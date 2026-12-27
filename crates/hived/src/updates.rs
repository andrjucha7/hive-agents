//! The release check (M6 S12b): is there a newer hived than this one? It only
//! reports; `apply` installs a release when the user asks for it.

pub mod apply;

use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use crate::terminal::Registry;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The daemon checks at start and then this often.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// One request to the release source gets this long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_RELEASE_URL: &str = "https://api.github.com/repos/andrjucha7/hive/releases/latest";
/// The only origin that gets `HIVED_RELEASE_TOKEN`.
const TOKEN_ORIGIN: &str = "https://api.github.com";
const TOKEN_REFUSED: &str = "GitHub refused HIVED_RELEASE_TOKEN.";
const NO_RELEASE: &str = "No release found. A private repo needs HIVED_RELEASE_TOKEN.";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

const MAX_NOTES_URL_LEN: usize = 2048;
const MAX_ANNOUNCED: usize = 64;

/// Serializes the brief state load/save/publish step so overlapping checks never
/// announce the same version twice. Never held across network I/O.
static STATE_LOCK: Mutex<()> = Mutex::new(());

/// What `GET /api/system/update` returns.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub current: &'static str,
    pub latest: Option<String>,
    pub api_version_of_latest: Option<u64>,
    pub notes_url: Option<String>,
    /// Unix seconds of the last check that worked.
    pub checked_at: Option<i64>,
    pub update_available: bool,
    /// Why the last check failed; the other fields then hold the result before it.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Release {
    version: String,
    api_version: Option<u64>,
    notes_url: Option<String>,
    /// This machine's archive and its `.sha256`, when the release has them.
    #[serde(default)]
    archive_url: Option<String>,
    #[serde(default)]
    checksum_url: Option<String>,
    /// The same two at GitHub's API; a private repo serves them only there.
    #[serde(default)]
    archive_api_url: Option<String>,
    #[serde(default)]
    checksum_api_url: Option<String>,
}

/// The stored result; it survives a daemon restart.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    latest: Option<Release>,
    checked_at: Option<i64>,
    error: Option<String>,
    /// Versions an `update_available` event has already gone out for.
    #[serde(default)]
    announced: Vec<String>,
}

fn trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|v| !v.is_empty()).map(String::from)
}

fn release_url_from(raw: Option<&str>) -> String {
    trimmed(raw).unwrap_or_else(|| DEFAULT_RELEASE_URL.into())
}

/// Where releases come from, and the token for a private repo. Not `Debug`, so
/// that no message can print the token.
#[derive(Clone)]
pub struct Source {
    url: String,
    token: Option<String>,
    token_origin: String,
}

impl Source {
    /// `token_origin` is GitHub's API; only a test puts another server there.
    pub fn new(url: impl Into<String>, token: Option<&str>, token_origin: &str) -> Self {
        Self {
            url: url.into(),
            token: trimmed(token),
            token_origin: token_origin.into(),
        }
    }

    fn at_token_origin(&self, url: &str) -> bool {
        parse_origin(url).is_some_and(|o| parse_origin(&self.token_origin) == Some(o))
    }

    /// The token, when a request to `url` may carry it.
    fn token_for(&self, url: &str) -> Option<&str> {
        self.token.as_deref().filter(|_| self.at_token_origin(url))
    }

    /// The address to load an asset from: with a token, the one at the API.
    fn pick<'a>(&self, browser: Option<&'a str>, api: Option<&'a str>) -> Option<&'a str> {
        api.filter(|_| self.token_for(&self.url).is_some()).or(browser)
    }
}

/// A source without a token.
impl<T: ToString> From<T> for Source {
    fn from(url: T) -> Self {
        Self::new(url.to_string(), None, TOKEN_ORIGIN)
    }
}

/// The release source: `HIVED_RELEASE_URL`, or the latest GitHub release, with
/// `HIVED_RELEASE_TOKEN` when it is set.
pub fn release_url() -> Source {
    let var = |k: &str| std::env::var(k).ok();
    Source::new(
        release_url_from(var("HIVED_RELEASE_URL").as_deref()),
        var("HIVED_RELEASE_TOKEN").as_deref(),
        TOKEN_ORIGIN,
    )
}

