use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use futures_util::{stream, StreamExt};
use reqwest::{Method, Url};
use serde::Serialize;

use crate::{
    config::{Config, SourceHealthConfig, Upstreams},
    database::{SourceEndpointHealthRecord, SourceHealthRecord},
    proxy, AppState,
};

const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(20);
const WORKER_POLL_INTERVAL: Duration = Duration::from_secs(5);
const CHECK_CONCURRENCY: usize = 8;
static CHECK_RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProbeRequestKey {
    huggingface: bool,
    head: bool,
    url: String,
}

#[derive(Clone, Debug)]
struct ProbeOutcome {
    http_status: Option<u16>,
    has_www_authenticate: bool,
    latency_ms: u64,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct ProbeSpec {
    target: &'static str,
    adapter: &'static str,
    head: bool,
    path: &'static str,
}

macro_rules! get {
    ($target:literal, $adapter:literal, $path:literal) => {
        ProbeSpec {
            target: $target,
            adapter: $adapter,
            head: false,
            path: $path,
        }
    };
}

macro_rules! head {
    ($target:literal, $adapter:literal, $path:literal) => {
        ProbeSpec {
            target: $target,
            adapter: $adapter,
            head: true,
            path: $path,
        }
    };
}

// Keep these representative paths aligned with scripts/smoke-public.sh. Each
// target appears once so the public catalog can display one unambiguous state.
const PROBES: &[ProbeSpec] = &[
    get!("julia", "julia", "/julia/registries"),
    get!("poetry", "pypi", "/pypi/simple/idna/"),
    get!("uv", "pypi", "/pypi/simple/idna/"),
    get!("pdm", "pypi", "/pypi/simple/idna/"),
    get!("bun", "npm", "/npm/is-number"),
    get!("nvm", "nvm", "/nvm/index.json"),
    get!("ocaml", "opam", "/opam/repo"),
    get!("lua", "luarocks", "/luarocks/manifest"),
    get!("rustup", "rustup", "/rustup/dist/channel-rust-stable.toml"),
    get!(
        "cocoapods",
        "cocoapods",
        "/cocoapods/all_pods_versions_2_0_0.txt"
    ),
    get!("apt", "os", "/os/debian/dists/stable/Release"),
    get!(
        "dnf",
        "os",
        "/os/fedora/releases/44/Everything/x86_64/os/repodata/repomd.xml"
    ),
    head!("pacman", "os", "/os/archlinux/core/os/x86_64/core.db"),
    get!("kali", "os", "/os/kali/dists/kali-rolling/Release"),
    get!(
        "rocky",
        "os",
        "/os/rocky/9/BaseOS/x86_64/os/repodata/repomd.xml"
    ),
    get!(
        "alma",
        "os",
        "/os/alma/9/BaseOS/x86_64/os/repodata/repomd.xml"
    ),
    head!("manjaro", "os", "/os/manjaro/stable/core/x86_64/core.db"),
    head!("msys2", "os", "/os/msys2/mingw/x86_64/mingw64.db"),
    get!("raspios", "os", "/os/raspios/dists/bookworm/Release"),
    get!("armbian", "os", "/os/armbian/dists/bookworm/Release"),
    get!(
        "openeuler",
        "os",
        "/os/openeuler/openEuler-24.03-LTS/OS/x86_64/repodata/repomd.xml"
    ),
    get!(
        "anolis",
        "os",
        "/os/anolis/8/BaseOS/x86_64/os/repodata/repomd.xml"
    ),
    get!("deepin", "os", "/os/deepin/dists/beige/InRelease"),
    get!("linuxmint", "os", "/os/linuxmint/dists/faye/Release"),
    head!("solus", "os", "/os/solus/polaris/eopkg-index.xml.xz"),
    get!("trisquel", "os", "/os/trisquel/dists/aramo/Release"),
    get!("linuxlite", "os", "/os/linuxlite/dists/emerald/Release"),
    head!("ros", "os", "/os/ros/dists"),
    get!("netbsd", "os", "/os/netbsd/pub/NetBSD/README"),
    head!("openbsd", "os", "/os/openbsd/pub/OpenBSD"),
    get!("alpine", "os", "/os/alpine/MIRRORS.txt"),
    head!("openwrt", "os", "/os/openwrt/releases"),
    head!("xbps", "os", "/os/void/current/x86_64-repodata"),
    head!("zypper", "os", "/os/opensuse/distribution"),
    head!("gentoo", "os", "/os/gentoo/releases"),
    get!(
        "freebsd",
        "os",
        "/os/freebsd/FreeBSD:14:amd64/quarterly/meta.conf"
    ),
    get!("termux", "os", "/os/termux/dists/stable/InRelease"),
    head!("flatpak", "flatpak", "/flatpak/summary"),
    get!("nix", "nix", "/nix/nix-cache-info"),
    get!("guix", "guix", "/guix/nix-cache-info"),
    get!(
        "huggingface",
        "huggingface",
        "/huggingface/gpt2/resolve/main/config.json"
    ),
    get!("elpa", "elpa", "/elpa/archive-contents"),
    head!("texlive", "texlive", "/texlive/tlpkg/texlive.tlpdb"),
    head!("winget", "winget", "/winget/cache/source.msix"),
    get!(
        "anaconda",
        "anaconda",
        "/anaconda/main/noarch/repodata.json"
    ),
    get!("npm", "npm", "/npm/is-number"),
    get!("pip", "pypi", "/pypi/simple/idna/"),
    get!("cargo", "crates", "/crates-index/by/te/bytes"),
    get!("go", "go", "/goproxy/github.com/gorilla/mux/@v/v1.8.1.info"),
    get!("composer", "composer", "/composer/packages.json"),
    get!(
        "maven",
        "maven",
        "/maven/org/apache/commons/commons-lang3/3.14.0/commons-lang3-3.14.0.pom"
    ),
    get!("rubygems", "rubygems", "/rubygems/specs.4.8.gz"),
    get!("nuget", "nuget", "/nuget/v3/index.json"),
    get!("cpan", "cpan", "/cpan/modules/02packages.details.txt.gz"),
    get!("cran", "cran", "/cran/src/contrib/PACKAGES.gz"),
    head!("hackage", "hackage", "/hackage/packages/index.tar.gz"),
    get!(
        "clojars",
        "clojars",
        "/clojars/ring/ring-core/1.12.2/ring-core-1.12.2.pom"
    ),
    get!("pub", "pub", "/pub/api/packages/http"),
    get!("docker", "oci", "/v2/"),
    get!("homebrew", "homebrew", "/homebrew/curl/tags/list"),
    get!(
        "github",
        "github",
        "/https://raw.githubusercontent.com/octocat/Hello-World/master/README"
    ),
];

#[derive(Serialize)]
pub struct SourceHealthReport {
    pub running: bool,
    pub total: usize,
    pub healthy: usize,
    pub degraded: usize,
    pub unhealthy: usize,
    pub disabled: usize,
    pub unknown: usize,
    pub last_checked_at: Option<i64>,
    pub items: Vec<SourceHealthRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::upstream_selection::SelectionReport>,
}

struct RunningGuard;

impl RunningGuard {
    fn acquire() -> Option<Self> {
        CHECK_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        CHECK_RUNNING.store(false, Ordering::Release);
    }
}

pub fn is_running() -> bool {
    CHECK_RUNNING.load(Ordering::Acquire)
}

pub async fn report(state: &AppState, include_errors: bool) -> anyhow::Result<SourceHealthReport> {
    let config = state.config();
    let custom_targets = custom_upstreams(&config.upstreams)
        .into_iter()
        .map(|(target, _)| target)
        .collect::<HashSet<_>>();
    let total = PROBES.len() + custom_targets.len();
    let mut items = state.database.source_health().await?;
    items.retain(|item| {
        PROBES.iter().any(|probe| probe.target == item.target_code)
            || custom_targets.contains(&item.target_code)
    });
    if !include_errors {
        for item in &mut items {
            item.error = None;
            for endpoint in &mut item.endpoints {
                endpoint.error = None;
            }
        }
    }
    let healthy = items.iter().filter(|item| item.status == "healthy").count();
    let unhealthy = items
        .iter()
        .filter(|item| item.status == "unhealthy")
        .count();
    let degraded = items
        .iter()
        .filter(|item| item.status == "degraded")
        .count();
    let disabled = items
        .iter()
        .filter(|item| item.status == "disabled")
        .count();
    let known = items.len().min(total);
    Ok(SourceHealthReport {
        running: is_running(),
        total,
        healthy,
        degraded,
        unhealthy,
        disabled,
        unknown: total.saturating_sub(known),
        last_checked_at: items.iter().map(|item| item.checked_at).max(),
        items,
        selection: include_errors
            .then(|| state.upstream_selector.report(&config.upstream_selection)),
    })
}

pub async fn run(state: AppState) -> anyhow::Result<SourceHealthReport> {
    let _guard = RunningGuard::acquire()
        .ok_or_else(|| anyhow::anyhow!("source health check is already running"))?;
    let config = state.config();
    let checked_at = jiff::Timestamp::now().as_second();
    let custom_list = custom_upstreams(&config.upstreams);

    // Collect every unique upstream request once so targets sharing the same
    // probe endpoint (such as pip/uv/poetry/pdm or npm/bun) only hit the
    // upstream once per check cycle.
    let mut seen_keys = HashSet::new();
    let mut unique_keys = Vec::new();
    for probe in PROBES.iter().copied() {
        if !config.is_enabled(probe.adapter) {
            continue;
        }
        let Some(configured) = configured_upstream(&config.upstreams, probe) else {
            continue;
        };
        let suffix = direct_path(probe);
        for endpoint in split_endpoints(configured) {
            if let Ok(url) = endpoint_url(endpoint, suffix) {
                let key = ProbeRequestKey {
                    huggingface: probe.adapter == "huggingface",
                    head: probe.head,
                    url: url.into(),
                };
                if seen_keys.insert(key.clone()) {
                    unique_keys.push(key);
                }
            }
        }
    }
    if config.is_enabled("os") {
        for (_, configured) in &custom_list {
            for endpoint in split_endpoints(configured) {
                if let Ok(url) = endpoint_url(endpoint, "") {
                    let key = ProbeRequestKey {
                        huggingface: false,
                        head: false,
                        url: url.into(),
                    };
                    if seen_keys.insert(key.clone()) {
                        unique_keys.push(key);
                    }
                }
            }
        }
    }

    let outcomes = stream::iter(unique_keys)
        .map(|key| {
            let state = state.clone();
            async move {
                let outcome = execute_probe_request(&state, &key).await;
                (key, outcome)
            }
        })
        .buffer_unordered(CHECK_CONCURRENCY)
        .collect::<HashMap<_, _>>()
        .await;

    let mut records = Vec::with_capacity(PROBES.len() + custom_list.len());
    for probe in PROBES.iter().copied() {
        if !config.is_enabled(probe.adapter) {
            records.push(disabled_record(probe.target, probe.adapter, checked_at));
            continue;
        }
        records.push(evaluate_probe(&config, probe, checked_at, &outcomes));
    }

    let os_enabled = config.is_enabled("os");
    for (target, configured) in custom_list {
        if !os_enabled {
            records.push(disabled_record(&target, "os", checked_at));
            continue;
        }
        records.push(evaluate_custom_upstream(
            &target,
            &configured,
            checked_at,
            &outcomes,
        ));
    }

    state.database.replace_source_health(&records).await?;
    report(&state, true).await
}

fn disabled_record(target: &str, adapter: &str, checked_at: i64) -> SourceHealthRecord {
    SourceHealthRecord {
        target_code: target.to_string(),
        adapter: adapter.to_string(),
        status: "disabled".to_string(),
        http_status: None,
        latency_ms: None,
        checked_at,
        error: None,
        endpoints: Vec::new(),
    }
}

fn split_endpoints(configured: &str) -> impl Iterator<Item = &str> {
    configured
        .split(',')
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
}

fn should_run_automatic_check(
    config: &SourceHealthConfig,
    started_at: Instant,
    last_run: Option<Instant>,
    now: Instant,
) -> bool {
    if !config.enabled {
        return false;
    }
    match last_run {
        None => now.saturating_duration_since(started_at) >= INITIAL_CHECK_DELAY,
        Some(previous) => {
            now.saturating_duration_since(previous) >= Duration::from_secs(config.interval_secs)
        }
    }
}

pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        let started_at = Instant::now();
        let mut last_run: Option<Instant> = None;
        let mut ticker = tokio::time::interval(WORKER_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let config = state.config();
            if !should_run_automatic_check(
                &config.source_health,
                started_at,
                last_run,
                Instant::now(),
            ) {
                continue;
            }
            if let Err(error) = run(state.clone()).await {
                if !error.to_string().contains("already running") {
                    tracing::warn!(%error, "automatic source health check failed");
                }
            }
            last_run = Some(Instant::now());
        }
    });
}

