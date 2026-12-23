use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue},
    response::Response,
};
use bytes::Bytes;
use reqwest::Url;
use serde_json::Value;

use crate::{proxy, AppState};

use super::ProxyError;

pub async fn root(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ProxyError> {
    let public_base_url = state.public_base_url(&headers);
    proxy_composer_path(state, "packages.json", None, public_base_url, None).await
}

pub async fn proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: axum::extract::Request,
) -> Result<Response, ProxyError> {
    let query = request.uri().query().map(ToString::to_string);
    let public_base_url = state.public_base_url(request.headers());
    proxy_composer_path(
        state,
        &path,
        query.as_deref(),
        public_base_url,
        Some(request),
    )
    .await
}

async fn proxy_composer_path(
    state: AppState,
    path: &str,
    query: Option<&str>,
    public_base_url: String,
    request: Option<axum::extract::Request>,
) -> Result<Response, ProxyError> {
    let config = state.config();
    if !config.is_enabled("composer") {
        return Err(ProxyError::Disabled("composer"));
    }

    let clean_path = sanitize_path(path)?;
    let mut repository = Url::parse(proxy::select_upstream(&config.upstreams.packagist)?)
        .map_err(|_| ProxyError::InvalidUrl)?;
    let prefix = repository.path().trim_end_matches('/');
    repository.set_path(&format!("{prefix}/"));
    repository.set_query(None);
    repository.set_fragment(None);
    let mut url = repository.clone();
    url.set_path(&format!("{}{clean_path}", repository.path()));
    url.set_query(query);
    let method = request
        .as_ref()
        .map(|req| req.method().clone())
        .unwrap_or(axum::http::Method::GET);

    if clean_path.ends_with(".json") {
        let headers = request
            .as_ref()
            .map(|req| req.headers())
            .cloned()
            .unwrap_or_default();
        let response = super::send_upstream_request(
            &state.client(),
            &config,
            state
                .client()
                .get(url)
                .headers(to_reqwest_headers(&headers)),
        )
        .await?;
        let status = response.status();
        let is_json = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|content_type| content_type.contains("json"))
            .unwrap_or(false);

        if status.is_success() && is_json {
            return rewrite_json_response(
                status,
                super::read_metadata(response, super::PACKAGE_METADATA_LIMIT).await?,
                &public_base_url,
                &repository,
                config.is_enabled("github"),
            );
        }

        return Response::builder()
            .status(status)
            .body(Body::from_stream(response.bytes_stream()))
            .map_err(|_| ProxyError::InvalidHeader);
    }

    let headers = request
        .as_ref()
        .map(|req| req.headers())
        .cloned()
        .unwrap_or_default();
    proxy::forward(&state, method, url, &headers).await
}

fn sanitize_path(path: &str) -> Result<String, ProxyError> {
    let path = path.trim_start_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| matches!(part, "." | "..") || part.contains('\0'))
    {
        return Err(ProxyError::InvalidUrl);
    }
    Ok(path.to_string())
}

fn rewrite_json_response(
    status: reqwest::StatusCode,
    bytes: Bytes,
    public_base_url: &str,
    repository: &Url,
    github_enabled: bool,
) -> Result<Response, ProxyError> {
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| ProxyError::InvalidUrl)?;
    rewrite_urls(&mut value, public_base_url, repository, github_enabled);
    let body = serde_json::to_vec(&value).map_err(|_| ProxyError::InvalidUrl)?;

    Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, super::metadata_cache_value())
        .header(header::VARY, super::metadata_vary_value())
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .body(Body::from(body))
        .map_err(|_| ProxyError::InvalidHeader)
}

fn rewrite_urls(value: &mut Value, public_base_url: &str, repository: &Url, github_enabled: bool) {
    let base = public_base_url.trim_end_matches('/');
    // Composer follows metadata-url before ever seeing a package's dist URL.
    for key in ["metadata-url", "providers-url", "providers-lazy-url"] {
        if let Some(Value::String(template)) = value.get_mut(key) {
            if let Some(rewritten) = repository_url(template, base, repository) {
                *template = rewritten;
            }
        }
    }
    if let Some(Value::String(summary)) = value.pointer_mut("/filter/summary-url") {
        if let Some(rewritten) = repository_url(summary, base, repository) {
            *summary = rewritten;
        }
    }

    // Packagist v2 uses arrays, while inline package versions can be keyed by version.
    let Some(packages) = value.get_mut("packages").and_then(Value::as_object_mut) else {
        return;
    };
    for versions in packages.values_mut() {
        let rewrite = |package: &mut Value| {
            for field in ["dist", "source"] {
                let Some(Value::String(url)) =
                    package.get_mut(field).and_then(|v| v.get_mut("url"))
                else {
                    continue;
                };
                if github_enabled
                    && !base.is_empty()
                    && super::github::is_github_proxy_path(&format!("/{url}"))
                {
                    *url = proxy::proxied_absolute_url(base, url);
                } else if let Some(rewritten) = repository_url(url, base, repository) {
                    *url = rewritten;
                }
            }
        };
        match versions {
            Value::Array(entries) => entries.iter_mut().for_each(rewrite),
            Value::Object(entries) => entries.values_mut().for_each(rewrite),
            _ => {}
        }
    }
}

