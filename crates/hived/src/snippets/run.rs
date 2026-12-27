//! `POST /api/snippets/{id}/run`: runs a snippet in a session (M6 S7b).
//! A prompt or each step of a sequence goes through the prompt queue (Enter
//! semantics); a command runs as a one-off shell in the session's place and
//! posts its output as a `command` chat message (M6-R16). The call answers while
//! the command runs: `snippet_runs` holds what runs now.

use crate::chat::kill_group;
use crate::server::AppState;
use crate::snippets::{SnippetKind, render};
use crate::role_box::Settings;
use crate::store::{Session, SessionRole, SessionStatus, Store, unix_now};
use crate::supervisor::{Supervisor, SupervisorError};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// How long a command snippet may run before it is killed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The most output of a command snippet kept in the chat.
const COMMAND_OUTPUT: u64 = 64 * 1024;
/// The most command snippets that run at once in one session.
const MAX_RUNNING: usize = 4;
/// How often a running command looks for a reason to end.
const WATCH: Duration = Duration::from_millis(200);
/// How long the processes of a stopped command get to end before hived gives up on them.
const END_WAIT: Duration = Duration::from_secs(5);
/// How often a running command counts as activity, so its session does not auto-sleep.
const ACTIVITY: Duration = Duration::from_secs(30);

/// Kills every process that carries the variable `$1` (`NAME=value`) in its environment, and
/// the group each of them leads. Host and container alike. Fails if there was none.
const KILL_RUN: &str = r#"n=1; for e in $(printf '%s\n' /proc/[0-9]*/environ | xargs grep -lsF -- "$1" 2>/dev/null); do tr '\0' '\n' < "$e" 2>/dev/null | grep -qxF -- "$1" || continue; p=${e#/proc/}; p=${p%/environ}; [ "$p" -gt 1 ] || continue; hit=0; kill -KILL "-$p" 2>/dev/null && hit=1; kill -KILL "$p" 2>/dev/null && hit=1; [ "$hit" = 1 ] && n=0; done; exit $n"#;

/// A command snippet that runs now.
#[derive(Debug, Clone, Serialize)]
pub struct CommandRun {
    id: String,
    session_id: String,
    snippet_id: String,
    command: String,
    started_at: i64,
}

/// Why a command ended before it was done.
#[derive(Debug, Clone, PartialEq)]
enum End {
    User,
    /// The session event that ended it.
    Session(String),
    Timeout,
    Restart,
}

impl End {
    fn note(&self) -> String {
        match self {
            End::User => "[stopped by the user]".into(),
            End::Session(kind) => {
                let how = if kind == "sleeping" { "put to sleep" } else { kind };
                format!("[stopped: the session was {how}]")
            }
            End::Timeout => "[killed after 5 min]".into(),
            End::Restart => "[interrupted: Hive restarted]".into(),
        }
    }

    /// `ended` in the message's meta; the app shows it in place of the exit code.
    fn label(&self) -> &'static str {
        match self {
            End::User | End::Session(_) => "stopped",
            End::Timeout => "timed out",
            End::Restart => "interrupted",
        }
    }
}

impl Store {
    /// Records a new run; `None` if the session already runs `MAX_RUNNING` commands.
    fn start_command(&self, session_id: &str, snippet_id: &str, command: &str) -> rusqlite::Result<Option<CommandRun>> {
        let run = CommandRun {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session_id.into(),
            snippet_id: snippet_id.into(),
            command: command.into(),
            started_at: unix_now(),
        };
        let added = self.with_conn(|c| {
            c.execute(
                "INSERT INTO snippet_runs (id, session_id, snippet_id, command, started_at)
                 SELECT ?1, ?2, ?3, ?4, ?5
                 WHERE (SELECT COUNT(*) FROM snippet_runs WHERE session_id = ?2) < ?6",
                params![run.id, session_id, snippet_id, command, run.started_at, MAX_RUNNING as i64],
            )
        })?;
        Ok((added == 1).then_some(run))
    }

    /// The commands that run now, oldest first, of one session or of all.
    pub fn running_commands(&self, session_id: Option<&str>) -> rusqlite::Result<Vec<CommandRun>> {
        self.with_conn(|c| {
            c.prepare(
                "SELECT id, session_id, snippet_id, command, started_at FROM snippet_runs
                 WHERE ?1 IS NULL OR session_id = ?1 ORDER BY rowid",
            )?
            .query_map([session_id], |r| {
                Ok(CommandRun {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    snippet_id: r.get(2)?,
                    command: r.get(3)?,
                    started_at: r.get(4)?,
                })
            })?
            .collect()
        })
    }

