//! What the founder writes to a worker or guard in Hive, for the Queen's report.
//!
//! A row marks a queued prompt that came from a signed-in client. The text stays in the chat,
//! which has a message only for a prompt that ran, as it ran.

use crate::server::{ApiError, AppState};
use crate::store::{SessionRole, Store, StoreResult};
use crate::supervisor::{Supervisor, SupervisorError};
use axum::Json;
use axum::extract::{Path, State};
use chrono::DateTime;
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::io::Read;

/// Limits of the section in a report.
const MAX_NOTES: usize = 20;
const MAX_CHARS: usize = 2000;
const MAX_STATE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Serialize)]
pub struct Note {
    /// Of the chat message.
    id: i64,
    session_id: String,
    role: SessionRole,
    text: String,
    ts: i64,
    /// The Queen has had it.
    reported: bool,
}

/// `after`: only later chat messages of the prompt are the founder's words.
fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS founder_prompts (
           prompt_id INTEGER PRIMARY KEY,
           session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
           after INTEGER NOT NULL, reported INTEGER NOT NULL DEFAULT 0,
           created_at INTEGER NOT NULL DEFAULT (unixepoch()));
         CREATE INDEX IF NOT EXISTS founder_prompts_session ON founder_prompts(session_id);",
    )
}

/// Marks a prompt that a signed-in client sent: for the Director's scan, and as a note
/// unless it went to a chat or a Queen.
pub(crate) fn record(store: &Store, session: &str, prompt: i64) {
    record_after(store, session, prompt, 0);
}

/// Marks a prompt that a client edited. What the agent got of it up to the chat message
/// `after` had the old text, which can be of hive.
pub(crate) fn record_after(store: &Store, session: &str, prompt: i64, after: i64) {
    let sql = "INSERT OR IGNORE INTO founder_prompts (prompt_id, session_id, after)
               SELECT ?1, id, ?3 FROM sessions
               WHERE id = ?2 AND role IN ('worker', 'guard') AND slice IS NOT NULL";
    let done = store.with_conn(|c| {
        crate::director::scan::mark_client_prompt(c, session, prompt, after)?;
        ensure(c)?;
        c.execute(sql, params![prompt, session, after])
    });
    // The prompt is queued already: the agent still gets it.
    if let Err(e) = done {
        eprintln!("hived: cannot note a message of the founder to {session}: {e}");
    }
}

/// The last chat message of the session, for `record_after`.
pub(crate) fn last_message(store: &Store, session: &str) -> StoreResult<i64> {
    let sql = "SELECT COALESCE(MAX(id), 0) FROM chat_messages WHERE session_id = ?1";
    store.with_conn(|c| c.query_row(sql, [session], |r| r.get(0)))
}

/// The worker and guard sessions of the slice, inside an existing DB lock.
fn slice_sessions(c: &Connection, project: &str, slice: &str) -> StoreResult<Vec<(String, SessionRole)>> {
    let (project, slice) = (hive_core::slug(project), hive_core::slug(slice));
    if project.is_empty() || slice.is_empty() {
        return Ok(Vec::new());
    }
    let sql = "SELECT id, project, role, slice FROM sessions
               WHERE role IN ('worker', 'guard') AND slice IS NOT NULL";
    let mut q = c.prepare(sql)?;
    let rows = q.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, p, role, sl) = row?;
        if hive_core::slug(&p) == project
            && hive_core::slug(&sl) == slice
            && let Some(role) = SessionRole::parse(&role)
        {
            out.push((id, role));
        }
    }
    Ok(out)
}