async fn execute_probe_request(state: &AppState, key: &ProbeRequestKey) -> ProbeOutcome {
    let started = Instant::now();
    let parsed = match Url::parse(&key.url) {
        Ok(url) => url,
        Err(error) => {
            return ProbeOutcome {
                http_status: None,
                has_www_authenticate: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(short_error(error.to_string())),
            };
        }
    };
    let result = if key.huggingface {
        proxy::huggingface::probe_endpoint(&state.config(), parsed).await
    } else {
        proxy::probe_endpoint(
            state,
            if key.head { Method::HEAD } else { Method::GET },
            parsed,
        )
        .await
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(response) => ProbeOutcome {
            http_status: Some(response.status().as_u16()),
            has_www_authenticate: response
                .headers()
                .contains_key(reqwest::header::WWW_AUTHENTICATE),
            latency_ms,
            error: None,
        },
        Err(error) => ProbeOutcome {
            http_status: match &error {
                proxy::ProxyError::Upstream(error) => error.status().map(|status| status.as_u16()),
                _ => None,
            },
            has_www_authenticate: false,
            latency_ms,
            error: Some(short_error(error.to_string())),
        },
    }
}

fn evaluate_probe(
    config: &Config,
    probe: ProbeSpec,
    checked_at: i64,
    outcomes: &HashMap<ProbeRequestKey, ProbeOutcome>,
) -> SourceHealthRecord {
    let Some(configured) = configured_upstream(&config.upstreams, probe) else {
        return failed_record(probe, checked_at, "no upstream configured");
    };
    let suffix = direct_path(probe);
    let endpoints = split_endpoints(configured)
        .enumerate()
        .map(|(position, configured_endpoint)| {
            let endpoint = Url::parse(configured_endpoint)
                .as_ref()
                .map(redacted_endpoint)
                .unwrap_or_else(|_| configured_endpoint.to_string());
            match endpoint_url(configured_endpoint, suffix) {
                Ok(url) => {
                    let key = ProbeRequestKey {
                        huggingface: probe.adapter == "huggingface",
                        head: probe.head,
                        url: url.into(),
                    };
                    match outcomes.get(&key) {
                        Some(outcome) => endpoint_record_from_outcome(
                            position as u32,
                            endpoint,
                            checked_at,
                            outcome,
                            |code, has_www_auth| {
                                endpoint_status_is_healthy(probe, code, has_www_auth)
                            },
                        ),
                        None => SourceEndpointHealthRecord {
                            position: position as u32,
                            endpoint,
                            status: "unhealthy".to_string(),
                            http_status: None,
                            latency_ms: None,
                            checked_at,
                            error: Some("probe result missing".to_string()),
                        },
                    }
                }
                Err(error) => SourceEndpointHealthRecord {
                    position: position as u32,
                    endpoint,
                    status: "unhealthy".to_string(),
                    http_status: None,
                    latency_ms: Some(0),
                    checked_at,
                    error: Some(short_error(error.to_string())),
                },
            }
        })
        .collect::<Vec<_>>();
    summarize_endpoints(probe.target, probe.adapter, endpoints, checked_at)
}

