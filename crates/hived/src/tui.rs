//! A session's CLI as its own screen (TUI) in a Hive terminal, in turns with the headless
//! chat on the same CLI session (M6-R143). The entry in `Supervisor::drivers` is the lock.

#[path = "tui_sync.rs"]
pub mod tui_sync;

use crate::chat::{CliSession, TurnActivity, TurnOpts};
use crate::cli_perms::{DEFAULT_MODE, turn_categories};
use crate::mcp::adapters::{McpLaunch, TurnCtx, prepare_turn};
use crate::server::{ApiError, AppState};
use crate::store::{Session, SessionRole, SessionStatus, Store, StoreResult, unix_now};
use crate::supervisor::{Driver, Supervisor, SupervisorError};
use crate::terminal::{Launch, Terminal};
use tui_sync::shell_cli::Proc;
use axum::Json;
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most bytes of one OSC sequence that are kept; a longer one is dropped.
const OSC_CAP: usize = 4096;
const STATES: [&str; 5] = ["idle", "working", "blocked", "done", "error"];
pub(crate) const TUI_OPEN_MSG: &str =
    "this session is open in the terminal view: close it there to write here";

/// What the CLI reports about itself (OSC 7501); `starting` before its first report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TuiState {
    pub state: String,
    /// Why it is blocked: `permission`, `auth`.
    pub kind: Option<String>,
    pub msg: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The CLI asks whether the terminal knows the protocol.
    Query,
    State(TuiState),
}

/// Finds the OSC 7501 sequences in PTY output, also when a chunk border cuts one.
#[derive(Default)]
pub struct Osc {
    /// The open sequence.
    buf: Option<Vec<u8>>,
    esc: bool,
}

impl Osc {
    pub fn feed(&mut self, data: &[u8]) -> Vec<Found> {
        let mut found = Vec::new();
        for &b in data {
            let after_esc = std::mem::replace(&mut self.esc, b == 0x1b);
            match b {
                0x1b => {}
                b']' if after_esc => self.buf = Some(Vec::new()),
                _ if b == 0x07 || (b == b'\\' && after_esc) => {
                    found.extend(self.buf.take().and_then(|b| parse(&b)));
                }
                _ if after_esc => self.buf = None,
                _ => {
                    if let Some(buf) = self.buf.as_mut().filter(|b| b.len() <= OSC_CAP) {
                        buf.push(b);
                    }
                }
            }
        }
        found
    }

    /// Bytes held for an open sequence.
    pub fn held(&self) -> usize {
        self.buf.as_ref().map_or(0, Vec::capacity)
    }
}

/// `7501;state=blocked:kind=permission:app=x:msg=<base64>`.
fn parse(osc: &[u8]) -> Option<Found> {
    if osc.len() > OSC_CAP {
        return None;
    }
    let body = std::str::from_utf8(osc).ok()?.strip_prefix("7501;")?;
    if body == "?" {
        return Some(Found::Query);
    }
    let fields: HashMap<_, _> = body.split(':').filter_map(|f| f.split_once('=')).collect();
    let state = fields.get("state").filter(|s| STATES.contains(*s))?;
    let decode = |m: &&str| base64::engine::general_purpose::STANDARD.decode(m).ok();
    let text = |b: Vec<u8>| -> String {
        let text = String::from_utf8_lossy(&b).into_owned();
        text.chars().filter(|c| !c.is_control()).take(500).collect()
    };
    Some(Found::State(TuiState {
        state: state.to_string(),
        kind: fields.get("kind").map(|k| k.chars().take(32).collect()),
        msg: fields.get("msg").and_then(decode).map(text),
    }))
}

/// A session's running TUI.
pub struct Tui {
    term: Arc<Terminal>,
    cli: String,
    /// The mode it really runs with, and what the CLI does not enforce of it.
    perms: Value,
    state: Arc<Mutex<TuiState>>,
    /// Set when the user started the CLI in a shell: only this process is the session's.
    proc: Option<Proc>,
    /// Single-flight guard so `Proc::end` runs at most once per TUI.
    ending: AtomicBool,
    /// Set when the CLI in a shell goes on with another conversation (M6-R217).
    left: Arc<AtomicBool>,
}

