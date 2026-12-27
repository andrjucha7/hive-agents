//! What hive does when a CLI's subscription usage runs low: notify, pause the
//! queue, or hand off to a fallback CLI and run the held prompt there.

use super::usage::{UsageEntry, UsageWindow, group_counts, last_usage};
use crate::chat::publish_queue;
use crate::context::{policy::gate_pending, settings};
use crate::handoff;
use crate::policy::ALLOWED_CLIS;
use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How often the watcher applies the last reading.
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// Reported reset times move a little within one window; a later one is a new window.
const RESET_JITTER_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Notify,
    Pause,
    Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsagePolicy {
    pub cli: String,
    pub action: Action,
    pub threshold_pct: u32,
    pub fallback_cli: Option<String>,
    /// Unix seconds; None for the default policy.
    pub updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyInput {
    action: Action,
    threshold_pct: u32,
    #[serde(default)]
    fallback_cli: Option<String>,
}

impl PolicyInput {
    fn check(&self, cli: &str) -> Result<(), String> {
        if !(1..=99).contains(&self.threshold_pct) {
            return Err("threshold_pct must be 1 to 99".into());
        }
        match self.fallback_cli.as_deref() {
            Some(f) if f == cli || !ALLOWED_CLIS.contains(&f) => Err(format!(
                "fallback_cli must be another CLI than {cli}, one of: {}",
                ALLOWED_CLIS.join(", ")
            )),
            None if self.action == Action::Fallback => Err("fallback needs a fallback_cli".into()),
            _ => Ok(()),
        }
    }
}

/// Why a turn may not start now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// The status of the held prompt and the reason of the pause.
    pub reason: &'static str,
    pub resets_at: Option<String>,
}

/// `usage_windows` holds the last reading of each window. `remaining_pct` is null
/// when it is not known, `model_group` when the window limits the whole CLI.
/// `alerted` is set once its alert was published.
fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_policies (
           cli TEXT PRIMARY KEY,
           action TEXT NOT NULL,
           threshold_pct INTEGER NOT NULL,
           fallback_cli TEXT,
           updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS usage_windows (
           cli TEXT NOT NULL,
           id TEXT NOT NULL,
           remaining_pct INTEGER,
           resets_at TEXT,
           alert_only INTEGER NOT NULL,
           model_group TEXT,
           alerted INTEGER NOT NULL,
           PRIMARY KEY (cli, id)
         );",
    )
}