fn evaluate_custom_upstream(
    target: &str,
    configured: &str,
    checked_at: i64,
    outcomes: &HashMap<ProbeRequestKey, ProbeOutcome>,
) -> SourceHealthRecord {
    let endpoints = split_endpoints(configured)
        .enumerate()
        .map(|(position, configured_endpoint)| {
            let endpoint = Url::parse(configured_endpoint)
                .as_ref()
                .map(redacted_endpoint)
                .unwrap_or_else(|_| configured_endpoint.to_string());
            match endpoint_url(configured_endpoint, "") {
                Ok(url) => {
                    let key = ProbeRequestKey {
                        huggingface: false,
                        head: false,
                        url: url.into(),
                    };
                    match outcomes.get(&key) {
                        Some(outcome) => endpoint_record_from_outcome(
                            position as u32,
                            endpoint,
                            checked_at,
                            outcome,
                            |code, _| (200..400).contains(&code),
                        ),
                        None => SourceEndpointHealthRecord {
                            position: position as u32,
                            endpoint,
                            status: "unhealthy".to_string(),
                            http_status: None,
                            latency_ms: None,
                            checked_at,
                            error: Some("probe result missing".to_string()),
                        },
                    }
                }
                Err(error) => SourceEndpointHealthRecord {
                    position: position as u32,
                    endpoint,
                    status: "unhealthy".to_string(),
                    http_status: None,
                    latency_ms: Some(0),
                    checked_at,
                    error: Some(short_error(error.to_string())),
                },
            }
        })
        .collect::<Vec<_>>();
    summarize_endpoints(target, "os", endpoints, checked_at)
}

