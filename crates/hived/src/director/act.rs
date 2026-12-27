//! The Director's interventions, in Autonomous mode only: it continues a queue
//! that a failed turn paused, or nudges a worker or guard idle with
//! no progress. After `MAX_CONTINUES` failed continues in a row it leaves the
//! session to the user and says so in the Inbox. It never targets a Queen, never
//! answers an approval or a question of hive and never touches permissions, merges,
//! sign-off or Hive gates (H-1). Routine questions in a chat are for `answers`.

use super::config::{self, Mode};
use crate::chat::{ChatMessage, QueuedPrompt, publish_queue};
use crate::inbox::{Inbox, NewItem};
use crate::store::{Session, SessionRole, SessionStatus, Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// At most one action per session in this time.
pub const RATE_LIMIT_SECS: i64 = 30 * 60;
/// A worker or guard idle this long without progress counts as stalled.
pub const STALL_SECS: i64 = 20 * 60;
/// After this many continues in a row that each ended in a failure, the user decides.
pub const MAX_CONTINUES: i64 = 3;
/// How much of the last error the Inbox item shows.
const ERROR_CHARS: usize = 300;

const NUDGE: &str = "Hive Director: this session has been idle for a while with no progress. \
Continue with your task, or say what blocks you.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Action {
    pub session_id: String,
    /// continue | nudge
    pub action: String,
    pub detail: String,
}

fn autonomous(store: &Store) -> bool {
    match config::load(store) {
        Ok(s) => s.config.mode == Mode::Autonomous,
        Err(e) => {
            eprintln!("hived: director settings unreadable: {e}");
            false
        }
    }
}

/// Acts on every stalled session; returns what it did.
pub fn tick(sup: &Arc<Supervisor>, now: i64) -> Vec<Action> {
    if !autonomous(&sup.store) {
        return Vec::new();
    }
    let Ok(sessions) = sup.list_sessions() else {
        return Vec::new();
    };
    sessions
        .iter()
        .filter_map(|s| {
            if !autonomous(&sup.store) {
                return None;
            }
            let fresh = sup.store.get_session(&s.id).ok()??;
            let step = stalled(sup, &fresh, now)?;
            act(sup, &fresh, step, now)
                .map_err(|e| eprintln!("hived: director action on {}: {e}", fresh.id))
                .ok()
        })
        .collect()
}

enum Step {
    /// Continue after this failed prompt, which holds the queue.
    Continue(Box<QueuedPrompt>),
    Nudge,
}

/// What a stalled session gets, or None when the Director leaves it alone.
fn stalled(sup: &Supervisor, s: &Session, now: i64) -> Option<Step> {
    if s.role == SessionRole::Queen || s.project == super::runner::PROJECT {
        return None;
    }
    if !matches!(
        s.status,
        SessionStatus::Running | SessionStatus::Idle | SessionStatus::Sleeping
    ) {
        return None;
    }
    if sup.turn_active(&s.id) || super::answers::typing(&s.id, now) || crate::context::policy::gate_pending(&sup.store, s).ok()? {
        return None;
    }
    let facts = facts(sup, &s.id).ok()?;
    if facts.waits_on_user {
        return None;
    }
    let paused = sup.store.paused_prompt(&s.id).ok()?;
    // A user-stopped turn, usage pause or handoff is the user's call.
    let failed = paused
        .as_ref()
        .filter(|p| p.status == "failed" && p.handoff.is_none());
    if let Some(p) = failed {
        match give_up(sup, s, p) {
            Ok(false) => {}
            Ok(true) => return None,
            Err(e) => {
                eprintln!("hived: director limit of {}: {e}", s.id);
                return None;
            }
        }
    }
    if facts.last_action.is_some_and(|t| now - t < RATE_LIMIT_SECS) {
        return None;
    }
    if paused.is_some() {
        return failed.cloned().map(Box::new).map(Step::Continue);
    }
    let idle = matches!(s.role, SessionRole::Worker | SessionRole::Guard)
        && sup.store.with_conn(|c| can_nudge(c, &s.id, now)).ok()?;
    idle.then_some(Step::Nudge)
}