    /// Asks a running command to stop; false if it does not run in that session.
    fn stop_command(&self, session_id: &str, run_id: &str) -> rusqlite::Result<bool> {
        self.with_conn(|c| {
            c.execute(
                "UPDATE snippet_runs SET stop = CASE WHEN stop = 0 THEN 1 ELSE stop END
                 WHERE id = ?1 AND session_id = ?2",
                [run_id, session_id],
            )
        })
        .map(|n| n == 1)
    }

    /// Marks every running command of `session_id` to end for the session event `kind`.
    pub fn end_session_commands(&self, session_id: &str, kind: &str) -> rusqlite::Result<()> {
        let code: i64 = match kind {
            "stopped" => 2,
            "sleeping" => 3,
            "archived" => 4,
            _ => 1,
        };
        self.with_conn(|c| {
            c.execute(
                "UPDATE snippet_runs SET stop = ?1 WHERE session_id = ?2 AND stop = 0",
                params![code, session_id],
            )
        })?;
        Ok(())
    }

    /// The newest session event: a later stop, sleep or archive ends the command.
    fn last_event(&self, session_id: &str) -> rusqlite::Result<i64> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM session_events WHERE session_id = ?1",
                [session_id],
                |r| r.get(0),
            )
        })
    }

    /// Why the run must end now, if it must. `since` is `last_event` at its start.
    fn command_end(&self, run: &CommandRun, since: i64) -> rusqlite::Result<Option<End>> {
        self.with_conn(|c| {
            let stop: Option<i64> = c
                .query_row("SELECT stop FROM snippet_runs WHERE id = ?1", [&run.id], |r| r.get(0))
                .optional()?;
            // No row: another hived on this database has already closed the run.
            match stop {
                None | Some(1) => return Ok(Some(End::User)),
                Some(2) => return Ok(Some(End::Session("stopped".into()))),
                Some(3) => return Ok(Some(End::Session("sleeping".into()))),
                Some(4) => return Ok(Some(End::Session("archived".into()))),
                Some(_) => {}
            }
            c.query_row(
                "SELECT kind FROM session_events WHERE session_id = ?1 AND seq > ?2
                   AND kind IN ('stopped', 'sleeping', 'archived') ORDER BY seq LIMIT 1",
                params![run.session_id, since],
                |r| r.get(0).map(End::Session),
            )
            .optional()
        })
    }

    /// Takes the run off the list and stores its message in one step, so a crash loses
    /// neither. `None` if the run was already off the list.
    fn finish_command(&self, run: &CommandRun, output: &str, meta: &Value) -> rusqlite::Result<Option<Value>> {
        self.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            if tx.execute("DELETE FROM snippet_runs WHERE id = ?1", [&run.id])? == 0 {
                return Ok(None);
            }
            let ts = unix_now();
            let turn: i64 = tx.query_row(
                "INSERT INTO chat_messages (session_id, turn, role, kind, content, meta_json, ts)
                 SELECT ?1, COALESCE(MAX(turn), 0) + 1, 'user', 'command', ?2, ?3, ?4
                 FROM chat_messages WHERE session_id = ?1 RETURNING turn",
                params![run.session_id, output, meta.to_string(), ts],
                |r| r.get(0),
            )?;
            let id = tx.last_insert_rowid();
            tx.commit()?;
            Ok(Some(json!({
                "id": id, "session_id": run.session_id, "turn": turn, "role": "user",
                "kind": "command", "content": output, "meta": meta, "ts": ts,
            })))
        })
    }
}

#[derive(Deserialize)]
pub struct RunRequest {
    session_id: String,
    #[serde(default)]
    values: HashMap<String, String>,
    /// How a prompt or sequence runs; None keeps the session's (M6-R60).
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<String>,
}

pub struct RunError(StatusCode, Value);

