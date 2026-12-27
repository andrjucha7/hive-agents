//! Handoffs: a turn in the current CLI session writes a handoff document, and the
//! next turn starts a fresh CLI session from it (M6-R92). A handoff is an item of the
//! prompt queue, so it runs in turn, can be stopped and pauses the queue on failure.

use crate::chat::{QueueEditError, QueuedPrompt, publish_queue};
use crate::context::settings;
use crate::policy::ALLOWED_CLIS;
use crate::server::AppState;
use crate::store::{Session, SessionStatus, Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path as FsPath;
use std::sync::LazyLock;

/// Where a handoff goes and why; stored with its queue item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    /// None keeps the session's CLI.
    pub to_cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub reason: String,
}

impl Handoff {
    fn checked(self) -> Result<Self, String> {
        let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let to_cli = clean(self.to_cli);
        let model = clean(self.model);
        let effort = clean(self.effort);
        check_cli(to_cli.as_deref())?;
        if self.reason.len() > 256 || self.reason.chars().any(char::is_control) {
            return Err("reason must be at most 256 printable characters".into());
        }
        if let Some(ref m) = model
            && (m.len() > 128
                || m.chars()
                    .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'')))
        {
            return Err("invalid model".into());
        }
        if let Some(ref e) = effort
            && (e.len() > 32
                || !e
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
        {
            return Err("invalid effort".into());
        }
        Ok(Self {
            to_cli,
            model,
            effort,
            reason: self.reason,
        })
    }
}

fn check_cli(cli: Option<&str>) -> Result<(), String> {
    match cli {
        Some(c) if !ALLOWED_CLIS.contains(&c) => Err(format!(
            "invalid cli {c:?}; expected one of: {}",
            ALLOWED_CLIS.join(", ")
        )),
        _ => Ok(()),
    }
}

/// Queues `h` ahead of every other prompt of the session.
pub fn insert_first(c: &Connection, sid: &str, h: &Handoff) -> StoreResult<()> {
    let label = match &h.to_cli {
        Some(cli) => format!("Hand off to {cli}"),
        None => "Hand off to a fresh session".into(),
    };
    c.execute(
        "INSERT INTO prompt_queue (session_id, prompt, status, created_at, position, handoff)
         VALUES (?1, ?2, 'queued', ?3,
           (SELECT COALESCE(MIN(position), 1) - 1 FROM prompt_queue WHERE session_id = ?1), ?4)",
        params![sid, label, unix_now(), json!(h).to_string()],
    )?;
    Ok(())
}

/// Ends the pause: a handoff to `cli` runs first, then the held prompt on that CLI.
/// Without `cli`, a usage pause goes to the fallback CLI of its policy and any other
/// to the prompt's own CLI.
pub fn resume(store: &Store, sid: &str, cli: Option<&str>) -> Result<(), QueueEditError> {
    check_cli(cli).map_err(QueueEditError::BadRequest)?;
    let (Some(p), Some(s)) = (store.paused_prompt(sid)?, store.get_session(sid)?) else {
        return Err(QueueEditError::NotQueued);
    };
    // A handoff that failed keeps its own target.
    let (own_cli, own_model, effort) = match p.handoff.clone() {
        Some(h) => (h.to_cli, h.model, h.effort),
        None => (p.cli.clone(), p.model.clone(), p.effort.clone()),
    };
    let old = own_cli.or(s.cli).unwrap_or_else(|| "claude".into());
    let cli = match cli {
        Some(c) => c.to_string(),
        None if p.status.starts_with("usage") => {
            fallback_cli(store, &old)?.unwrap_or_else(|| old.clone())
        }
        None => old.clone(),
    };
    if p.status.starts_with("usage") && cli == old {
        return Err(QueueEditError::BadRequest(
            "choose another CLI to hand off to".into(),
        ));
    }
    // A model fits only its own CLI (M6-R109).
    let model = own_model.filter(|_| cli == old);
    let n = store.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        // A held handoff is replaced: its target changes, and it runs once.
        let status = if p.handoff.is_some() {
            "cancelled"
        } else {
            "queued"
        };
        let n = tx.execute(
            "UPDATE prompt_queue SET status = ?3, cli = ?4, model = ?5,
               position = (SELECT MIN(position) - 1 FROM prompt_queue WHERE session_id = ?6)
             WHERE id = ?1 AND status = ?2",
            params![p.id, p.status, status, cli, model, sid],
        )?;
        if n > 0 {
            let h = Handoff {
                to_cli: Some(cli),
                model,
                effort,
                reason: p.status.clone(),
            };
            insert_first(&tx, sid, &h)?;
        }
        tx.commit()?;
        Ok(n)
    })?;
    // The pause may have ended by itself meanwhile.
    (n > 0).then_some(()).ok_or(QueueEditError::NotQueued)
}

