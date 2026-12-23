use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, Method},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::TryStreamExt;
use reqwest::{header::WWW_AUTHENTICATE, Url};
use std::net::IpAddr;

use crate::{config::Upstreams, proxy, AppState};

use super::ProxyError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciTarget {
    pub registry: OciRegistry,
    pub repository: String,
    pub suffix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OciRegistry {
    DockerHub,
    Ghcr,
    Quay,
    Kubernetes,
    Gcr,
    Mcr,
    Elastic,
    Gitlab,
    Nvcr,
    Oracle,
}

impl OciRegistry {
    fn config_name(self) -> &'static str {
        match self {
            Self::DockerHub => "docker_hub",
            Self::Ghcr => "ghcr",
            Self::Quay => "quay",
            Self::Kubernetes => "kubernetes",
            Self::Gcr => "gcr",
            Self::Mcr => "mcr",
            Self::Elastic => "elastic",
            Self::Gitlab => "gitlab",
            Self::Nvcr => "nvcr",
            Self::Oracle => "oracle",
        }
    }
}

pub async fn root(State(state): State<AppState>) -> Result<Response, ProxyError> {
    if !state.config().is_enabled("oci") {
        return Err(ProxyError::Disabled("oci"));
    }

    Response::builder()
        .status(200)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .body(axum::body::Body::from("{}"))
        .map_err(|_| ProxyError::InvalidHeader)
}

pub async fn proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: axum::extract::Request,
) -> Result<Response, ProxyError> {
    let config = state.config();
    if !config.is_enabled("oci") {
        return Err(ProxyError::Disabled("oci"));
    }

    let target = parse_oci_path(&path)?;
    let upstream = build_upstream_url(&config.upstreams, &target, request.uri().query())?;
    forward_with_public_auth(
        &state,
        target.registry,
        request.method().clone(),
        upstream,
        request.headers(),
    )
    .await
}

pub(super) async fn forward_with_public_auth(
    state: &AppState,
    registry: OciRegistry,
    method: Method,
    url: Url,
    incoming_headers: &HeaderMap,
) -> Result<Response, ProxyError> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ProxyError::MethodNotAllowed);
    }

    let reqwest_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| ProxyError::MethodNotAllowed)?;
    let config = state.config();
    let candidates = config.upstream_candidates_for(&url);
    for (index, candidate) in candidates.iter().enumerate() {
        let result = send_with_public_auth(
            state,
            registry,
            reqwest_method.clone(),
            candidate.clone(),
            incoming_headers,
            &config,
        )
        .await;

        // Decide before streaming. Never replay a partially delivered blob.
        let (stage, reason, status) = match result {
            Ok(response)
                if matches!(
                    response.status(),
                    reqwest::StatusCode::OK
                        | reqwest::StatusCode::PARTIAL_CONTENT
                        | reqwest::StatusCode::NOT_MODIFIED
                ) =>
            {
                return response_to_axum(response).await;
            }
            Ok(ref response) => ("registry", "http_status", response.status()),
            Err((stage, ref error)) => (stage, failure_reason(stage, error), error.status_code()),
        };
        let upstream_status = match &result {
            Ok(response) => Some(response.status().as_u16()),
            Err((_, ProxyError::Upstream(error))) => error.status().map(|s| s.as_u16()),
            _ => None,
        };
        let attempt = index + 1;
        let total = candidates.len();
        let upstream = candidate.origin().ascii_serialization();
        let registry = registry.config_name();
        if let Some(next) = candidates.get(attempt) {
            tracing::warn!(
                registry,
                attempt,
                total,
                upstream,
                next_upstream = %next.origin().ascii_serialization(),
                stage,
                reason,
                upstream_status,
                "trying next OCI upstream"
            );
            continue;
        }
        tracing::warn!(
            registry,
            attempt,
            total,
            upstream,
            stage,
            reason,
            upstream_status,
            status = status.as_u16(),
            "all OCI upstreams failed"
        );
        let mut response = match result {
            Ok(response) => response_to_axum(response).await?,
            Err((_, error)) => {
                // reqwest errors can include query strings from signed URLs.
                let message = match error {
                    ProxyError::Upstream(_) => "upstream request failed".to_owned(),
                    _ => error.to_string(),
                };
                (
                    status,
                    Json(serde_json::json!({
                        "error": message, "attempts": total, "stage": stage, "reason": reason
                    })),
                )
                    .into_response()
            }
        };
        response
            .headers_mut()
            .insert("x-mirrorproxy-oci-attempts", HeaderValue::from(total));
        return Ok(response);
    }
    unreachable!("every OCI request has at least one upstream candidate")
}