fn endpoint_record_from_outcome(
    position: u32,
    endpoint: String,
    checked_at: i64,
    outcome: &ProbeOutcome,
    is_healthy: impl FnOnce(u16, bool) -> bool,
) -> SourceEndpointHealthRecord {
    if let Some(error) = &outcome.error {
        return SourceEndpointHealthRecord {
            position,
            endpoint,
            status: "unhealthy".to_string(),
            http_status: outcome.http_status,
            latency_ms: Some(outcome.latency_ms),
            checked_at,
            error: Some(error.clone()),
        };
    }
    let Some(code) = outcome.http_status else {
        return SourceEndpointHealthRecord {
            position,
            endpoint,
            status: "unhealthy".to_string(),
            http_status: None,
            latency_ms: Some(outcome.latency_ms),
            checked_at,
            error: Some("missing HTTP status".to_string()),
        };
    };
    let healthy = is_healthy(code, outcome.has_www_authenticate);
    SourceEndpointHealthRecord {
        position,
        endpoint,
        status: if healthy { "healthy" } else { "unhealthy" }.to_string(),
        http_status: Some(code),
        latency_ms: Some(outcome.latency_ms),
        checked_at,
        error: (!healthy).then(|| format!("HTTP {code}")),
    }
}

#[cfg(test)]
async fn check_probe(
    state: &AppState,
    config: &Config,
    probe: ProbeSpec,
    checked_at: i64,
) -> SourceHealthRecord {
    let Some(configured) = configured_upstream(&config.upstreams, probe) else {
        return failed_record(probe, checked_at, "no upstream configured");
    };
    let suffix = direct_path(probe);
    let mut keys = Vec::new();
    for endpoint in split_endpoints(configured) {
        if let Ok(url) = endpoint_url(endpoint, suffix) {
            keys.push(ProbeRequestKey {
                huggingface: probe.adapter == "huggingface",
                head: probe.head,
                url: url.into(),
            });
        }
    }
    let outcomes = stream::iter(keys)
        .map(|key| {
            let state = state.clone();
            async move {
                let outcome = execute_probe_request(&state, &key).await;
                (key, outcome)
            }
        })
        .buffer_unordered(CHECK_CONCURRENCY)
        .collect::<HashMap<_, _>>()
        .await;
    evaluate_probe(config, probe, checked_at, &outcomes)
}