impl Tui {
    fn left(&self) -> bool {
        self.left.load(Ordering::Acquire)
    }

    /// Asks the CLI to quit, then ends it. A shell around it lives on.
    fn kill(&self) {
        if self.proc.is_some()
            && let Some(shell) = self.term.shell.as_ref()
            && let Some(home) = std::env::var_os("HOME")
        {
            shell.check(std::path::Path::new(&home));
        }
        // The process works for another session by now.
        if self.left() {
            return;
        }
        match &self.proc {
            Some(proc) => {
                if !self.ending.swap(true, Ordering::AcqRel) {
                    proc.end(&self.left);
                }
            }
            None => self.term.kill(),
        }
    }

    /// Waits until the CLI has ended or left. One in a shell does not outlive the shell.
    async fn ended(&self) {
        let Some(proc) = &self.proc else {
            return self.term.ended().await;
        };
        while proc.runs() && !self.left() {
            if self.term.has_ended() {
                self.kill();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn state(&self) -> TuiState {
        self.state.lock().unwrap().clone()
    }

    fn json(&self) -> Value {
        let s = self.state();
        json!({"terminal_id": self.term.id(), "cli": self.cli,
            "permission_mode": self.perms["mode"], "unsupported": self.perms["unsupported"],
            "state": s.state, "kind": s.kind, "msg": s.msg})
    }
}

fn conflict<T>(msg: impl Into<String>) -> Result<T, SupervisorError> {
    Err(SupervisorError::Conflict(msg.into()))
}

/// Whether `id` is safe as an argument: never a flag, a path or two words.
fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

fn status_for(state: &str) -> SessionStatus {
    match state {
        "working" | "blocked" => SessionStatus::Running,
        _ => SessionStatus::Idle,
    }
}

fn valid_model(m: &str) -> bool {
    m.len() <= 128
        && !m.starts_with('-')
        && !m
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\''))
}

fn valid_effort(e: &str) -> bool {
    e.len() <= 32
        && !e.starts_with('-')
        && e.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The CLI's interactive command, without the program.
fn args(
    cli: &str,
    target: &CliSession,
    s: &Session,
    mode: &str,
    agy_models: Option<&[crate::providers::detect::Model]>,
) -> Vec<String> {
    let set = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
    let (mut model, mut effort) = (set(&s.model), set(&s.effort));
    if cli == "agy" {
        let stored = (s.model.as_deref(), s.effort.as_deref());
        let fetched;
        let models = match agy_models {
            Some(m) => m,
            None => {
                fetched = crate::providers::detect::agy_models();
                &fetched
            }
        };
        (model, effort) = crate::providers::detect::agy_pair_with((model, effort), stored, models);
        model = model.filter(|m| valid_model(m));
        effort = effort.filter(|e| valid_effort(e));
    }
    let (id, new) = match target {
        CliSession::Resume(id) => (id.as_str(), false),
        CliSession::New(id) => (id.as_str(), true),
        CliSession::Unnamed => ("", true),
    };
    let mut out: Vec<String> = Vec::new();
    let mut add = |a: &[&str]| out.extend(a.iter().map(|a| a.to_string()));
    match cli {
        // A shared daemon or server would hold the session, not the TUI's own process.
        "codex" if new => add(&["--no-daemon"]),
        "agy" if new => add(&["--no-server"]),
        "claude" if new => add(&["--session-id", id]),
        "claude" => add(&["--resume", id]),
        // The shared daemon would go on with a turn after the TUI has ended.
        "codex" => add(&["resume", id, "--no-daemon"]),
        "pi" if new => add(&["--session-id", id]),
        "pi" => add(&["--session", id]),
        _ => add(&["--conversation", id]),
    }
    match (cli, &model, &effort) {
        ("pi", Some(m), Some(e)) if !m.contains(':') => add(&["--model", &format!("{m}:{e}")]),
        ("codex", Some(m), _) => add(&["-m", m]),
        (_, Some(m), _) => add(&["--model", m]),
        _ => {}
    }
    match (cli, &effort) {
        ("pi", _) | (_, None) => {}
        ("codex", Some(e)) => add(&["-c", &format!("model_reasoning_effort=\"{e}\"")]),
        (_, Some(e)) => add(&["--effort", e]),
    }
    add(match (cli, mode) {
        ("codex", "plan") => &["-a", "never"],
        ("codex", "ask" | "auto_edit") => &["-a", "on-request"],
        _ => &[],
    });
    out
}

/// Merges `trustedWorkspaces` into any existing `--settings` JSON object for `agy`
/// (agy uses a single non-repeatable `--settings` flag; last wins).
fn merge_agy_settings(args: &mut Vec<String>, cwd: &str) {
    let mut merged = serde_json::Map::new();
    let mut i = 0;
    while i < args.len() {
        let raw = if let Some(rest) = args[i].strip_prefix("--settings=") {
            let s = rest.to_string();
            args.remove(i);
            Some(s)
        } else if args[i] == "--settings" && i + 1 < args.len() {
            args.remove(i);
            Some(args.remove(i))
        } else {
            i += 1;
            None
        };
        if let Some(Ok(Value::Object(obj))) = raw.map(|s| serde_json::from_str::<Value>(&s)) {
            merged.extend(obj);
        }
    }
    merged.insert("trustedWorkspaces".into(), json!([cwd]));
    args.push("--settings".into());
    args.push(Value::Object(merged).to_string());
}

/// A TUI that is ready to start.
struct Plan {
    launch: Launch,
    cli: String,
    perms: Value,
    /// The id Hive chose for a new CLI session.
    new_id: Option<String>,
    /// The CLI session the TUI opens.
    cli_id: String,
    mcp: McpLaunch,
}

impl Supervisor {
    pub(crate) fn tui(&self, id: &str) -> Option<Arc<Tui>> {
        match self.drivers.lock().unwrap().get(id) {
            Some(Driver::Tui(tui)) => tui.clone(),
            _ => None,
        }
    }

    /// Whether a TUI holds the session, also while it starts.
    pub fn tui_open(&self, id: &str) -> bool {
        matches!(self.drivers.lock().unwrap().get(id), Some(Driver::Tui(_)))
    }

    /// Starts the session's CLI as a TUI, or returns the one that runs. Needs a tokio runtime.
    pub fn start_tui(
        self: &Arc<Self>,
        id: &str,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Arc<Tui>, SupervisorError> {
        // Fetch agy's model list before taking the global `tui_start` lock so a slow
        // `agy models` subprocess cannot block unrelated stop/sleep/archive calls.
        let agy_models = self
            .get_session(id)
            .ok()
            .filter(|(s, _)| s.cli.as_deref() == Some("agy"))
            .map(|_| crate::providers::detect::agy_models());
        let _starting = self.tui_start.lock().unwrap();
        if let Some(tui) = self.tui(id) {
            return Ok(tui);
        }
        // The lock comes first: what the plan reads cannot change any more.
        if !self.take_slot(id, Driver::Tui(None)) {
            return conflict("a turn is running: wait until it ends, or stop it");
        }
        let started = self
            .plan_tui(id, agy_models.as_deref())
            .and_then(|p| self.run_tui(id, p, cols, rows));
        if started.is_err() {
            self.free_tui(id);
        }
        started
    }

    fn plan_tui(
        &self,
        id: &str,
        agy_models: Option<&[crate::providers::detect::Model]>,
    ) -> Result<Plan, SupervisorError> {
        let (s, _) = self.get_session(id)?;
        if s.role != SessionRole::Chat {
            return conflict("the terminal view is not available for this session yet");
        }
        if s.status == SessionStatus::Archived {
            return conflict("the session is archived");
        }
        let cli = s.cli.clone().unwrap_or_else(|| "claude".into());
        if !crate::policy::ALLOWED_CLIS.contains(&cli.as_str()) {
            return conflict(format!("{cli} has no terminal view"));
        }
        if let Some(m) = s.model.as_deref().filter(|m| !m.is_empty())
            && !valid_model(m)
        {
            return conflict("the stored model is not valid");
        }
        if let Some(e) = s.effort.as_deref().filter(|e| !e.is_empty())
            && !valid_effort(e)
        {
            return conflict("the stored effort is not valid");
        }
        let known = match cli.as_str() {
            "claude" => s.native_session_id.clone(),
            _ => self.store.cli_resume_id(id, &cli)?,
        };
        let target = match known.filter(|k| !k.is_empty()) {
            Some(known) if valid_id(&known) => CliSession::Resume(known),
            Some(_) => return conflict(format!("the stored {cli} session id is not valid")),
            None if matches!(cli.as_str(), "claude" | "pi") => {
                CliSession::New(uuid::Uuid::new_v4().to_string())
            }
            // codex and agy name it themselves, with the first message (M6-R168).
            None => CliSession::Unnamed,
        };
        // Nobody can approve claude's asks for the user in a TUI (M6-R146).
        let mode = match s.permission_mode.clone() {
            Some(m) if cli == "claude" && m == "full" => "auto_edit".into(),
            Some(m) => m,
            None => DEFAULT_MODE.to_string(),
        };
        let host = hive_core::hostname();
        let rules = self.store.resolve_permissions(&s, &host);
        let rules = rules.map_err(|e| SupervisorError::Store(format!("{e:?}")))?;
        let ctx = TurnCtx {
            cli: &cli,
            session: id,
            machine: &host,
            role: s.role,
            mode: &mode,
        };
        let mcp = prepare_turn(&self.store, &ctx).map_err(SupervisorError::Runtime)?;
        let opts = TurnOpts {
            permission_mode: Some(mode.clone()),
            permissions: turn_categories(&mode, rules),
            mcp: mcp.clone(),
            ..TurnOpts::default()
        };
        // The folder of a headless turn: a CLI finds its session only there.
        let cwd = match PathBuf::from(&s.worktree) {
            dir if dir.is_dir() => dir,
            _ => std::env::current_dir().map_err(|e| SupervisorError::Runtime(e.to_string()))?,
        };
        let mut env: Vec<_> = mcp.env.clone().into_iter().collect();
        if cli == "agy" {
            env.extend(crate::providers::detect::agy_env().map(|(k, v)| (k.to_string(), v)));
        }
        let perms = opts.launch(&cli, s.role).map_err(SupervisorError::Runtime)?;
        let mut args = args(&cli, &target, &s, &mode, agy_models);
        args.extend(perms.args);
        if cli == "agy" {
            // For this run only: agy would ask whether to trust the folder.
            let real = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
            merge_agy_settings(&mut args, &real.to_string_lossy());
        }
        if let Some(first) = crate::handoff::tui_prompt(&self.store, id, &cli)? {
            // Without `--`, one of claude's list flags could take the prompt.
            let flag = if cli == "agy" { "--prompt-interactive" } else { "--" };
            args.extend([flag.to_string(), first]);
        }
        let mut unsupported = perms.unsupported;
        // Interactive, codex asks, which a headless turn cannot.
        if (cli.as_str(), mode.as_str()) == ("codex", "ask") {
            unsupported.retain(|u| *u != mode);
        }
        Ok(Plan {
            launch: Launch {
                id: Some(uuid::Uuid::new_v4().to_string()),
                prog: cli.clone(),
                args,
                cwd: Some(cwd),
                env,
                session_id: Some(id.to_string()),
                tap: None,
                shell: false,
            },
            cli_id: match &target {
                CliSession::New(id) | CliSession::Resume(id) => id.clone(),
                CliSession::Unnamed => String::new(),
            },
            new_id: match target {
                CliSession::New(id) => Some(id),
                _ => None,
            },
            cli,
            perms: json!({"mode": mode, "unsupported": unsupported}),
            mcp,
        })
    }

    fn run_tui(
        self: &Arc<Self>,
        id: &str,
        plan: Plan,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Arc<Tui>, SupervisorError> {
        let mut launch = plan.launch;
        let sync = tui_sync::prepare(self, id, &plan.cli, &plan.cli_id, launch.cwd.as_deref());
        let turns = sync.as_ref().map(tui_sync::Follower::turns);
        let state = Arc::new(Mutex::new(TuiState {
            state: "starting".into(),
            kind: None,
            msg: None,
        }));
        let (sup, sid, cur) = (self.clone(), id.to_string(), state.clone());
        let (term_id, cli) = (launch.id.clone(), plan.cli.clone());
        let (mut osc, mut answered) = (Osc::default(), false);
        // A CLI that names its session itself is known only later: see `claim_cli_resume_id`.
        let mut first_turn = (!plan.cli_id.is_empty()).then_some(plan.new_id);
        launch.tap = Some(Box::new(move |data| {
            let mut asked = false;
            for found in osc.feed(data) {
                let s = match found {
                    Found::Query => {
                        if !answered {
                            answered = true;
                            asked = true;
                        }
                        continue;
                    }
                    Found::State(s) => s,
                };
                sup.tui_says(&sid, term_id.as_deref(), &cur, turns.as_deref(), &s, || {
                    // The CLI writes its session with the first turn: before, no resume finds it.
                    if s.state == "working"
                        && let Some(new) = first_turn.take()
                        && let Err(e) = sup.store.tui_turn_began(&sid, &cli, new.as_deref())
                    {
                        eprintln!("hived: cannot store the {cli} session of {sid}: {e}");
                    }
                });
            }
            asked.then(|| b"\x1b]7501;?\x1b\\".to_vec())
        }));
        let term = self.terminals.start_tui(launch, cols, rows);
        let term = term.map_err(SupervisorError::Runtime)?;
        let sync = sync.map(|f| tui_sync::start(f, term.group));
        let tui = Arc::new(Tui {
            term,
            cli: plan.cli,
            perms: plan.perms,
            state,
            proc: None,
            ending: AtomicBool::new(false),
            left: Arc::default(),
        });
        self.hold_tui(id, tui.clone(), sync, Some(plan.mcp));
        Ok(tui)
    }

    /// The CLI reported `s`: clients and the session's status follow it.
    fn tui_says(
        &self,
        sid: &str,
        term_id: Option<&str>,
        cur: &Mutex<TuiState>,
        turns: Option<&tui_sync::Turns>,
        s: &TuiState,
        first: impl FnOnce(),
    ) {
        let away = turns.is_some_and(tui_sync::Turns::check_elsewhere);
        // Held to the end: output read after the close changes nothing any more.
        let mut cur = cur.lock().unwrap();
        if *cur == *s || cur.state == "closed" {
            return;
        }
        *cur = s.clone();
        // A turn in another conversation is not the session's.
        if !away {
            if let Some(turns) = turns {
                turns.report(&s.state);
            }
            first();
        }
        self.events
            .publish(json!({"type": "tui_state", "session_id": sid,
            "terminal_id": term_id, "state": s.state, "kind": s.kind, "msg": s.msg,
            "waits_for_you": s.state == "blocked"}));
        self.follow(sid, status_for(&s.state), "status IN ('running', 'idle')");
    }

    /// Makes the running `tui` the session's driver until its CLI has ended.
    fn hold_tui(
        self: &Arc<Self>,
        id: &str,
        tui: Arc<Tui>,
        sync: Option<tui_sync::Running>,
        mcp: Option<McpLaunch>,
    ) {
        let initial = status_for(&tui.state().state);
        self.follow(id, initial, "status != 'archived'");
        let tracked = tui
            .proc
            .as_ref()
            .map(|p| (p.pid, Some(p.start.as_str()), true))
            .or_else(|| tui.term.group.map(|pid| (pid, None, false)));
        if let Some((pid, start, single)) = tracked
            && let Err(e) = self.store.keep_tui_proc(id, pid, start, single)
        {
            eprintln!("hived: cannot record the terminal of {id}: {e}");
        }
        let slot = Driver::Tui(Some(tui.clone()));
        self.drivers.lock().unwrap().insert(id.to_string(), slot);
        let (sup, id, closing) = (self.clone(), id.to_string(), tui);
        tokio::spawn(async move {
            closing.ended().await;
            closing.state.lock().unwrap().state = "closed".into();
            // Its config file has the name that the next turn's file gets.
            drop(mcp);
            sup.events
                .publish(json!({"type": "tui_state", "session_id": id,
                "terminal_id": closing.term.id(), "state": "closed", "waits_for_you": false}));
            sup.follow(&id, SessionStatus::Idle, "status = 'running'");
            if let Err(e) = sup.store.drop_tui_proc(&id) {
                eprintln!("hived: cannot forget the terminal of {id}: {e}");
            }
            if let Some((stop, reads)) = sync {
                let _ = stop.send(());
                let _ = reads.await;
            }
            let shell = closing.proc.as_ref().and(closing.term.shell.as_ref());
            if let Some(shell) = shell {
                let cli = closing.left().then_some("claude");
                shell.show(&sup.events, closing.term.id(), cli, None, None);
            }
            sup.free_tui(&id);
            if let Some(shell) = shell {
                shell.release();
            }
        });
    }

    /// Releases the lock; what was queued meanwhile runs now, unless the session was closed.
    fn free_tui(self: &Arc<Self>, id: &str) {
        self.drivers.lock().unwrap().remove(id);
        let session = self.store.get_session(id).ok().flatten();
        let closed = session.is_none_or(|s| {
            use SessionStatus::{Archived, Sleeping, Stopped};
            matches!(s.status, Archived | Sleeping | Stopped)
        });
        if !closed && self.store.has_runnable_prompt(id).unwrap_or(false) {
            self.kick_queue(id);
        }
    }

    /// Ends the session's TUI soon. The lock is free once its process has ended.
    pub fn end_tui(&self, id: &str) {
        let _ = self.close_tui(id, || Ok(()));
    }

    /// Waits for any in-flight `start_tui`, then returns the session's running TUI.
    pub(crate) fn tui_ready(&self, id: &str) -> Option<Arc<Tui>> {
        let _starting = self.tui_start.lock().unwrap();
        self.tui(id)
    }

    /// Updates session state and kills any open TUI atomically against `start_tui`.
    pub(crate) fn close_tui(
        &self,
        id: &str,
        update: impl FnOnce() -> StoreResult<()>,
    ) -> StoreResult<()> {
        let _starting = self.tui_start.lock().unwrap();
        update()?;
        if let Some(tui) = self.tui(id) {
            tui.kill();
        }
        Ok(())
    }

    /// Moves the session to `status` if the SQL condition `only` holds, and tells clients.
    fn follow(&self, id: &str, status: SessionStatus, only: &'static str) {
        let sql = format!(
            "UPDATE sessions SET status = ?2, stop_reason = NULL, updated_at = ?3,
               last_activity_at = ?3 WHERE id = ?1 AND status != ?2 AND {only}"
        );
        let args = params![id, status.as_str(), unix_now()];
        match self.store.with_conn(|c| c.execute(&sql, args)) {
            Ok(0) => {}
            Ok(_) => {
                self.events.session_status(id, status);
            }
            Err(e) => eprintln!("hived: cannot set the status of {id}: {e}"),
        }
    }
}

/// `(pgrp, starttime)` from `/proc/<pid>/stat`; with the boot id, `starttime` names one process.
fn proc_stat(pid: &str) -> Option<(u32, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit(')').next()?.split_whitespace();
    let pgrp = fields.nth(2)?.parse().ok()?;
    let start = fields.nth(16)?.to_string();
    Some((pgrp, start))
}

fn started(pid: u32) -> Option<String> {
    proc_stat(&pid.to_string()).map(|(_, s)| s)
}

/// Whether any live process in group `pgid` started at or after `leader_start` ticks.
fn group_has_member_since(pgid: u32, leader_start: &str) -> bool {
    let Ok(min_start) = leader_start.parse::<u64>() else {
        return false;
    };
    std::fs::read_dir("/proc").ok().into_iter().flatten().flatten().any(|e| {
        let name = e.file_name();
        let Some(s) = name.to_str().filter(|s| s.bytes().all(|b| b.is_ascii_digit())) else {
            return false;
        };
        proc_stat(s)
            .and_then(|(p, t)| Some((p, t.parse::<u64>().ok()?)))
            .is_some_and(|(p, t)| p == pgid && t >= min_start)
    })
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default()
}

impl Store {
    /// The CLI began its first turn in a terminal view: keeps the id that Hive chose for its
    /// session. That session has the conversation of a handoff or a fork now, so both are
    /// stored together: no later turn brings it again.
    fn tui_turn_began(&self, sid: &str, cli: &str, new_id: Option<&str>) -> StoreResult<()> {
        self.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            match new_id {
                Some(new) if cli == "claude" => {
                    let sql = "UPDATE sessions SET native_session_id = ?2 WHERE id = ?1";
                    tx.execute(sql, [sid, new])?;
                }
                Some(new) => {
                    let sql = "UPDATE sessions SET resume_cli = ?2, resume_id = ?3 WHERE id = ?1";
                    tx.execute(sql, [sid, cli, new])?;
                }
                None => {}
            }
            crate::handoff::used_on(&tx, sid)?;
            crate::fork::used_on(&tx, sid)?;
            tx.commit()
        })
    }

    /// Claims `cli_id` for `sid` atomically unless another Hive session already has it. The CLI
    /// has its first message then, and with it the conversation of a handoff or a fork.
    pub(crate) fn claim_cli_resume_id(
        &self,
        sid: &str,
        cli: &str,
        cli_id: &str,
    ) -> StoreResult<bool> {
        let sql = "UPDATE sessions SET resume_cli = ?2, resume_id = ?3
           WHERE id = ?1
             AND NOT EXISTS (SELECT 1 FROM sessions
               WHERE id != ?1 AND (resume_id = ?3 OR native_session_id = ?3))";
        self.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            let claimed = tx.execute(sql, params![sid, cli, cli_id])? == 1;
            if claimed {
                crate::handoff::used_on(&tx, sid)?;
                crate::fork::used_on(&tx, sid)?;
            }
            tx.commit()?;
            Ok(claimed)
        })
    }