fn failure_reason(stage: &str, error: &ProxyError) -> &'static str {
    match error {
        ProxyError::Upstream(e) if e.is_timeout() => "timeout",
        ProxyError::Upstream(e) if e.is_connect() => "connection_failed",
        ProxyError::Upstream(e) if e.is_status() => "http_status",
        ProxyError::UnsafeRedirect => "unsafe_redirect",
        ProxyError::UnsupportedTarget => "target_rejected",
        ProxyError::InvalidUrl if stage == "token_dns" => "resolution_failed",
        ProxyError::InvalidUrl if stage == "token_fetch" => "invalid_token_response_or_config",
        ProxyError::InvalidUrl => "invalid_url",
        ProxyError::MetadataTooLarge => "metadata_too_large",
        _ => "request_failed",
    }
}

async fn send_with_public_auth(
    state: &AppState,
    registry: OciRegistry,
    method: reqwest::Method,
    url: Url,
    incoming_headers: &HeaderMap,
    config: &crate::config::Config,
) -> Result<reqwest::Response, (&'static str, ProxyError)> {
    let client = state.client();
    let request = super::upstream_request(
        &client,
        method.clone(),
        url.clone(),
        incoming_headers,
        config,
    );

    let response = super::send_upstream_request(&client, config, request)
        .await
        .map_err(|err| ("registry", err))?;
    if response.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(response);
    }

    let Some(challenge) = response
        .headers()
        .get(WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_bearer_challenge)
    else {
        return Ok(response);
    };

    let realm = validate_bearer_realm(config, registry, response.url(), &challenge.realm)
        .map_err(|err| ("token_realm", err))?;
    let resolved = if should_delegate_dns_to_outbound_proxy(config, &realm) {
        None
    } else {
        Some(
            public_destination_addresses(&realm)
                .await
                .map_err(|err| ("token_dns", err))?,
        )
    };
    let token = fetch_bearer_token(config, realm, resolved.as_deref(), &challenge)
        .await
        .map_err(|err| ("token_fetch", err))?;
    let retry = super::upstream_request(&client, method, url, incoming_headers, config);

    super::send_upstream_request(&client, config, retry.bearer_auth(token))
        .await
        .map_err(|err| ("registry_retry", err))
}

async fn response_to_axum(response: reqwest::Response) -> Result<Response, ProxyError> {
    let status = response.status();
    let headers = response.headers().clone();
    let stream = response.bytes_stream().map_err(std::io::Error::other);

    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        if let Some(name) = name {
            if should_forward_oci_response_header(&name) {
                builder = builder.header(name, value);
            }
        }
    }

    builder
        .body(axum::body::Body::from_stream(stream))
        .map_err(|_| ProxyError::InvalidHeader)
}

fn build_upstream_url(
    upstreams: &Upstreams,
    target: &OciTarget,
    query: Option<&str>,
) -> Result<Url, ProxyError> {
    let base = match target.registry {
        OciRegistry::DockerHub => &upstreams.docker_hub,
        OciRegistry::Ghcr => &upstreams.ghcr,
        OciRegistry::Quay => &upstreams.quay,
        OciRegistry::Kubernetes => &upstreams.kubernetes,
        OciRegistry::Gcr => &upstreams.gcr,
        OciRegistry::Mcr => &upstreams.mcr,
        OciRegistry::Elastic => &upstreams.elastic,
        OciRegistry::Gitlab => &upstreams.gitlab,
        OciRegistry::Nvcr => &upstreams.nvcr,
        OciRegistry::Oracle => &upstreams.oracle,
    };
    let path = format!("/v2/{}/{}", target.repository, target.suffix);
    proxy::build_url(base, &path, query)
}