fn policy(c: &Connection, cli: &str) -> StoreResult<UsagePolicy> {
    ensure(c)?;
    let saved = c
        .query_row(
            "SELECT action, threshold_pct, fallback_cli, updated_at FROM usage_policies WHERE cli = ?1",
            [cli],
            |r| {
                Ok(UsagePolicy {
                    cli: cli.into(),
                    action: match r.get::<_, String>(0)?.as_str() {
                        "pause" => Action::Pause,
                        "fallback" => Action::Fallback,
                        _ => Action::Notify,
                    },
                    threshold_pct: r.get(1)?,
                    fallback_cli: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(saved.unwrap_or_else(|| UsagePolicy {
        cli: cli.into(),
        action: Action::Notify,
        threshold_pct: 10,
        fallback_cli: None,
        updated_at: None,
    }))
}

fn save(c: &Connection, cli: &str, p: &PolicyInput) -> StoreResult<UsagePolicy> {
    ensure(c)?;
    c.execute(
        "INSERT OR REPLACE INTO usage_policies VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            cli,
            json!(p.action).as_str(),
            p.threshold_pct,
            p.fallback_cli,
            unix_now()
        ],
    )?;
    policy(c, cli)
}

fn unix(time: Option<&str>) -> Option<i64> {
    DateTime::parse_from_rfc3339(time?)
        .ok()
        .map(|t| t.timestamp())
}

/// Whether a turn of `cli` must wait: its policy is pause or fallback and a window
/// is below the threshold. An alert-only window never counts, nor does one of a model
/// group that is left out (M6-R59). Usage that is not known never blocks.
pub fn gate(store: &Store, cli: &str) -> Option<Block> {
    blocked(store, cli).unwrap_or_else(|e| {
        eprintln!("hived: usage policy of {cli} unreadable: {e}");
        None
    })
}

fn blocked(store: &Store, cli: &str) -> StoreResult<Option<Block>> {
    store.with_conn(|c| {
        let p = policy(c, cli)?;
        let reason = match p.action {
            Action::Notify => return Ok(None),
            Action::Pause => "usage",
            Action::Fallback => "usage_fallback",
        };
        let known: Vec<(u32, Option<String>, Option<String>)> = c
            .prepare(
                "SELECT remaining_pct, resets_at, model_group FROM usage_windows
                 WHERE cli = ?1 AND remaining_pct IS NOT NULL AND NOT alert_only",
            )?
            .query_map([cli], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<StoreResult<_>>()?;
        // The last reset of the low windows ends the pause.
        Ok(known
            .into_iter()
            // An older hive stored the windows of every group.
            .filter(|(_, _, group)| group_counts(group.as_deref()))
            .map(|(remaining, resets_at, _)| (remaining, unix(resets_at.as_deref()), resets_at))
            // A window past its reset time is full again.
            .filter(|(remaining, at, _)| {
                *remaining < p.threshold_pct && at.is_none_or(|at| at > unix_now())
            })
            .map(|(_, at, resets_at)| (at, resets_at))
            .max()
            .map(|(_, resets_at)| Block { reason, resets_at }))
    })
}

/// Holds prompt `id`, which was about to run; its queue pauses. A stop that came
/// first keeps its own reason. A steer does not end the prompt: it never ran.
/// Under a fallback policy the prompt goes on to the fallback CLI if it can.
pub fn hold(store: &Store, id: i64, block: &Block) -> StoreResult<()> {
    let sid: Option<String> = store.with_conn(|c| {
        c.query_row(
            "UPDATE prompt_queue SET resets_at = ?2,
               status = CASE status WHEN 'stopping' THEN 'stopped' ELSE ?3 END
             WHERE id = ?1 RETURNING session_id",
            params![id, block.resets_at, block.reason],
            |r| r.get(0),
        )
        .optional()
    })?;
    if let Some(sid) = sid {
        fall_back(store, &sid, block);
    }
    Ok(())
}

/// Moves the prompt that a fallback policy holds to the fallback CLI, after a handoff.
/// Returns whether it did; the pause stays otherwise, and the watcher tries again.
fn fall_back(store: &Store, sid: &str, block: &Block) -> bool {
    block.reason == "usage_fallback"
        && try_fall_back(store, sid).unwrap_or_else(|e| {
            eprintln!("hived: no usage fallback for {sid}: {e}");
            false
        })
}

fn try_fall_back(store: &Store, sid: &str) -> StoreResult<bool> {
    let (Some(p), Some(s)) = (store.paused_prompt(sid)?, store.get_session(sid)?) else {
        return Ok(false);
    };
    let from = p.cli.as_deref().or(s.cli.as_deref()).unwrap_or("claude");
    let pol = store.with_conn(|c| policy(c, from))?;
    let Some(to) = pol.fallback_cli.filter(|_| pol.action == Action::Fallback) else {
        return Ok(false);
    };
    // Two CLIs that are both low must not pass the prompt back and forth.
    if s.project == crate::director::runner::PROJECT
        || p.status != "usage_fallback"
        || !settings::load(store)?.on_usage_exhausted
        || gate(store, &to).is_some()
        || gate_pending(store, &s)?
    {
        return Ok(false);
    }
    if p.handoff.is_some() || s.cli.as_deref().unwrap_or("claude") != to {
        return Ok(handoff::resume(store, sid, None).is_ok());
    }
    // The session is on the fallback CLI already. A model fits only its own CLI (M6-R109).
    let n = store.with_conn(|c| {
        c.execute(
            "UPDATE prompt_queue SET status = 'queued', cli = ?2, model = NULL,
               position = (SELECT MIN(position) - 1 FROM prompt_queue WHERE session_id = ?3)
             WHERE id = ?1 AND status = 'usage_fallback'",
            params![p.id, to, sid],
        )
    })?;
    Ok(n > 0)
}

/// Takes in a reading: publishes the alerts it causes and lifts the usage pauses
/// it ends. A CLI that was not read yet keeps its last known state.
pub fn apply(sup: &Arc<Supervisor>, usage: &[UsageEntry]) {
    for e in usage.iter().filter(|e| e.refreshed_at.is_some()) {
        match sup.store.with_conn(|c| record(c, e)) {
            Ok(alerts) => alerts.into_iter().for_each(|a| {
                sup.events.publish(a);
            }),
            Err(err) => eprintln!("hived: usage of {} not recorded: {err}", e.cli),
        }
    }
    lift(sup);
}

/// Stores the reading of one CLI and returns its new alerts.
fn record(c: &Connection, e: &UsageEntry) -> StoreResult<Vec<Value>> {
    let p = policy(c, &e.cli)?;
    let tx = c.unchecked_transaction()?;
    // A window missing from this reading is not known any more; its alert mark stays.
    // A failed read keeps the windows that a reset time will end (M6-R51).
    tx.execute(
        "UPDATE usage_windows SET remaining_pct = NULL
         WHERE cli = ?1 AND (NOT ?2 OR resets_at IS NULL)",
        params![e.cli, e.failed],
    )?;
    let mut alerts = vec![];
    let counted = |w: &&UsageWindow| group_counts(w.group.as_deref());
    for w in e.windows.iter().filter(counted) {
        // A time that cannot be read is no reset time. A window past it is full again.
        let resets = unix(w.resets_at.as_deref());
        let resets_at = resets.and(w.resets_at.as_deref());
        let remaining = match resets {
            Some(at) if at <= unix_now() => 100,
            _ => w.remaining_pct,
        };
        let low = remaining < p.threshold_pct;
        let before: Option<(Option<String>, bool)> = tx
            .query_row(
                "SELECT resets_at, alerted FROM usage_windows WHERE cli = ?1 AND id = ?2",
                params![e.cli, w.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let alerted = before.is_some_and(|(old, alerted)| {
            let reset = match (unix(old.as_deref()), resets) {
                (Some(old), Some(new)) => new - old > RESET_JITTER_SECS,
                _ => !low,
            };
            alerted && !reset
        });
        if low && !alerted {
            alerts.push(alert(&p, w));
        }
        tx.execute(
            "INSERT OR REPLACE INTO usage_windows VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                e.cli,
                w.id,
                remaining,
                resets_at,
                w.alert_only,
                w.group,
                alerted || low
            ],
        )?;
    }
    tx.commit()?;
    Ok(alerts)
}

/// The inbox and the activity list show `message`. The inbox keeps one open item per
/// `id`, so each period of a window has its own.
fn alert(p: &UsagePolicy, w: &UsageWindow) -> Value {
    json!({
        "type": "usage_alert", "cli": p.cli, "window": w.name,
        "remaining_pct": w.remaining_pct, "resets_at": w.resets_at, "action": p.action,
        "id": format!("{}-{}-{}", p.cli, w.id, unix(w.resets_at.as_deref()).unwrap_or_else(unix_now)),
        "message": format!("{}: {}% of the {} limit left", p.cli, w.remaining_pct, w.name),
    })
}

/// Runs the prompts held by a usage pause whose CLI may run again, or that may now go
/// to their fallback CLI. A session the user
/// stopped or archived keeps its pause until the user resumes it.
fn lift(sup: &Arc<Supervisor>) {
    if let Err(e) = try_lift(sup) {
        eprintln!("hived: usage pauses not lifted: {e}");
    }
}

fn try_lift(sup: &Arc<Supervisor>) -> StoreResult<()> {
    let store = &sup.store;
    let held: Vec<(i64, String, String)> = store.with_conn(|c| {
        c.prepare(
            "SELECT q.id, q.session_id, COALESCE(q.cli, s.cli, 'claude')
             FROM prompt_queue q JOIN sessions s ON s.id = q.session_id
             WHERE q.status IN ('usage', 'usage_fallback')
               AND s.status NOT IN ('archived', 'stopped') AND s.project <> ?1",
        )?
        .query_map([crate::director::runner::PROJECT], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect()
    })?;
    for (id, sid, cli) in held {
        let lifted = match gate(store, &cli) {
            Some(block) => fall_back(store, &sid, &block),
            // The user may have ended the pause meanwhile.
            None => store.with_conn(|c| {
                c.execute(
                    "UPDATE prompt_queue SET status = 'queued', position = (SELECT MIN(position) - 1
                       FROM prompt_queue WHERE session_id = ?2)
                     WHERE id = ?1 AND status IN ('usage', 'usage_fallback')",
                    params![id, sid],
                )
                .map(|n| n > 0)
            })?,
        };
        if lifted {
            publish_queue(store, &sup.events, &sid);
            if let Err(e) = sup.wake_session(&sid) {
                eprintln!("hived: session {sid} not woken: {e}");
            }
            sup.kick_queue(&sid);
        }
    }
    Ok(())
}

/// Applies the last reading every few seconds, on its own thread.
pub fn spawn(sup: Arc<Supervisor>) {
    std::thread::spawn(move || {
        loop {
            apply(&sup, &last_usage());
            std::thread::sleep(WATCH_EVERY);
        }
    });
}

fn answer(res: StoreResult<UsagePolicy>) -> Response {
    match res {
        Ok(p) => Json(p).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn error(code: StatusCode, msg: String) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

fn unknown(cli: &str) -> Option<Response> {
    (!ALLOWED_CLIS.contains(&cli))
        .then(|| error(StatusCode::NOT_FOUND, format!("unknown cli: {cli}")))
}

pub async fn get_policy(State(svc): State<AppState>, Path(cli): Path<String>) -> Response {
    unknown(&cli).unwrap_or_else(|| answer(svc.store.with_conn(|c| policy(c, &cli))))
}

/// Sets the policy; one that no longer blocks lifts the usage pauses at once.
pub async fn put_policy(
    State(svc): State<AppState>,
    Path(cli): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Some(r) = unknown(&cli) {
        return r;
    }
    let input = serde_json::from_value::<PolicyInput>(body)
        .map_err(|e| e.to_string())
        .and_then(|p| p.check(&cli).map(|()| p));
    let input = match input {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let saved = svc.store.with_conn(|c| save(c, &cli, &input));
    if saved.is_ok() {
        lift(&svc);
    }
    answer(saved)
}
