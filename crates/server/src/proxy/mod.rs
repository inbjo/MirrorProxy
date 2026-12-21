mod cache;
use cache::*;
pub mod anaconda;
pub mod clojars;
pub mod cocoapods;
pub mod composer;
pub mod cpan;
pub mod cran;
pub mod cratesio;
pub mod elpa;
pub mod flatpak;
pub mod github;
pub mod go;
pub mod guix;
pub mod hackage;
pub mod homebrew;
pub mod huggingface;
pub mod julia;
pub mod luarocks;
pub mod maven;
pub mod nix;
pub mod npm;
pub mod nuget;
pub mod nvm;
pub mod oci;
pub mod opam;
pub mod os;
pub mod pub_repository;
pub mod pypi;
pub mod rubygems;
pub mod rustup;
pub mod texlive;
pub mod winget;

use std::{
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
};
use futures_util::TryStreamExt;
use opentelemetry::global;
use opentelemetry_http::HeaderInjector;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing_opentelemetry::OpenTelemetrySpanExt;

use crate::{config::CacheConfig, AppState};

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("proxy is disabled: {0}")]
    Disabled(&'static str),
    #[error("upstream metadata exceeds the size limit")]
    MetadataTooLarge,
    #[error("cache worker failed")]
    CacheWorker,
    #[error("invalid upstream url")]
    InvalidUrl,
    #[error("unsupported proxy target")]
    UnsupportedTarget,
    #[error("method is not allowed")]
    MethodNotAllowed,
    #[error("upstream request failed: {0}")]
    Upstream(#[from] reqwest::Error),
    #[error("upstream returned invalid header")]
    InvalidHeader,
    #[error("upstream redirect has an unsafe destination")]
    UnsafeRedirect,
}

/// Returns the first endpoint from an ordered comma-separated upstream group.
/// The forwarding layer expands the remaining endpoints and retries failures
/// which are safe for another mirror to satisfy.
pub fn select_upstream(configured: &str) -> Result<&str, ProxyError> {
    configured
        .split(',')
        .map(str::trim)
        .find(|endpoint| !endpoint.is_empty())
        .ok_or(ProxyError::InvalidUrl)
}

impl ProxyError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Disabled(_) => StatusCode::NOT_FOUND,
            Self::InvalidUrl | Self::UnsupportedTarget | Self::InvalidHeader => {
                StatusCode::BAD_REQUEST
            }
            Self::UnsafeRedirect | Self::MetadataTooLarge => StatusCode::BAD_GATEWAY,
            Self::CacheWorker => StatusCode::INTERNAL_SERVER_ERROR,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Upstream(_) => StatusCode::BAD_GATEWAY,
        }
    }
}

// Full-registry indexes can be substantially larger than per-package metadata.
const PACKAGE_METADATA_LIMIT: usize = 32 * 1024 * 1024;
const INDEX_METADATA_LIMIT: usize = 128 * 1024 * 1024;