impl From<SupervisorError> for RunError {
    fn from(e: SupervisorError) -> Self {
        let code = match e {
            SupervisorError::NotFound(_) => StatusCode::NOT_FOUND,
            SupervisorError::BadRequest(_) => StatusCode::BAD_REQUEST,
            SupervisorError::Conflict(_) => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        RunError(code, json!({ "error": e.to_string() }))
    }
}

impl From<rusqlite::Error> for RunError {
    fn from(e: rusqlite::Error) -> Self {
        SupervisorError::from(e).into()
    }
}

impl IntoResponse for RunError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

pub async fn run(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<RunRequest>,
) -> Result<Response, RunError> {
    let snippet = svc
        .store
        .get_snippet(&id)?
        .ok_or_else(|| SupervisorError::NotFound(format!("snippet {id}")))?;
    let (session, _) = svc.get_session(&req.session_id)?;
    let rendered = render(&snippet, &req.values).map_err(|missing| {
        RunError(
            StatusCode::BAD_REQUEST,
            json!({ "error": format!("missing variables: {}", missing.join(", ")), "missing": missing }),
        )
    })?;
    let sid = session.id.clone();
    let publish_run = || {
        svc.events.publish(json!({
            "type": "snippet_run", "snippet_id": snippet.id, "session_id": sid, "kind": snippet.kind,
        }));
    };
    let prompts = match snippet.kind {
        SnippetKind::Prompt => vec![rendered.content],
        SnippetKind::Sequence => rendered.steps,
        SnippetKind::Command => {
            let run = start_command(&svc, &sid, &snippet.id, &rendered.content)?;
            publish_run();
            return Ok((StatusCode::ACCEPTED, Json(json!({ "run": run }))).into_response());
        }
    };
    let (res, start) = svc.blocking({ let sid = sid.clone(); move |s| Ok(enqueue(s, &sid, prompts, &req)) }).await?;
    crate::chat::publish_queue(&svc.store, &svc.events, &sid);
    if start {
        let bg = svc.clone();
        let sid = sid.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = bg.drain_session_queue(&sid) {
                eprintln!("hived: chat queue error for {sid}: {e}");
            }
        });
    }
    let queued = res?;
    publish_run();
    Ok((StatusCode::ACCEPTED, Json(json!({ "queued": queued }))).into_response())
}

/// Queues each prompt in order; true if this call took the session's turn slot.
fn enqueue(
    svc: &Supervisor,
    sid: &str,
    prompts: Vec<String>,
    run: &RunRequest,
) -> (Result<Vec<Value>, SupervisorError>, bool) {
    // A step that fails after the first took the turn slot would hold it forever.
    if prompts.iter().any(|p| p.trim().is_empty()) {
        return (Err(SupervisorError::BadRequest(
            "a prompt is empty once its variables are filled".into(),
        )), false);
    }
    let mut queued = Vec::new();
    let mut start = false;
    for prompt in prompts {
        let req = crate::chat::SendPromptRequest {
            prompt,
            cli: run.cli.clone(),
            model: run.model.clone(),
            effort: run.effort.clone(),
            permission_mode: run.permission_mode.clone(),
        };
        let (item, now) = match svc.submit_prompt(sid, &req) { Ok(v) => v, Err(e) => return (Err(e), start) };
        crate::founder_notes::record(&svc.store, sid, item.id);
        start |= now;
        queued.push(json!(item));
    }
    (Ok(queued), start)
}