#[cfg(test)]
async fn check_custom_upstream(
    state: &AppState,
    target: &str,
    configured: &str,
    checked_at: i64,
) -> SourceHealthRecord {
    let mut keys = Vec::new();
    for endpoint in split_endpoints(configured) {
        if let Ok(url) = endpoint_url(endpoint, "") {
            keys.push(ProbeRequestKey {
                huggingface: false,
                head: false,
                url: url.into(),
            });
        }
    }
    let outcomes = stream::iter(keys)
        .map(|key| {
            let state = state.clone();
            async move {
                let outcome = execute_probe_request(&state, &key).await;
                (key, outcome)
            }
        })
        .buffer_unordered(CHECK_CONCURRENCY)
        .collect::<HashMap<_, _>>()
        .await;
    evaluate_custom_upstream(target, configured, checked_at, &outcomes)
}

fn summarize_endpoints(
    target: &str,
    adapter: &str,
    mut endpoints: Vec<SourceEndpointHealthRecord>,
    checked_at: i64,
) -> SourceHealthRecord {
    if endpoints.is_empty() {
        return SourceHealthRecord {
            target_code: target.to_string(),
            adapter: adapter.to_string(),
            status: "unhealthy".to_string(),
            http_status: None,
            latency_ms: None,
            checked_at,
            error: Some("no upstream configured".to_string()),
            endpoints,
        };
    }
    endpoints.sort_by_key(|endpoint| endpoint.position);
    let available = endpoints
        .iter()
        .filter(|endpoint| endpoint.status == "healthy")
        .count();
    let status = if available == endpoints.len() {
        "healthy"
    } else if available > 0 {
        "degraded"
    } else {
        "unhealthy"
    };
    let error = match status {
        "degraded" => Some(format!(
            "{} of {} upstreams unavailable",
            endpoints.len() - available,
            endpoints.len()
        )),
        "unhealthy" => Some(format!("all {} upstreams unavailable", endpoints.len())),
        _ => None,
    };
    let http_status = (endpoints.len() == 1)
        .then(|| endpoints[0].http_status)
        .flatten();
    let latency_ms = endpoints
        .iter()
        .filter_map(|endpoint| endpoint.latency_ms)
        .max();
    SourceHealthRecord {
        target_code: target.to_string(),
        adapter: adapter.to_string(),
        status: status.to_string(),
        http_status,
        latency_ms,
        checked_at,
        error,
        endpoints,
    }
}

fn failed_record(probe: ProbeSpec, checked_at: i64, error: &str) -> SourceHealthRecord {
    SourceHealthRecord {
        target_code: probe.target.to_string(),
        adapter: probe.adapter.to_string(),
        status: "unhealthy".to_string(),
        http_status: None,
        latency_ms: None,
        checked_at,
        error: Some(error.to_string()),
        endpoints: Vec::new(),
    }
}

fn endpoint_url(configured: &str, suffix: &str) -> anyhow::Result<Url> {
    let mut url = Url::parse(configured)?;
    let base_path = url.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/{}", suffix.trim_start_matches('/')));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn redacted_endpoint(url: &Url) -> String {
    let mut value = url.clone();
    let _ = value.set_username("");
    let _ = value.set_password(None);
    value.set_query(None);
    value.set_fragment(None);
    value.as_str().trim_end_matches('/').to_string()
}

fn direct_path(probe: ProbeSpec) -> &'static str {
    if probe.adapter == "os" {
        let rest = probe.path.strip_prefix("/os/").unwrap_or(probe.path);
        return rest.split_once('/').map(|(_, path)| path).unwrap_or("");
    }
    let prefix = match probe.adapter {
        "pypi" => "/pypi/simple/",
        "crates" => "/crates-index/",
        "go" => "/goproxy/",
        "oci" => "/",
        "github" => "/https://raw.githubusercontent.com/",
        _ => {
            return probe
                .path
                .trim_start_matches('/')
                .split_once('/')
                .map(|(_, path)| path)
                .unwrap_or("")
        }
    };
    probe.path.strip_prefix(prefix).unwrap_or(probe.path)
}

fn endpoint_status_is_healthy(probe: ProbeSpec, status: u16, has_www_authenticate: bool) -> bool {
    status == reqwest::StatusCode::OK.as_u16()
        || (matches!(probe.adapter, "oci" | "homebrew")
            && status == reqwest::StatusCode::UNAUTHORIZED.as_u16()
            && has_www_authenticate)
}