struct Facts {
    /// An approval or question is pending.
    waits_on_user: bool,
    /// When the Director last wrote in the session.
    last_action: Option<i64>,
}

fn facts(sup: &Supervisor, sid: &str) -> rusqlite::Result<Facts> {
    sup.store.with_conn(|c| {
        let waits_on_user = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM approvals WHERE session_id = ?1 AND status = 'pending')",
            [sid],
            |r| r.get(0),
        )?;
        let last_action = c.query_row(
            "SELECT MAX(ts) FROM chat_messages WHERE session_id = ?1 AND role = 'director'",
            [sid],
            |r| r.get(0),
        )?;
        Ok(Facts {
            waits_on_user,
            last_action,
        })
    })
}

/// The Director's continues in a row that did not help, and the message id of the last
/// one. A turn that ends well or a prompt of the user, also one that still waits, starts
/// the count again; so does a "continue" of the Director that the user edited.
fn continues(c: &Connection, sid: &str) -> StoreResult<(i64, i64)> {
    c.query_row(
        "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM chat_messages
         WHERE session_id = ?1 AND role = 'director' AND kind = 'director_continue'
           AND json_extract(meta_json, '$.forked_from') IS NULL
           AND id > (SELECT COALESCE(MAX(id), 0) FROM chat_messages
             WHERE session_id = ?1 AND role = 'assistant' AND kind = 'assistant'
               AND json_extract(meta_json, '$.exit_code') = 0
               AND json_extract(meta_json, '$.status') IS NOT 'stopped')
           AND json_extract(meta_json, '$.prompt_id') > (
             SELECT COALESCE(MAX(q.id), 0) FROM prompt_queue q
             WHERE q.session_id = ?1 AND (q.handoff IS NULL OR q.handoff = 'skip')
               AND (q.id NOT IN (SELECT prompt_id FROM director_loop_prompts)
                 OR (q.prompt <> 'continue' AND q.id IN (
                   SELECT json_extract(meta_json, '$.prompt_id') FROM chat_messages
                   WHERE session_id = ?1 AND kind = 'director_continue'
                     AND json_extract(meta_json, '$.forked_from') IS NULL))))",
        [sid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// Whether `p` still holds the queue: another trigger may have continued it meanwhile.
fn still_failed(c: &Connection, p: &QueuedPrompt) -> StoreResult<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM prompt_queue WHERE id = ?1 AND status = 'failed')";
    c.query_row(sql, [p.id], |r| r.get(0))
}

/// At the limit the user decides: posts that once to the Inbox and returns true.
fn give_up(sup: &Supervisor, s: &Session, p: &QueuedPrompt) -> StoreResult<bool> {
    let found = sup.store.with_conn(|c| {
        let (count, last) = continues(c, &s.id)?;
        if count < MAX_CONTINUES || !still_failed(c, p)? {
            return Ok(None);
        }
        let error: Option<String> = c
            .query_row(
                "SELECT content FROM chat_messages WHERE session_id = ?1 AND id > ?2
                   AND role = 'assistant' AND kind = 'error' ORDER BY id DESC LIMIT 1",
                params![s.id, last],
                |r| r.get(0),
            )
            .optional()?;
        Ok(Some((count, last, error)))
    })?;
    let Some((count, last, error)) = found else {
        return Ok(false);
    };
    let error = error.unwrap_or_else(|| "the turn was interrupted".into());
    let label = s.slice.as_deref().filter(|l| !l.is_empty());
    Inbox::new(sup.store.clone(), sup.events.clone()).record(NewItem {
        kind: "failure".into(),
        source: "director".into(),
        source_id: last.to_string(),
        session_id: Some(s.id.clone()),
        project: Some(s.project.clone()),
        title: format!("Director stopped continuing {}", label.unwrap_or(&s.id)),
        body: format!(
            "The Director continued this session {count} times in a row and each turn failed. \
             You decide what happens now. Last error: {}",
            short(error.trim())
        ),
        once: true,
    })?;
    Ok(true)
}

/// The end of an error names its cause (M6-R84).
fn short(error: &str) -> String {
    match error.char_indices().rev().nth(ERROR_CHARS - 1) {
        Some((at, _)) if at > 0 => format!("…{}", &error[at..]),
        _ => error.into(),
    }
}

/// Mode, live session state, approvals, typing and rate limit allow an action.
fn may_act(tx: &Connection, sid: &str, now: i64) -> StoreResult<bool> {
    if super::answers::typing(sid, now) {
        return Ok(false);
    }
    let cfg: String = tx.query_row(
        "SELECT config_json FROM director_state WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    if !serde_json::from_str::<config::DirectorConfig>(&cfg)
        .is_ok_and(|c| c.mode == Mode::Autonomous)
    {
        return Ok(false);
    }
    let live: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1
           AND status IN ('running', 'idle', 'sleeping'))
         AND NOT EXISTS (SELECT 1 FROM approvals WHERE session_id = ?1 AND status = 'pending')",
        [sid],
        |r| r.get(0),
    )?;
    if !live {
        return Ok(false);
    }
    let last_action: Option<i64> = tx.query_row(
        "SELECT MAX(ts) FROM chat_messages WHERE session_id = ?1 AND role = 'director'",
        [sid],
        |r| r.get(0),
    )?;
    Ok(last_action.is_none_or(|t| now - t >= RATE_LIMIT_SECS))
}

