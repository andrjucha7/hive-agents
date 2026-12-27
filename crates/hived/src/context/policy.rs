//! What hive does when a session's context fills up: an alert, then a compaction,
//! and after a context-limit error a handoff that runs the prompt again.

use super::settings::{self, ContextSettings, Mode};
use crate::chat::{QueuedPrompt, SendPromptRequest};
use crate::events::EventHub;
use crate::handoff::{self, Handoff};
use crate::providers::usage_policy;
use crate::store::{Session, SessionRole, Store, StoreResult};
use regex::Regex;
use rusqlite::{Connection, params};
use serde_json::json;
use std::sync::LazyLock;

/// Claude's own compaction; it runs as a turn of the resumed session (M6-R93).
const COMPACT: &str = "/compact";

/// Models with a 1M window compact near this count, so it is their 100% (M6-R124).
const LONG_WINDOW: i64 = 1_000_000;
const LONG_COMPACT_POINT: i64 = 400_000;

/// How the CLIs and their APIs say that a prompt does not fit the context.
static CONTEXT_LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    let shapes = [
        r"prompt (?:is )?too long",
        r"input is too long for requested model",
        r"exceeds? (?:the )?context (?:limit|window)",
        r"ran out of room in the model's context window",
        r"context window exceeded",
        r"context[_ ]length[_ ]exceeded",
        r"maximum context length",
        r"input token count.*exceeds the maximum",
    ];
    Regex::new(&format!("(?i){}", shapes.join("|"))).unwrap()
});

/// The error comes last; the lines before it may be the reply of the turn.
fn is_context_limit(error: &str) -> bool {
    let mut tail = error.lines().rev().filter(|l| !l.trim().is_empty()).take(5);
    tail.any(|l| CONTEXT_LIMIT.is_match(l))
}

/// `context_alerts` has a row while a session is above its notify threshold,
/// `context_retries` one per prompt that a context-limit error made run again.
fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS context_alerts (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE);
         CREATE TABLE IF NOT EXISTS context_retries (
           prompt_id INTEGER PRIMARY KEY REFERENCES prompt_queue(id) ON DELETE CASCADE);",
    )
}

/// Acts on the turn of `item` that ended by itself on `cli`. `read` says that the
/// turn reported its context, `error` is the text of a failed turn.
pub fn after_turn(
    store: &Store,
    events: &EventHub,
    item: &QueuedPrompt,
    cli: &str,
    read: bool,
    error: Option<&str>,
) {
    if let Err(e) = try_after_turn(store, events, item, cli, read, error) {
        eprintln!("hived: context policy of {}: {e}", item.session_id);
    }
}

fn try_after_turn(
    store: &Store,
    events: &EventHub,
    item: &QueuedPrompt,
    cli: &str,
    read: bool,
    error: Option<&str>,
) -> StoreResult<()> {
    let sid = &item.session_id;
    store.with_conn(ensure)?;
    // These turns make room, so they start no other one; the next alert is a new crossing.
    if item.handoff.is_some() || item.prompt == COMPACT {
        return match error {
            None => clear_alert(store, sid),
            Some(_) => Ok(()),
        };
    }
    let Some(session) = store.get_session(sid)? else {
        return Ok(());
    };
    if session.project == crate::director::runner::PROJECT || gate_pending(store, &session)? {
        return Ok(());
    }
    let s = settings::load(store)?;
    if let Some((tokens, limit)) = super::last(store, sid)?.filter(|_| read) {
        if !alerting(&s, tokens, limit) {
            clear_alert(store, sid)?;
        } else if store
            .with_conn(|c| c.execute("INSERT OR IGNORE INTO context_alerts VALUES (?1)", [sid]))?
            > 0
        {
            events.publish(json!({"type": "context_alert", "session_id": sid,
                "pct": full_at(limit).and_then(|f| super::pct(tokens, f)), "tokens": tokens}));
        }
        if error.is_none() && reached(&s, tokens, limit, s.compact_pct, s.compact_tokens) {
            compact(store, &session, cli, &s)?;
        }
    }
    if s.on_context_limit && error.is_some_and(is_context_limit) {
        retry_fresh(store, item)?;
    }
    Ok(())
}

/// The tokens that count as 100%.
fn full_at(limit: Option<i64>) -> Option<i64> {
    limit.filter(|&l| l > 0).map(|l| {
        if l >= LONG_WINDOW {
            LONG_COMPACT_POINT
        } else {
            l
        }
    })
}

