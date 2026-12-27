//! Forks: a new host chat starts from a message of another one, with the messages up
//! to it copied. Its first turn resumes the parent's claude session as a new one when
//! the fork point is the parent's last message; otherwise it gets the copied
//! conversation as a transcript in front of the prompt.

use crate::chat::ChatMessage;
use crate::handoff::redact;
use crate::role_box::HostGit;
use crate::server::AppState;
use crate::store::{SessionRole, Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

const GIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForkRequest {
    message_id: i64,
    mode: Mode,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Shared,
    Worktree,
}

fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_forks (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           parent_id TEXT NOT NULL,
           message_id INTEGER NOT NULL,
           first_turn TEXT,
           resume_id TEXT);",
    )
}

/// What the first turn of a fork needs: `(prompt_to_send, parent_native_id_to_fork)`.
/// Non-fork sessions and subsequent turns return `(prompt, None)`.
pub fn turn_prompt(
    store: &Store,
    sid: &str,
    cli: &str,
    prompt: &str,
) -> StoreResult<(String, Option<String>)> {
    turn_prompt_guarded(store, sid, cli, prompt, |_| false)
}

/// Like `turn_prompt`, falling back to a transcript preamble when `parent_busy` reports
/// that the parent session currently has an active driver (headless turn or TUI).
pub fn turn_prompt_guarded(
    store: &Store,
    sid: &str,
    cli: &str,
    prompt: &str,
    parent_busy: impl Fn(&str) -> bool,
) -> StoreResult<(String, Option<String>)> {
    let pending: Option<(String, Option<String>, Option<String>, bool)> = store.with_conn(|c| {
        ensure(c)?;
        // claude keeps the id when the parent goes on: its session then knows more than the fork.
        let sql = "SELECT parent_id, first_turn, resume_id, EXISTS (SELECT 1 FROM chat_messages m
                     WHERE m.session_id = parent_id AND m.id > message_id)
                   FROM session_forks WHERE session_id = ?1";
        c.query_row(sql, [sid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()
    })?;
    match pending {
        Some((parent_id, Some(kind), resume, went_on)) if kind == "fork_session" => {
            match resume.filter(|r| !r.is_empty()) {
                Some(id) if cli == "claude" && !went_on && !parent_busy(&parent_id) => {
                    Ok((prompt.to_string(), Some(id)))
                }
                _ => with_preamble(store, sid, prompt).map(|p| (p, None)),
            }
        }
        Some((_, Some(kind), ..)) if kind == "preamble" => {
            with_preamble(store, sid, prompt).map(|p| (p, None))
        }
        _ => Ok((prompt.to_string(), None)),
    }
}

/// The first turn reached a CLI session (or handed off): later turns are normal ones.
pub fn used(store: &Store, sid: &str) -> StoreResult<()> {
    store.with_conn(|c| used_on(c, sid))
}

pub(crate) fn used_on(c: &Connection, sid: &str) -> StoreResult<()> {
    ensure(c)?;
    let sql = "UPDATE session_forks SET first_turn = NULL, resume_id = NULL WHERE session_id = ?1";
    c.execute(sql, [sid]).map(|_| ())
}

/// The most bytes of conversation the preamble carries; codex, pi and agy take the
/// prompt as one argument, which Linux limits to 128 KiB.
const TRANSCRIPT_BYTES: usize = 60_000;

static CLOSE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</\s*transcript\b[^>]*>").unwrap());

/// `prompt` with the session's copied conversation in front, as a handoff does it.
fn with_preamble(store: &Store, sid: &str, prompt: &str) -> StoreResult<String> {
    let all = store.list_chat_messages(sid)?;
    let said = all
        .iter()
        .filter(|m| matches!(m.kind.as_str(), "user" | "assistant"));
    let lines: Vec<_> = said.map(|m| format!("{}: {}", m.role, m.content)).collect();
    let redacted = redact(&lines.join("\n\n"));
    let text = CLOSE_TAG.replace_all(&redacted, "&lt;/transcript&gt;");
    let mut cut = text.len().saturating_sub(TRANSCRIPT_BYTES);
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    Ok(format!(
        "This chat was forked from another one. This is the conversation so far:\n\n\
         <transcript>\n{}\n</transcript>\n\n{prompt}",
        &text[cut..]
    ))
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

fn bad(msg: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg.into())
}

struct CreatedWorktree {
    git: HostGit,
    path: String,
    branch: String,
}

/// Adds a worktree on a new branch `fork/<short>` from the workspace's HEAD, next to
/// the workspace (M6-R5), and returns its details for rollback on failure.
fn add_worktree(store: &Store, workspace: &str, short: &str) -> Result<CreatedWorktree, String> {
    let expanded = hive_core::expand_user(workspace);
    if !expanded.is_absolute() {
        return Err("the workspace must be an absolute path".into());
    }
    let host = HostGit::at(store, &expanded)?;
    let ws = expanded
        .canonicalize()
        .map_err(|e| format!("workspace not found: {e}"))?;
    let git = |args: &[&str]| {
        let mut cmd = host.without_index();
        cmd.args(args);
        let out = hive_core::run_command_with_timeout(cmd, Some(GIT_TIMEOUT))
            .map_err(|e| e.to_string())?;
        if out.timed_out {
            return Err("git command timed out".to_string());
        }
        Ok(out)
    };
    let inside = git(&["rev-parse", "--is-inside-work-tree"])?;
    if inside.status_code != 0 || inside.stdout.trim() != "true" {
        return Err("the workspace is not a git repository".into());
    }
    let top_out = git(&["rev-parse", "--show-toplevel"])?;
    let top = (top_out.status_code == 0)
        .then(|| PathBuf::from(top_out.stdout.trim()).canonicalize().ok())
        .flatten();
    if top.as_deref() != Some(ws.as_path()) {
        return Err("the workspace must be the root of a git repository".into());
    }
    let (Some(parent), Some(name)) = (ws.parent(), ws.file_name()) else {
        return Err("the workspace has no parent directory".into());
    };
    let path = parent.join(format!("{}-fork-{short}", name.to_string_lossy()));
    if path.parent() != Some(parent) {
        return Err("invalid workspace name".into());
    }
    let (branch, p) = (format!("fork/{short}"), path.to_string_lossy().to_string());
    let out = git(&["worktree", "add", "-q", "-b", &branch, "--", &p, "HEAD"])?;
    if out.status_code != 0 {
        return Err(format!("git worktree add failed: {}", out.stderr.trim()));
    }
    Ok(CreatedWorktree {
        git: host,
        path: p,
        branch,
    })
}

fn cleanup_worktree(wt: &CreatedWorktree) {
    for args in [
        &["worktree", "remove", "--force", "--", &wt.path][..],
        &["branch", "-D", "--", &wt.branch][..],
    ] {
        let mut cmd = wt.git.without_index();
        cmd.args(args);
        let _ = hive_core::run_command_with_timeout(cmd, Some(GIT_TIMEOUT));
    }
}

fn load_msgs(c: &Connection, sid: &str) -> StoreResult<Vec<ChatMessage>> {
    let sql = "SELECT id, session_id, turn, role, kind, content, meta_json, ts \
               FROM chat_messages WHERE session_id = ?1 ORDER BY id ASC";
    c.prepare(sql)?
        .query_map([sid], |r| {
            let meta_s: Option<String> = r.get(6)?;
            Ok(ChatMessage {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn: r.get(2)?,
                role: r.get(3)?,
                kind: r.get(4)?,
                content: r.get(5)?,
                meta: meta_s.and_then(|s| serde_json::from_str(&s).ok()),
                ts: r.get(7)?,
            })
        })?
        .collect()
}

fn is_forkable(role: Option<SessionRole>, project: &str) -> bool {
    role == Some(SessionRole::Chat)
        && project != crate::director::runner::PROJECT
        && !project.trim().is_empty()
}

/// Validates parent + message before creating a worktree, returning the workspace path.
fn precheck_worktree(store: &Store, sid: &str, upto: i64) -> Result<String, (StatusCode, String)> {
    let internal = |e: rusqlite::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let parent = store
        .get_session(sid)
        .map_err(internal)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("session not found: {sid}")))?;
    if !is_forkable(Some(parent.role), &parent.project) {
        return Err(bad("only a chat session can be forked"));
    }
    let msgs = store.list_chat_messages(sid).map_err(internal)?;
    if !msgs.iter().any(|m| m.id == upto) {
        return Err(bad("the message is not in this session"));
    }
    Ok(parent.worktree)
}