fn can_continue(tx: &Connection, sid: &str, p: &QueuedPrompt, now: i64) -> StoreResult<bool> {
    Ok(may_act(tx, sid, now)? && still_failed(tx, p)? && continues(tx, sid)?.0 < MAX_CONTINUES)
}

/// Idle without progress, with no prompt that waits, runs or holds the queue, and someone
/// wrote since the Director's last nudge.
fn can_nudge(tx: &Connection, sid: &str, now: i64) -> StoreResult<bool> {
    let idle: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1
           AND status IN ('running', 'idle') AND ?2 - last_activity_at >= ?3)
         AND NOT EXISTS (SELECT 1 FROM prompt_queue WHERE session_id = ?1 AND status IN
           ('queued', 'running', 'stopping', 'steering',
            'failed', 'stopped', 'usage', 'usage_fallback'))",
        params![sid, now, STALL_SECS],
        |r| r.get(0),
    )?;
    if !idle || !may_act(tx, sid, now)? {
        return Ok(false);
    }
    let last: Option<(String, String)> = tx
        .query_row(
            "SELECT kind, content FROM chat_messages WHERE session_id = ?1
               AND role IN ('user', 'director') ORDER BY id DESC LIMIT 1",
            [sid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(!last.is_some_and(|(kind, text)| kind == "director_nudge" || text == NUDGE))
}

/// Checks the session again, then records the step and queues its prompt, all in one
/// transaction: triggers or a user at the same time cannot make it act twice or pass the
/// limit. None when the session is no longer eligible.
fn queue_step(
    store: &Store,
    s: &Session,
    step: &Step,
    action: &str,
    detail: &str,
    now: i64,
) -> StoreResult<Option<(ChatMessage, i64)>> {
    store.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        let eligible = match step {
            Step::Continue(p) => can_continue(&tx, &s.id, p, now)?,
            Step::Nudge => can_nudge(&tx, &s.id, now)?,
        };
        if !eligible {
            return Ok(None);
        }
        let ts = unix_now();
        match step {
            Step::Continue(p) => {
                tx.execute(
                    "UPDATE prompt_queue SET status = 'done' WHERE id = ?1",
                    [p.id],
                )?;
                // It runs with the options of the failed prompt, before every queued one.
                tx.execute(
                    "INSERT INTO prompt_queue (session_id, prompt, cli, model, effort,
                       permission_mode, status, created_at, position)
                     SELECT session_id, 'continue', cli, model, effort, permission_mode, 'queued',
                       ?2, (SELECT MIN(position) - 1 FROM prompt_queue WHERE session_id = ?3)
                     FROM prompt_queue WHERE id = ?1",
                    params![p.id, ts, s.id],
                )?;
            }
            Step::Nudge => queue_last(&tx, &s.id, NUDGE, ts)?,
        }
        let prompt_id = tx.last_insert_rowid();
        // `continues` counts by the prompt.
        let meta = json!({ "action": action, "prompt_id": prompt_id });
        let msg = record(&tx, &s.id, detail, meta, ts)?;
        tx.commit()?;
        Ok(Some((msg, prompt_id)))
    })
}

