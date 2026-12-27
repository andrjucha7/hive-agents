//! The activity history: what happened, recorded by the inbox recorder from
//! the event hub (never deltas or queue churn), searchable over HTTP, kept
//! 90 days or 100 000 rows (M6-R36).

use super::recorder::{one_line, session_name, short_id};
use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Activity {
    pub id: i64,
    pub seq: i64,
    pub ts: i64,
    pub r#type: String,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub summary: String,
    pub data: Value,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Retention {
    pub max_age_secs: i64,
    pub max_rows: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            max_age_secs: 90 * 86_400,
            max_rows: 100_000,
        }
    }
}

const MAX_SUMMARY: usize = 120;
const PRUNE_EVERY: i64 = 3_600;

fn ensure(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS activity (
           id INTEGER PRIMARY KEY AUTOINCREMENT, seq INTEGER NOT NULL, ts INTEGER NOT NULL,
           type TEXT NOT NULL, session_id TEXT, project TEXT, summary TEXT NOT NULL,
           data_json TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS activity_ts ON activity(ts);
         CREATE TABLE IF NOT EXISTS activity_prune (id INTEGER PRIMARY KEY CHECK (id = 1),
           last INTEGER NOT NULL);",
    )
}

/// Records event `ev` (hub seq `seq`) when its type belongs in the history,
/// and prunes when an hour has passed since the last prune.
pub fn record(store: &Store, seq: u64, ev: &Value) {
    let now = unix_now();
    record_at(store, seq, ev, now);
    if let Err(e) = prune_due(store, now, &Retention::default()) {
        eprintln!("hived: activity prune failed: {e}");
    }
}

/// Records `ev` with timestamp `ts`.
pub fn record_at(store: &Store, seq: u64, ev: &Value, ts: i64) {
    let res = store.with_conn(|c| {
        ensure(c)?;
        let Some((sid, summary, data)) = describe(c, ev) else {
            return Ok(());
        };
        let project: Option<String> = match &sid {
            Some(s) => c
                .query_row("SELECT project FROM sessions WHERE id = ?1", [s], |r| {
                    r.get(0)
                })
                .optional()?,
            None => None,
        }
        .or_else(|| ev["project"].as_str().map(str::to_string));
        if project.as_deref() == Some(crate::director::runner::PROJECT) {
            return Ok(());
        }
        let summary: String = summary.chars().take(MAX_SUMMARY).collect();
        c.execute(
            "INSERT INTO activity (seq, ts, type, session_id, project, summary, data_json)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                seq as i64,
                ts,
                kind_of(ev),
                sid,
                project,
                summary,
                data.to_string()
            ],
        )?;
        Ok(())
    });
    if let Err(e) = res {
        eprintln!("hived: activity cannot record event {seq}: {e}");
    }
}

/// The history type of `ev`; a chat message, loop run or session status is renamed.
fn kind_of(ev: &Value) -> String {
    let t = ev["type"].as_str().unwrap_or_default();
    match t {
        "chat_message" if ev["message"]["kind"] == "error" => "turn_failed".into(),
        "chat_message" => "turn_finished".into(),
        "loop_run_finished" => "loop_run".into(),
        "session_status" => format!("session_{}", text(&ev["status"])),
        _ => t.into(),
    }
}