/// "1.2.3" as numbers; None for anything else, such as "1.2.3-rc.1".
fn parse_version(v: &str) -> Option<[u64; 3]> {
    let parts: Vec<u64> = v
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn newer(version: &str, than: &str) -> bool {
    parse_version(version)
        .zip(parse_version(than))
        .is_some_and(|(a, b)| a > b)
}

fn load(store: &Store) -> StoreResult<Saved> {
    let raw: Option<String> = store.with_conn(|c| {
        c.query_row(
            "SELECT value FROM daemon_settings WHERE key = 'release_check'",
            [],
            |r| r.get(0),
        )
        .optional()
    })?;
    Ok(raw
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default())
}

fn save(store: &Store, saved: &Saved) -> StoreResult<()> {
    let raw = serde_json::to_string(saved).unwrap_or_default();
    store.with_conn(|c| {
        c.execute(
            "INSERT OR REPLACE INTO daemon_settings (key, value) VALUES ('release_check', ?1)",
            [raw],
        )?;
        Ok(())
    })
}

fn view(saved: Saved) -> UpdateStatus {
    let (latest, api_version, notes_url) = match saved.latest {
        Some(r) => (Some(r.version), r.api_version, r.notes_url),
        None => (None, None, None),
    };
    UpdateStatus {
        current: CURRENT,
        update_available: latest.as_deref().is_some_and(|v| newer(v, CURRENT)),
        latest,
        api_version_of_latest: api_version,
        notes_url,
        checked_at: saved.checked_at,
        error: saved.error,
    }
}

/// The last result, without a check.
pub fn status(store: &Store) -> StoreResult<UpdateStatus> {
    load(store).map(view)
}

fn get_json(
    url: &str,
    timeout: Duration,
    allowed: impl Fn(&str) -> bool,
    source: Option<&Source>,
) -> Result<Value, String> {
    let fail = |e: String| match e.as_str() {
        TOKEN_REFUSED | NO_RELEASE => e,
        _ => format!("release check failed: {e}"),
    };
    let mut resp = apply::get_checked(url, timeout, allowed, source).map_err(&fail)?;
    let body = resp.body_mut().read_to_string().map_err(|e| fail(e.to_string()))?;
    serde_json::from_str(&body).map_err(|_| "release check failed: the answer is not JSON".into())
}

fn parse_origin(raw: &str) -> Option<(String, String, u16)> {
    let uri: ureq::http::Uri = raw.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let port = uri.port_u16().or(match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    })?;
    let host = uri.host().filter(|h| !h.is_empty())?.to_ascii_lowercase();
    if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
        return None;
    }
    Some((scheme, host, port))
}

fn allowed_asset_url(release_url: &str, manifest_url: &str) -> bool {
    let (Some(base), Some(target)) = (parse_origin(release_url), parse_origin(manifest_url)) else {
        return false;
    };
    if base == target {
        return true;
    }
    let gh_base = base.0 == "https" && matches!(base.1.as_str(), "api.github.com" | "github.com");
    let gh_asset = target.1 == "github.com"
        || target
            .1
            .strip_suffix(".githubusercontent.com")
            .is_some_and(|s| !s.is_empty());
    gh_base && target.0 == "https" && target.2 == 443 && gh_asset
}

fn safe_notes_url(raw: &str) -> Option<String> {
    if raw.len() > MAX_NOTES_URL_LEN || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    parse_origin(raw)
        .filter(|(scheme, _, _)| scheme == "https")
        .map(|_| raw.to_string())
}