/// The notes of the slice, oldest first. A prompt that ran again with the same text counts once.
pub fn notes(svc: &Supervisor, project: &str, slice: &str) -> Result<Vec<Note>, SupervisorError> {
    let cleaned = cleaned_at(project, slice);
    let sql = "SELECT MIN(m.id), m.content, m.ts, MIN(m.id) <= f.reported
               FROM founder_prompts f JOIN chat_messages m ON m.session_id = f.session_id
                 AND m.role = 'user' AND m.kind = 'user' AND m.id > f.after
                 AND json_extract(m.meta_json, '$.prompt_id') = f.prompt_id
               WHERE f.session_id = ?1 GROUP BY f.prompt_id, m.content";
    let mut out = svc.store.with_conn(|c| {
        ensure(c)?;
        let sessions = slice_sessions(c, project, slice)?;
        if let Some(at) = cleaned {
            let mut del = c.prepare("DELETE FROM founder_prompts WHERE session_id = ?1 AND created_at <= ?2")?;
            for (sid, _) in &sessions {
                del.execute(params![sid, at])?;
            }
        }
        let mut q = c.prepare(sql)?;
        let mut out = Vec::new();
        for (sid, role) in sessions {
            let rows = q.query_map([&sid], |r| {
                let (id, text, ts, reported) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                Ok(Note { id, session_id: sid.clone(), role, text, ts, reported })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    })?;
    out.sort_by_key(|n| n.id);
    Ok(out)
}

/// `GET /api/hive/{project}/slices/{slice}/founder-notes`
pub(crate) async fn list(
    State(svc): State<AppState>,
    Path((project, slice)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let notes = notes(&svc, &project, &slice)?;
    Ok(Json(json!({ "project": project, "slice": slice, "notes": notes })))
}

/// The section "Founder messages" with what the Queen has not had yet, the id for
/// `mark_reported`, and the total number of unreported messages. None: there is nothing new.
pub fn section(svc: &Supervisor, project: &str, slice: &str) -> Result<Option<(String, i64)>, SupervisorError> {
    Ok(section_with_count(svc, project, slice)?.map(|(text, upto, _)| (text, upto)))
}

fn section_with_count(
    svc: &Supervisor,
    project: &str,
    slice: &str,
) -> Result<Option<(String, i64, usize)>, SupervisorError> {
    let mut new = notes(svc, project, slice)?;
    new.retain(|n| !n.reported);
    let Some(upto) = new.last().map(|n| n.id) else {
        return Ok(None);
    };
    let count = new.len();
    let mut out = String::from("## Founder messages\n\nThe founder wrote this to the agents of the slice. \
                                Private: never copy it into a PR.\n");
    let older = count.saturating_sub(MAX_NOTES);
    if older > 0 {
        out += &format!("\n({older} older messages are not shown.)\n");
    }
    for n in &new[older..] {
        let at = DateTime::from_timestamp(n.ts, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ");
        out += &format!("\n{}, {at}:\n\n{}", n.role.as_str(), quote(&n.text));
        let chars = n.text.chars().count();
        if chars > MAX_CHARS {
            out += &format!("\n(cut: the message has {chars} characters)\n");
        }
    }
    Ok(Some((out, upto, count)))
}

/// The start of `text` with "> " before every line, so that no line can pass as one of hive.
fn quote(text: &str) -> String {
    let text: String = text.chars().take(MAX_CHARS).collect();
    let breaks = ['\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'];
    let lines = text.split(breaks);
    lines.map(|l| format!("> {}\n", l.replace(|c: char| c.is_control() && c != '\t', ""))).collect()
}

/// The Queen has the section that ended at chat message `upto`.
pub fn mark_reported(svc: &Supervisor, project: &str, slice: &str, upto: i64) -> Result<(), SupervisorError> {
    let sql = "UPDATE founder_prompts SET reported = ?2 WHERE session_id = ?1 AND reported < ?2";
    svc.store.with_conn(|c| {
        ensure(c)?;
        let sessions = slice_sessions(c, project, slice)?;
        let mut q = c.prepare(sql)?;
        for (sid, _) in sessions {
            q.execute(params![sid, upto])?;
        }
        Ok(())
    })?;
    Ok(())
}

/// The answer to a line of `hive rpc` about founder notes, else None.
/// Worker/guard: own slice only (`founder_notes: true`). Queen: any slice of her project (`founder_notes: "<slice>"`).
pub(crate) fn reply(
    svc: &Supervisor,
    project: &str,
    role: SessionRole,
    slice: Option<&str>,
    msg: &Value,
) -> Option<Value> {
    if !msg["founder_notes"].is_null() {
        let target = match (role, &msg["founder_notes"]) {
            (SessionRole::Queen, Value::String(s)) => Some(s.as_str()),
            (SessionRole::Worker | SessionRole::Guard, Value::Bool(true)) => slice,
            _ => None,
        };
        let Some(target) = target else {
            return Some(json!({ "error": "not allowed to read founder notes for that slice" }));
        };
        let done = section_with_count(svc, project, target).map(|s| match s {
            Some((section, upto, count)) => json!({ "section": section, "upto": upto, "count": count }),
            None => json!({ "section": null, "count": 0 }),
        });
        return Some(done.unwrap_or_else(|e| json!({ "error": e.to_string() })));
    }
    if !msg["founder_notes_reported"].is_null() {
        let Some(upto) = msg["founder_notes_reported"].as_i64() else {
            return Some(json!({ "error": "invalid founder_notes_reported" }));
        };
        let target = match role {
            SessionRole::Queen => msg["slice"].as_str(),
            SessionRole::Worker | SessionRole::Guard => slice,
            _ => None,
        };
        let Some(target) = target else {
            return Some(json!({ "error": "not allowed to mark founder notes for that slice" }));
        };
        let done = mark_reported(svc, project, target, upto).map(|()| json!({ "ok": true }));
        return Some(done.unwrap_or_else(|e| json!({ "error": e.to_string() })));
    }
    None
}

/// Reads `<HIVE_HOME>/state/<project>/slices/<slice>/state.json` without following links,
/// blocking on a pipe, or reading past `MAX_STATE_BYTES`.
fn cleaned_at(project: &str, slice: &str) -> Option<i64> {
    let (project, slice) = (hive_core::slug(project), hive_core::slug(slice));
    if project.is_empty() || slice.is_empty() {
        return None;
    }
    let state_root = hive_core::hive_home().join("state");
    let root = cap_std::fs::Dir::open_ambient_dir(&state_root, cap_std::ambient_authority()).ok()?;
    let dir = root.open_dir(&project).ok()?.open_dir("slices").ok()?.open_dir(&slice).ok()?;
    let meta = dir.symlink_metadata("state.json").ok()?;
    if !meta.is_file() || meta.len() >= MAX_STATE_BYTES {
        return None;
    }
    let mut opts = cap_std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, 0x800);
    let file = dir.open_with("state.json", &opts).ok()?.into_std();
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() || fmeta.len() >= MAX_STATE_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_STATE_BYTES).read_to_string(&mut text).ok()?;
    let state: Value = serde_json::from_str(&text).ok()?;
    let ts = state["cleaned_at"].as_str()?;
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.timestamp())
}

/// Drops the notes of a slice when hive cleans it up from a container.
pub(crate) fn drop_slice(store: &Store, project: &str, slice: &str) -> StoreResult<()> {
    store.with_conn(|c| {
        ensure(c)?;
        for (session, _) in slice_sessions(c, project, slice)? {
            c.execute("DELETE FROM founder_prompts WHERE session_id = ?1", [session])?;
        }
        Ok(())
    })
}

/// Drops the notes of slices that hive has cleaned up. The state file stays after a cleanup,
/// and a slice can start again: its later notes stay.
pub(crate) fn drop_cleaned(store: &Store) -> StoreResult<()> {
    let noted: Vec<(String, String, String)> = store.with_conn(|c| {
        ensure(c)?;
        let sql = "SELECT id, project, slice FROM sessions
                   WHERE slice IS NOT NULL AND id IN (SELECT session_id FROM founder_prompts)";
        let mut q = c.prepare(sql)?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    })?;
    for (session, project, slice) in noted {
        if let Some(at) = cleaned_at(&project, &slice) {
            let sql = "DELETE FROM founder_prompts WHERE session_id = ?1 AND created_at <= ?2";
            store.with_conn(|c| c.execute(sql, params![session, at]))?;
        }
    }
    Ok(())
}