fn configured_upstream(upstreams: &Upstreams, probe: ProbeSpec) -> Option<&str> {
    Some(match probe.adapter {
        "julia" => &upstreams.julia,
        "pypi" => &upstreams.pypi_simple,
        "npm" => &upstreams.npm,
        "nvm" => &upstreams.nvm,
        "opam" => &upstreams.opam,
        "luarocks" => &upstreams.luarocks,
        "rustup" => &upstreams.rustup,
        "cocoapods" => &upstreams.cocoapods,
        "flatpak" => &upstreams.flatpak,
        "nix" => &upstreams.nix,
        "guix" => &upstreams.guix,
        "huggingface" => &upstreams.huggingface,
        "elpa" => &upstreams.elpa,
        "texlive" => &upstreams.texlive,
        "winget" => &upstreams.winget,
        "anaconda" => &upstreams.anaconda,
        "crates" => &upstreams.crates_index,
        "go" => &upstreams.go_proxy,
        "composer" => &upstreams.packagist,
        "maven" => &upstreams.maven,
        "rubygems" => &upstreams.rubygems,
        "nuget" => &upstreams.nuget,
        "cpan" => &upstreams.cpan,
        "cran" => &upstreams.cran,
        "hackage" => &upstreams.hackage,
        "clojars" => &upstreams.clojars,
        "pub" => &upstreams.pub_repository,
        "oci" => &upstreams.docker_hub,
        "homebrew" => &upstreams.homebrew,
        "github" => &upstreams.github_raw,
        "os" => return os_upstream(upstreams, probe.path),
        _ => return None,
    })
}

fn os_upstream<'a>(upstreams: &'a Upstreams, path: &str) -> Option<&'a str> {
    let target = path.strip_prefix("/os/")?.split('/').next()?;
    Some(match target {
        "alpine" => &upstreams.alpine,
        "openwrt" => &upstreams.openwrt,
        "termux" => &upstreams.termux,
        "debian" => &upstreams.debian,
        "ubuntu" => &upstreams.ubuntu,
        "fedora" => &upstreams.fedora,
        "archlinux" => &upstreams.archlinux,
        "opensuse" => &upstreams.opensuse,
        "void" => &upstreams.void,
        "gentoo" => &upstreams.gentoo,
        "freebsd" => &upstreams.freebsd,
        target => return upstreams.additional_os.get(target).map(String::as_str),
    })
}

fn custom_upstreams(upstreams: &Upstreams) -> Vec<(String, String)> {
    upstreams
        .additional_os
        .iter()
        .filter(|(target, _)| !PROBES.iter().any(|probe| probe.target == target.as_str()))
        .map(|(target, configured)| (target.clone(), configured.clone()))
        .collect()
}