    fn keep_tui_proc(&self, sid: &str, pid: u32, start: Option<&str>, single: bool) -> StoreResult<()> {
        let start = start.map(str::to_string).or_else(|| started(pid));
        self.with_conn(|c| {
            ensure(c)?;
            let sql = "INSERT OR REPLACE INTO tui_procs (session_id, pid, started, boot, single) VALUES (?1, ?2, ?3, ?4, ?5)";
            c.execute(sql, params![sid, pid, start, boot_id(), single as i32]).map(|_| ())
        })
    }

    fn drop_tui_proc(&self, sid: &str) -> StoreResult<()> {
        let sql = "DELETE FROM tui_procs WHERE session_id = ?1";
        self.with_conn(|c| ensure(c).and_then(|()| c.execute(sql, [sid]).map(|_| ())))
    }

    /// After a daemon restart: ends the TUIs that outlived the old daemon. A pid that
    /// another process has by now is left alone.
    pub(crate) fn end_left_tuis(self: &Arc<Self>) -> StoreResult<()> {
        let left: Vec<(u32, Option<String>, String, i64)> = self.with_conn(|c| {
            ensure(c)?;
            let sql = "DELETE FROM tui_procs RETURNING pid, started, boot, single";
            let mut stmt = c.prepare(sql)?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect()
        })?;
        let here = boot_id();
        for (pid, start, boot, single) in left {
            let Some(start) = start else {
                continue;
            };
            if pid <= 1 || boot.is_empty() || boot != here {
                continue;
            }
            if single != 0 {
                // Shell CLI: signal only the proven CLI process, never a process group.
                Proc { pid, start }.signal("-KILL");
                continue;
            }
            // The leader may be gone while its children still run.
            let same = match started(pid) {
                Some(now) => now == start,
                None => group_has_member_since(pid, &start),
            };
            if same {
                crate::chat::kill_group(pid, "-KILL");
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let events = Arc::new(crate::events::EventHub::new());
            tui_sync::finish_left(self, &events, std::path::Path::new(&home));
        }
        Ok(())
    }
}

fn ensure(c: &rusqlite::Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS tui_procs (session_id TEXT PRIMARY KEY,
           pid INTEGER NOT NULL, started TEXT, boot TEXT NOT NULL, single INTEGER NOT NULL DEFAULT 0);",
    )?;
    let _ = c.execute("ALTER TABLE tui_procs ADD COLUMN single INTEGER NOT NULL DEFAULT 0", []);
    Ok(())
}

