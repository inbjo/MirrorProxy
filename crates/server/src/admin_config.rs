//! Authenticated runtime configuration reads and serialized, versioned updates.
use super::*;

pub(super) const CONFIG_REVISION: HeaderName =
    HeaderName::from_static("x-mirrorproxy-config-revision");

pub(super) fn config_version_headers(revision: &str) -> [(HeaderName, String); 2] {
    [
        (CONFIG_REVISION, revision.to_owned()),
        (header::ETAG, format!("\"{revision}\"")),
    ]
}

pub(super) async fn admin_config(headers: HeaderMap, State(state): State<AppState>) -> Response {
    match is_admin_authorized(&headers, &state).await {
        Ok(true) => {
            let runtime = state.runtime.read().unwrap();
            (
                config_version_headers(&runtime.revision),
                [(header::CACHE_CONTROL, "no-store")],
                Json(admin_config_value((*runtime.config).clone())),
            )
                .into_response()
        }
        Ok(false) => unauthorized_response(),
        Err(error) => {
            tracing::error!(%error, "administrator authorization query failed");
            internal_error_response()
        }
    }
}

pub(super) async fn update_admin_config(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(next): Json<Config>,
) -> Response {
    // Finish persist + publish even if the saving browser disconnects.
    let pending = state.database.tasks.enter();
    tokio::spawn(async move {
        let _pending = pending;
        update_admin_config_inner(headers, State(state), Json(next)).await
    })
    .await
    .unwrap_or_else(|_| internal_error_response())
}

pub(super) async fn update_admin_config_inner(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(mut next_config): Json<Config>,
) -> Response {
    let identity = match authenticated_admin(&headers, &state).await {
        Ok(Some(identity)) => identity,
        Ok(None) => return unauthorized_response(),
        Err(error) => {
            tracing::error!(%error, "administrator authorization query failed");
            return internal_error_response();
        }
    };

    let _update = state.config_update.lock().await;
    let revision = state.runtime.read().unwrap().revision.clone();
    let etag = format!("\"{revision}\"");
    if headers
        .get_all(CONFIG_REVISION)
        .iter()
        .any(|value| value.as_bytes() != revision.as_bytes())
        || headers
            .get_all(header::IF_MATCH)
            .iter()
            .any(|value| value.as_bytes() != etag.as_bytes())
    {
        return (StatusCode::PRECONDITION_FAILED, Json(serde_json::json!({"error":"configuration changed; reload before saving","code":"config_conflict"}))).into_response();
    }
    let current = state.config();
    if next_config.download != current.download && identity.role != "super_admin" {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error":"super administrator access required"})),
        )
            .into_response();
    }
    if next_config.alerts.webhook_url.trim().is_empty()
        && !current.alerts.webhook_url.trim().is_empty()
    {
        next_config.alerts.webhook_url = current.alerts.webhook_url.clone();
    }
    if next_config
        .outbound_proxy
        .username
        .as_deref()
        .is_none_or(|username| username.trim().is_empty())
    {
        next_config.outbound_proxy.username = None;
        next_config.outbound_proxy.password = None;
    } else if next_config.outbound_proxy.password.is_none()
        && next_config.outbound_proxy.username == current.outbound_proxy.username
    {
        next_config.outbound_proxy.password = current.outbound_proxy.password.clone();
    }
    // ACME settings and temporary proxy pause use dedicated endpoints so
    // general runtime configuration saves never overwrite them.
    next_config.acme = current.acme.clone();
    next_config.proxy_pause = current.proxy_pause.clone();
    if next_config.alerts.enabled && next_config.alerts.email_enabled {
        match state.database.smtp_settings().await {
            Ok(Some(settings)) if settings.enabled => {}
            Ok(_) => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "SMTP must be enabled before email alerts can be enabled"
                    })),
                )
                    .into_response();
            }
            Err(error) => {
                tracing::error!(%error, "failed to validate SMTP for email alerts");
                return internal_error_response();
            }
        }
    }
    next_config.upstreams.fill_system_repository_defaults();
    if let Err(error) = next_config.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response();
    }
    // Private per-upstream credentials remain service-owned.
    next_config.upstream_auth = current.upstream_auth.clone();
    if next_config.listen_addr != current.listen_addr
        || next_config.management != current.management
        || next_config.database_path != current.database_path
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "listener addresses and database_path cannot be changed through the runtime API; update the service configuration and restart"
            })),
        )
            .into_response();
    }
    let next_webauthn = if next_config.webauthn != current.webauthn {
        if next_config.webauthn.require_passkey {
            match state
                .database
                .admins_without_minimum_passkeys(2, &next_config.webauthn.break_glass_username)
                .await
            {
                Ok(admins) if admins.is_empty() => {}
                Ok(admins) => {
                    return conflict_response(&format!(
                        "cannot require passkeys until every non-break-glass administrator has two passkeys: {}",
                        admins.join(", ")
                    ));
                }
                Err(error) => {
                    tracing::error!(%error, "failed to verify administrator passkey readiness");
                    return internal_error_response();
                }
            }
        }
        match build_webauthn(&next_config) {
            Ok(webauthn) => Some(webauthn),
            Err(error) => return bad_request_response(error.to_string()),
        }
    } else {
        None
    };
    let next_client = if next_config.timeout.request_secs != current.timeout.request_secs
        || next_config.outbound_proxy != current.outbound_proxy
        || next_config.upstream_tls != current.upstream_tls
    {
        match build_upstream_client(&next_config) {
            Ok(client) => Some(client),
            Err(error) => return bad_request_response(error.to_string()),
        }
    } else {
        None
    };
    let restart_required = if next_config.geoip != current.geoip {
        vec!["geoip"]
    } else {
        Vec::new()
    };
    if let Err(error) = state
        .database
        .save_runtime_config(
            &identity.username,
            &next_config,
            "update runtime configuration",
        )
        .await
    {
        tracing::error!(%error, "failed to save runtime configuration");
        return internal_error_response();
    }
    if next_config.download != current.download {
        state.downloads.cancel_all();
    }
    state.upstream_selector.configure(&next_config);
    {
        let mut runtime = state.runtime.write().unwrap();
        runtime.config = Arc::new(next_config.clone());
        if let Some(client) = next_client {
            runtime.client = client;
        }
        if let Some(webauthn) = next_webauthn {
            runtime.webauthn = webauthn;
        }
        runtime.revision = uuid::Uuid::new_v4().to_string();
    }
    log_upstream_tls_configuration(&next_config);
    let version_headers = config_version_headers(&state.runtime.read().unwrap().revision);
    (
        version_headers,
        Json(AdminConfigUpdateResponse {
            config: admin_config_value(next_config),
            restart_required,
        }),
    )
        .into_response()
}