pub(crate) async fn read_metadata(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<bytes::Bytes, ProxyError> {
    if response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|size| size > limit as u64)
    {
        return Err(ProxyError::MetadataTooLarge);
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - body.len() {
            return Err(ProxyError::MetadataTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

fn stream_metadata_fallback(response: reqwest::Response) -> Result<Response, ProxyError> {
    let status = response.status();
    let headers = response.headers().clone();
    response_with_headers(status, &headers, Body::from_stream(response.bytes_stream()))
}

pub async fn forward(
    state: &AppState,
    method: Method,
    url: Url,
    incoming_headers: &HeaderMap,
) -> Result<Response, ProxyError> {
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(ProxyError::MethodNotAllowed);
    }

    forward_request(state, method, url, incoming_headers, None).await
}

pub async fn forward_with_body(
    state: &AppState,
    method: Method,
    url: Url,
    incoming_headers: &HeaderMap,
    body: Body,
) -> Result<Response, ProxyError> {
    if method != Method::POST {
        return Err(ProxyError::MethodNotAllowed);
    }

    let body = reqwest::Body::wrap_stream(body.into_data_stream());
    forward_request(state, method, url, incoming_headers, Some(body)).await
}

async fn forward_request(
    state: &AppState,
    method: Method,
    url: Url,
    incoming_headers: &HeaderMap,
    mut body: Option<reqwest::Body>,
) -> Result<Response, ProxyError> {
    let reqwest_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|_| ProxyError::MethodNotAllowed)?;
    let config = state.config();
    let client = state.client();
    let candidates = if body.is_some() {
        vec![url]
    } else {
        state.upstream_selector.rank(
            config.upstream_candidates_for(&url),
            &config.upstream_selection,
        )
    };
    for (index, candidate) in candidates.iter().enumerate() {
        let cached = if cacheable_request(method.clone(), incoming_headers) && config.cache.enabled
        {
            let cache = config.cache.clone();
            let candidate = candidate.clone();
            let headers = incoming_headers.clone();
            cache_work(false, move || load_disk_cache(&cache, &candidate, &headers))
                .await
                .unwrap_or(None)
        } else {
            None
        };
        if cached
            .as_ref()
            .is_some_and(|entry| entry.metadata.expires_at > unix_timestamp())
        {
            return cached_response(cached.expect("fresh cache entry exists"), "HIT");
        }
        let mut request = upstream_request(
            &client,
            reqwest_method.clone(),
            candidate.clone(),
            incoming_headers,
            &config,
        );
        if let Some(entry) = &cached {
            if let Some(value) = cached_header(&entry.metadata, "etag") {
                request = request.header("if-none-match", value);
            }
            if let Some(value) = cached_header(&entry.metadata, "last-modified") {
                request = request.header("if-modified-since", value);
            }
        }
        if let Some(body) = body.take() {
            request = request.body(body);
        }
        let started_at = Instant::now();
        let upstream = match send_upstream_request(&client, &config, request).await {
            Ok(response) => response,
            Err(error) if index + 1 < candidates.len() => {
                state
                    .upstream_selector
                    .record_failure(candidate, &config.upstream_selection);
                tracing::warn!(upstream = %candidate, %error, next_upstream = %candidates[index + 1], "upstream request failed; trying the next configured endpoint");
                continue;
            }
            Err(error) => {
                state
                    .upstream_selector
                    .record_failure(candidate, &config.upstream_selection);
                return Err(error);
            }
        };
        let status = upstream.status();
        if status == StatusCode::NOT_MODIFIED {
            if let Some(mut entry) = cached {
                let cache = config.cache.clone();
                let cache_candidate = candidate.clone();
                let headers = upstream.headers().clone();
                entry = cache_work(true, move || {
                    refresh_cache_metadata(&cache, &cache_candidate, &mut entry.metadata, &headers);
                    entry
                })
                .await
                .map_err(|_| ProxyError::CacheWorker)?;
                state
                    .upstream_selector
                    .record_success(candidate, started_at.elapsed());
                return cached_response(entry, "REVALIDATED");
            }
        }
        if should_failover_status(status) && index + 1 < candidates.len() {
            state
                .upstream_selector
                .record_failure(candidate, &config.upstream_selection);
            tracing::info!(upstream = %candidate, status = %status, next_upstream = %candidates[index + 1], "upstream did not return 200; trying the next configured endpoint");
            continue;
        }
        if should_failover_status(status) {
            state
                .upstream_selector
                .record_failure(candidate, &config.upstream_selection);
        } else {
            state
                .upstream_selector
                .record_success(candidate, started_at.elapsed());
        }
        let headers = upstream.headers().clone();
        if cacheable_request(method.clone(), incoming_headers)
            && config.cache.enabled
            && status == StatusCode::OK
            && headers
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|length| length <= max_cache_entry_bytes(&config.cache))
        {
            let response_body = upstream.bytes().await?;
            let cache = config.cache.clone();
            let candidate = candidate.clone();
            let incoming = incoming_headers.clone();
            let stored_headers = headers.clone();
            let stored_body = response_body.clone();
            let _ = cache_work(true, move || {
                write_disk_cache(
                    &cache,
                    &candidate,
                    &incoming,
                    status,
                    &stored_headers,
                    &stored_body,
                )
            })
            .await;
            return response_with_headers(status, &headers, Body::from(response_body));
        }
        let stream = upstream.bytes_stream().map_err(std::io::Error::other);
        return response_with_headers(status, &headers, Body::from_stream(stream));
    }
    unreachable!("every upstream request has at least one candidate")
}

pub async fn get_with_fallback(
    state: &AppState,
    url: Url,
) -> Result<reqwest::Response, ProxyError> {
    let config = state.config();
    let client = state.client();
    let candidates = state.upstream_selector.rank(
        config.upstream_candidates_for(&url),
        &config.upstream_selection,
    );
    for (index, candidate) in candidates.iter().enumerate() {
        let started_at = Instant::now();
        let response = match send_upstream_request(
            &client,
            &config,
            upstream_request(
                &client,
                reqwest::Method::GET,
                candidate.clone(),
                &HeaderMap::new(),
                &config,
            ),
        )
        .await
        {
            Ok(response) => response,
            Err(error) if index + 1 < candidates.len() => {
                state
                    .upstream_selector
                    .record_failure(candidate, &config.upstream_selection);
                tracing::warn!(upstream = %candidate, %error, next_upstream = %candidates[index + 1], "upstream request failed; trying the next configured endpoint");
                continue;
            }
            Err(error) => {
                state
                    .upstream_selector
                    .record_failure(candidate, &config.upstream_selection);
                return Err(error);
            }
        };
        if should_failover_status(response.status()) && index + 1 < candidates.len() {
            state
                .upstream_selector
                .record_failure(candidate, &config.upstream_selection);
            tracing::info!(upstream = %candidate, status = %response.status(), next_upstream = %candidates[index + 1], "upstream did not return 200; trying the next configured endpoint");
            continue;
        }
        if should_failover_status(response.status()) {
            state
                .upstream_selector
                .record_failure(candidate, &config.upstream_selection);
        } else {
            state
                .upstream_selector
                .record_success(candidate, started_at.elapsed());
        }
        return Ok(response);
    }
    unreachable!("every upstream request has at least one candidate")
}

fn upstream_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: Url,
    incoming_headers: &HeaderMap,
    config: &crate::config::Config,
) -> reqwest::RequestBuilder {
    let mut request = client.request(method, url.clone());
    for (name, value) in incoming_headers {
        if should_forward_request_header(name) {
            request = request.header(name.as_str(), value.as_bytes());
        }
    }
    let mut trace_headers = HeaderMap::new();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(
            &tracing::Span::current().context(),
            &mut HeaderInjector(&mut trace_headers),
        );
    });
    request = request.headers(trace_headers);
    if let Some(auth) = config.upstream_auth_for(&url) {
        request = match (&auth.username, &auth.password, &auth.bearer_token) {
            (Some(username), Some(password), None) => request.basic_auth(username, Some(password)),
            (None, None, Some(token)) => request.bearer_auth(token),
            _ => unreachable!("validated upstream authentication configuration"),
        };
    } else if config.forward_client_authorization {
        if let Some(value) = incoming_headers.get("authorization") {
            request = request.header("authorization", value);
        }
    }

    request
}