/// Reads the release at `source`; None when it is a draft or a prerelease.
fn fetch(source: &Source) -> Result<Option<Release>, String> {
    let allow = |u: &str| allowed_asset_url(&source.url, u);
    let release = get_json(&source.url, REQUEST_TIMEOUT, allow, Some(source))?;
    if release["prerelease"] == true || release["draft"] == true {
        return Ok(None);
    }
    let tag = release["tag_name"]
        .as_str()
        .ok_or("release check failed: the answer has no tag_name")?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    if version.contains('-') {
        return Ok(None);
    }
    if parse_version(version).is_none() {
        return Err(format!("release check failed: {tag:?} is not a version"));
    }
    // manifest.json carries the release's api_version (M6-R101).
    let asset = |name: &str, address: &str| {
        release["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["name"] == name)
            .and_then(|a| a[address].as_str())
    };
    let (browser, api) = ("browser_download_url", "url");
    let manifest = "manifest.json";
    let api_version = match source.pick(asset(manifest, browser), asset(manifest, api)) {
        Some(manifest_url) => {
            get_json(manifest_url, REQUEST_TIMEOUT, allow, Some(source))?["api_version"].as_u64()
        }
        None => None,
    };
    let archive = apply::asset_name(version);
    let checksum = format!("{archive}.sha256");
    Ok(Some(Release {
        version: version.into(),
        archive_url: asset(&archive, browser).map(String::from),
        checksum_url: asset(&checksum, browser).map(String::from),
        archive_api_url: asset(&archive, api).map(String::from),
        checksum_api_url: asset(&checksum, api).map(String::from),
        api_version,
        notes_url: release["html_url"].as_str().and_then(safe_notes_url),
    }))
}

/// Checks `source` now, stores the result and announces a version not announced
/// before. Blocks on the network: call it off the async runtime.
pub fn check(svc: &Supervisor, source: impl Into<Source>) -> StoreResult<UpdateStatus> {
    let fetched = fetch(&source.into());
    let _one = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut saved = load(&svc.store)?;
    match fetched {
        Ok(release) => {
            saved.latest = release.or(saved.latest);
            saved.checked_at = Some(unix_now());
            saved.error = None;
        }
        Err(e) => saved.error = Some(e),
    }
    let announce = saved
        .latest
        .as_ref()
        .map(|r| r.version.clone())
        .filter(|v| newer(v, CURRENT) && !saved.announced.iter().any(|a| a == v));
    if let Some(version) = &announce {
        saved.announced.push(version.clone());
        if saved.announced.len() > MAX_ANNOUNCED {
            let excess = saved.announced.len() - MAX_ANNOUNCED;
            saved.announced.drain(..excess);
        }
    }
    save(&svc.store, &saved)?;
    let status = view(saved);
    if announce.is_some() {
        svc.events.publish(json!({
            "type": "update_available", "current": CURRENT,
            "latest": status.latest, "notes_url": status.notes_url,
        }));
    }
    Ok(status)
}

/// Checks now and then every `interval`.
pub fn spawn(svc: Arc<Supervisor>, source: impl Into<Source>, interval: Duration) {
    let source = source.into();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let (svc, source) = (svc.clone(), source.clone());
            let done = tokio::task::spawn_blocking(move || check(&svc, source)).await;
            if let Ok(Err(e)) = done {
                eprintln!("hived: release check: {e}");
            }
        }
    });
}

#[derive(Clone)]
struct CheckRoute {
    source: Source,
    in_flight: Arc<tokio::sync::Semaphore>,
}

/// The update routes; a forced check reads `source`.
pub fn routes(source: impl Into<Source>) -> Router<AppState> {
    routes_with(source, apply::Config::from_env())
}

/// The update routes with an installer that uses `cfg`.
pub fn routes_with(source: impl Into<Source>, cfg: apply::Config) -> Router<AppState> {
    let source = source.into();
    let updater = apply::Updater::new(cfg, source.clone());
    let route = CheckRoute {
        source,
        in_flight: Arc::new(tokio::sync::Semaphore::new(1)),
    };
    Router::new()
        .route("/api/system/update", get(get_update))
        .route("/api/system/update/check", post(force_check))
        .route("/api/system/update/apply", post(apply::apply))
        .layer(Extension(route))
        .layer(Extension(updater))
}