pub(super) fn admin_config_value(mut config: Config) -> serde_json::Value {
    let has_password = config.outbound_proxy.password.is_some();
    let has_alert_webhook = !config.alerts.webhook_url.is_empty();
    config.outbound_proxy.password = None;
    config.alerts.webhook_url.clear();
    let mut value = serde_json::to_value(config).expect("configuration is serializable");
    value["built_in_os_repositories"] =
        serde_json::json!(crate::config::additional_system_repositories()
            .map(|repository| repository.code)
            .collect::<Vec<_>>());
    let client_endpoints: std::collections::BTreeMap<_, _> = value["upstreams"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, upstream)| upstream.is_string())
        .filter_map(|(name, _)| upstream_client_endpoint(name).map(|endpoint| (name, endpoint)))
        .collect();
    value["upstream_client_endpoints"] = serde_json::json!(client_endpoints);
    if let Some(outbound_proxy) = value
        .get_mut("outbound_proxy")
        .and_then(serde_json::Value::as_object_mut)
    {
        outbound_proxy.insert("has_password".into(), has_password.into());
    }
    if let Some(alerts) = value
        .get_mut("alerts")
        .and_then(serde_json::Value::as_object_mut)
    {
        alerts.insert("has_webhook_url".into(), has_alert_webhook.into());
    }
    value
}

#[derive(Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum UpstreamClientEndpoint {
    Url(&'static str),
    Repository(String),
    DockerMirror,
    ImagePrefix(&'static str),
    Internal,
}

fn upstream_client_endpoint(name: &str) -> Option<UpstreamClientEndpoint> {
    use UpstreamClientEndpoint as Endpoint;
    let target = match name {
        "pypi_files" | "crates_api" => return Some(Endpoint::Internal),
        "github_raw" => return Some(Endpoint::Url("/https://raw.githubusercontent.com/")),
        "docker_hub" => return Some(Endpoint::DockerMirror),
        "alpine" | "openwrt" | "termux" | "debian" | "ubuntu" | "fedora" | "archlinux"
        | "opensuse" | "void" | "gentoo" | "freebsd" => {
            return Some(Endpoint::Repository(format!("/os/{name}")))
        }
        "packagist" => "composer",
        "opam" => "ocaml",
        "go_proxy" => "go",
        "luarocks" => "lua",
        "pub_repository" => "pub",
        "crates_index" => "cargo",
        "pypi_simple" => "pip",
        name => name,
    };
    if let Some(registry) = catalog::CONTAINER_REGISTRIES
        .iter()
        .find(|registry| registry.code == name && !registry.legacy)
    {
        return Some(Endpoint::ImagePrefix(registry.host));
    }
    catalog::TARGET_SOURCES
        .iter()
        .find(|entry| entry.target_code == target && entry.provider_code == "mirrorproxy")
        .map(|entry| Endpoint::Url(entry.repo_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_config_classifies_every_upstream_and_uses_client_specific_entries() {
        let config = admin_config_value(Config::default());
        let endpoints = &config["upstream_client_endpoints"];
        for (name, _) in config["upstreams"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, entry)| entry.is_string())
        {
            assert!(
                endpoints.get(name).is_some(),
                "missing client entry for {name}"
            );
        }
        for (name, path) in [
            ("winget", "/winget/cache"),
            ("npm", "/npm/"),
            ("pypi_simple", "/pypi/simple/"),
            ("crates_index", "/crates-index/"),
            ("nuget", "/nuget/v3/index.json"),
        ] {
            assert_eq!(
                endpoints[name],
                serde_json::json!({"kind":"url","value":path})
            );
        }
        assert_eq!(
            endpoints["pypi_files"],
            serde_json::json!({"kind":"internal"})
        );
        assert_eq!(
            endpoints["crates_api"],
            serde_json::json!({"kind":"internal"})
        );
        assert_eq!(
            endpoints["debian"],
            serde_json::json!({"kind":"repository","value":"/os/debian"})
        );
        assert_eq!(
            endpoints["docker_hub"],
            serde_json::json!({"kind":"docker_mirror"})
        );
        assert_eq!(
            endpoints["ghcr"],
            serde_json::json!({"kind":"image_prefix","value":"ghcr.io"})
        );
    }
}
