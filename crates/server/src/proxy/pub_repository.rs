use super::ProxyError;
use crate::{proxy, AppState};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue},
    response::Response,
};
use serde_json::Value;

pub async fn root(State(state): State<AppState>) -> Result<Response, ProxyError> {
    if !state.config().is_enabled("pub") {
        return Err(ProxyError::Disabled("pub"));
    }
    Response::builder()
        .status(200)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )
        .body(Body::from("MirrorProxy Pub repository proxy\n"))
        .map_err(|_| ProxyError::InvalidHeader)
}
pub async fn proxy(
    State(state): State<AppState>,
    Path(path): Path<String>,
    request: axum::extract::Request,
) -> Result<Response, ProxyError> {
    let config = state.config();
    if !config.is_enabled("pub") {
        return Err(ProxyError::Disabled("pub"));
    }
    let path = sanitize(&path)?;
    if let Some(rest) = path.strip_prefix("upstream/storage.googleapis.com/") {
        if !is_pub_archive(rest) {
            return Err(ProxyError::UnsupportedTarget);
        }
        let url = repository_url(
            "https://storage.googleapis.com",
            rest,
            request.uri().query(),
        )?;
        return Ok(archive_response(
            proxy::forward(&state, request.method().clone(), url, request.headers()).await?,
        ));
    }
    let url = repository_url(
        &config.upstreams.pub_repository,
        &path,
        request.uri().query(),
    )?;
    if path.starts_with("api/archives/") {
        if !path
            .strip_prefix("api/archives/")
            .is_some_and(is_archive_name)
        {
            return Err(ProxyError::UnsupportedTarget);
        }
        return Ok(archive_response(
            proxy::forward(&state, request.method().clone(), url, request.headers()).await?,
        ));
    }
    let response = proxy::get_with_fallback(&state, url).await?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();

    if status.is_success() && content_type.contains("json") {
        let bytes = super::read_metadata(response, super::PACKAGE_METADATA_LIMIT).await?;
        let mut value: Value =
            serde_json::from_slice(&bytes).map_err(|_| ProxyError::InvalidUrl)?;
        rewrite_archive_urls(&mut value, &state.public_base_url(request.headers()));
        return Response::builder()
            .status(status)
            .header(header::CACHE_CONTROL, proxy::metadata_cache_value())
            .header(header::VARY, proxy::metadata_vary_value())
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            )
            .body(Body::from(
                serde_json::to_vec(&value).map_err(|_| ProxyError::InvalidUrl)?,
            ))
            .map_err(|_| ProxyError::InvalidHeader);
    }
    Ok(archive_response(super::stream_metadata_fallback(response)?))
}
fn archive_response(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    response
}

fn is_pub_archive(path: &str) -> bool {
    path.strip_prefix("pub-packages/packages/")
        .is_some_and(is_archive_name)
}

fn is_archive_name(file: &str) -> bool {
    file.strip_suffix(".tar.gz").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
    })
}

fn sanitize(path: &str) -> Result<String, ProxyError> {
    let path = path.trim_start_matches('/');
    if path.is_empty()
        || path.contains('\\')
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.contains('\0'))
    {
        return Err(ProxyError::InvalidUrl);
    }
    Ok(path.to_string())
}
fn repository_url(base: &str, path: &str, query: Option<&str>) -> Result<reqwest::Url, ProxyError> {
    let mut url =
        reqwest::Url::parse(proxy::select_upstream(base)?).map_err(|_| ProxyError::InvalidUrl)?;
    let base_path = url.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/{path}"));
    url.set_query(query);
    Ok(url)
}
fn rewrite_archive_urls(value: &mut Value, base: &str) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "archive_url" {
                    if let Some(url) = value.as_str() {
                        let base = base.trim_end_matches('/');
                        if let Some(path) = url
                            .strip_prefix("https://storage.googleapis.com/")
                            .filter(|p| is_pub_archive(p))
                        {
                            *value = Value::String(format!(
                                "{base}/pub/upstream/storage.googleapis.com/{path}"
                            ));
                        } else if let Some(name) = url
                            .strip_prefix("https://pub.dev/api/archives/")
                            .filter(|p| is_archive_name(p))
                        {
                            *value = Value::String(format!("{base}/pub/api/archives/{name}"));
                        }
                    }
                } else {
                    rewrite_archive_urls(value, base)
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                rewrite_archive_urls(value, base)
            }
        }
        _ => {}
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unsafe_path() {
        assert!(sanitize("../pubspec.yaml").is_err())
    }
    #[test]
    fn storage_only_serves_official_package_archives_as_downloads() {
        assert!(is_pub_archive("pub-packages/packages/foo-1.2.3+4.tar.gz"));
        for invalid in [
            "another-bucket/packages/foo.tar.gz",
            "pub-packages/other/foo.tar.gz",
            "pub-packages/packages/page.html",
            "pub-packages/packages/sub/foo.tar.gz",
            "pub-packages/packages/%2e%2e%2ffoo.tar.gz",
        ] {
            assert!(!is_pub_archive(invalid));
        }
        let original = Response::builder()
            .header(header::CONTENT_TYPE, "text/html")
            .header(header::CONTENT_DISPOSITION, "inline")
            .body(Body::empty())
            .unwrap();
        let safe = archive_response(original);
        assert_eq!(
            safe.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(safe.headers()[header::CONTENT_DISPOSITION], "attachment");
    }

    #[test]
    fn rewrites_archive_urls() {
        let mut v = serde_json::json!({"archive_url":"https://storage.googleapis.com/pub-packages/packages/foo-1.tar.gz"});
        rewrite_archive_urls(&mut v, "https://mirror.example");
        assert_eq!(v["archive_url"],"https://mirror.example/pub/upstream/storage.googleapis.com/pub-packages/packages/foo-1.tar.gz");
    }
}