/// Follow data-plane redirects only after validating and pinning each new target.
/// The initially configured upstream remains operator-controlled, including
/// explicitly configured private addresses.
pub(crate) async fn send_upstream_request(
    initial_client: &reqwest::Client,
    config: &crate::config::Config,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ProxyError> {
    let mut client = initial_client.clone();
    let mut request = request.build()?;
    let original = request.url().clone();
    let mut redirects = 0;
    loop {
        let replay = request.try_clone();
        let previous_url = request.url().clone();
        let method = request.method().clone();
        let mut headers = request.headers().clone();
        let response = client.execute(request).await?;
        let status = response.status();
        if !matches!(
            status,
            reqwest::StatusCode::MOVED_PERMANENTLY
                | reqwest::StatusCode::FOUND
                | reqwest::StatusCode::SEE_OTHER
                | reqwest::StatusCode::TEMPORARY_REDIRECT
                | reqwest::StatusCode::PERMANENT_REDIRECT
        ) {
            return Ok(response);
        }
        let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
            return Ok(response);
        };
        let location = location.to_str().map_err(|_| ProxyError::UnsafeRedirect)?;
        let target = response
            .url()
            .join(location)
            .map_err(|_| ProxyError::UnsafeRedirect)?;
        if redirects == 10
            || !matches!(target.scheme(), "http" | "https")
            || (previous_url.scheme() == "https" && target.scheme() != "https")
            || target.host_str().is_none()
            || !target.username().is_empty()
            || target.password().is_some()
            || target.fragment().is_some()
        {
            return Err(ProxyError::UnsafeRedirect);
        }
        let same_origin = previous_url.scheme() == target.scheme()
            && previous_url.host_str() == target.host_str()
            && previous_url.port_or_known_default() == target.port_or_known_default();
        let original_origin = original.scheme() == target.scheme()
            && original.host_str() == target.host_str()
            && original.port_or_known_default() == target.port_or_known_default();
        let explicit_ip_origin = same_origin
            && original_origin
            && target
                .host_str()
                .and_then(|host| host.parse::<IpAddr>().ok())
                .is_some();
        let host = target.host_str().ok_or(ProxyError::UnsafeRedirect)?;
        let mut builder = crate::build_streaming_upstream_client_builder(config)
            .map_err(|_| ProxyError::UnsafeRedirect)?;
        if explicit_ip_origin {
            let addresses = vec![std::net::SocketAddr::new(
                host.parse().map_err(|_| ProxyError::UnsafeRedirect)?,
                target
                    .port_or_known_default()
                    .ok_or(ProxyError::UnsafeRedirect)?,
            )];
            builder = builder.resolve_to_addrs(host, &addresses);
        } else if !oci::should_delegate_dns_to_outbound_proxy(config, &target) {
            let addresses = oci::public_destination_addresses(&target)
                .await
                .map_err(|_| ProxyError::UnsafeRedirect)?;
            builder = builder.resolve_to_addrs(host, &addresses);
        }
        client = builder.build()?;
        if !same_origin {
            for name in [
                reqwest::header::AUTHORIZATION,
                reqwest::header::COOKIE,
                reqwest::header::PROXY_AUTHORIZATION,
            ] {
                headers.remove(name);
            }
        }
        let change_to_get = method != reqwest::Method::GET
            && method != reqwest::Method::HEAD
            && matches!(
                status,
                reqwest::StatusCode::MOVED_PERMANENTLY
                    | reqwest::StatusCode::FOUND
                    | reqwest::StatusCode::SEE_OTHER
            );
        request = if change_to_get {
            headers.remove(reqwest::header::CONTENT_LENGTH);
            headers.remove(reqwest::header::CONTENT_TYPE);
            headers.remove(reqwest::header::TRANSFER_ENCODING);
            client
                .request(reqwest::Method::GET, target)
                .headers(headers)
                .build()?
        } else {
            let Some(mut replay) = replay else {
                return Ok(response);
            };
            *replay.url_mut() = target;
            *replay.headers_mut() = headers;
            replay
        };
        redirects += 1;
    }
}

