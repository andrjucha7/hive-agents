//! The Director's own task: it wakes every `interval_min` and, when the user wrote
//! enough new messages, runs one scan turn in a hidden chat session (M6-R95). A scan
//! never sends a prompt to another session; `answers`, on the same thread, does.

use super::config::{self, DirectorConfig, Mode};
use super::{learnings, proposals, scan};
use crate::chat::{ResumeAction, SendPromptRequest};
use crate::inbox::{Inbox, NewItem};
use crate::loops::schedule::local_day_start;
use crate::providers::usage_policy;
use crate::server::AppState;
use crate::store::{Store, unix_now};
use crate::supervisor::Supervisor;
use axum::{Json, extract::{Request, State}, http::StatusCode, middleware::Next, response::{IntoResponse, Response}};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// The project name of the hidden Director session.
pub const PROJECT: &str = "__director";

/// How often the task checks whether it is time to wake.
const CHECK_EVERY: Duration = Duration::from_secs(15);

/// What one wake did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Not enough new messages.
    Waiting,
    /// The usage limit pauses the CLI, and the fallback if there is one.
    UsagePaused,
    BudgetSpent,
    /// The CLI to use is one that never scans (M6-R131).
    NoCli,
    /// The turn failed; the next wake reads the same messages again.
    Failed,
    /// A scan ran and made this many proposals.
    Scanned(usize),
}

pub struct Runner {
    sup: Arc<Supervisor>,
    last_wake: Option<i64>,
}

