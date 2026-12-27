//! Plan and subscription usage limits per CLI, read from `quota-axi --json`.
//! Never API spending: only window percentages and reset times leave this module.
//! What quota-axi does not report shows as `unavailable` with a reason.

use super::detect::{Out, USAGE_READER, locate, run, scrub};
use crate::events::EventHub;
use crate::policy::ALLOWED_CLIS;
use crate::server::AppState;
use crate::store::unix_now;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One quota-axi run gets this long; one still running then is killed.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// The poller reads this often.
pub const POLL_INTERVAL: Duration = Duration::from_secs(300);
/// A manual refresh reads at most this often.
pub const REFRESH_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    Ok,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageWindow {
    /// Names the window in one reading; two windows can share a name. Internal.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub used_pct: u32,
    pub remaining_pct: u32,
    pub resets_at: Option<String>,
    /// Limits one model or code reviews only, so it never pauses the CLI (M6-R46,
    /// M6-R52). Internal: the API does not show it.
    #[serde(skip)]
    pub alert_only: bool,
    /// The model group it limits; None when it limits the whole CLI. Internal.
    #[serde(skip)]
    pub group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageEntry {
    pub cli: String,
    pub status: UsageStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub windows: Vec<UsageWindow>,
    /// Unix seconds of the read; None before the first read.
    pub refreshed_at: Option<i64>,
    pub stale: bool,
    /// The read itself failed, so the last reading still counts (M6-R51). Internal.
    #[serde(skip)]
    pub failed: bool,
}

fn unavailable(cli: &str, reason: &str, refreshed_at: Option<i64>, stale: bool) -> UsageEntry {
    UsageEntry {
        cli: cli.into(),
        status: UsageStatus::Unavailable,
        reason: Some(reason.into()),
        windows: vec![],
        refreshed_at,
        stale,
        failed: false,
    }
}

/// Every CLI after a quota-axi run that gave no reading.
fn all_failed(reason: &str, now: i64) -> Vec<UsageEntry> {
    let mut all = all_unavailable(reason, now);
    all.iter_mut().for_each(|e| e.failed = true);
    all
}

fn all_unavailable(reason: &str, now: i64) -> Vec<UsageEntry> {
    ALLOWED_CLIS
        .iter()
        .map(|cli| unavailable(cli, reason, Some(now), false))
        .collect()
}

/// What the daemon shows before its first read (after a start or restart).
pub fn unread() -> Vec<UsageEntry> {
    ALLOWED_CLIS
        .iter()
        .map(|cli| unavailable(cli, "not read yet", None, true))
        .collect()
}

/// The quota-axi provider that reports a CLI; pi has none.
fn quota_provider(cli: &str) -> Option<&str> {
    matches!(cli, "claude" | "codex" | "agy").then_some(cli)
}

/// `quota-axi --json` output, read at `now`, as one entry per CLI.
pub fn parse(stdout: &str, now: i64) -> Vec<UsageEntry> {
    let Ok(v) = serde_json::from_str::<Value>(stdout) else {
        return all_failed("quota-axi output unreadable", now);
    };
    let providers = v["providers"].as_array().cloned().unwrap_or_default();
    ALLOWED_CLIS
        .iter()
        .map(|cli| {
            let found =
                quota_provider(cli).and_then(|q| providers.iter().find(|p| p["provider"] == q));
            match found {
                Some(p) => entry(cli, p, now),
                None => unavailable(cli, "not reported", Some(now), false),
            }
        })
        .collect()
}

fn entry(cli: &str, p: &Value, now: i64) -> UsageEntry {
    let stale = p["state"]["stale"].as_bool().unwrap_or(false);
    if p["notSetUp"].as_bool() == Some(true) {
        return unavailable(cli, "not set up", Some(now), stale);
    }
    if let Some(err) = p["state"]["error"].as_str() {
        return UsageEntry {
            failed: true,
            ..unavailable(cli, &scrub(err), Some(now), stale)
        };
    }
    let windows: Vec<UsageWindow> = p["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| window(cli, w))
        .collect();
    if windows.is_empty() {
        return unavailable(cli, "not reported", Some(now), stale);
    }
    UsageEntry {
        cli: cli.into(),
        status: UsageStatus::Ok,
        reason: None,
        windows,
        refreshed_at: Some(now),
        stale,
        failed: false,
    }
}

/// Whether the windows of a model group count for the pause and the alerts. agy also
/// reports its Claude/GPT limits; only the Gemini ones count (M6-R59), the same rule
/// as on its usage card (M6-R57).
pub fn group_counts(group: Option<&str>) -> bool {
    group.is_none_or(|g| g.starts_with("Gemini"))
}

/// Only the name, percentages and reset time; every other field is dropped.
/// A window of kind `credits` (Claude's extra usage, Codex's credit cap) measures
/// spending, not a plan limit, so it is dropped whole.
fn window(cli: &str, w: &Value) -> Option<UsageWindow> {
    if w["kind"] == "credits" {
        return None;
    }
    let remaining = w["percentRemaining"].as_f64()?.round().clamp(0.0, 100.0) as u32;
    let name = w["label"].as_str().or(w["id"].as_str())?;
    // agy names each window "<model group> <period>".
    let group = (cli == "agy").then(|| {
        [" 5-hour", " weekly", " quota"]
            .iter()
            .find_map(|period| name.strip_suffix(period))
            .unwrap_or(name)
            .to_string()
    });
    let id = w["id"].as_str().unwrap_or(name);
    Some(UsageWindow {
        id: id.into(),
        name: name.into(),
        used_pct: 100 - remaining,
        remaining_pct: remaining,
        resets_at: w["resetsAt"].as_str().map(str::to_string),
        alert_only: w["kind"] == "model" || id.starts_with("code_review"),
        group,
    })
}

/// Reads with the quota-axi found on the daemon's PATH.
pub fn read_usage() -> Vec<UsageEntry> {
    read_usage_with(&std::env::var("PATH").unwrap_or_default(), READ_TIMEOUT)
}

/// Reads with the quota-axi found in `bin_path` (a PATH-style list).
pub fn read_usage_with(bin_path: &str, timeout: Duration) -> Vec<UsageEntry> {
    let now = unix_now();
    let Some(path) = locate(USAGE_READER, bin_path) else {
        return all_unavailable("quota-axi not installed", now);
    };
    match run(
        &path,
        &["--json", "--max-age", "5m"],
        Instant::now() + timeout,
    ) {
        None => all_failed("quota-axi timed out", now),
        Some(Out { ok: false, .. }) => all_failed("quota-axi failed", now),
        Some(o) => parse(&o.stdout, now),
    }
}

struct Last {
    usage: Vec<UsageEntry>,
    refreshed: Option<Instant>,
}

/// The last reading, in memory only.
static LAST: Mutex<Option<Last>> = Mutex::new(None);

pub fn last_usage() -> Vec<UsageEntry> {
    LAST.lock()
        .unwrap()
        .as_ref()
        .map_or_else(unread, |l| l.usage.clone())
}

/// True when two readings differ in anything but their read time.
fn changed(a: &[UsageEntry], b: &[UsageEntry]) -> bool {
    let strip = |v: &[UsageEntry]| -> Vec<UsageEntry> {
        v.iter()
            .cloned()
            .map(|mut e| {
                e.refreshed_at = None;
                e
            })
            .collect()
    };
    strip(a) != strip(b)
}

/// Reads off the async runtime, keeps the reading and publishes a change.
async fn read_and_store(events: &EventHub) -> Vec<UsageEntry> {
    let usage = tokio::task::spawn_blocking(read_usage)
        .await
        .unwrap_or_else(|_| all_failed("quota-axi failed", unix_now()));
    store(events, usage)
}

/// Reads again after a job changed quota-axi. It blocks until the read ends.
pub(super) fn read_again(events: &EventHub, bin_path: &str) {
    store(events, read_usage_with(bin_path, READ_TIMEOUT));
}

fn store(events: &EventHub, usage: Vec<UsageEntry>) -> Vec<UsageEntry> {
    let before = {
        let mut last = LAST.lock().unwrap();
        let refreshed = last.as_ref().and_then(|l| l.refreshed);
        let before = last.take().map_or_else(unread, |l| l.usage);
        *last = Some(Last {
            usage: usage.clone(),
            refreshed,
        });
        before
    };
    if changed(&before, &usage) {
        events.publish(json!({ "type": "usage_changed", "usage": usage }));
    }
    usage
}

/// Reads now and then every `interval`.
pub fn spawn_poller(events: Arc<EventHub>, interval: Duration) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            read_and_store(&events).await;
        }
    });
}

pub async fn get_usage() -> Json<Value> {
    Json(json!({ "usage": last_usage() }))
}

pub async fn refresh_usage(State(svc): State<AppState>) -> (StatusCode, Json<Value>) {
    {
        let mut last = LAST.lock().unwrap();
        let last = last.get_or_insert_with(|| Last {
            usage: unread(),
            refreshed: None,
        });
        if last.refreshed.is_some_and(|t| t.elapsed() < REFRESH_EVERY) {
            let error = "usage was refreshed less than 30 s ago";
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": error })),
            );
        }
        last.refreshed = Some(Instant::now());
    }
    let usage = read_and_store(&svc.events).await;
    (StatusCode::OK, Json(json!({ "usage": usage })))
}