pub(crate) async fn probe_endpoint(
    state: &AppState,
    method: reqwest::Method,
    url: Url,
) -> Result<reqwest::Response, ProxyError> {
    let config = state.config();
    let mut headers = HeaderMap::new();
    let user_agent = config.source_health.user_agent.trim();
    if !user_agent.is_empty() {
        if let Ok(value) = HeaderValue::from_str(user_agent) {
            headers.insert(reqwest::header::USER_AGENT, value);
        }
    }
    send_upstream_request(
        &state.client(),
        &config,
        upstream_request(&state.client(), method, url, &headers, &config),
    )
    .await
}

fn cacheable_request(method: Method, headers: &HeaderMap) -> bool {
    method == Method::GET
        && !headers.contains_key("authorization")
        && !headers.contains_key("cookie")
        && !headers.contains_key("range")
}

fn response_with_headers(
    status: reqwest::StatusCode,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, ProxyError> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        if should_forward_response_header(name) {
            builder = builder.header(name, value);
        }
    }
    builder.body(body).map_err(|_| ProxyError::InvalidHeader)
}

fn max_cache_entry_bytes(cache: &CacheConfig) -> u64 {
    cache.max_entry_mb.saturating_mul(1024 * 1024)
}
fn max_cache_total_bytes(cache: &CacheConfig) -> u64 {
    cache.max_total_mb.saturating_mul(1024 * 1024)
}

#[cfg(test)]
mod upstream_selection_tests {
    use super::*;