fn fallback_cli(store: &Store, cli: &str) -> StoreResult<Option<String>> {
    let sql = "SELECT fallback_cli FROM usage_policies WHERE cli = ?1";
    let found: Option<Option<String>> =
        store.with_conn(|c| c.query_row(sql, [cli], |r| r.get(0)).optional())?;
    Ok(found.flatten())
}

/// Puts a handoff before `item`, which was about to run on `cli`, if that leaves a
/// CLI session behind. Only claude sessions are resumed, so only those have one.
/// Returns whether it did: `item` is then queued again.
pub fn before_switch(
    store: &Store,
    item: &QueuedPrompt,
    session: &Session,
    cli: &str,
) -> StoreResult<bool> {
    let leaves = session.cli.as_deref().unwrap_or("claude") == "claude"
        && session.native_session_id.is_some()
        && cli != "claude"
        && ALLOWED_CLIS.contains(&cli);
    if !leaves
        || item.handoff.is_some()
        || item.skip_handoff
        || !settings::load(store)?.on_cli_switch
    {
        return Ok(false);
    }
    let h = Handoff {
        to_cli: Some(cli.into()),
        model: item.model.clone(),
        effort: item.effort.clone(),
        reason: "cli_switch".into(),
    };
    store.with_conn(|c| {
        let tx = c.unchecked_transaction()?;
        // A stop or steer that came first ends the prompt instead. Mark `skip` so
        // cancelling a failed switch handoff lets this prompt run without looping.
        let n = tx.execute(
            "UPDATE prompt_queue SET status = 'queued', handoff = 'skip',
               position = (SELECT MIN(position) - 1 FROM prompt_queue WHERE session_id = ?2)
             WHERE id = ?1 AND status = 'running'",
            params![item.id, item.session_id],
        )?;
        if n > 0 {
            insert_first(&tx, &item.session_id, &h)?;
        }
        tx.commit()?;
        Ok(n > 0)
    })
}

fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS pending_handoffs (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           doc TEXT NOT NULL);",
    )
}

/// What the CLI gets for `item`: its prompt, or the handoff request. The first turn
/// after a handoff has the document in front.
pub fn turn_prompt(
    store: &Store,
    item: &QueuedPrompt,
    session: &Session,
    cli: &str,
) -> StoreResult<String> {
    let resumes = cli == "claude" && session.native_session_id.is_some();
    let prompt = match item.handoff {
        Some(_) if resumes => request(store)?,
        // The CLI does not know the conversation (M6-R127).
        Some(_) => format!(
            "This is the conversation to hand off:\n\n<transcript>\n{}\n</transcript>\n\n{}",
            escape_tags(&transcript(store, &session.id)?),
            request(store)?
        ),
        None => item.prompt.clone(),
    };
    with_doc(store, &item.session_id, prompt)
}

/// The last line of a terminal view's first prompt.
const TUI_READY: &str = "The user opened the terminal view and writes next. Do not start yet and do \
     not change anything: only answer that you are ready, then wait.";

/// The first prompt of a terminal view (M6-R173): what the chat's first turn would have in
/// front after a handoff or a fork. None when the CLI session has the conversation already.
pub fn tui_prompt(store: &Store, sid: &str, cli: &str) -> StoreResult<Option<String>> {
    let text = with_doc(store, sid, TUI_READY.into())?;
    // Always the transcript: a copy of the parent's claude session would show its turns twice.
    let (text, _) = crate::fork::turn_prompt_guarded(store, sid, cli, &text, |_| true)?;
    Ok((text != TUI_READY).then_some(text))
}

/// `prompt` with the pending handoff document in front, if there is one.
fn with_doc(store: &Store, sid: &str, prompt: String) -> StoreResult<String> {
    let doc: Option<String> = store.with_conn(|c| {
        ensure(c)?;
        let sql = "SELECT doc FROM pending_handoffs WHERE session_id = ?1";
        c.query_row(sql, [sid], |r| r.get(0))
            .optional()
    })?;
    Ok(match doc {
        Some(doc) => format!(
            "Continue the work described in this handoff document from the previous session.\n\n\
             <handoff>\n{}\n</handoff>\n\n{prompt}",
            escape_tags(&doc)
        ),
        None => prompt,
    })
}

static CLOSE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</(transcript|handoff)>").unwrap());

fn escape_tags(s: &str) -> std::borrow::Cow<'_, str> {
    CLOSE_TAG.replace_all(s, "&lt;/$1&gt;")
}

