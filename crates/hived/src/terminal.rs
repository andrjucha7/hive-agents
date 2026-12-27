//! Daemon-persistent terminals (M6-R4): a registry of PTYs that outlive their sockets.
use crate::chat::kill_group;
use crate::server::AppState;
use crate::tui::tui_sync::shell_cli::{self, Shell};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, oneshot, watch};

pub const MAX_TERMINALS: usize = 32;
pub const SCROLLBACK_CAP: usize = 1024 * 1024;
/// The code hived closes a terminal's socket with when its shell ended by itself after the user
/// typed. All other ends of a socket (a stop of hived, a kill, a shell that did not start) lack it.
pub const EXIT_CLOSE_CODE: u16 = 4000;
const ENDED: &str = "this terminal has ended";
const EXIT_DRAIN: Duration = Duration::from_millis(200);
/// How long a refused client gets to close its socket.
const REFUSE_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TerminalQuery {
    pub id: Option<String>,
    pub target: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct ResizeMsg {
    #[serde(rename = "type")]
    kind: String,
    cols: u16,
    rows: u16,
}

pub fn resolve_terminal_command(
    svc: &AppState,
    q: &TerminalQuery,
) -> Result<(String, Vec<String>, Option<PathBuf>), String> {
    let target = q.target.as_deref().unwrap_or("host");
    if target == "container" {
        let sid = q
            .session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "session_id required for container terminal".to_string())?;
        let (session, _) = svc.get_session(sid).map_err(|e| e.to_string())?;
        if session.role == crate::store::SessionRole::Chat {
            return Err("ordinary chats use a host terminal".into());
        }
        let cwd = crate::role_box::Settings::cwd(&svc.store, &session)?;
        let mut args = Vec::new();
        if let Some(p) = svc
            .role_box
            .as_deref()
            .map(|b| b.incus_project.as_str())
            .filter(|p| !p.is_empty() && *p != "default")
        {
            args.extend(["--project", p]);
        }
        args.extend(["exec", "-t", &session.container, "--cwd", &cwd, "--"]);
        args.extend(["bash", "-l"]);
        return Ok(("incus".into(), args.into_iter().map(String::from).collect(), None));
    }

    // Host VPS shell (either in a session's worktree or a requested workspace folder).
    let cwd = if let Some(ref sid) = q.session_id
        && !sid.is_empty()
        && let Ok((session, _)) = svc.get_session(sid)
        && !session.worktree.is_empty()
    {
        PathBuf::from(session.worktree)
    } else if let Some(ref raw_cwd) = q.cwd
        && !raw_cwd.is_empty()
    {
        hive_core::expand_user(raw_cwd)
    } else {
        hive_core::home_dir()
    };

    let valid_cwd = if cwd.is_dir() {
        Some(cwd)
    } else {
        Some(hive_core::home_dir())
    };
    Ok(("bash".into(), vec!["-l".into()], valid_cwd))
}

/// Reads the raw output of a TUI; what it returns goes to the CLI as input.
pub(crate) type Tap = Box<dyn FnMut(&[u8]) -> Option<Vec<u8>> + Send>;

/// What runs in a terminal.
#[derive(Default)]
pub(crate) struct Launch {
    /// The terminal's id; a new one if not set.
    pub id: Option<String>,
    pub prog: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub session_id: Option<String>,
    /// Set for the CLI of a session, whose whole process group ends with it.
    pub tap: Option<Tap>,
    /// A host shell, where the user can start a CLI.
    pub shell: bool,
}

/// How long a TUI gets to exit on SIGTERM before SIGKILL.
const QUIT_GRACE: Duration = Duration::from_secs(5);

struct Live {
    scrollback: String,
    /// Live output; `None` once the shell has ended.
    tx: Option<broadcast::Sender<String>>,
    /// The user ended the shell: see `EXIT_CLOSE_CODE`.
    exited: bool,
}