/// Queues `text` as the session's last prompt, with the session's own options.
pub(super) fn queue_last(tx: &Connection, sid: &str, text: &str, ts: i64) -> StoreResult<()> {
    tx.execute(
        "INSERT INTO prompt_queue (session_id, prompt, cli, model, effort,
           permission_mode, status, created_at, position)
         SELECT id, ?2, cli, model, effort, permission_mode, 'queued', ?3,
           (SELECT COALESCE(MAX(position), 0) + 1 FROM prompt_queue WHERE session_id = ?1)
         FROM sessions WHERE id = ?1",
        params![sid, text, ts],
    )
    .map(|_| ())
}

/// Marks the prompt `meta.prompt_id` as the Director's, so no scan learns from it, and
/// stores the chat line that says what the Director did (`meta.action`).
pub(super) fn record(
    tx: &Connection,
    sid: &str,
    detail: &str,
    meta: Value,
    ts: i64,
) -> StoreResult<ChatMessage> {
    tx.execute(
        "INSERT OR IGNORE INTO director_loop_prompts (prompt_id) VALUES (?1)",
        [meta["prompt_id"].as_i64()],
    )?;
    let kind = format!("director_{}", meta["action"].as_str().unwrap_or_default());
    let (id, turn) = tx.query_row(
        "INSERT INTO chat_messages (session_id, turn, role, kind, content, meta_json, ts)
         VALUES (?1, (SELECT COALESCE(MAX(turn), 0) FROM chat_messages WHERE session_id = ?1),
           'director', ?5, ?2, ?3, ?4) RETURNING id, turn",
        params![sid, detail, meta.to_string(), ts, kind],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(ChatMessage {
        id,
        session_id: sid.into(),
        turn,
        role: "director".into(),
        kind,
        content: detail.into(),
        meta: Some(meta),
        ts,
    })
}

/// Runs `step` and attributes it: a director chat message, a
/// `director_action` event (the activity history records it).
fn act(sup: &Arc<Supervisor>, s: &Session, step: Step, now: i64) -> Result<Action, String> {
    let text = |e: rusqlite::Error| e.to_string();
    let (action, detail) = match step {
        Step::Continue(_) => ("continue", "Director: continued after the failed turn."),
        Step::Nudge => (
            "nudge",
            "Director: sent a nudge after a stretch without progress.",
        ),
    };
    let publish = |msg: ChatMessage| {
        sup.events
            .publish(json!({ "type": "chat_message", "message": msg }));
    };
    let queued = queue_step(&sup.store, s, &step, action, detail, now).map_err(text)?;
    let Some((msg, prompt_id)) = queued else {
        return Err("the session went on meanwhile".into());
    };
    publish(msg);
    if let Err(e) = sup.wake_session(&s.id) {
        let err = format!("Could not wake session: {e}");
        let _ = sup.store.finish_queued_prompt(prompt_id, "failed");
        if let Ok(turn) = sup.store.next_turn_number(&s.id)
            && let Ok(m) =
                sup.store
                    .append_chat_message(&s.id, turn, "assistant", "error", &err, None)
        {
            publish(m);
        }
        publish_queue(&sup.store, &sup.events, &s.id);
        return Err(e.to_string());
    }
    publish_queue(&sup.store, &sup.events, &s.id);
    sup.kick_queue(&s.id);
    announce(sup, s, action, detail);
    Ok(Action {
        session_id: s.id.clone(),
        action: action.into(),
        detail: detail.into(),
    })
}

/// The event that the activity history records.
pub(super) fn announce(sup: &Supervisor, s: &Session, action: &str, detail: &str) {
    sup.events.publish(json!({
        "type": "director_action", "session_id": s.id, "project": s.project,
        "action": action, "detail": detail, "ts": unix_now(),
    }));
}
