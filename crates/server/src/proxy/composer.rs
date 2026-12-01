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
    let upstream_path = format!("/{clean_path}");
    let url = proxy::build_url(&config.upstreams.packagist, &upstream_path, query)?;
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
) -> Result<Response, ProxyError> {
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| ProxyError::InvalidUrl)?;
    rewrite_urls(&mut value, public_base_url);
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

fn rewrite_urls(value: &mut Value, public_base_url: &str) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "url" {
                    if let Value::String(url) = value {
                        if is_packagist_download_url(url) {
                            *url = proxy::proxied_absolute_url(public_base_url, url);
                        }
                    }
                } else {
                    rewrite_urls(value, public_base_url);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_urls(item, public_base_url);
            }
        }
        _ => {}
    }
}

fn is_packagist_download_url(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host.to_string()))
        .map(|host| {
            matches!(
                host.as_str(),
                "api.github.com"
                    | "github.com"
                    | "codeload.github.com"
                    | "objects.githubusercontent.com"
                    | "repo.packagist.org"
            )
        })
        .unwrap_or(false)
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

        rewrite_urls(&mut value, "https://mirror.example");
        assert_eq!(
            value["packages"]["demo/pkg"][0]["dist"]["url"],
            "https://mirror.example/https://github.com/demo/pkg/archive/1.0.0.zip"
        );
    }
}