pub struct Terminal {
    id: String,
    title: String,
    cwd: String,
    session_id: Option<String>,
    created_at: i64,
    live: Mutex<Live>,
    writer: tokio::sync::Mutex<pty_process::OwnedWritePty>,
    /// True once a client sent a key.
    typed: AtomicBool,
    kill_tx: Mutex<Option<oneshot::Sender<()>>>,
    /// Stops the reader on kill, so a background job holding the PTY cannot keep it open.
    stopped: tokio::sync::Notify,
    /// The process group of a session's CLI; `None` for a shell.
    pub(crate) group: Option<u32>,
    /// Set for a host shell: the CLI that the user runs in it.
    pub(crate) shell: Option<Shell>,
    /// The process of a host shell.
    shell_pid: Option<u32>,
    /// True once the process, and a TUI's group, has ended.
    ended: watch::Receiver<bool>,
}

impl Terminal {
    fn prepare_launch(svc: &AppState, q: &TerminalQuery) -> Result<Launch, String> {
        let (prog, args, cwd) = resolve_terminal_command(svc, q)?;
        let session_id = q.session_id.clone().filter(|s| !s.is_empty());
        let shell = prog != "incus";
        Ok(Launch {
            env: if shell { shell_cli::shell_env() } else { Vec::new() },
            shell,
            prog,
            args,
            cwd,
            session_id,
            ..Launch::default()
        })
    }