/// (session id, summary, data) of an event the history keeps; None for the rest.
fn describe(c: &rusqlite::Connection, ev: &Value) -> Option<(Option<String>, String, Value)> {
    let sid = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let label = |s: &str| session_name(c, s);
    // The name of a loop or snippet; a short id once it is deleted.
    let name_in = |table: &str, id: &Value| -> String {
        let id = text(id);
        let sql = format!("SELECT name FROM {table} WHERE id = ?1");
        let name = c.query_row(&sql, [&id], |r| r.get::<_, String>(0));
        let name = name.map(|n| one_line(&n)).unwrap_or_default();
        if name.is_empty() { short_id(&id) } else { name }
    };
    let t = ev["type"].as_str()?;
    Some(match t {
        "session_created" => {
            let s = sid(&ev["session_id"])?;
            (
                Some(s.clone()),
                format!("Session {} created", label(&s)),
                json!({}),
            )
        }
        "session_status" if matches!(ev["status"].as_str(), Some("archived" | "failed")) => {
            let s = sid(&ev["session_id"])?;
            let summary = format!("Session {} {}", label(&s), text(&ev["status"]));
            (Some(s), summary, json!({}))
        }
        "chat_message" => {
            let m = &ev["message"];
            let kind = m["kind"].as_str()?;
            if m["role"] != "assistant" || !matches!(kind, "assistant" | "error") {
                return None;
            }
            let s = sid(&m["session_id"])?;
            let prompt: String = c
                .query_row(
                    "SELECT content FROM chat_messages WHERE session_id = ?1 AND turn = ?2
                     AND role = 'user' AND kind = 'user' ORDER BY id LIMIT 1",
                    params![s, m["turn"].as_i64().unwrap_or(0)],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            let meta = &m["meta"];
            let data = json!({"message_id": m["id"], "turn": m["turn"], "exit_code": meta["exit_code"],
                              "cli": meta["cli"], "status": meta["status"]});
            (Some(s), prompt, data)
        }
        "approval_requested" | "approval_resolved" => {
            let a = &ev["approval"];
            let s = sid(&a["session_id"]);
            let mut summary = format!("{} in {}", text(&a["tool"]), label(&text(&a["session_id"])));
            if t == "approval_resolved" {
                summary = format!("{summary}: {}", text(&a["status"]));
            }
            let data = json!({"approval_id": a["id"], "tool": a["tool"], "status": a["status"]});
            (s, summary, data)
        }
        "loop_run_finished" => (
            None,
            format!(
                "Loop {}: {}",
                name_in("loops", &ev["loop_id"]),
                text(&ev["status"])
            ),
            json!({"loop_id": ev["loop_id"], "run_id": ev["run_id"], "status": ev["status"],
                   "exit_code": ev["exit_code"]}),
        ),
        "loop_paused" => (
            None,
            format!(
                "Loop {} paused: {}",
                name_in("loops", &ev["loop_id"]),
                text(&ev["reason"])
            ),
            json!({"loop_id": ev["loop_id"], "reason": ev["reason"]}),
        ),
        "snippet_run" => {
            let s = sid(&ev["session_id"]);
            let summary = format!(
                "Snippet {} ran in {}",
                name_in("snippets", &ev["snippet_id"]),
                label(&text(&ev["session_id"]))
            );
            (
                s,
                summary,
                json!({"snippet_id": ev["snippet_id"], "kind": ev["kind"]}),
            )
        }
        "permissions_changed" => (
            None,
            format!(
                "Permissions changed: {} {}",
                text(&ev["scope"]),
                text(&ev["scope_id"])
            ),
            json!({"scope": ev["scope"], "scope_id": ev["scope_id"]}),
        ),
        "provider_job_finished" => {
            let summary = first(ev, &["message", "title"]).unwrap_or_else(|| {
                format!(
                    "{} {}: {}",
                    text(&ev["cli"]),
                    text(&ev["action"]),
                    text(&ev["status"])
                )
            });
            (sid(&ev["session_id"]), summary, ev.clone())
        }
        "usage_alert" => {
            let summary = first(ev, &["message", "title"]).unwrap_or_else(|| "Usage alert".into());
            (None, summary, ev.clone())
        }
        "sync_token_created" | "sync_token_revoked" => {
            let done = t.trim_start_matches("sync_token_");
            let name = text(&ev["name"]);
            (None, format!("Sync key {name} {done}"), json!({ "name": name }))
        }
        "mcp_changed" => (None, "MCP servers changed".into(), json!({})),
        "director_action" => {
            let data = json!({"action": ev["action"]});
            (sid(&ev["session_id"]), text(&ev["detail"]), data)
        }
        _ => return None,
    })
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

fn first(ev: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().map(|k| text(&ev[*k])).find(|s| !s.is_empty())
}

/// Prunes rows older than the retention or beyond its cap, at most once an
/// hour; returns how many rows went.
pub fn prune_due(store: &Store, now: i64, keep: &Retention) -> StoreResult<usize> {
    store.with_conn(|c| {
        ensure(c)?;
        let last: Option<i64> = c
            .query_row("SELECT last FROM activity_prune WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        if last.is_some_and(|l| now - l < PRUNE_EVERY) {
            return Ok(0);
        }
        c.execute(
            "INSERT OR REPLACE INTO activity_prune (id, last) VALUES (1, ?1)",
            [now],
        )?;
        let old = c.execute(
            "DELETE FROM activity WHERE ts < ?1",
            [now - keep.max_age_secs],
        )?;
        let over = c.execute(
            "DELETE FROM activity WHERE id <= (SELECT id FROM activity ORDER BY id DESC
             LIMIT 1 OFFSET ?1)",
            [keep.max_rows],
        )?;
        Ok(old + over)
    })
}

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    pub q: Option<String>,
    pub r#type: Option<String>,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub before: Option<i64>,
    pub limit: Option<i64>,
}