/// Creates the forked host chat session, copies messages up to `upto`, records
/// `session_forks`, and logs the `created` event in a single SQLite transaction.
fn create_fork_tx(
    store: &Store,
    parent_id: &str,
    upto: i64,
    worktree_override: Option<&str>,
    parent_active: bool,
) -> Result<(String, String), (StatusCode, String)> {
    let internal = |e: rusqlite::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    store
        .with_conn(|c| {
            ensure(c)?;
            let tx = c.unchecked_transaction()?;
            let sql = "SELECT project, role, cli, native_session_id FROM sessions WHERE id = ?1";
            let row = tx
                .query_row(sql, [parent_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                })
                .optional()?;
            let Some((project, role_s, cli, native)) = row else {
                let msg = format!("session not found: {parent_id}");
                return Ok(Err((StatusCode::NOT_FOUND, msg)));
            };
            if !is_forkable(SessionRole::parse(&role_s), &project) {
                return Ok(Err(bad("only a chat session can be forked")));
            }
            let msgs = load_msgs(&tx, parent_id)?;
            if !msgs.iter().any(|m| m.id == upto) {
                return Ok(Err(bad("the message is not in this session")));
            }
            let is_last = msgs
                .last()
                .is_some_and(|m| m.id == upto && m.kind == "assistant");
            let claude = cli.as_deref().unwrap_or("claude") == "claude";
            let resume = (is_last && claude && !parent_active)
                .then(|| native.filter(|n| !n.is_empty()))
                .flatten();
            let first_kind = if resume.is_some() {
                "fork_session"
            } else {
                "preamble"
            };
            let (new_id, now) = (Uuid::new_v4().to_string(), unix_now());
            tx.execute(
                "INSERT INTO sessions (id, project, slice, role, container, worktree, command_json,
                   status, stop_reason, restart_count, created_at, updated_at, cli, model, effort,
                   native_session_id, last_activity_at, permission_mode)
                 SELECT ?1, project, slice, 'chat', '', COALESCE(?2, worktree), '[]', 'idle', NULL,
                   0, ?3, ?3, cli, model, effort, NULL, ?3, permission_mode
                 FROM sessions WHERE id = ?4",
                params![new_id, worktree_override, now, parent_id],
            )?;
            tx.execute(
                "INSERT INTO session_events (session_id, kind, message, ts)
                 VALUES (?1, 'created', 'host chat ready', ?2)",
                params![new_id, now],
            )?;
            for m in msgs.iter().filter(|m| m.id <= upto) {
                let mut meta = m
                    .meta
                    .clone()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                meta["forked_from"] = json!({"session_id": parent_id, "message_id": m.id});
                tx.execute(
                    "INSERT INTO chat_messages (session_id, turn, role, kind, content, meta_json, ts)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![new_id, m.turn, m.role, m.kind, m.content, meta.to_string(), m.ts],
                )?;
            }
            tx.execute(
                "INSERT INTO session_forks (session_id, parent_id, message_id, first_turn, resume_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![new_id, parent_id, upto, first_kind, resume],
            )?;
            tx.commit()?;
            Ok(Ok((new_id, project)))
        })
        .map_err(internal)?
}