/// The most bytes of conversation a handoff turn gets. codex, pi and agy take the
/// prompt as one argument, which Linux limits to 128 KiB.
const TRANSCRIPT_BYTES: usize = 60_000;

/// The end of the session's conversation, without its tool calls.
fn transcript(store: &Store, sid: &str) -> StoreResult<String> {
    let all = store.list_chat_messages(sid)?;
    let said = all
        .iter()
        .filter(|m| matches!(m.kind.as_str(), "user" | "assistant"));
    let lines: Vec<_> = said.map(|m| format!("{}: {}", m.role, m.content)).collect();
    let text = redact(&lines.join("\n\n"));
    let mut cut = text.len().saturating_sub(TRANSCRIPT_BYTES);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    Ok(text[cut..].to_string())
}

fn request(store: &Store) -> StoreResult<String> {
    let s = settings::load(store)?;
    Ok(format!(
        "{}\n\n{}\n\nReply with the document only. Do not write it to a file and do not change \
         anything. Write commit hashes in their short form.",
        s.template.trim(),
        s.instructions.trim()
    ))
}

/// The document reached a CLI session: later turns go without it.
pub fn used(store: &Store, sid: &str) -> StoreResult<()> {
    store.with_conn(|c| used_on(c, sid))
}

pub(crate) fn used_on(c: &Connection, sid: &str) -> StoreResult<()> {
    ensure(c)?;
    let sql = "DELETE FROM pending_handoffs WHERE session_id = ?1";
    c.execute(sql, [sid]).map(|_| ())
}

/// Most bytes kept for a stored handoff doc so `doc + transcript + request` fits
/// under Linux's 128 KiB single-argv limit for codex, pi and agy.
const DOC_BYTES: usize = 48_000;

/// Validates, redacts and bounds the reply of a handoff turn before writing it to disk.
pub fn prepare(cli: &str, reply: &str) -> Result<String, String> {
    // The driver answers with the exit status when the CLI printed nothing.
    if reply.trim().is_empty() || reply.starts_with(&format!("({cli} exited with status ")) {
        return Err(format!("The handoff failed. {cli} returned no document."));
    }
    let mut doc = redact(reply);
    if doc.len() > DOC_BYTES {
        let mut cut = DOC_BYTES;
        while !doc.is_char_boundary(cut) {
            cut -= 1;
        }
        doc.truncate(cut);
        doc.push_str("\n\n[handoff truncated]");
    }
    Ok(doc)
}

fn ensure_private_dir(dir: &FsPath) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true).mode(0o700).create(dir)?;
    if !std::fs::symlink_metadata(dir)?.file_type().is_dir() {
        return Err(std::io::Error::other(
            "handoff directory is not a directory",
        ));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Saves the redacted handoff document for `item` outside the workspace and returns its path.
pub fn write_doc(item: &QueuedPrompt, doc: &str) -> Result<String, String> {
    let safe_sid = !item.session_id.is_empty()
        && item
            .session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !safe_sid {
        return Err("The handoff failed. Invalid session id.".into());
    }
    let root = hive_core::hive_home().join("handoffs");
    let dir = root.join(&item.session_id);
    let path = dir.join(format!("{}.md", item.id));
    let write = || {
        ensure_private_dir(&root)?;
        ensure_private_dir(&dir)?;
        // Never follow a pre-existing symlink or reuse a file with looser permissions.
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true).mode(0o600);
        o.open(&path)?.write_all(doc.as_bytes())
    };
    write().map_err(|e| format!("The handoff failed. Cannot save {}: {e}", path.display()))?;
    Ok(path.display().to_string())
}

/// Moves the session to the target of `h`: the next turn starts a fresh CLI session
/// with `doc`. Returns the meta of the `handoff` chat message.
pub fn finish(
    store: &Store,
    session: &Session,
    h: &Handoff,
    doc: &str,
    path: &str,
) -> StoreResult<Value> {
    let from = session.cli.as_deref().unwrap_or("claude");
    let to = h.to_cli.as_deref().unwrap_or(from);
    // A model fits only its own CLI (M6-R109).
    let model = (h.model.as_ref()).or(session.model.as_ref().filter(|_| to == from));
    store.with_conn(|c| {
        ensure(c)?;
        let tx = c.unchecked_transaction()?;
        tx.execute(
            "UPDATE sessions SET cli = ?2, model = ?3, effort = COALESCE(?4, effort),
               native_session_id = NULL, resume_cli = NULL, resume_id = NULL,
               updated_at = ?5 WHERE id = ?1",
            params![session.id, to, model, h.effort, unix_now()],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO pending_handoffs (session_id, doc) VALUES (?1, ?2)",
            params![session.id, doc],
        )?;
        tx.commit()
    })?;
    Ok(json!({"from_cli": from, "to_cli": to, "reason": h.reason, "path": path}))
}