/// The sidebar's activity per session: an open TUI's own state wins.
pub(crate) fn turn_activity(
    svc: &Supervisor,
) -> Result<HashMap<String, TurnActivity>, SupervisorError> {
    let mut all = svc.store.turn_activity()?;
    for (id, driver) in svc.drivers.lock().unwrap().iter() {
        let Driver::Tui(Some(tui)) = driver else {
            continue;
        };
        let state = match tui.state().state.as_str() {
            "blocked" => "waiting",
            "done" => "finished",
            "idle" | "starting" => "ready",
            other => other,
        }
        .to_string();
        let cli = Some(tui.cli.clone());
        all.insert(id.clone(), TurnActivity { state, cli });
    }
    Ok(all)
}

#[derive(Deserialize, Default)]
pub(crate) struct Size {
    cols: Option<u16>,
    rows: Option<u16>,
}

/// `POST /api/sessions/{id}/tui {cols, rows}`.
pub(crate) async fn start(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(size): Json<Size>,
) -> Result<Json<Value>, ApiError> {
    let tui = tokio::task::spawn_blocking(move || svc.start_tui(&id, size.cols, size.rows));
    let tui = tui
        .await
        .map_err(|e| SupervisorError::Runtime(e.to_string()))??;
    Ok(Json(tui.json()))
}