    #[test]
    fn selects_the_first_comma_separated_upstream() {
        let configured = "https://rr-one.invalid/root, https://rr-two.invalid/root";
        assert_eq!(
            select_upstream(configured).unwrap(),
            "https://rr-one.invalid/root"
        );
    }

    #[test]
    fn rejects_an_empty_upstream_group() {
        assert!(matches!(
            select_upstream(" , "),
            Err(ProxyError::InvalidUrl)
        ));
    }
}

pub fn sanitize_repository_path(path: &str) -> Result<&str, ProxyError> {
    let path = path.trim_start_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\0'))
    {
        return Err(ProxyError::InvalidUrl);
    }
    Ok(path)
}

pub fn repository_url(base: &str, path: &str, query: Option<&str>) -> Result<Url, ProxyError> {
    let mut url = Url::parse(select_upstream(base)?).map_err(|_| ProxyError::InvalidUrl)?;
    let base_path = url.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/{path}"));
    url.set_query(query);
    Ok(url)
}

pub fn build_url(base: &str, path: &str, query: Option<&str>) -> Result<Url, ProxyError> {
    let mut url = Url::parse(select_upstream(base)?).map_err(|_| ProxyError::InvalidUrl)?;
    url.set_path(path);
    url.set_query(query);
    Ok(url)
}

pub fn proxied_absolute_url(public_base_url: &str, absolute: &str) -> String {
    format!("{}/{}", public_base_url.trim_end_matches('/'), absolute)
}

pub fn metadata_cache_value() -> HeaderValue {
    HeaderValue::from_static("public, max-age=300, stale-while-revalidate=3600")
}

pub fn metadata_vary_value() -> HeaderValue {
    HeaderValue::from_static("X-Forwarded-Host, X-Forwarded-Proto")
}