    fn start(launch: Launch, cols: Option<u16>, rows: Option<u16>) -> Result<Arc<Self>, String> {
        let Launch {
            id,
            prog,
            args,
            cwd,
            env,
            session_id,
            mut tap,
            shell,
        } = launch;
        let (pty, pts) = pty_process::open().map_err(|_| "cannot open PTY".to_string())?;
        let cols = cols.unwrap_or(120).clamp(20, 400);
        let rows = rows.unwrap_or(36).clamp(5, 200);
        let _ = pty.resize(pty_process::Size::new(rows, cols));
        let mut cmd = crate::child_start::pty_command(&prog)
            .args(&args)
            .envs(env)
            .env("TERM", "xterm-256color");
        if let Some(dir) = &cwd {
            cmd = cmd.current_dir(dir);
        }
        let mut child = cmd
            .spawn(pts)
            .map_err(|_| format!("failed to spawn {prog}"))?;
        let (mut reader, writer) = pty.into_split();
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let (ended_tx, ended) = watch::channel(false);
        let group = child.id().filter(|_| tap.is_some());
        let shell_pid = child.id().filter(|_| shell);
        let shell = shell_pid.map(Shell::new);
        let title = match cwd.as_deref().and_then(|p| p.file_name()) {
            Some(name) => name.to_string_lossy().into_owned(),
            None if prog == "incus" => "container".into(),
            None => "/".into(),
        };
        // In a container: the folder that `incus exec` starts in.
        let inside = args.iter().skip_while(|a| *a != "--cwd").nth(1).cloned();
        let cwd_text = cwd.map(|p| p.display().to_string()).or(inside).unwrap_or_else(|| "/".into());
        let term = Arc::new(Self {
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            title,
            cwd: cwd_text,
            session_id,
            created_at: crate::store::unix_now(),
            live: Mutex::new(Live {
                scrollback: String::new(),
                tx: Some(broadcast::channel(1024).0),
                exited: false,
            }),
            writer: tokio::sync::Mutex::new(writer),
            typed: AtomicBool::new(false),
            kill_tx: Mutex::new(Some(kill_tx)),
            stopped: tokio::sync::Notify::new(),
            group,
            shell,
            shell_pid,
            ended,
        });
        let waiter = tokio::spawn(async move {
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                _ = kill_rx => {
                    if let Some(group) = group {
                        let _ = tokio::task::spawn_blocking(move || kill_group(group, "-TERM")).await;
                        let _ = tokio::time::timeout(QUIT_GRACE, child.wait()).await;
                    }
                    let _ = child.kill().await;
                    None
                }
            };
            // What the CLI started must not outlive it.
            if let Some(group) = group {
                let _ = tokio::task::spawn_blocking(move || kill_group(group, "-KILL")).await;
            }
            let _ = ended_tx.send(true);
            code
        });
        let t = term.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let mut pending = Vec::new();
            let mut waiter = waiter;
            // Once the shell exits, read what is left for a moment: a background job
            // may hold the PTY open, so EOF may never come.
            let mut exit: Option<Option<i32>> = None;
            let mut drain_until = tokio::time::Instant::now() + Duration::from_secs(1 << 30);
            loop {
                let n = tokio::select! {
                    r = reader.read(&mut buf) => match r {
                        Ok(n) if n > 0 => n,
                        _ => break,
                    },
                    () = t.stopped.notified() => break,
                    c = &mut waiter, if exit.is_none() => {
                        exit = Some(c.ok().flatten());
                        drain_until = tokio::time::Instant::now() + EXIT_DRAIN;
                        continue;
                    }
                    () = tokio::time::sleep_until(drain_until) => break,
                };
                let answer = match (&mut tap, &t.shell) {
                    (Some(tap), _) => tap(&buf[..n]),
                    (None, Some(shell)) => shell.output(&buf[..n]),
                    _ => None,
                };
                if let Some(answer) = answer {
                    // Not awaited: a CLI that does not read its input must not stop its output.
                    let t = t.clone();
                    tokio::spawn(async move { t.writer.lock().await.write_all(&answer).await });
                }
                t.push(&decode_utf8(&mut pending, &buf[..n]));
            }
            drop(reader);
            let code = match exit {
                Some(code) => code,
                None => waiter.await.ok().flatten(),
            };
            // A kill or a signal gives no code.
            let exited = code.is_some() && t.group.is_none() && t.typed.load(Ordering::Relaxed);
            let code = code.map_or_else(String::new, |c| format!(" with code {c}"));
            let line = format!("\r\n[process exited{code}]\r\n");
            // One lock: an attach sees either the live terminal or the exit line, not both.
            let mut live = t.live.lock().unwrap();
            live.scrollback.push_str(&line);
            live.exited = exited;
            if let Some(tx) = live.tx.take() {
                let _ = tx.send(line);
            }
        });
        Ok(term)
    }

    /// Appends output to the scrollback and sends it live, under one lock so
    /// an attach never sees a gap or a duplicate.
    fn push(&self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let mut live = self.live.lock().unwrap();
        live.scrollback.push_str(chunk);
        trim_scrollback(&mut live.scrollback, SCROLLBACK_CAP);
        if let Some(tx) = &live.tx {
            let _ = tx.send(chunk.to_string());
        }
    }

    /// Ends the process: a shell at once, a TUI with a quit first.
    pub(crate) fn kill(&self) {
        if let Some(tx) = self.kill_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        // A TUI that quits still writes, and blocks if nobody reads.
        if self.group.is_none() {
            self.stopped.notify_one();
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The session that the terminal was opened for.
    pub(crate) fn opened_for(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub(crate) fn has_ended(&self) -> bool {
        *self.ended.borrow()
    }

    /// Waits until the process has ended.
    pub(crate) async fn ended(&self) {
        let _ = self.ended.clone().wait_for(|ended| *ended).await;
    }

    fn info(&self) -> serde_json::Value {
        json!({
            "id": self.id,
            "title": self.title,
            "cwd": self.cwd,
            "session_id": self.session_id,
            "shell_cli": self.shell.as_ref().map(|s| s.json(&self.id)),
            "tui": self.group.is_some(),
            "alive": self.live.lock().unwrap().tx.is_some(),
            "created_at": self.created_at,
        })
    }
}

/// Decodes PTY bytes, keeping an incomplete UTF-8 tail for the next read.
pub fn decode_utf8(pending: &mut Vec<u8>, data: &[u8]) -> String {
    pending.extend_from_slice(data);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                out.push_str(s);
                pending.clear();
                return out;
            }
            Err(e) => {
                let good = e.valid_up_to();
                out.push_str(std::str::from_utf8(&pending[..good]).unwrap_or_default());
                match e.error_len() {
                    None => {
                        pending.drain(..good);
                        return out;
                    }
                    Some(bad) => {
                        out.push('\u{FFFD}');
                        pending.drain(..good + bad);
                    }
                }
            }
        }
    }
}

/// Drops the oldest text so `s` fits `cap` bytes, cutting on a char boundary.
pub fn trim_scrollback(s: &mut String, cap: usize) {
    if s.len() <= cap {
        return;
    }
    let mut cut = s.len() - cap;
    while !s.is_char_boundary(cut) {
        cut += 1;
    }
    s.drain(..cut);
}