pub fn parse_oci_path(path: &str) -> Result<OciTarget, ProxyError> {
    let parts = path
        .trim_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();

    let marker_index = parts
        .iter()
        .position(|part| matches!(*part, "manifests" | "blobs" | "tags" | "referrers"))
        .ok_or(ProxyError::InvalidUrl)?;

    if marker_index == 0 || marker_index + 2 != parts.len() {
        return Err(ProxyError::InvalidUrl);
    }

    if parts
        .iter()
        .any(|part| *part == "." || *part == ".." || part.contains('\\') || part.contains('\0'))
    {
        return Err(ProxyError::InvalidUrl);
    }

    let repo_parts = &parts[..marker_index];
    let suffix = parts[marker_index..].join("/");
    let (registry, repository_parts) = match repo_parts[0] {
        "ghcr.io" => (OciRegistry::Ghcr, &repo_parts[1..]),
        "quay.io" => (OciRegistry::Quay, &repo_parts[1..]),
        "registry.k8s.io" => (OciRegistry::Kubernetes, &repo_parts[1..]),
        // k8s.gcr.io is a frozen legacy endpoint. Keep accepting old image
        // references while serving them from the current Kubernetes registry.
        "k8s.gcr.io" => (OciRegistry::Kubernetes, &repo_parts[1..]),
        "gcr.io" => (OciRegistry::Gcr, &repo_parts[1..]),
        "mcr.microsoft.com" => (OciRegistry::Mcr, &repo_parts[1..]),
        "docker.elastic.co" => (OciRegistry::Elastic, &repo_parts[1..]),
        "registry.gitlab.com" => (OciRegistry::Gitlab, &repo_parts[1..]),
        "nvcr.io" => (OciRegistry::Nvcr, &repo_parts[1..]),
        "container-registry.oracle.com" => (OciRegistry::Oracle, &repo_parts[1..]),
        _ => (OciRegistry::DockerHub, repo_parts),
    };

    if repository_parts.is_empty() {
        return Err(ProxyError::InvalidUrl);
    }

    let repository = if registry == OciRegistry::DockerHub && repository_parts.len() == 1 {
        format!("library/{}", repository_parts[0])
    } else {
        repository_parts.join("/")
    };

    Ok(OciTarget {
        registry,
        repository,
        suffix,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BearerChallenge {
    realm: String,
    service: Option<String>,
    scope: Option<String>,
}

fn parse_bearer_challenge(value: &str) -> Option<BearerChallenge> {
    let value = value.trim();
    let params = value.strip_prefix("Bearer ")?;
    let mut challenge = BearerChallenge {
        realm: String::new(),
        service: None,
        scope: None,
    };

    for part in params.split(',') {
        let (key, raw_value) = part.trim().split_once('=')?;
        let parsed_value = raw_value.trim().trim_matches('"').to_string();
        match key {
            "realm" => challenge.realm = parsed_value,
            "service" => challenge.service = Some(parsed_value),
            "scope" => challenge.scope = Some(parsed_value),
            _ => {}
        }
    }

    (!challenge.realm.is_empty()).then_some(challenge)
}

async fn fetch_bearer_token(
    config: &crate::config::Config,
    mut url: Url,
    resolved: Option<&[std::net::SocketAddr]>,
    challenge: &BearerChallenge,
) -> Result<String, ProxyError> {
    if let Some(service) = challenge.service.as_deref() {
        url.query_pairs_mut().append_pair("service", service);
    }
    if let Some(scope) = &challenge.scope {
        url.query_pairs_mut().append_pair("scope", scope);
    }

    let host = url.host_str().ok_or(ProxyError::InvalidUrl)?;
    let mut client_builder = crate::build_upstream_client_builder(config)
        .map_err(|_| ProxyError::InvalidUrl)?
        .redirect(reqwest::redirect::Policy::none());
    if let Some(resolved) = resolved {
        client_builder = client_builder.resolve_to_addrs(host, resolved);
    }
    let client = client_builder.build()?;
    let response = client.get(url).send().await?.error_for_status()?;
    let bytes = super::read_metadata(response, 1024 * 1024).await?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| ProxyError::InvalidUrl)?;

    value
        .get("token")
        .or_else(|| value.get("access_token"))
        .and_then(|value| value.as_str())
        .map(ToString::to_string)
        .ok_or(ProxyError::InvalidUrl)
}

fn validate_bearer_realm(
    config: &crate::config::Config,
    registry: OciRegistry,
    challenged_url: &Url,
    realm: &str,
) -> Result<Url, ProxyError> {
    let url = Url::parse(realm).map_err(|_| {
        tracing::warn!(
            registry = registry.config_name(),
            "rejected unparseable OCI bearer token realm"
        );
        ProxyError::InvalidUrl
    })?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        tracing::warn!(
            registry = registry.config_name(),
            realm_scheme = url.scheme(),
            "rejected OCI bearer token realm with invalid scheme, credentials, or fragment"
        );
        return Err(ProxyError::InvalidUrl);
    }

    let allowed = same_origin(&url, challenged_url)
        || config
            .oci_token_issuers
            .get(registry.config_name())
            .into_iter()
            .flatten()
            .filter_map(|issuer| Url::parse(issuer).ok())
            .any(|issuer| same_origin(&url, &issuer));
    if !allowed {
        tracing::warn!(
            registry = registry.config_name(),
            realm_origin = %url.origin().ascii_serialization(),
            challenged_origin = %challenged_url.origin().ascii_serialization(),
            "rejected OCI bearer token realm not allowed by [oci_token_issuers]"
        );
        return Err(ProxyError::UnsupportedTarget);
    }
    Ok(url)
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

pub(super) async fn public_destination_addresses(
    url: &Url,
) -> Result<Vec<std::net::SocketAddr>, ProxyError> {
    let host = url.host_str().ok_or(ProxyError::InvalidUrl)?;
    let port = url.port_or_known_default().ok_or(ProxyError::InvalidUrl)?;
    if let Ok(address) = host.parse::<IpAddr>() {
        if is_public_address(address) {
            return Ok(vec![std::net::SocketAddr::new(address, port)]);
        }
        tracing::warn!(
            host,
            port,
            "rejected non-public IP address for upstream destination"
        );
        return Err(ProxyError::UnsupportedTarget);
    }

    let lookup = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await;
    let addresses = match lookup {
        Ok(Ok(resolved)) => resolved.take(64).collect::<Vec<_>>(),
        Ok(Err(error)) => {
            tracing::warn!(host, port, %error, "DNS lookup failed for upstream destination");
            return Err(ProxyError::InvalidUrl);
        }
        Err(_) => {
            tracing::warn!(host, port, "DNS lookup timed out for upstream destination");
            return Err(ProxyError::InvalidUrl);
        }
    };
    if addresses.is_empty()
        || !addresses
            .iter()
            .all(|address| is_public_address(address.ip()))
    {
        let rejected_ips = addresses
            .iter()
            .filter(|address| !is_public_address(address.ip()))
            .map(|address| address.ip().to_string())
            .collect::<Vec<_>>();
        tracing::warn!(
            host,
            port,
            resolved_count = addresses.len(),
            ?rejected_ips,
            "rejected upstream destination resolving to empty or non-public IP addresses"
        );
        return Err(ProxyError::UnsupportedTarget);
    }
    Ok(addresses)
}

pub(super) fn should_delegate_dns_to_outbound_proxy(
    config: &crate::config::Config,
    url: &Url,
) -> bool {
    if !config.outbound_proxy.enabled {
        return false;
    }
    let Ok(proxy_url) = Url::parse(&config.outbound_proxy.url) else {
        return false;
    };
    // Only proxy schemes that perform remote DNS resolution should bypass local
    // DNS lookup. Plain socks5 resolves DNS locally.
    if !matches!(proxy_url.scheme(), "http" | "https" | "socks5h") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    // Literal IP addresses never need DNS and are always validated locally.
    if host.parse::<IpAddr>().is_ok() {
        return false;
    }
    if !is_public_domain_name(host) {
        return false;
    }
    !host_matches_no_proxy(host, &config.outbound_proxy.no_proxy)
}

fn is_public_domain_name(host: &str) -> bool {
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    normalized.contains('.')
        && normalized != "localhost"
        && !normalized.ends_with(".localhost")
        && !normalized.ends_with(".local")
        && !normalized.ends_with(".internal")
        && !normalized.ends_with(".home.arpa")
}

fn host_matches_no_proxy(host: &str, no_proxy: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    no_proxy.iter().any(|raw| {
        let entry = raw.trim().to_ascii_lowercase();
        if entry.is_empty() {
            return false;
        }
        if entry == "*" {
            return true;
        }
        // Fail closed on host match even if a port suffix was specified.
        let pattern = if entry.starts_with('[') {
            entry
                .split(']')
                .next()
                .map(|part| part.trim_start_matches('['))
                .unwrap_or(&entry)
        } else {
            entry.split(':').next().unwrap_or(&entry)
        };
        let domain = pattern.trim_start_matches('.').trim_end_matches('.');
        !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
    })
}

fn is_public_address(address: IpAddr) -> bool {
    crate::download::public_ip(address)
}

fn should_forward_oci_response_header(name: &header::HeaderName) -> bool {
    !matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "clear-site-data"
            | "connection"
            | "http2-settings"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "x-mirrorproxy-cache"
            | "x-mirrorproxy-oci-attempts"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_official_image() {
        let target = parse_oci_path("nginx/manifests/latest").unwrap();
        assert_eq!(target.registry, OciRegistry::DockerHub);
        assert_eq!(target.repository, "library/nginx");
        assert_eq!(target.suffix, "manifests/latest");
    }

    #[test]
    fn parses_docker_user_image() {
        let target = parse_oci_path("user/image/blobs/sha256:abc").unwrap();
        assert_eq!(target.registry, OciRegistry::DockerHub);
        assert_eq!(target.repository, "user/image");
        assert_eq!(target.suffix, "blobs/sha256:abc");
    }

    #[test]
    fn parses_prefixed_registries() {
        let ghcr = parse_oci_path("ghcr.io/user/image/manifests/latest").unwrap();
        assert_eq!(ghcr.registry, OciRegistry::Ghcr);
        assert_eq!(ghcr.repository, "user/image");

        let quay = parse_oci_path("quay.io/org/image/tags/list").unwrap();
        assert_eq!(quay.registry, OciRegistry::Quay);
        assert_eq!(quay.repository, "org/image");

        let k8s = parse_oci_path("registry.k8s.io/pause/manifests/3.8").unwrap();
        assert_eq!(k8s.registry, OciRegistry::Kubernetes);
        assert_eq!(k8s.repository, "pause");

        let legacy_k8s = parse_oci_path("k8s.gcr.io/pause/manifests/3.8").unwrap();
        assert_eq!(legacy_k8s.registry, OciRegistry::Kubernetes);
        assert_eq!(legacy_k8s.repository, "pause");

        let gcr = parse_oci_path("gcr.io/google-containers/pause/manifests/3.9").unwrap();
        assert_eq!(gcr.registry, OciRegistry::Gcr);
        assert_eq!(gcr.repository, "google-containers/pause");

        let mcr = parse_oci_path("mcr.microsoft.com/dotnet/runtime/manifests/8.0").unwrap();
        assert_eq!(mcr.registry, OciRegistry::Mcr);
        assert_eq!(mcr.repository, "dotnet/runtime");

        let elastic =
            parse_oci_path("docker.elastic.co/elasticsearch/elasticsearch/manifests/8.13.4")
                .unwrap();
        assert_eq!(elastic.registry, OciRegistry::Elastic);
        assert_eq!(elastic.repository, "elasticsearch/elasticsearch");

        let gitlab = parse_oci_path(
            "registry.gitlab.com/gitlab-org/gitlab-runner/gitlab-runner-helper/manifests/x86_64-latest",
        )
        .unwrap();
        assert_eq!(gitlab.registry, OciRegistry::Gitlab);
        assert_eq!(
            gitlab.repository,
            "gitlab-org/gitlab-runner/gitlab-runner-helper"
        );

        let nvcr = parse_oci_path("nvcr.io/nvidia/cuda/manifests/12.6.0-base-ubuntu22.04").unwrap();
        assert_eq!(nvcr.registry, OciRegistry::Nvcr);
        assert_eq!(nvcr.repository, "nvidia/cuda");

        let oracle =
            parse_oci_path("container-registry.oracle.com/os/oraclelinux/manifests/9-slim")
                .unwrap();
        assert_eq!(oracle.registry, OciRegistry::Oracle);
        assert_eq!(oracle.repository, "os/oraclelinux");
    }

    #[test]
    fn parses_oci_referrers_path() {
        let target = parse_oci_path(
            "ghcr.io/agentscope/qwenpaw/referrers/sha256:b170f205b6e46dcb5f35af839daa334132de869804686204cba357cc1b07f02f",
        )
        .unwrap();
        assert_eq!(target.registry, OciRegistry::Ghcr);
        assert_eq!(target.repository, "agentscope/qwenpaw");
        assert_eq!(
            target.suffix,
            "referrers/sha256:b170f205b6e46dcb5f35af839daa334132de869804686204cba357cc1b07f02f"
        );
    }

    #[test]
    fn builds_new_registry_upstream_urls() {
        let upstreams = Upstreams::default();
        for (path, expected) in [
            (
                "gcr.io/google-containers/pause/manifests/3.9",
                "https://gcr.io/v2/google-containers/pause/manifests/3.9",
            ),
            (
                "mcr.microsoft.com/dotnet/runtime/manifests/8.0",
                "https://mcr.microsoft.com/v2/dotnet/runtime/manifests/8.0",
            ),
            (
                "docker.elastic.co/elasticsearch/elasticsearch/manifests/8.13.4",
                "https://docker.elastic.co/v2/elasticsearch/elasticsearch/manifests/8.13.4",
            ),
            (
                "k8s.gcr.io/pause/manifests/3.8",
                "https://registry.k8s.io/v2/pause/manifests/3.8",
            ),
            (
                "registry.gitlab.com/gitlab-org/gitlab-runner/gitlab-runner-helper/manifests/x86_64-latest",
                "https://registry.gitlab.com/v2/gitlab-org/gitlab-runner/gitlab-runner-helper/manifests/x86_64-latest",
            ),
            (
                "nvcr.io/nvidia/cuda/manifests/12.6.0-base-ubuntu22.04",
                "https://nvcr.io/v2/nvidia/cuda/manifests/12.6.0-base-ubuntu22.04",
            ),
            (
                "container-registry.oracle.com/os/oraclelinux/manifests/9-slim",
                "https://container-registry.oracle.com/v2/os/oraclelinux/manifests/9-slim",
            ),
        ] {
            let target = parse_oci_path(path).unwrap();
            assert_eq!(
                build_upstream_url(&upstreams, &target, None)
                    .unwrap()
                    .as_str(),
                expected
            );
        }
    }

    #[test]
    fn rejects_invalid_oci_paths() {
        assert!(parse_oci_path("nginx").is_err());
        assert!(parse_oci_path("ghcr.io/manifests/latest").is_err());
        assert!(parse_oci_path("../nginx/manifests/latest").is_err());
        assert!(parse_oci_path("nginx/manifests/..").is_err());
        assert!(parse_oci_path("nginx/manifests/latest/../../admin").is_err());
        assert!(parse_oci_path("nginx/blobs/sha256:abc/extra").is_err());
    }

    #[test]
    fn oci_response_headers_strip_cookies_and_site_data() {
        assert!(!should_forward_oci_response_header(&header::SET_COOKIE));
        assert!(!should_forward_oci_response_header(
            &header::HeaderName::from_static("clear-site-data")
        ));
        assert!(!should_forward_oci_response_header(
            &header::HeaderName::from_static("http2-settings")
        ));
        assert!(should_forward_oci_response_header(&header::CONTENT_TYPE));
    }

    #[test]
    fn oci_public_address_blocks_azure_wireserver_and_non_global_ipv6() {
        assert!(!is_public_address("168.63.129.16".parse().unwrap()));
        assert!(!is_public_address("64:ff9b::1.1.1.1".parse().unwrap()));
        assert!(!is_public_address("fec0::1".parse().unwrap()));
        assert!(!is_public_address("2002::1".parse().unwrap()));
        assert!(is_public_address("1.1.1.1".parse().unwrap()));
        assert!(is_public_address("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn parses_bearer_challenge() {
        let challenge = parse_bearer_challenge(
            r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/nginx:pull""#,
        )
        .unwrap();

        assert_eq!(challenge.realm, "https://auth.docker.io/token");
        assert_eq!(challenge.service.as_deref(), Some("registry.docker.io"));
        assert_eq!(
            challenge.scope.as_deref(),
            Some("repository:library/nginx:pull")
        );
    }

    #[test]
    fn bearer_realms_are_bound_to_registry_issuers() {
        let config = crate::config::Config::default();
        let docker =
            Url::parse("https://registry-1.docker.io/v2/library/nginx/manifests/latest").unwrap();
        assert!(validate_bearer_realm(
            &config,
            OciRegistry::DockerHub,
            &docker,
            "https://auth.docker.io/token"
        )
        .is_ok());
        assert!(validate_bearer_realm(
            &config,
            OciRegistry::DockerHub,
            &docker,
            "https://registry-1.docker.io/token"
        )
        .is_ok());
        assert!(validate_bearer_realm(
            &config,
            OciRegistry::DockerHub,
            &docker,
            "https://attacker.example/token"
        )
        .is_err());
        assert!(validate_bearer_realm(
            &config,
            OciRegistry::DockerHub,
            &docker,
            "http://auth.docker.io/token"
        )
        .is_err());
    }

    #[test]
    fn private_and_special_token_addresses_are_rejected() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
        ] {
            assert!(!is_public_address(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public_address(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn delegates_oci_token_dns_only_for_remote_resolving_outbound_proxies() {
        let token_url = Url::parse("https://auth.docker.io/token").unwrap();
        let literal_ip_url = Url::parse("https://127.0.0.1/token").unwrap();
        let public_ip_url = Url::parse("https://1.1.1.1/token").unwrap();

        let mut config = crate::config::Config::default();
        assert!(!should_delegate_dns_to_outbound_proxy(&config, &token_url));

        config.outbound_proxy.enabled = true;
        for scheme in [
            "http://127.0.0.1:7890",
            "https://proxy.example:8443",
            "socks5h://127.0.0.1:1080",
        ] {
            config.outbound_proxy.url = scheme.to_string();
            assert!(
                should_delegate_dns_to_outbound_proxy(&config, &token_url),
                "{scheme} should delegate DNS"
            );
            assert!(
                !should_delegate_dns_to_outbound_proxy(&config, &literal_ip_url),
                "literal private IP must stay locally validated"
            );
            assert!(
                !should_delegate_dns_to_outbound_proxy(&config, &public_ip_url),
                "literal public IP needs no DNS delegation"
            );
            for internal in [
                "https://localhost/token",
                "https://sub.localhost/token",
                "https://service.local/token",
                "https://metadata.google.internal/token",
                "https://intranet/token",
            ] {
                let internal_url = Url::parse(internal).unwrap();
                assert!(
                    !should_delegate_dns_to_outbound_proxy(&config, &internal_url),
                    "internal hostname {internal} must not bypass local validation"
                );
            }
        }

        config.outbound_proxy.url = "socks5://127.0.0.1:1080".to_string();
        assert!(!should_delegate_dns_to_outbound_proxy(&config, &token_url));

        config.outbound_proxy.url = "socks5h://127.0.0.1:1080".to_string();
        for no_proxy in [
            vec!["auth.docker.io".to_string()],
            vec![".docker.io".to_string()],
            vec!["docker.io:443".to_string()],
            vec!["*".to_string()],
        ] {
            config.outbound_proxy.no_proxy = no_proxy.clone();
            assert!(
                !should_delegate_dns_to_outbound_proxy(&config, &token_url),
                "no_proxy {no_proxy:?} must disable DNS delegation"
            );
        }
    }
}