pub(super) fn should_forward_request_header(name: &HeaderName) -> bool {
    !matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "host"
            | "authorization"
            | "cookie"
            | "connection"
            // h2c settings describe the client-to-proxy connection only.
            // Forwarding them over a negotiated HTTP/2 upstream is invalid.
            | "http2-settings"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "traceparent"
            | "tracestate"
            | "baggage"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn should_forward_response_header(name: &HeaderName) -> bool {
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
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::header;
    use axum::{routing::get, Router};
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn metadata_limit_checks_declared_and_streamed_size() {
        let response = |chunks: Vec<&'static [u8]>, length: Option<&str>| {
            let stream =
                futures_util::stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>));
            let mut builder = axum::http::Response::builder();
            if let Some(length) = length {
                builder = builder.header(header::CONTENT_LENGTH, length);
            }
            reqwest::Response::from(builder.body(reqwest::Body::wrap_stream(stream)).unwrap())
        };
        assert_eq!(
            read_metadata(response(vec![b"ab", b"cd"], None), 4)
                .await
                .unwrap(),
            "abcd"
        );
        for oversized in [
            response(vec![b"ab", b"cde"], None),
            response(vec![], Some("5")),
        ] {
            assert!(matches!(
                read_metadata(oversized, 4).await,
                Err(ProxyError::MetadataTooLarge)
            ));
        }
    }

    #[test]
    fn proxy_response_headers_strip_cookies_and_clear_site_data() {
        assert!(!should_forward_response_header(&header::SET_COOKIE));
        assert!(!should_forward_response_header(&HeaderName::from_static(
            "clear-site-data"
        )));
        assert!(should_forward_response_header(&header::CONTENT_TYPE));
    }

    #[test]
    fn injects_configured_upstream_credentials_without_forwarding_client_credentials() {
        let mut config = crate::config::Config::default();
        config.upstream_auth = BTreeMap::from([(
            "npm".to_string(),
            crate::config::UpstreamAuth {
                username: Some("mirror".to_string()),
                password: Some("secret".to_string()),
                bearer_token: None,
            },
        )]);
        let mut incoming = HeaderMap::new();
        incoming.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer client-secret"),
        );
        let request = upstream_request(
            &reqwest::Client::new(),
            reqwest::Method::GET,
            Url::parse("https://registry.npmjs.org/package").unwrap(),
            &incoming,
            &config,
        )
        .build()
        .unwrap();
        assert_eq!(
            request.headers()[header::AUTHORIZATION],
            "Basic bWlycm9yOnNlY3JldA=="
        );
    }

    #[tokio::test]
    async fn redirects_stay_on_an_explicitly_configured_private_origin() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/start",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/end")]) }),
            )
            .route("/end", get(|| async { "redirected" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = crate::config::Config::default();
        let client = crate::build_upstream_client(&config).unwrap();
        let response = send_upstream_request(
            &client,
            &config,
            client.get(format!("http://{address}/start")),
        )
        .await
        .unwrap();
        assert_eq!(response.text().await.unwrap(), "redirected");
        server.abort();
    }

    #[tokio::test]
    async fn redirects_to_other_loopback_origins_and_private_dns_are_rejected() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/ip",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, "http://127.0.0.1:12345/secret")],
                    )
                }),
            )
            .route(
                "/dns",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, "http://localhost:12345/secret")],
                    )
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = crate::config::Config::default();
        let client = crate::build_upstream_client(&config).unwrap();
        for path in ["ip", "dns"] {
            let result = send_upstream_request(
                &client,
                &config,
                client.get(format!("http://{address}/{path}")),
            )
            .await;
            assert!(matches!(result, Err(ProxyError::UnsafeRedirect)), "{path}");
        }
        let mut proxied = crate::config::Config::default();
        proxied.outbound_proxy.enabled = true;
        proxied.outbound_proxy.url = "socks5h://127.0.0.1:1080".to_string();
        for path in ["ip", "dns"] {
            let result = send_upstream_request(
                &client,
                &proxied,
                client.get(format!("http://{address}/{path}")),
            )
            .await;
            assert!(
                matches!(result, Err(ProxyError::UnsafeRedirect)),
                "proxied {path}"
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn disk_cache_round_trip_preserves_response_headers() {
        let directory =
            std::env::temp_dir().join(format!("mirrorproxy-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let cache = CacheConfig {
            enabled: true,
            directory: directory.display().to_string(),
            max_entry_mb: 1,
            max_total_mb: 2,
            ..CacheConfig::default()
        };
        let url = Url::parse("https://upstream.example/package").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        write_disk_cache(
            &cache,
            &url,
            &HeaderMap::new(),
            reqwest::StatusCode::OK,
            &headers,
            b"{} ",
        );

        let response = cached_response(
            load_disk_cache(&cache, &url, &HeaderMap::new()).expect("cache hit"),
            "HIT",
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            &to_bytes(response.into_body(), usize::MAX).await.unwrap()[..],
            b"{} "
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn cacheable_requests_exclude_private_and_partial_responses() {
        let mut headers = HeaderMap::new();
        assert!(cacheable_request(Method::GET, &headers));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer token"),
        );
        assert!(!cacheable_request(Method::GET, &headers));
        headers.clear();
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-99"));
        assert!(!cacheable_request(Method::GET, &headers));
    }

    #[test]
    fn cache_policy_rejects_private_responses_and_caps_upstream_ttl() {
        let cache = CacheConfig {
            default_ttl_secs: 60,
            max_ttl_secs: 300,
            ..CacheConfig::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=3600"),
        );
        let (stored_at, expires_at) = cache_lifetime(&cache, &headers).unwrap();
        assert_eq!(expires_at - stored_at, 300);

        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=300"),
        );
        assert!(cache_lifetime(&cache, &headers).is_none());
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        assert!(cache_lifetime(&cache, &headers).is_none());
    }

    #[test]
    fn cache_vary_requires_the_original_request_header_value() {
        let mut response_headers = HeaderMap::new();
        response_headers.insert(header::VARY, HeaderValue::from_static("Accept, X-Flavor"));
        let mut incoming = HeaderMap::new();
        incoming.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        incoming.insert("x-flavor", HeaderValue::from_static("stable"));
        assert_eq!(
            cache_vary(&response_headers, &incoming).unwrap(),
            vec![
                ("accept".to_string(), "application/json".to_string()),
                ("x-flavor".to_string(), "stable".to_string())
            ]
        );

        response_headers.insert(header::VARY, HeaderValue::from_static("*"));
        assert!(cache_vary(&response_headers, &incoming).is_none());
    }

    #[test]
    fn failover_preserves_protocol_success_and_authentication_statuses() {
        assert!(!should_failover_status(StatusCode::PARTIAL_CONTENT));
        assert!(!should_failover_status(StatusCode::NOT_MODIFIED));
        assert!(!should_failover_status(StatusCode::UNAUTHORIZED));
        assert!(should_failover_status(StatusCode::NOT_FOUND));
        assert!(should_failover_status(StatusCode::BAD_GATEWAY));
        assert!(should_failover_status(StatusCode::TOO_MANY_REQUESTS));
    }

    #[test]
    fn never_forwards_client_credentials_or_cookies() {
        assert!(!should_forward_request_header(&header::AUTHORIZATION));
        assert!(!should_forward_request_header(&header::COOKIE));
        assert!(!should_forward_request_header(&header::PROXY_AUTHORIZATION));
        assert!(!should_forward_request_header(&HeaderName::from_static(
            "traceparent"
        )));
        assert!(!should_forward_request_header(&HeaderName::from_static(
            "tracestate"
        )));
        assert!(!should_forward_request_header(&HeaderName::from_static(
            "baggage"
        )));
        assert!(should_forward_request_header(&header::ACCEPT));
    }

    #[test]
    fn never_forwards_h2c_connection_settings() {
        let settings = HeaderName::from_static("http2-settings");
        assert!(!should_forward_request_header(&settings));
        assert!(!should_forward_response_header(&settings));
    }

    #[test]
    fn client_authorization_requires_explicit_opt_in() {
        let config = crate::config::Config::default();
        assert!(!config.forward_client_authorization);
    }

    #[test]
    fn capacity_eviction_removes_cached_body_and_metadata() {
        let directory =
            std::env::temp_dir().join(format!("mirrorproxy-evict-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let cache = CacheConfig {
            enabled: true,
            directory: directory.display().to_string(),
            max_entry_mb: 1,
            max_total_mb: 0,
            ..CacheConfig::default()
        };
        let url = Url::parse("https://upstream.example/evict").unwrap();
        write_disk_cache(
            &cache,
            &url,
            &HeaderMap::new(),
            reqwest::StatusCode::OK,
            &HeaderMap::new(),
            b"entry",
        );
        let (body, metadata) = cache_paths(&cache, &url).unwrap();
        assert!(!body.exists());
        assert!(!metadata.exists());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn capacity_eviction_keeps_most_recently_read_entry() {
        let directory =
            std::env::temp_dir().join(format!("mirrorproxy-lru-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let mut cache = CacheConfig {
            enabled: true,
            directory: directory.display().to_string(),
            max_entry_mb: 1,
            max_total_mb: 2,
            ..CacheConfig::default()
        };
        let headers = HeaderMap::new();
        let first = Url::parse("https://upstream.example/first").unwrap();
        let second = Url::parse("https://upstream.example/second").unwrap();
        let third = Url::parse("https://upstream.example/third").unwrap();
        let payload = vec![0; 600 * 1024];
        write_disk_cache(
            &cache,
            &first,
            &HeaderMap::new(),
            reqwest::StatusCode::OK,
            &headers,
            &payload,
        );
        let (first_body, _) = cache_paths(&cache, &first).unwrap();
        write_disk_cache(
            &cache,
            &second,
            &HeaderMap::new(),
            reqwest::StatusCode::OK,
            &headers,
            &payload,
        );
        fs::OpenOptions::new()
            .write(true)
            .open(&first_body)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(1))
            .unwrap();
        cache.max_total_mb = 1;
        write_disk_cache(
            &cache,
            &third,
            &HeaderMap::new(),
            reqwest::StatusCode::OK,
            &headers,
            &payload,
        );
        let (second_body, _) = cache_paths(&cache, &second).unwrap();
        assert!(first_body.exists());
        assert!(!second_body.exists());
        let _ = fs::remove_dir_all(directory);
    }
}

fn should_failover_status(status: StatusCode) -> bool {
    status == StatusCode::NOT_FOUND
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub async fn cache_stats(cache: CacheConfig) -> Result<cache::CacheStats, tokio::task::JoinError> {
    cache_work(false, move || disk_cache_stats(&cache)).await
}

pub async fn purge_cache(cache: CacheConfig) -> anyhow::Result<u64> {
    Ok(cache_work(true, move || purge_disk_cache(&cache)).await??)
}