/// `POST /api/sessions/{id}/commands/{run}/stop`: the command's message follows once it ended.
pub async fn stop(
    State(svc): State<AppState>,
    Path((id, run)): Path<(String, String)>,
) -> Result<StatusCode, RunError> {
    if !svc.store.stop_command(&id, &run)? {
        return Err(SupervisorError::NotFound(format!("running command {run}")).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Refuses what cannot run, else starts `script` in the background and returns its run.
fn start_command(svc: &AppState, sid: &str, snippet_id: &str, script: &str) -> Result<CommandRun, RunError> {
    // Read before the status, so that an archive in between still ends the command.
    let since = svc.store.last_event(sid)?;
    let (session, _) = svc.get_session(sid)?;
    if session.status == SessionStatus::Archived {
        return Err(SupervisorError::BadRequest("the session is archived".into()).into());
    }
    crate::supervisor::refuse_ended(&session)?;
    if script.trim().is_empty() {
        let e = "the command is empty once its variables are filled";
        return Err(SupervisorError::BadRequest(e.into()).into());
    }
    check_container(&session)?;
    let run = svc.store.start_command(sid, snippet_id, script)?.ok_or_else(|| {
        let e = format!("{MAX_RUNNING} commands already run in this session. Stop one or wait until one ends.");
        RunError(StatusCode::CONFLICT, json!({ "error": e }))
    })?;
    let _ = svc.store.touch_session_activity(sid, unix_now());
    svc.events
        .publish(json!({ "type": "command_started", "session_id": sid, "run": run }));
    let (bg, started) = (svc.clone(), run.clone());
    tokio::task::spawn_blocking(move || {
        let (output, exit_code, end) =
            run_command(&bg, &started, since).unwrap_or_else(|e| (e.to_string(), -1, None));
        finish(&bg, &started, output, Some(exit_code), end);
    });
    Ok(run)
}

/// Runs the command to its end; blocks.
fn run_command(svc: &AppState, run: &CommandRun, since: i64) -> Result<(String, i32, Option<End>), SupervisorError> {
    if let Some(end) = svc.store.command_end(run, since)? {
        return Ok((String::new(), -1, Some(end)));
    }
    let session = svc.wake_session(&run.session_id)?;
    if let Some(end) = svc.store.command_end(run, since)? {
        return Ok((String::new(), -1, Some(end)));
    }
    let role_box = svc.role_box.as_deref();
    let cmd = place(&svc.store, role_box, &session, run)?;
    let mut active: Option<Instant> = None;
    let watch = || {
        if active.is_none_or(|t| t.elapsed() >= ACTIVITY) {
            let _ = svc.store.touch_session_activity(&session.id, unix_now());
            active = Some(Instant::now());
        }
        svc.store.command_end(run, since).unwrap_or(None)
    };
    execute(cmd, COMMAND_TIMEOUT, watch, || kill_run(role_box, &session, &run.id))
        .map_err(SupervisorError::Runtime)
}

/// Posts the command's message and tells every client that it ended.
fn finish(svc: &AppState, run: &CommandRun, mut output: String, exit_code: Option<i32>, end: Option<End>) {
    let mut meta = json!({
        "snippet_id": run.snippet_id, "exit_code": exit_code, "command": run.command, "run_id": run.id,
    });
    if let Some(end) = end {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&end.note());
        meta["ended"] = json!(end.label());
    }
    match svc.store.finish_command(run, &output, &meta) {
        Ok(Some(message)) => {
            svc.events.publish(json!({ "type": "chat_message", "message": message }));
        }
        Ok(None) => {}
        Err(e) => eprintln!("hived: cannot store the output of command {}: {e}", run.id),
    }
    svc.events
        .publish(json!({ "type": "command_ended", "session_id": run.session_id, "run_id": run.id }));
}

/// Called once before hived serves: the commands of the last hived are interrupted.
pub fn recover(svc: &AppState) -> Result<(), SupervisorError> {
    for run in svc.store.running_commands(None)? {
        finish(svc, &run, String::new(), None, Some(End::Restart));
        if let Some(session) = svc.store.get_session(&run.session_id)? {
            // One in a container outlives hived.
            let role_box = svc.role_box.clone();
            std::thread::spawn(move || kill_run(role_box.as_deref(), &session, &run.id));
        }
    }
    Ok(())
}

/// Runs `cmd` on the host with the output limit of a command snippet, until it ends or
/// `stopped` says so. Kills what it started, also a process that left its group.
pub(crate) fn run_on_host(mut cmd: Command, stopped: impl Fn() -> bool) -> Result<(String, i32), String> {
    let id = uuid::Uuid::new_v4().to_string();
    cmd.env("HIVE_SNIPPET_RUN", &id);
    let watch = || stopped().then_some(End::User);
    let kill = || {
        kill_in(crate::child_start::command("sh"), &format!("HIVE_SNIPPET_RUN={id}"), END_WAIT);
    };
    let res = execute(cmd, Duration::MAX, watch, kill).map(|(out, code, _)| (out, code));
    if res.is_ok() {
        kill();
    }
    res
}

/// Kills all processes of a run where they run.
fn kill_run(role_box: Option<&Settings>, session: &Session, run_id: &str) {
    let cmd = if session.role == SessionRole::Chat {
        crate::child_start::command("sh")
    } else {
        let mut cmd = incus_exec(role_box, session);
        cmd.args(["--", "sh"]);
        cmd
    };
    kill_in(cmd, &format!("HIVE_SNIPPET_RUN={run_id}"), END_WAIT);
}

/// Kills all processes on the host that carry `mark` (`NAME=value`) in their environment,
/// and looks again until there is none: one may start another during the look.
pub(crate) fn kill_marked(mark: &str) {
    let began = Instant::now();
    while let Some(left) = END_WAIT.checked_sub(began.elapsed()).filter(|d| !d.is_zero()) {
        if !kill_in(crate::child_start::command("sh"), mark, left) {
            break;
        }
        if let Some(left) = END_WAIT.checked_sub(began.elapsed()).filter(|d| !d.is_zero()) {
            std::thread::sleep(left.min(Duration::from_millis(25)));
        }
    }
}

/// Kills all processes with `mark` that the shell `cmd` sees; true if there were any.
fn kill_in(mut cmd: Command, mark: &str, limit: Duration) -> bool {
    cmd.args(["-c", KILL_RUN, "hive-kill", mark]).stdin(Stdio::null());
    run_quiet(cmd, limit).is_some_and(|s| s.success())
}

/// Runs `cmd` without its output, so an untrusted one never buffers or holds pipes open,
/// killing its process group if it outlives `limit`. `None` if it did not end by itself.
pub(crate) fn run_quiet(mut cmd: Command, limit: Duration) -> Option<ExitStatus> {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let pid = child.id();
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Err(_) => return None,
            Ok(None) if started.elapsed() >= limit => {
                kill_group(pid, "-KILL");
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn check_container(session: &Session) -> Result<(), SupervisorError> {
    if session.role != SessionRole::Chat && session.container.is_empty() {
        return Err(SupervisorError::BadRequest(format!(
            "{} session has no container; its commands never run on the host",
            session.role.as_str()
        )));
    }
    Ok(())
}

/// `incus exec <container>`, up to where its options start.
fn incus_exec(role_box: Option<&Settings>, session: &Session) -> Command {
    let mut cmd = crate::child_start::command("incus");
    let project = role_box
        .map(|b| b.incus_project.clone())
        .unwrap_or_else(|| std::env::var("HIVED_INCUS_PROJECT").unwrap_or_default());
    let project = project.trim();
    if !project.is_empty() && project != "default" {
        cmd.args(["--project", project]);
    }
    cmd.args(["exec", &session.container]);
    cmd
}

/// The same placement as a chat turn: a chat session's shell runs on the host in
/// its worktree, a role session's in its container through `incus exec`.
fn place(
    store: &Store,
    role_box: Option<&Settings>,
    session: &Session,
    run: &CommandRun,
) -> Result<Command, SupervisorError> {
    if session.role == SessionRole::Chat {
        let mut cmd = crate::child_start::command("bash");
        cmd.args(["-c", &run.command]).env("HIVE_SNIPPET_RUN", &run.id);
        if !session.worktree.is_empty() && std::path::Path::new(&session.worktree).is_dir() {
            cmd.current_dir(&session.worktree);
        }
        return Ok(cmd);
    }
    check_container(session)?;
    let mut cmd = incus_exec(role_box, session);
    let cwd = Settings::cwd(store, session).map_err(SupervisorError::Runtime)?;
    cmd.args(["--cwd", &cwd, "--env", &format!("HIVE_SNIPPET_RUN={}", run.id), "--"]);
    cmd.args([
        // Killing the host's `incus` client leaves the command running in the
        // container, so the container enforces a safety-net limit just past hived's.
        "timeout",
        "--kill-after=10",
        &(COMMAND_TIMEOUT.as_secs() + 10).to_string(),
        "bash",
        "-c",
        &run.command,
    ]);
    Ok(cmd)
}

/// Runs `cmd` with stdout and stderr in one stream and keeps the first
/// `COMMAND_OUTPUT` bytes. Once `watch` gives a reason or `limit` is over, it calls
/// `kill` until the command is gone.
fn execute(
    mut cmd: Command,
    limit: Duration,
    mut watch: impl FnMut() -> Option<End>,
    kill: impl Fn(),
) -> Result<(String, i32, Option<End>), String> {
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let err_writer = writer.try_clone().map_err(|e| e.to_string())?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(err_writer)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot start the command: {e}"))?;
    // Drop the parent's copies of the write end (moved into `cmd`), so the
    // reader sees EOF once the command's group is gone.
    drop(cmd);
    let pid = child.id();
    // One byte past the limit tells that the output was cut.
    let out = Arc::new(Mutex::new(Vec::new()));
    let (eof, at_eof) = mpsc::channel();
    let collected = out.clone();
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut chunk = [0u8; 8192];
        // Read to EOF, dropping what is past the limit, so the command never
        // blocks on a full pipe.
        while let Ok(n @ 1..) = reader.read(&mut chunk) {
            let mut out = collected.lock().unwrap();
            let room = (COMMAND_OUTPUT as usize + 1).saturating_sub(out.len());
            out.extend_from_slice(&chunk[..n.min(room)]);
        }
        let _ = eof.send(());
    });
    let started = Instant::now();
    let mut watched: Option<Instant> = None;
    let mut ending: Option<(End, Instant)> = None;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if watched.is_none_or(|t| t.elapsed() >= WATCH) {
            let end = || (started.elapsed() >= limit).then_some(End::Timeout);
            ending = ending.or_else(|| watch().or_else(end).map(|e| (e, Instant::now())));
            // Again each time: a command may still be about to start in its container.
            if let Some((_, since)) = &ending {
                kill();
                if since.elapsed() >= END_WAIT {
                    kill_group(pid, "-KILL");
                    break child.wait().map_err(|e| e.to_string())?;
                }
            }
            watched = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if ending.is_none() {
        let timed_out = || (started.elapsed() >= limit).then_some(End::Timeout);
        ending = watch().or_else(timed_out).map(|e| (e, Instant::now()));
    }
    // A one-off shell leaves nothing behind: a job it put in the background
    // would hold the output pipe open.
    kill_group(pid, "-KILL");
    // A process that left the group may still hold the pipe: kill the run if EOF
    // does not follow right away, so neither the child nor the reader thread leaks.
    if at_eof.recv_timeout(Duration::from_millis(50)).is_err() {
        kill();
        let _ = at_eof.recv_timeout(Duration::from_secs(1));
    }
    let out = std::mem::take(&mut *out.lock().unwrap());
    let cut = out.len() > COMMAND_OUTPUT as usize;
    let mut text =
        String::from_utf8_lossy(&out[..out.len().min(COMMAND_OUTPUT as usize)]).into_owned();
    if cut {
        text.push_str("\n[output cut at 64 KiB]");
    }
    Ok((text, status.code().unwrap_or(-1), ending.map(|(end, _)| end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session(role: &str, container: &str) -> Session {
        serde_json::from_value(json!({
            "id": "s1", "project": "demo", "slice": null, "role": role,
            "container": container, "worktree": "", "command": [], "status": "idle",
            "stop_reason": null, "restart_count": 0, "created_at": 0, "updated_at": 0,
        }))
        .unwrap()
    }

    #[test]
    fn a_role_session_command_is_timed_out_inside_its_container() {
        let session = test_session("worker", "hive-w1");
        let run = CommandRun {
            id: "r1".into(),
            session_id: "s1".into(),
            snippet_id: "c".into(),
            command: "make".into(),
            started_at: 0,
        };
        let store = Store::memory().unwrap();
        store.insert_session(&session).unwrap();
        let place = || {
            let cmd = place(&store, None, &session, &run).unwrap();
            let args = cmd.get_args().map(|a| a.to_string_lossy().into_owned());
            args.collect::<Vec<_>>()
        };
        // A container from before role boxes has only /work.
        assert!(place().join(" ").contains("--cwd /work "));
        store.set_role_cwd("s1", "/srv/tree").unwrap();
        let args = place();
        assert!(args.join(" ").contains("--cwd /srv/tree --env HIVE_SNIPPET_RUN=r1 "));
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            args[at + 1..],
            ["timeout", "--kill-after=10", "310", "bash", "-c", "make"]
        );
        let settings = Settings::from_vars(
            |k| (k == "HIVED_INCUS_PROJECT").then(|| "custom-proj".into()),
            std::path::Path::new("/h"),
            "127.0.0.1:1".parse().unwrap(),
        )
        .unwrap();
        let cmd = super::place(&store, Some(&settings), &session, &run).unwrap();
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[..2], ["--project", "custom-proj"]);
    }

    #[test]
    fn a_command_over_its_limit_is_killed_and_keeps_its_output() {
        let mut cmd = crate::child_start::command("bash");
        cmd.args(["-c", "echo part; sleep 60"]).env("HIVE_SNIPPET_RUN", "limit-test");
        let session = test_session("chat", "");
        let began = Instant::now();
        let (out, _, end) =
            execute(cmd, Duration::from_millis(500), || None, || kill_run(None, &session, "limit-test")).unwrap();
        assert!(began.elapsed() < END_WAIT, "{:?}", began.elapsed());
        assert_eq!((out.as_str(), &end), ("part\n", &Some(End::Timeout)));
        assert_eq!(end.unwrap().note(), "[killed after 5 min]");
    }

    #[test]
    fn kill_run_uses_bounded_posix_scan_and_guards_pid_one() {
        assert!(KILL_RUN.contains("xargs") && KILL_RUN.contains("-gt 1") && !KILL_RUN.contains("-z"));
        let spawn = |id: &str| {
            let mut c = crate::child_start::command("bash");
            c.args(["-c", "sleep 60"]).env("HIVE_SNIPPET_RUN", id).spawn().unwrap()
        };
        let (mut victim, mut bystander) = (spawn("run-exact"), spawn("run-exact-2"));
        std::thread::sleep(Duration::from_millis(50));
        kill_run(None, &test_session("chat", ""), "run-exact");
        assert!(victim.wait().is_ok());
        assert!(bystander.try_wait().unwrap().is_none(), "prefix match must not be killed");
        let _ = (bystander.kill(), bystander.wait());
    }

    #[test]
    fn execute_records_timeout_when_process_exits_at_the_limit_between_watch_ticks() {
        let mut cmd = crate::child_start::command("bash");
        cmd.args(["-c", "sleep 0.08; exit 124"]);
        assert_eq!(execute(cmd, Duration::from_millis(50), || None, || {}).unwrap().2, Some(End::Timeout));
    }

    #[test]
    fn execute_does_not_mark_a_finished_command_timed_out_during_cleanup() {
        let mut cmd = crate::child_start::command("bash");
        cmd.args(["-c", "setsid sleep 10 & echo ok; exit 0"])
            .env("HIVE_SNIPPET_RUN", "cleanup-timing-test");
        let session = test_session("chat", "");
        let started = Instant::now();
        let limit = Duration::from_millis(200);
        let (out, code, end) = execute(
            cmd,
            limit,
            || (started.elapsed() >= limit).then_some(End::User),
            || {
                std::thread::sleep(Duration::from_millis(250));
                kill_run(None, &session, "cleanup-timing-test");
            },
        )
        .unwrap();
        assert_eq!((out.trim(), code, end), ("ok", 0, None));
    }

    #[test]
    fn finish_stores_timeout_note_and_clears_running_and_publishes_ended() {
        let sup = Arc::new(crate::supervisor::Supervisor::new(
            Arc::new(Store::memory().unwrap()),
            Arc::new(crate::incus::FakeRuntime::default()),
            crate::supervisor::RestartPolicy::default(),
        ));
        sup.store.insert_session(&test_session("chat", "")).unwrap();
        let run = sup.store.start_command("s1", "sn1", "sleep 999").unwrap().unwrap();
        finish(&sup, &run, "partial".into(), Some(-1), Some(End::Timeout));
        assert!(sup.store.running_commands(Some("s1")).unwrap().is_empty());
        let msgs = sup.store.list_chat_messages("s1").unwrap();
        assert_eq!(msgs[0].content, "partial\n[killed after 5 min]");
        assert_eq!(msgs[0].meta.as_ref().unwrap()["ended"], "timed out");
        let (_, crate::events::Start::Replay(ev), _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id())) else {
            panic!("expected replay");
        };
        assert!(ev.iter().any(|e| e.contains("\"command_ended\"") && e.contains(&run.id)));
    }

    #[test]
    fn run_quiet_discards_output_and_kills_hanging_group() {
        let mut cmd = crate::child_start::command("bash");
        cmd.args(["-c", "sleep 60 & yes"]);
        let began = Instant::now();
        run_quiet(cmd, Duration::from_millis(150));
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    }

    #[test]
    fn kill_marked_handles_leading_dash_and_bounds_retries() {
        assert!(KILL_RUN.contains("grep -lsF --") && KILL_RUN.contains("grep -qxF --"));
        let mut child = crate::child_start::command("bash");
        child.args(["-c", "sleep 60"]).env("-x", "dash-test");
        let mut child = child.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        kill_marked("-x=dash-test");
        let exited = child.try_wait().unwrap().is_some();
        if !exited {
            let _ = (child.kill(), child.wait());
        }
        assert!(exited, "kill_marked must kill processes even when mark starts with '-'");
    }
}