/// `POST /api/sessions/{id}/fork {message_id, mode: shared|worktree}`.
pub async fn post_fork(
    State(svc): State<AppState>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let req = match serde_json::from_value::<ForkRequest>(body) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let created_wt = match req.mode {
        Mode::Shared => None,
        Mode::Worktree => {
            let ws = match precheck_worktree(&svc.store, &sid, req.message_id) {
                Ok(w) => w,
                Err((c, m)) => return error(c, m),
            };
            let short = Uuid::new_v4().simple().to_string()[..8].to_string();
            let store = svc.store.clone();
            match tokio::task::spawn_blocking(move || add_worktree(&store, &ws, &short)).await {
                Ok(Ok(wt)) => Some(wt),
                Ok(Err(e)) => return error(StatusCode::BAD_REQUEST, e),
                Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
    };
    let wt_override = created_wt.as_ref().map(|w| w.path.as_str());
    let active = svc.turn_active(&sid);
    let (new_id, project) =
        match create_fork_tx(&svc.store, &sid, req.message_id, wt_override, active) {
            Ok(v) => v,
            Err((code, msg)) => {
                if let Some(wt) = created_wt {
                    let _ = tokio::task::spawn_blocking(move || cleanup_worktree(&wt)).await;
                }
                return error(code, msg);
            }
        };
    let Some(session) = svc.store.get_session(&new_id).ok().flatten() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "forked session missing");
    };
    // M6-R42: announce the session only after its messages and fork row are committed.
    let ev = json!({"type": "session_created", "session_id": new_id, "project": project});
    svc.events.publish(ev);
    let forked_from = json!({"session_id": sid, "message_id": req.message_id});
    let resp = json!({"session": session, "forked_from": forked_from});
    (StatusCode::CREATED, Json(resp)).into_response()
}