/// Tokens with a known shape.
static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    let shapes = [
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        r"\b(?:sk-[A-Za-z0-9_-]{16,}|(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}|whsec_[A-Za-z0-9]{16,})",
        r"\b(?:gh[pousr]|github_pat)_[A-Za-z0-9_]{16,}",
        r"\b(?:xox[baprs]|xapp)-[A-Za-z0-9-]{16,}",
        r"\bglpat-[A-Za-z0-9_-]{16,}",
        r"\bAIza[0-9A-Za-z_-]{35}\b",
        r"\bAKIA[0-9A-Z]{16}\b",
        r"(?i:\bbearer)\s+[A-Za-z0-9._~+/=-]{8,}",
        r"(?i:\bauthorization:\s*basic)\s+[A-Za-z0-9+/=]{8,}",
        r"://[^/\s:@]+:[^/\s@]+@",
        // A JWT.
        r"\beyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_-]+)*",
        r"\b(?:0[xX])?[0-9a-fA-F]{32,}\b",
    ];
    Regex::new(&shapes.join("|")).unwrap()
});
/// What may be standard or URL-safe base64; `is_random` and `is_uuid` leave out
/// paths, UUIDs and long names.
static BASE64: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_-]{32,}={0,2}").unwrap());

/// Removes token-like strings, whatever the CLI left in.
pub fn redact(doc: &str) -> String {
    let doc = TOKENS.replace_all(doc, "[redacted]");
    let random = |m: &regex::Captures| match !is_uuid(&m[0]) && is_random(&m[0]) {
        true => "[redacted]".to_string(),
        false => m[0].to_string(),
    };
    BASE64.replace_all(&doc, random).into_owned()
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && [8, 13, 18, 23].into_iter().all(|i| b[i] == b'-')
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

/// Random text changes between lower case, upper case and digits at about 60% of its
/// characters; a path or a name in words at far fewer.
fn is_random(s: &str) -> bool {
    let class = |c: char| (c.is_ascii_digit(), c.is_ascii_uppercase());
    let classes: Vec<_> = (s.chars().filter(char::is_ascii_alphanumeric))
        .map(class)
        .collect();
    let changes = classes.windows(2).filter(|w| w[0] != w[1]).count();
    changes.saturating_mul(100) > classes.len().saturating_mul(35)
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// `POST /api/sessions/{id}/handoff`: runs a handoff as the session's next turn.
pub async fn post_handoff(
    State(svc): State<AppState>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let h = match serde_json::from_value::<Handoff>(body)
        .map_err(|e| e.to_string())
        .and_then(Handoff::checked)
    {
        Ok(h) => h,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let internal = |e: String| error(StatusCode::INTERNAL_SERVER_ERROR, e);
    match svc.store.get_session(&sid) {
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("session not found: {sid}")),
        Ok(Some(s)) if s.status == SessionStatus::Archived => {
            return error(StatusCode::CONFLICT, "the session is archived");
        }
        Ok(Some(s)) => {
            if let Err(e) = crate::supervisor::refuse_ended(&s) {
                return error(StatusCode::CONFLICT, e.to_string());
            }
        }
        Err(e) => return internal(e.to_string()),
    }
    match svc.store.paused_prompt(&sid) {
        Ok(None) => {}
        Ok(Some(_)) => return error(StatusCode::CONFLICT, "the queue is paused: resume it first"),
        Err(e) => return internal(e.to_string()),
    }
    if let Err(e) = svc.blocking({ let sid = sid.clone(); move |s| s.wake_without_drain(&sid) }).await {
        return match e {
            crate::supervisor::SupervisorError::BadRequest(m) => error(StatusCode::BAD_REQUEST, m),
            crate::supervisor::SupervisorError::Conflict(m) => error(StatusCode::CONFLICT, m),
            crate::supervisor::SupervisorError::NotFound(m) => error(StatusCode::NOT_FOUND, m),
            other => internal(other.to_string()),
        };
    }
    if let Err(e) = svc.store.with_conn(|c| insert_first(c, &sid, &h)) {
        return internal(e.to_string());
    }
    let items = publish_queue(&svc.store, &svc.events, &sid);
    svc.kick_queue(&sid);
    (StatusCode::ACCEPTED, Json(json!({ "items": items }))).into_response()
}