fn reached(
    s: &ContextSettings,
    tokens: i64,
    limit: Option<i64>,
    pct: i64,
    count: Option<i64>,
) -> bool {
    match s.mode {
        Mode::Percent => full_at(limit)
            .is_some_and(|f| i128::from(tokens) * 100 >= i128::from(f) * i128::from(pct)),
        Mode::Tokens => count.is_some_and(|c| tokens >= c),
    }
}

/// Whether a reading is at or above the notify threshold.
pub(crate) fn alerting(s: &ContextSettings, tokens: i64, limit: Option<i64>) -> bool {
    reached(s, tokens, limit, s.notify_pct, s.notify_tokens)
}

fn clear_alert(store: &Store, sid: &str) -> StoreResult<()> {
    let sql = "DELETE FROM context_alerts WHERE session_id = ?1";
    store.with_conn(|c| c.execute(sql, [sid]).map(|_| ()))
}

/// Makes room before the next prompt: inside the CLI, or by a handoff to the same CLI.
fn compact(store: &Store, session: &Session, cli: &str, s: &ContextSettings) -> StoreResult<()> {
    // Codex reports turn totals, which read too high to act on (M6-R135). A CLI that
    // is low on usage gets no extra turn, nor does a session restarted onto another CLI.
    if cli == "codex"
        || session.cli.as_deref().unwrap_or("claude") != cli
        || usage_policy::gate(store, cli).is_some()
    {
        return Ok(());
    }
    let native = s.native_compaction.get(cli) == Some(&true);
    // Only claude has a session to compact.
    if native && cli == "claude" && session.native_session_id.is_some() {
        let req = SendPromptRequest {
            prompt: COMPACT.into(),
            cli: Some(cli.into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        return match store.enqueue_prompt(&session.id, &req) {
            Ok(q) => store.move_to_front(&session.id, q.id),
            Err(e) => {
                eprintln!("hived: compaction of {} not queued: {e}", session.id);
                Ok(())
            }
        };
    }
    let h = Handoff {
        to_cli: Some(cli.into()),
        model: None,
        effort: None,
        reason: "compact".into(),
    };
    store.with_conn(|c| handoff::insert_first(c, &session.id, &h))
}

/// Hands off and runs `item` again, once: a prompt that is too long by itself fails
/// in a fresh session too.
fn retry_fresh(store: &Store, item: &QueuedPrompt) -> StoreResult<()> {
    let sql = "INSERT OR IGNORE INTO context_retries VALUES (?1)";
    if store.with_conn(|c| c.execute(sql, [item.id]))? == 0 {
        return Ok(());
    }
    if let Err(e) = handoff::resume(store, &item.session_id, None) {
        eprintln!("hived: no handoff after a context limit: {e:?}");
        return Ok(());
    }
    // The full session cannot write the document: it comes from the transcript (M6-R127).
    let sql = "UPDATE sessions SET native_session_id = NULL, resume_cli = NULL, resume_id = NULL WHERE id = ?1";
    store.with_conn(|c| c.execute(sql, [&item.session_id]).map(|_| ()))
}

/// Whether a role session waits for a decision, so no trigger may move it (M6-R134):
/// an open question of its slice or a pending approval. For a Queen, those of any
/// slice or session of her project count.
pub fn gate_pending(store: &Store, s: &Session) -> StoreResult<bool> {
    if s.role == SessionRole::Chat {
        return Ok(false);
    }
    let queen = s.role == SessionRole::Queen;
    let slices = hive_core::hive_home()
        .join("state")
        .join(hive_core::slug(&s.project))
        .join("slices");
    let asked = |dir: std::path::PathBuf| dir.join("question.md").exists();
    let question = if queen {
        let dirs = std::fs::read_dir(&slices).into_iter().flatten().flatten();
        dirs.into_iter().any(|d| asked(d.path()))
    } else {
        let slice = s.slice.as_deref().map(hive_core::slug);
        slice.is_some_and(|name| asked(slices.join(name)))
    };
    if question {
        return Ok(true);
    }
    store.with_conn(|c| {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM approvals a JOIN sessions s ON s.id = a.session_id
               WHERE a.status = 'pending' AND (s.id = ?1 OR (?2 AND s.project = ?3)))",
            params![s.id, queen, s.project],
            |r| r.get(0),
        )
    })
}