/// Rows matching `f`, newest first; `q` matches summary, project and the
/// session's label (slice or id), case-insensitive.
pub fn list(store: &Store, f: &Filter) -> StoreResult<Vec<Activity>> {
    let some = |s: &Option<String>| s.clone().filter(|s| !s.is_empty());
    let limit = f.limit.unwrap_or(50).clamp(1, 500);
    store.with_conn(|c| {
        ensure(c)?;
        let mut stmt = c.prepare(
            "SELECT a.id, a.seq, a.ts, a.type, a.session_id, a.project, a.summary, a.data_json
             FROM activity a LEFT JOIN sessions s ON s.id = a.session_id
             WHERE (?1 IS NULL OR instr(lower(a.summary), lower(?1)) > 0
                    OR instr(lower(coalesce(a.project, '')), lower(?1)) > 0
                    OR instr(lower(coalesce(s.slice, '')), lower(?1)) > 0
                    OR instr(lower(coalesce(a.session_id, '')), lower(?1)) > 0)
               AND (?2 IS NULL OR a.type = ?2) AND (?3 IS NULL OR a.session_id = ?3)
               AND (?4 IS NULL OR a.project = ?4) AND (?5 IS NULL OR a.ts >= ?5)
               AND (?6 IS NULL OR a.ts <= ?6) AND (?7 IS NULL OR a.id < ?7)
             ORDER BY a.id DESC LIMIT ?8",
        )?;
        let args = params![
            some(&f.q),
            some(&f.r#type),
            some(&f.session_id),
            some(&f.project),
            f.since,
            f.until,
            f.before,
            limit
        ];
        stmt.query_map(args, |r| {
            let data: String = r.get(7)?;
            Ok(Activity {
                id: r.get(0)?,
                seq: r.get(1)?,
                ts: r.get(2)?,
                r#type: r.get(3)?,
                session_id: r.get(4)?,
                project: r.get(5)?,
                summary: r.get(6)?,
                data: serde_json::from_str(&data).unwrap_or(Value::Null),
            })
        })?
        .collect()
    })
}

/// `GET /api/activity?q=&type=&session_id=&project=&since=&until=&before=&limit=`:
/// newest first; `next_before` pages on when the page is full.
pub async fn list_activity(State(svc): State<AppState>, Query(f): Query<Filter>) -> Response {
    match list(&svc.store, &f) {
        Ok(items) => {
            let full = items.len() as i64 == f.limit.unwrap_or(50).clamp(1, 500);
            let next = items.last().filter(|_| full).map(|a| a.id);
            Json(json!({ "items": items, "next_before": next })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}