fn answer(result: Result<impl Serialize, String>) -> Response {
    match result {
        Ok(status) => Json(status).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
    }
}

/// The last check, plus where an update stands and what it would wait for.
async fn get_update(
    State(svc): State<AppState>,
    Extension(updater): Extension<apply::Updater>,
    terminals: Option<Extension<Arc<Registry>>>,
) -> Response {
    let open = terminals.map_or(0, |Extension(t)| t.open());
    let both = status(&svc.store).and_then(|s| Ok((s, updater.view(&svc, open)?)));
    answer(both.map_err(|e| e.to_string()).map(|(status, apply)| {
        let mut body = json!(status);
        if let (Value::Object(body), Value::Object(apply)) = (&mut body, apply) {
            body.extend(apply);
        }
        body
    }))
}

async fn force_check(
    State(svc): State<AppState>,
    Extension(route): Extension<CheckRoute>,
) -> Response {
    let Ok(permit) = route.in_flight.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "a release check is already running" })),
        )
            .into_response();
    };
    let source = route.source;
    let done = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        check(&svc, source)
    })
    .await;
    answer(match done {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_requires_both_versions_to_parse() {
        assert!(!newer("0.0.1", "0.2.0-rc.1"));
        assert!(!newer("1.2.3", "bad"));
        assert!(!newer("1.2.3-rc.1", "1.2.3"));
        assert!(!newer("1.2.3", "1.2.3"));
        assert!(newer("1.2.4", "1.2.3"));
    }

    #[test]
    fn release_url_trims_and_falls_back_to_default() {
        assert_eq!(release_url_from(None), DEFAULT_RELEASE_URL);
        assert_eq!(release_url_from(Some("   \n")), DEFAULT_RELEASE_URL);
        assert_eq!(
            release_url_from(Some(" https://example.com/latest \n")),
            "https://example.com/latest"
        );
    }

    #[test]
    fn token_goes_only_to_the_github_api_over_https() {
        let source = Source::new(DEFAULT_RELEASE_URL, Some(" made-up \n"), TOKEN_ORIGIN);
        for ok in [DEFAULT_RELEASE_URL, "https://API.github.com:443/a"] {
            assert_eq!(source.token_for(ok), Some("made-up"), "{ok}");
        }
        for bad in [
            "http://api.github.com/a",
            "http://api.github.com:443/a",
            "https://api.github.com:8443/a",
            "https://github.com/a",
            "https://objects.githubusercontent.com/a",
            "https://api.github.com.evil.com/a",
            "https://evil.com/api.github.com",
            "https://api.github.com@evil.com/a",
            "not a url",
        ] {
            assert_eq!(source.token_for(bad), None, "{bad}");
        }
        let blank = Source::new(DEFAULT_RELEASE_URL, Some(" "), TOKEN_ORIGIN);
        assert_eq!(blank.token_for(DEFAULT_RELEASE_URL), None);
        assert!(crate::child_start::is_own("HIVED_RELEASE_TOKEN".as_ref()));
    }

    #[test]
    fn allowed_asset_url_enforces_origin_and_github_https() {
        let gh = DEFAULT_RELEASE_URL;
        for ok in [
            "https://github.com/a/b/manifest.json",
            "https://objects.githubusercontent.com/a/manifest.json",
        ] {
            assert!(allowed_asset_url(gh, ok), "{ok}");
        }
        for bad in [
            "http://github.com/a/b/manifest.json",
            "https://notgithubusercontent.com/m.json",
            "https://.githubusercontent.com/m.json",
            "https://github.com.evil.com/m.json",
            "https://127.0.0.1/m.json",
            "http://169.254.169.254/latest/meta-data",
            "https://evil@github.com/a/manifest.json",
        ] {
            assert!(!allowed_asset_url(gh, bad), "{bad}");
        }
        assert!(allowed_asset_url("http://127.0.0.1:4000/latest", "http://127.0.0.1:4000/m.json"));
        assert!(!allowed_asset_url("http://127.0.0.1:4000/latest", "http://127.0.0.1:4001/m.json"));
    }
}