/// The folder in which a process is now.
pub fn folder_of(pid: u32) -> Result<PathBuf, String> {
    let dir = std::fs::read_link(format!("/proc/{pid}/cwd")).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "the shell runs as another user: its folder cannot be read".to_string(),
        std::io::ErrorKind::NotFound => ENDED.to_string(),
        _ => format!("the folder of the shell cannot be read: {e}"),
    })?;
    // Linux still names a folder that was deleted.
    if dir.is_dir() { Ok(dir) } else { Err("the folder of the shell no longer exists".into()) }
}

/// The last `lines` lines of terminal text with ANSI escapes and control bytes removed.
pub fn plain_tail(text: &str, lines: usize) -> String {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]|[\x00-\x08\x0b-\x1f\x7f]",
        )
        .unwrap()
    });
    let clean = ANSI.replace_all(text, "");
    let all: Vec<&str> = clean.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[derive(Default)]
pub struct Registry {
    terminals: Mutex<Vec<Arc<Terminal>>>,
    /// Whether a task looks for CLIs in the shells. Changes only under the lock of `terminals`.
    watched: AtomicBool,
    /// The places of short-lived terminals. Grows only under the lock of `terminals`.
    short_lived: AtomicUsize,
}

/// The place of a short-lived terminal under `MAX_TERMINALS`; dropping it frees the place.
struct Place(Arc<Registry>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.short_lived.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Registry {
    /// How many terminals still run a shell.
    pub fn open(&self) -> usize {
        let all = self.terminals.lock().unwrap();
        all.iter().filter(|t| t.live.lock().unwrap().tx.is_some()).count()
            + self.short_lived.load(Ordering::Relaxed)
    }

    /// The host shells that run. Without one, the watch is over.
    pub(crate) fn shells(&self) -> Vec<Arc<Terminal>> {
        let all = self.terminals.lock().unwrap();
        let runs = |t: &&Arc<Terminal>| t.shell.is_some() && !t.has_ended();
        let shells: Vec<_> = all.iter().filter(runs).cloned().collect();
        if shells.is_empty() {
            self.watched.store(false, Ordering::Relaxed);
        }
        shells
    }

    /// Starts a session's CLI in place of the ended one that the session had before.
    pub(crate) fn start_tui(
        &self,
        launch: Launch,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Arc<Terminal>, String> {
        let mut all = self.terminals.lock().unwrap();
        all.retain(|t| t.group.is_none() || t.session_id != launch.session_id);
        self.check_room(&mut all)?;
        let term = Terminal::start(launch, cols, rows)?;
        all.push(term.clone());
        Ok(term)
    }

    pub(crate) fn remove(&self, id: &str) {
        self.terminals.lock().unwrap().retain(|t| t.id != id);
    }

    /// Fails if registered and short-lived terminals take all places. An ended TUI makes room.
    fn check_room(&self, all: &mut Vec<Arc<Terminal>>) -> Result<(), String> {
        let short_lived = self.short_lived.load(Ordering::Relaxed);
        if all.len() + short_lived >= MAX_TERMINALS
            && let Some(pos) = all.iter().position(|t| t.group.is_some() && *t.ended.borrow())
        {
            all.remove(pos);
        }
        if all.len() + short_lived >= MAX_TERMINALS {
            return Err(format!("at most {MAX_TERMINALS} terminals"));
        }
        Ok(())
    }

    /// Takes the place of a short-lived terminal before it starts.
    fn reserve(self: &Arc<Self>) -> Result<Place, String> {
        let mut all = self.terminals.lock().unwrap();
        self.check_room(&mut all)?;
        self.short_lived.fetch_add(1, Ordering::Relaxed);
        Ok(Place(self.clone()))
    }

    fn get(&self, id: &str) -> Option<Arc<Terminal>> {
        self.terminals
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == id)
            .cloned()
    }
}

/// The terminal routes, each with `registry`. Merged into the protected router.
pub fn routes(registry: Arc<Registry>) -> Router<AppState> {
    Router::new()
        .route("/api/terminals", get(list_terminals).post(create_terminal))
        .route(
            "/api/terminals/{id}",
            axum::routing::delete(delete_terminal),
        )
        .route("/api/terminals/{id}/output", get(terminal_output))
        .route("/api/terminals/{id}/cwd", get(terminal_cwd))
        .route("/api/ws/terminal", get(ws_terminal))
        .layer(Extension(registry))
}

type Reg = Extension<Arc<Registry>>;

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

async fn list_terminals(Extension(reg): Reg) -> Json<serde_json::Value> {
    let all: Vec<_> = reg
        .terminals
        .lock()
        .unwrap()
        .iter()
        .map(|t| t.info())
        .collect();
    Json(json!({ "terminals": all }))
}

async fn create_terminal(
    State(svc): State<AppState>,
    Extension(reg): Reg,
    Json(q): Json<TerminalQuery>,
) -> Response {
    if let Err(e) = reg.check_room(&mut reg.terminals.lock().unwrap()) {
        return error(StatusCode::TOO_MANY_REQUESTS, &e);
    }
    let (svc2, q2) = (svc.clone(), q.clone());
    let launch = match tokio::task::spawn_blocking(move || Terminal::prepare_launch(&svc2, &q2)).await {
        Ok(Ok(l)) => l,
        Ok(Err(e)) => return error(StatusCode::BAD_REQUEST, &e),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mut all = reg.terminals.lock().unwrap();
    if let Err(e) = reg.check_room(&mut all) {
        return error(StatusCode::TOO_MANY_REQUESTS, &e);
    }
    let term = match Terminal::start(launch, q.cols, q.rows) {
        Ok(t) => t,
        Err(e) => return error(StatusCode::BAD_REQUEST, &e),
    };
    all.push(term.clone());
    if term.shell.is_some() && !reg.watched.swap(true, Ordering::Relaxed) {
        shell_cli::watch(svc.clone());
    }
    Json(term.info()).into_response()
}

async fn delete_terminal(Extension(reg): Reg, Path(id): Path<String>) -> Response {
    let mut all = reg.terminals.lock().unwrap();
    let Some(pos) = all.iter().position(|t| t.id == id) else {
        return error(StatusCode::NOT_FOUND, "no such terminal");
    };
    if all[pos].group.is_some() && !*all[pos].ended.borrow() {
        let msg = "this terminal runs a session's CLI: close it in the session";
        return error(StatusCode::CONFLICT, msg);
    }
    all.remove(pos).kill();
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct OutputQuery {
    lines: Option<usize>,
}

async fn terminal_output(
    Extension(reg): Reg,
    Path(id): Path<String>,
    Query(q): Query<OutputQuery>,
) -> Response {
    let Some(term) = reg.get(&id) else {
        return error(StatusCode::NOT_FOUND, "no such terminal");
    };
    let text = term.live.lock().unwrap().scrollback.clone();
    let body = plain_tail(&text, q.lines.unwrap_or(200).clamp(1, 100_000));
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

/// The folder in which the shell itself is now, also after `cd` (M6-R196).
async fn terminal_cwd(Extension(reg): Reg, Path(id): Path<String>) -> Response {
    let Some(term) = reg.get(&id) else {
        return error(StatusCode::NOT_FOUND, "no such terminal");
    };
    let Some(pid) = term.shell_pid else {
        return error(StatusCode::BAD_REQUEST, "this terminal is not a shell on this machine");
    };
    if term.has_ended() {
        return error(StatusCode::CONFLICT, ENDED);
    }
    let found = match tokio::task::spawn_blocking(move || folder_of(pid)).await {
        Ok(found) => found,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    // Checked again after the read: once the shell has ended, its pid can be of another process.
    if term.has_ended() {
        return error(StatusCode::CONFLICT, ENDED);
    }
    match found {
        Ok(dir) => Json(json!({ "cwd": dir.to_string_lossy() })).into_response(),
        Err(e) => error(StatusCode::CONFLICT, &e),
    }
}

async fn ws_terminal(
    ws: WebSocketUpgrade,
    State(svc): State<AppState>,
    Extension(reg): Reg,
    headers: HeaderMap,
    cf_exp: Option<Extension<crate::server::CfAccessExp>>,
    Query(q): Query<TerminalQuery>,
) -> Response {
    let ended = crate::server::sign_in_ended(&svc, &headers, cf_exp.map(|Extension(e)| e));
    ws.on_upgrade(move |socket| handle_terminal_ws(socket, svc, reg, q, ended))
}

/// Starts a terminal that ends with its socket, with the place that it takes.
async fn start_short_lived(
    svc: AppState,
    reg: &Arc<Registry>,
    q: TerminalQuery,
) -> Result<(Place, Arc<Terminal>), String> {
    let place = reg.reserve()?;
    let (cols, rows) = (q.cols, q.rows);
    let launch = tokio::task::spawn_blocking(move || Terminal::prepare_launch(&svc, &q))
        .await
        .map_err(|e| e.to_string())??;
    Ok((place, Terminal::start(launch, cols, rows)?))
}

/// Tells the client why it gets no terminal, then closes the socket.
async fn refuse(mut socket: WebSocket, why: &str) {
    let clean: String = why.chars().filter(|c| !c.is_control()).collect();
    let msg = format!("\r\n[hive terminal error: {clean}]\r\n");
    let _ = tokio::time::timeout(REFUSE_GRACE, async {
        let _ = socket.send(Message::Text(msg.into())).await;
        let _ = socket.send(Message::Close(None)).await;
        // Input left unread would reset the connection, and the client could lose the message.
        for _ in 0..64 {
            match socket.recv().await {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
}

async fn handle_terminal_ws(
    socket: WebSocket,
    svc: AppState,
    reg: Arc<Registry>,
    q: TerminalQuery,
    signed_out: impl Future<Output = ()> + Send,
) {
    let Some(id) = q.id.as_deref().filter(|s| !s.is_empty()) else {
        // Without an id: an ephemeral terminal that ends with its socket.
        match start_short_lived(svc, &reg, q).await {
            Ok((_place, term)) => {
                tokio::select! {
                    () = signed_out => {}
                    () = pump(socket, &term) => {}
                }
                term.kill();
                term.ended().await;
            }
            Err(e) => refuse(socket, &e).await,
        }
        return;
    };
    match reg.get(id) {
        Some(term) => tokio::select! {
            () = signed_out => {}
            () = pump(socket, &term) => {}
        },
        None => refuse(socket, "no such terminal").await,
    }
}

/// Sends the scrollback, then live output; forwards input and resizes.
async fn pump(socket: WebSocket, term: &Arc<Terminal>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    // Snapshot and subscribe under the lock that `push` holds: no gap, no duplicate.
    let (scrollback, live) = {
        let l = term.live.lock().unwrap();
        (l.scrollback.clone(), l.tx.as_ref().map(|t| t.subscribe()))
    };
    let ended = term.clone();
    // Ends with this function, also when that is dropped.
    let mut out_task = tokio::task::JoinSet::new();
    out_task.spawn(async move {
        if !scrollback.is_empty() && ws_tx.send(Message::Text(scrollback.into())).await.is_err() {
            return;
        }
        if let Some(mut live) = live {
            loop {
                let chunk = match live.recv().await {
                    Ok(chunk) => chunk,
                    // A client that falls behind skips what it missed; the scrollback keeps it.
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if ws_tx.send(Message::Text(chunk.into())).await.is_err() {
                    return;
                }
            }
        }
        let frame = ended.live.lock().unwrap().exited.then(|| CloseFrame {
            code: EXIT_CLOSE_CODE,
            reason: "exited".into(),
        });
        let _ = ws_tx.send(Message::Close(frame)).await;
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        let bytes = match msg {
            Message::Text(txt) => {
                if txt.starts_with('{')
                    && let Ok(r) = serde_json::from_str::<ResizeMsg>(&txt)
                    && r.kind == "resize"
                {
                    let size = pty_process::Size::new(r.rows.clamp(5, 200), r.cols.clamp(20, 400));
                    let _ = term.writer.lock().await.resize(size);
                    continue;
                }
                txt.as_bytes().to_vec()
            }
            Message::Binary(bin) => bin.to_vec(),
            Message::Close(_) => break,
            _ => continue,
        };
        term.typed.store(true, Ordering::Relaxed);
        // It fails once the shell has ended: `out_task` then still tells the client how.
        let _ = term.writer.lock().await.write_all(&bytes).await;
    }
}