/// Runs the task on its own thread, so a turn never blocks the runtime.
pub fn spawn(sup: Arc<Supervisor>) {
    std::thread::spawn(move || {
        let mut runner = Runner::new(sup);
        loop {
            runner.poll(unix_now());
            super::answers::poll(&runner.sup, unix_now());
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

impl Runner {
    pub fn new(sup: Arc<Supervisor>) -> Self {
        Self { sup, last_wake: None }
    }

    /// Wakes if the mode is on and `interval_min` passed since the last wake.
    pub fn poll(&mut self, now: i64) -> Option<Outcome> {
        let cfg = match config::load(&self.sup.store) {
            Ok(s) => s.config,
            Err(e) => {
                eprintln!("hived: director settings unreadable: {e}");
                return None;
            }
        };
        if cfg.mode == Mode::Off {
            self.last_wake = None;
            return None;
        }
        let interval = i64::from(cfg.interval_min) * 60;
        if self.last_wake.is_some_and(|at| now - at < interval) {
            return None;
        }
        self.last_wake = Some(now);
        wake(&self.sup, &cfg, now)
            .map_err(|e| eprintln!("hived: director scan: {e}"))
            .ok()
    }
}

fn wake(sup: &Arc<Supervisor>, cfg: &DirectorConfig, now: i64) -> Result<Outcome, String> {
    let store = &sup.store;
    let text = |e: rusqlite::Error| e.to_string();
    let progress = scan::progress(store).map_err(text)?;
    let messages =
        scan::new_messages(store, progress.last_message, cfg.watch_hive).map_err(text)?;
    let lessons = learnings::list_learnings(store).map_err(text)?;
    let needed = scan::threshold(lessons.len(), progress.empty_scans);
    let Some(last) = messages.last().filter(|_| messages.len() >= needed) else {
        return Ok(Outcome::Waiting);
    };
    let (cli, model) = match ready_cli(sup, cfg, now)? {
        Ok(picked) => picked,
        Err(stop) => return Ok(stop),
    };
    let max = if progress.scans == 0 { scan::FIRST_SCAN_MAX } else { 1 };
    let open = proposals::list_open(store).map_err(text)?;
    let inst = super::instructions::current(store).map_err(text)?;
    let prompt = scan::prompt(&inst.text, &messages, &lessons, &open, max);
    let Some(reply) = run_turn(sup, cli, model, prompt)? else { return Ok(Outcome::Failed); };
    // An unreadable reply counts as an empty scan so it never loops spending budget.
    let found = scan::parse(&reply, &messages, max).unwrap_or_else(|| {
        eprintln!("hived: director scan reply holds no proposals object");
        Vec::new()
    });
    let made = scan::finish(store, last.id, &found).map_err(text)?;
    made.iter().for_each(|p| proposals::publish(sup, p));
    Ok(Outcome::Scanned(made.len()))
}

/// Checks the daily budget and picks the CLI for one Director turn, reporting
/// once to the Inbox when budget or CLI blocks it.
pub(super) fn ready_cli(
    sup: &Supervisor, cfg: &DirectorConfig, now: i64,
) -> Result<Result<(String, Option<String>), Outcome>, String> {
    let text = |e: rusqlite::Error| e.to_string();
    let day = local_day_start(now);
    if turns_since(sup, day).map_err(text)? >= cfg.budget {
        report_budget(sup, cfg.budget, day).map_err(text)?;
        return Ok(Err(Outcome::BudgetSpent));
    }
    match pick_cli(sup, cfg) {
        Pick::Run(cli, model) => Ok(Ok((cli, model))),
        Pick::UsagePaused => Ok(Err(Outcome::UsagePaused)),
        Pick::NoCli(cli) => { report_cli(sup, &cli).map_err(text)?; Ok(Err(Outcome::NoCli)) }
    }
}

enum Pick {
    Run(String, Option<String>),
    UsagePaused,
    NoCli(String),
}

/// The CLI that may run now and its model. The model fits only the primary CLI
/// (M6-R122). A non-scanning CLI is refused before usage-pause checks (M6-R131).
fn pick_cli(sup: &Supervisor, cfg: &DirectorConfig) -> Pick {
    if !config::can_scan(&cfg.cli) {
        return Pick::NoCli(cfg.cli.clone());
    }
    let free = |cli: &str| usage_policy::gate(&sup.store, cli).is_none();
    if free(&cfg.cli) {
        return Pick::Run(cfg.cli.clone(), cfg.model.clone());
    }
    match cfg.fallback_cli.as_deref() {
        Some(cli) if !config::can_scan(cli) => Pick::NoCli(cli.into()),
        Some(cli) if free(cli) => Pick::Run(cli.into(), None),
        _ => Pick::UsagePaused,
    }
}

/// Director turns started since `day`.
fn turns_since(sup: &Supervisor, day: i64) -> rusqlite::Result<u32> {
    sup.store.with_conn(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM chat_messages m JOIN sessions s ON s.id = m.session_id
             WHERE s.project = ?1 AND m.role = 'user' AND m.ts >= ?2",
            params![PROJECT, day],
            |r| r.get(0),
        )
    })
}

fn report_budget(sup: &Supervisor, budget: u32, day: i64) -> rusqlite::Result<()> {
    let item = NewItem {
        kind: "failure".into(), source: "director".into(), source_id: format!("budget-{day}"),
        title: "The Director stopped for today".into(),
        body: format!("It used its budget of {budget} turns. It goes on tomorrow."),
        once: true, ..Default::default()
    };
    Inbox::new(sup.store.clone(), sup.events.clone()).record(item).map(|_| ())
}

/// Reports once that the stored CLI does not scan.
fn report_cli(sup: &Supervisor, cli: &str) -> rusqlite::Result<()> {
    let item = NewItem {
        kind: "failure".into(), source: "director".into(), source_id: format!("cli-{cli}"),
        title: "The Director has no CLI".into(),
        body: format!("{cli} cannot run without tools. Choose claude, codex or pi for the Director."),
        once: true, ..Default::default()
    };
    Inbox::new(sup.store.clone(), sup.events.clone()).record(item).map(|_| ())
}

/// The empty working folder of one scan, removed when the scan ends.
struct ScanDir(PathBuf);

impl ScanDir {
    fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("hived-scan-{}", uuid::Uuid::new_v4()));
        // Fails when the path exists, so the folder is new, and only this user's.
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for ScanDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(sup: &Supervisor) -> Result<String, String> {
    let sql = "SELECT id FROM sessions WHERE project = ?1 AND role = 'chat' AND status <> 'archived' LIMIT 1";
    let kept: Option<String> = sup.store.with_conn(|c| c.query_row(sql, [PROJECT], |r| r.get(0)).optional())
        .map_err(|e| e.to_string())?;
    match kept {
        Some(id) => Ok(id),
        None => sup.start_director_session().map(|s| s.id).map_err(|e| e.to_string()),
    }
}

pub(super) fn run_turn(sup: &Arc<Supervisor>, cli: String, model: Option<String>, prompt: String) -> Result<Option<String>, String> {
    let store = &sup.store;
    let sid = session(sup)?;
    // A failed turn, or one a restart cut off, still holds the queue.
    let _ = store.resume_queue(&sid, &ResumeAction::Cancel);
    let dir = ScanDir::new().map_err(|e| format!("cannot make the scan folder: {e}"))?;
    let folder = dir.0.display().to_string();
    // Each scan starts a new CLI conversation: its prompt holds all it needs.
    let before: i64 = store.with_conn(|c| {
        c.execute("UPDATE sessions SET cli = ?2, model = ?3, native_session_id = NULL, resume_cli = NULL, resume_id = NULL, worktree = ?4 WHERE id = ?1", params![sid, cli, model, folder])?;
        c.query_row("SELECT COALESCE(MAX(id), 0) FROM chat_messages WHERE session_id = ?1", [&sid], |r| r.get(0))
    }).map_err(|e| e.to_string())?;
    let req = SendPromptRequest { prompt, cli: Some(cli), model, effort: None, permission_mode: Some("plan".into()) };
    let (item, started_now) = sup.submit_prompt(&sid, &req).map_err(|e| e.to_string())?;
    if !started_now {
        let _ = store.cancel_queued_prompt(&sid, item.id);
        return Err("another turn runs in the Director session".into());
    }
    sup.drain_session_queue(&sid)
        .inspect_err(|_| { let _ = store.resume_queue(&sid, &ResumeAction::Cancel); })
        .map_err(|e| e.to_string())?;
    if store.queued_status(item.id).map_err(|e| e.to_string())?.as_deref() != Some("done") {
        let _ = store.resume_queue(&sid, &ResumeAction::Cancel);
        return Ok(None);
    }
    store.with_conn(|c| {
        c.query_row(
            "SELECT content FROM chat_messages WHERE session_id = ?1 AND id > ?2
               AND role = 'assistant' AND kind = 'assistant' ORDER BY id DESC LIMIT 1",
            params![&sid, before], |r| r.get(0),
        ).optional()
    }).map_err(|e| e.to_string())
}

fn percent_decode(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let hex = |x| std::str::from_utf8(x).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
        if b[i] == b'%' && i + 2 < b.len() && let Some(v) = hex(&b[i + 1..i + 3]) {
            out.push(v); i += 3;
        } else {
            out.push(b[i]); i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) async fn hide_session(State(svc): State<AppState>, req: Request, next: Next) -> Response {
    let raw = req.uri().path().strip_prefix("/api/sessions/").and_then(|r| r.split('/').next());
    if let Some(id) = raw.filter(|s| !s.is_empty()).map(percent_decode)
        && svc.store.get_session(&id).ok().flatten().is_some_and(|s| s.project == PROJECT)
    {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": format!("not found: {id}") }))).into_response();
    }
    next.run(req).await
}

pub(crate) fn hides_event(store: &Store, text: &str) -> bool {
    if !text.contains("session_id") && !text.contains(PROJECT) { return false; }
    let Ok(v) = serde_json::from_str::<Value>(text) else { return false };
    v["project"].as_str() == Some(PROJECT) || v["session_id"].as_str()
        .or_else(|| v["message"]["session_id"].as_str())
        .is_some_and(|id| store.get_session(id).ok().flatten().is_some_and(|s| s.project == PROJECT))
}