fn short_error(mut value: String) -> String {
    const MAX_CHARS: usize = 240;
    if value.chars().count() > MAX_CHARS {
        value = value.chars().take(MAX_CHARS).collect::<String>();
        value.push('…');
    }
    value
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use axum::{http::StatusCode, routing::any, Router};

    use super::*;

    #[test]
    fn probes_cover_each_public_mirrorproxy_target_once() {
        let targets = PROBES
            .iter()
            .map(|probe| probe.target)
            .collect::<HashSet<_>>();
        assert_eq!(targets.len(), PROBES.len());
        let catalog_targets = mirrorproxy_catalog::TARGET_SOURCES
            .iter()
            .filter(|source| {
                source.provider_code == "mirrorproxy"
                    && source.capability == mirrorproxy_catalog::SourceMode::ProxyAdapter
            })
            .map(|source| source.target_code)
            .collect::<HashSet<_>>();
        assert_eq!(targets, catalog_targets);
    }

    #[test]
    fn short_errors_are_bounded() {
        assert_eq!(short_error("brief".to_string()), "brief");
        assert_eq!(short_error("x".repeat(300)).chars().count(), 241);
    }

    #[test]
    fn every_probe_maps_to_a_configured_upstream_and_direct_path() {
        let config = Config::default();
        for probe in PROBES {
            assert!(
                configured_upstream(&config.upstreams, *probe)
                    .is_some_and(|value| !value.is_empty()),
                "{} has no configured upstream",
                probe.target
            );
            assert!(
                !direct_path(*probe).is_empty(),
                "{} has no direct probe path",
                probe.target
            );
        }
        let dnf = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "dnf")
            .unwrap();
        let kali = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "kali")
            .unwrap();
        let maven = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "maven")
            .unwrap();
        assert_eq!(
            configured_upstream(&config.upstreams, dnf),
            Some("https://dl.fedoraproject.org/pub/fedora/linux")
        );
        assert_eq!(
            configured_upstream(&config.upstreams, kali),
            Some("https://kali.download/kali")
        );
        assert_eq!(
            configured_upstream(&config.upstreams, maven),
            Some("https://maven-central.storage-download.googleapis.com/maven2")
        );
        let pip = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "pip")
            .unwrap();
        assert_eq!(direct_path(pip), "idna/");
    }

    async fn spawn_upstream(
        status: StatusCode,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let app = Router::new().fallback(any(move || async move { status }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (address, server)
    }

    #[tokio::test]
    async fn persists_each_upstream_and_marks_a_mixed_group_degraded() {
        let (unavailable, unavailable_server) = spawn_upstream(StatusCode::FORBIDDEN).await;
        let (available, available_server) = spawn_upstream(StatusCode::OK).await;
        let (database, _) = crate::database::Database::open(":memory:").await.unwrap();
        let mut config = crate::config::Config::default();
        config.upstreams.maven = format!("http://{unavailable}, http://{available}");
        config
            .upstreams
            .additional_os
            .insert("clickhouse".to_string(), format!("http://{available}"));
        let state = AppState {
            runtime: crate::runtime::RuntimeState::from_parts(
                std::sync::Arc::new(std::sync::RwLock::new(std::sync::Arc::new(config.clone()))),
                std::sync::Arc::new(std::sync::RwLock::new(reqwest::Client::new())),
                std::sync::Arc::new(std::sync::RwLock::new(None)),
            ),
            config_update: Default::default(),
            maintenance: Default::default(),
            downloads: std::sync::Arc::new(crate::download::Runtime::default()),
            doh_cache: Default::default(),
            database: std::sync::Arc::new(database),
            rate_limiter: std::sync::Arc::new(crate::RateLimiter::new()),
            admin_login_limiter: std::sync::Arc::new(crate::AdminLoginRateLimiter::new()),
            discoverable_challenges: Default::default(),
            observability: std::sync::Arc::new(crate::observability::Observability::new().unwrap()),
            geoip: std::sync::Arc::new(crate::geoip::GeoIpService::new(
                false,
                "missing-v4.xdb".into(),
                "missing-v6.xdb".into(),
            )),
            ip_access_policy: std::sync::Arc::new(std::sync::RwLock::new(
                crate::geoip::IpAccessPolicy::default(),
            )),
            acme: crate::test_acme_manager(),
            acme_environment_managed: false,
            upstream_selector: std::sync::Arc::new(
                crate::upstream_selection::UpstreamSelector::default(),
            ),
        };
        let probe = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "maven")
            .unwrap();
        let record = check_probe(&state, &config, probe, 1_721_880_000).await;
        assert_eq!(record.status, "degraded");
        assert_eq!(record.endpoints.len(), 2);
        assert_eq!(record.endpoints[0].http_status, Some(403));
        assert_eq!(record.endpoints[1].http_status, Some(200));
        let custom_record = check_custom_upstream(
            &state,
            "clickhouse",
            &format!("http://{available}"),
            1_721_880_000,
        )
        .await;
        assert_eq!(custom_record.target_code, "clickhouse");
        assert_eq!(custom_record.adapter, "os");
        assert_eq!(custom_record.status, "healthy");
        assert_eq!(custom_record.endpoints[0].http_status, Some(200));
        state
            .database
            .replace_source_health(&[record, custom_record])
            .await
            .unwrap();
        let report = report(&state, true).await.unwrap();
        assert_eq!(report.total, 87);
        assert_eq!(report.degraded, 1);
        assert_eq!(report.unknown, 85);
        assert!(report
            .items
            .iter()
            .any(|item| item.target_code == "maven" && item.endpoints.len() == 2));
        unavailable_server.abort();
        available_server.abort();
    }

    #[tokio::test]
    async fn accepts_an_oci_bearer_challenge_as_a_healthy_endpoint() {
        let app = Router::new().fallback(any(|| async {
            (
                StatusCode::UNAUTHORIZED,
                [(
                    "www-authenticate",
                    "Bearer realm=\"https://auth.example/token\"",
                )],
            )
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (database, _) = crate::database::Database::open(":memory:").await.unwrap();
        let mut config = crate::config::Config::default();
        config.upstreams.docker_hub = format!("http://{address}");
        let state = AppState {
            runtime: crate::runtime::RuntimeState::from_parts(
                std::sync::Arc::new(std::sync::RwLock::new(std::sync::Arc::new(config.clone()))),
                std::sync::Arc::new(std::sync::RwLock::new(reqwest::Client::new())),
                std::sync::Arc::new(std::sync::RwLock::new(None)),
            ),
            config_update: Default::default(),
            maintenance: Default::default(),
            downloads: std::sync::Arc::new(crate::download::Runtime::default()),
            doh_cache: Default::default(),
            database: std::sync::Arc::new(database),
            rate_limiter: std::sync::Arc::new(crate::RateLimiter::new()),
            admin_login_limiter: std::sync::Arc::new(crate::AdminLoginRateLimiter::new()),
            discoverable_challenges: Default::default(),
            observability: std::sync::Arc::new(crate::observability::Observability::new().unwrap()),
            geoip: std::sync::Arc::new(crate::geoip::GeoIpService::new(
                false,
                "missing-v4.xdb".into(),
                "missing-v6.xdb".into(),
            )),
            ip_access_policy: std::sync::Arc::new(std::sync::RwLock::new(
                crate::geoip::IpAccessPolicy::default(),
            )),
            acme: crate::test_acme_manager(),
            acme_environment_managed: false,
            upstream_selector: std::sync::Arc::new(
                crate::upstream_selection::UpstreamSelector::default(),
            ),
        };
        let probe = PROBES
            .iter()
            .copied()
            .find(|probe| probe.target == "docker")
            .unwrap();
        let record = check_probe(&state, &config, probe, 1_721_880_000).await;
        assert_eq!(record.status, "healthy");
        assert_eq!(record.endpoints[0].http_status, Some(401));
        server.abort();
    }

    #[tokio::test]
    async fn deduplicates_identical_upstream_probes_and_applies_custom_user_agent() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        };

        let pypi_hits = Arc::new(AtomicUsize::new(0));
        let npm_hits = Arc::new(AtomicUsize::new(0));
        let seen_user_agents = Arc::new(Mutex::new(Vec::<String>::new()));

        let pypi_hits_handler = pypi_hits.clone();
        let seen_ua_pypi = seen_user_agents.clone();
        let pypi_app = Router::new().fallback(any(move |headers: axum::http::HeaderMap| {
            let hits = pypi_hits_handler.clone();
            let seen = seen_ua_pypi.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if let Some(ua) = headers
                    .get(axum::http::header::USER_AGENT)
                    .and_then(|value| value.to_str().ok())
                {
                    seen.lock().unwrap().push(ua.to_string());
                }
                StatusCode::OK
            }
        }));
        let pypi_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pypi_addr = pypi_listener.local_addr().unwrap();
        let pypi_server =
            tokio::spawn(async move { axum::serve(pypi_listener, pypi_app).await.unwrap() });

        let npm_hits_handler = npm_hits.clone();
        let seen_ua_npm = seen_user_agents.clone();
        let npm_app = Router::new().fallback(any(move |headers: axum::http::HeaderMap| {
            let hits = npm_hits_handler.clone();
            let seen = seen_ua_npm.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                if let Some(ua) = headers
                    .get(axum::http::header::USER_AGENT)
                    .and_then(|value| value.to_str().ok())
                {
                    seen.lock().unwrap().push(ua.to_string());
                }
                StatusCode::OK
            }
        }));
        let npm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let npm_addr = npm_listener.local_addr().unwrap();
        let npm_server =
            tokio::spawn(async move { axum::serve(npm_listener, npm_app).await.unwrap() });

        let (database, _) = crate::database::Database::open(":memory:").await.unwrap();
        let mut config = crate::config::Config {
            enabled_proxies: vec!["pypi".to_string(), "npm".to_string()],
            ..Default::default()
        };
        config.upstreams.pypi_simple = format!("http://{pypi_addr}/simple");
        config.upstreams.npm = format!("http://{npm_addr}");
        config.source_health.user_agent = "CustomHealthProbe/1.0".to_string();

        let state = AppState {
            runtime: crate::runtime::RuntimeState::from_parts(
                Arc::new(std::sync::RwLock::new(Arc::new(config))),
                Arc::new(std::sync::RwLock::new(reqwest::Client::new())),
                Arc::new(std::sync::RwLock::new(None)),
            ),
            config_update: Default::default(),
            maintenance: Default::default(),
            downloads: Arc::new(crate::download::Runtime::default()),
            doh_cache: Default::default(),
            database: Arc::new(database),
            rate_limiter: Arc::new(crate::RateLimiter::new()),
            admin_login_limiter: Arc::new(crate::AdminLoginRateLimiter::new()),
            discoverable_challenges: Default::default(),
            observability: Arc::new(crate::observability::Observability::new().unwrap()),
            geoip: Arc::new(crate::geoip::GeoIpService::new(
                false,
                "missing-v4.xdb".into(),
                "missing-v6.xdb".into(),
            )),
            ip_access_policy: Arc::new(std::sync::RwLock::new(
                crate::geoip::IpAccessPolicy::default(),
            )),
            acme: crate::test_acme_manager(),
            acme_environment_managed: false,
            upstream_selector: Arc::new(crate::upstream_selection::UpstreamSelector::default()),
        };

        let report = run(state).await.unwrap();
        assert_eq!(pypi_hits.load(Ordering::SeqCst), 1);
        assert_eq!(npm_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            seen_user_agents.lock().unwrap().as_slice(),
            &["CustomHealthProbe/1.0", "CustomHealthProbe/1.0"]
        );
        for target in ["pip", "uv", "poetry", "pdm", "npm", "bun"] {
            let item = report
                .items
                .iter()
                .find(|record| record.target_code == target)
                .unwrap_or_else(|| panic!("missing health record for {target}"));
            assert_eq!(item.status, "healthy", "{target} should be healthy");
            assert_eq!(item.endpoints[0].http_status, Some(200));
        }

        pypi_server.abort();
        npm_server.abort();
    }

    #[test]
    fn automatic_check_respects_enabled_flag_and_custom_interval() {
        let start = Instant::now();
        let disabled = SourceHealthConfig {
            enabled: false,
            interval_secs: 60,
            user_agent: String::new(),
        };
        assert!(!should_run_automatic_check(
            &disabled,
            start,
            None,
            start + Duration::from_secs(3600)
        ));

        let custom = SourceHealthConfig {
            enabled: true,
            interval_secs: 3600,
            user_agent: String::new(),
        };
        assert!(!should_run_automatic_check(
            &custom,
            start,
            None,
            start + Duration::from_secs(10)
        ));
        assert!(should_run_automatic_check(
            &custom,
            start,
            None,
            start + INITIAL_CHECK_DELAY
        ));
        let first_run = start + INITIAL_CHECK_DELAY;
        assert!(!should_run_automatic_check(
            &custom,
            start,
            Some(first_run),
            first_run + Duration::from_secs(3599)
        ));
        assert!(should_run_automatic_check(
            &custom,
            start,
            Some(first_run),
            first_run + Duration::from_secs(3600)
        ));
    }
}