fn repository_url(raw: &str, base: &str, repository: &Url) -> Option<String> {
    let url = repository.join(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return None;
    }
    let suffix = &url[url::Position::BeforePath..];
    let relative = if url.origin() == repository.origin() {
        suffix.strip_prefix(repository.path())?
    } else {
        url.as_str().strip_prefix("https://repo.packagist.org/")?
    };
    Some(format!("{base}/composer/{relative}"))
}

fn to_reqwest_headers(headers: &axum::http::HeaderMap) -> reqwest::header::HeaderMap {
    let mut out = reqwest::header::HeaderMap::new();
    for (name, value) in headers {
        if name == header::ACCEPT_ENCODING || !super::should_forward_request_header(name) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
            reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            out.insert(name, value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rejects_path_traversal() {
        assert!(sanitize_path("../packages.json").is_err());
        assert!(sanitize_path("p/provider.json").is_ok());
    }

    #[test]
    fn filters_host_credentials_and_hop_by_hop_headers() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("mirror.example"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        headers.insert(header::COOKIE, HeaderValue::from_static("session=secret"));
        headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));

        let forwarded = to_reqwest_headers(&headers);

        assert!(!forwarded.contains_key(reqwest::header::HOST));
        assert!(!forwarded.contains_key(reqwest::header::AUTHORIZATION));
        assert!(!forwarded.contains_key(reqwest::header::COOKIE));
        assert!(!forwarded.contains_key(reqwest::header::CONNECTION));
        assert!(!forwarded.contains_key(reqwest::header::ACCEPT_ENCODING));
        assert_eq!(
            forwarded.get(reqwest::header::ACCEPT).unwrap(),
            "application/json"
        );
    }

    #[test]
    fn rewrites_nested_dist_urls() {
        let mut value = json!({
            "packages": {
                "demo/pkg": [{
                    "dist": {
                        "type": "zip",
                        "url": "https://github.com/demo/pkg/archive/1.0.0.zip"
                    }
                }]
            }
        });

        rewrite_urls(
            &mut value,
            "https://mirror.example",
            &Url::parse("https://repo.packagist.org/").unwrap(),
            true,
        );
        assert_eq!(
            value["packages"]["demo/pkg"][0]["dist"]["url"],
            "https://mirror.example/https://github.com/demo/pkg/archive/1.0.0.zip"
        );
    }

    #[test]
    fn routes_repository_templates_without_changing_other_services() {
        let mut data = json!({
            "metadata-url":"https://repo.packagist.org/p2/%package%.json",
            "providers-url":"/p/%package%$%hash%.json",
            "providers-lazy-url":"p/%package%.json?x=1",
            "filter":{"summary-url":"https://repo.packagist.org/lists/all/summary.json"},
            "security-advisories":{"api-url":"https://packagist.org/api/security-advisories/"},
            "notify-batch":"https://packagist.org/downloads/",
            "mirrors":[{"dist-url":"https://other.example/%package%.zip"}]
        });
        let original = data.clone();
        let repo = Url::parse("https://repo.packagist.org/").unwrap();
        rewrite_urls(&mut data, "https://mirror.example/sub/", &repo, true);
        assert_eq!(
            data["metadata-url"],
            "https://mirror.example/sub/composer/p2/%package%.json"
        );
        assert_eq!(
            data["providers-url"],
            "https://mirror.example/sub/composer/p/%package%$%hash%.json"
        );
        assert_eq!(
            data["providers-lazy-url"],
            "https://mirror.example/sub/composer/p/%package%.json?x=1"
        );
        assert_eq!(
            data["filter"]["summary-url"],
            "https://mirror.example/sub/composer/lists/all/summary.json"
        );
        for field in ["security-advisories", "notify-batch", "mirrors"] {
            assert_eq!(data[field], original[field]);
        }
    }

    #[test]
    fn respects_repository_prefix_and_disabled_github() {
        let repo = Url::parse("https://repo.example/composer/").unwrap();
        let mut data = json!({
            "metadata-url":"/composer/p2/%package%.json",
            "packages":{"vendor/name":{"1.0":{
                "dist":{"url":"https://repo.example/composer/dist/file.zip"},
                "source":{"url":"https://github.com/vendor/name.git"},
                "support":{"url":"https://github.com/vendor/name/issues"}
            }}}
        });
        rewrite_urls(&mut data, "https://mirror.example", &repo, false);
        assert_eq!(
            data["metadata-url"],
            "https://mirror.example/composer/p2/%package%.json"
        );
        let pkg = &data["packages"]["vendor/name"]["1.0"];
        assert_eq!(
            pkg["dist"]["url"],
            "https://mirror.example/composer/dist/file.zip"
        );
        assert_eq!(pkg["source"]["url"], "https://github.com/vendor/name.git");
        rewrite_urls(&mut data, "https://mirror.example", &repo, true);
        let pkg = &data["packages"]["vendor/name"]["1.0"];
        assert_eq!(
            pkg["source"]["url"],
            "https://mirror.example/https://github.com/vendor/name.git"
        );
        assert_eq!(
            pkg["support"]["url"],
            "https://github.com/vendor/name/issues"
        );
        for raw in [
            "https://repo.example/other",
            "https://repo.packagist.org.invalid/p2/",
            "//other.example/p2/",
            "https://user@repo.example/composer/p2/",
        ] {
            assert_eq!(repository_url(raw, "https://mirror.example", &repo), None);
        }
    }
}