#[derive(Deserialize)]
pub(crate) struct StopQuery {
    #[serde(default)]
    force: bool,
}

/// `DELETE /api/sessions/{id}/tui?force=`: answers once the lock is free.
pub(crate) async fn stop(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<StopQuery>,
) -> Result<Response, ApiError> {
    let tui = tokio::task::spawn_blocking({
        let (svc, id) = (svc.clone(), id.clone());
        move || svc.tui_ready(&id)
    })
    .await
    .map_err(|e| SupervisorError::Runtime(e.to_string()))?;
    let Some(tui) = tui else {
        return Err(SupervisorError::NotFound("no open terminal view".into()).into());
    };
    let state = tui.state().state;
    if !q.force && matches!(state.as_str(), "working" | "blocked") {
        let error = format!("the CLI is {state}: closing it now ends its turn");
        let body = json!({"error": error, "state": state});
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }
    tui.kill();
    tui.ended().await;
    if tui.proc.is_none() {
        svc.terminals.remove(tui.term.id());
    }
    while svc.tui(&id).is_some_and(|now| Arc::ptr_eq(&now, &tui)) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(Json(json!({ "ok": true })).into_response())
}

/// In front of the prompt and steer routes: 409 while a TUI holds the session.
pub(crate) async fn hold(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    req: Request,
    next: Next,
) -> Response {
    if svc.tui_open(&id) {
        return ApiError::from(SupervisorError::Conflict(TUI_OPEN_MSG.into())).into_response();
    }
    next.run(req).await
}
