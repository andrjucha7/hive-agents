//! How `hive` in a role container runs on the host (M6-R191): the container reaches one route
//! on a Unix socket, hived checks the token of its session and runs `hive rpc`. The rules are
//! in `bin/hive` only. docs/role-containers.md has the whole way.

use crate::founder_notes;
use crate::hive_round::{agents, is_live, queen_of};
use crate::passkey::hash_token;
use crate::role_box::{Settings, main_checkout};
use crate::role_preview;
use crate::round_watch;
use crate::server::{AppState, extract_request_token, unauthorized};
use crate::supervisor::StartSessionRequest;
use crate::store::{Session, SessionRole, SessionStatus, Store, StoreResult, unix_now};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::Semaphore;

/// The version of a request, as `RPC_V` in `bin/hive`.
const V: u64 = 1;
const PREFIX: &str = "hive_role_";
const MAX_BODY: usize = 64 * 1024;
const MAX_RPC_LINE: usize = 512 * 1024;
const CONFIG_TIMEOUT: Duration = Duration::from_secs(20);
/// The end of a command that goes on after its caller has gone.
pub(crate) const MAX_RUN: Duration = Duration::from_secs(600);

/// The token of one start of a role container. It is never printed.
#[derive(Clone)]
pub struct SessionToken(String);

impl std::fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionToken(…)")
    }
}

impl SessionToken {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// Who a token belongs to.
pub(crate) struct Caller {
    pub session: String,
    pub project: String,
    pub role: SessionRole,
    pub slice: Option<String>,
    pub worktree: String,
}

type LockMap = HashMap<(usize, String), std::sync::Weak<Mutex<()>>>;

/// One message at a time per project, so two calls do not wake one session at once while other projects go on.
fn deliver_lock(svc: &AppState, project: &str) -> Arc<Mutex<()>> {
    static LOCKS: std::sync::OnceLock<Mutex<LockMap>> = std::sync::OnceLock::new();
    let key = (std::ptr::from_ref(svc.as_ref()) as usize, hive_core::slug(project));
    let mut map = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.strong_count() > 0);
    if let Some(lock) = map.get(&key).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    map.insert(key, Arc::downgrade(&lock));
    lock
}

fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS role_tokens (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           token_hash TEXT NOT NULL UNIQUE, project TEXT NOT NULL, role TEXT NOT NULL,
           slice TEXT, created_at INTEGER NOT NULL);",
    )
}

impl Store {
    /// A new token for the session; its older one ends. Only the hash is stored.
    pub(crate) fn issue_role_token(&self, s: &Session) -> Result<SessionToken, String> {
        let mut bytes = [0u8; 32];
        SystemRandom::new().fill(&mut bytes).map_err(|_| "no random bytes from the system")?;
        let token = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
        let sql = "INSERT OR REPLACE INTO role_tokens VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
        let row = params![s.id, hash_token(&token), s.project, s.role.as_str(), s.slice, unix_now()];
        self.with_conn(|c| ensure(c).and_then(|()| c.execute(sql, row)))
            .map_err(|e| format!("cannot store the session token: {e}"))?;
        Ok(SessionToken(token))
    }

    pub(crate) fn revoke_role_token(&self, session: &str) -> StoreResult<()> {
        let sql = "DELETE FROM role_tokens WHERE session_id = ?1";
        self.with_conn(|c| ensure(c).and_then(|()| c.execute(sql, [session]).map(|_| ())))
    }

    /// The token must be the session's last one, and the session must not have ended.
    fn role_caller(&self, token: &str) -> StoreResult<Option<Caller>> {
        let sql = "SELECT t.session_id, t.project, t.role, t.slice, s.worktree
                   FROM role_tokens t JOIN sessions s ON s.id = t.session_id WHERE t.token_hash = ?1
                   AND s.status IN ('starting', 'running', 'idle')";
        self.with_conn(|c| {
            let row = c.query_row(sql, [hash_token(token)], |r| {
                let role = SessionRole::parse(&r.get::<_, String>(2)?);
                Ok(role.map(|role| {
                    Ok(Caller { session: r.get(0)?, project: r.get(1)?, role, slice: r.get(3)?, worktree: r.get(4)? })
                }))
            });
            match row {
                Err(rusqlite::Error::SqliteFailure(_, Some(m))) if m.contains("no such table") => Ok(None),
                other => other.optional()?.flatten().transpose(),
            }
        })
    }
}

/// Around the normal API: a role token opens nothing there, whatever hived asks of others.
pub(crate) async fn refuse_token(req: Request, next: Next) -> Response {
    if extract_request_token(req.headers()).is_some_and(|t| t.starts_with(PREFIX)) {
        return unauthorized("a role token works only for hive in its container");
    }
    next.run(req).await
}

#[derive(Debug, Clone)]
pub struct Limits {
    /// Requests of one session.
    pub per_minute: u32,
    /// For one call, with the wake of a sleeping session.
    pub call: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { per_minute: 30, call: Duration::from_secs(120) }
    }
}

#[derive(Clone)]
struct Api {
    svc: AppState,
    limits: Limits,
    /// By session (or "" for unauthenticated callers): the start of its minute and requests since then.
    seen: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
    inflight: Arc<Semaphore>,
}

/// The only route on the role socket. It is not on the normal listener: there it would be
/// behind Cloudflare Access and passkeys, which a container does not have.
pub fn router(svc: AppState, limits: Limits) -> Router {
    let api = Api {
        svc,
        limits,
        seen: Arc::default(),
        inflight: Arc::new(Semaphore::new(8)),
    };
    Router::new()
        .route("/api/role/hive", post(call))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(api)
}

/// Makes the socket in a folder that only hived's user can enter.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        let msg = format!("another hived serves {}", path.display());
        return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, msg));
    }
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        if dir.symlink_metadata()?.file_type().is_symlink() {
            return Err(std::io::Error::other(format!("{} is a symlink", dir.display())));
        }
        std::fs::set_permissions(dir, PermissionsExt::from_mode(0o700))?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o600))?;
    Ok(listener)
}

#[derive(Serialize, Deserialize)]
struct Call {
    cmd: String,
    args: Vec<String>,
    /// Contents of files by name: a container sends no path.
    #[serde(default)]
    texts: BTreeMap<String, String>,
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

async fn call(State(api): State<Api>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Response {
    let Ok(permit) = api.inflight.clone().try_acquire_owned() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "too many hive commands at once: try again");
    };
    let token = extract_request_token(&headers).unwrap_or_default();
    let bad = || {
        if !api.may_call("") {
            return error(StatusCode::TOO_MANY_REQUESTS, "too many hive commands: wait a minute");
        }
        unauthorized("the token of this session is not valid: restart the session in Hive")
    };
    if !token.starts_with(PREFIX) {
        return bad();
    }
    let store = api.svc.store.clone();
    let who = match tokio::task::spawn_blocking(move || store.role_caller(&token)).await {
        Ok(Ok(Some(who))) => who,
        Ok(Ok(None)) => return bad(),
        _ => return error(StatusCode::INTERNAL_SERVER_ERROR, "hived cannot check the session token"),
    };
    if !api.may_call(&who.session) {
        return error(StatusCode::TOO_MANY_REQUESTS, "too many hive commands: wait a minute");
    }
    let body = match body {
        Ok(b) => b,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error(e.status(), "too long: a hive command from a container may have 64 KiB");
        }
        Err(e) => return error(e.status(), e.body_text()),
    };
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("not a hive request: {e}")),
    };
    if req["v"] != V {
        let msg = "the hive in this container does not fit the host's hived: rebuild the role image \
                   (docs/role-image.md) and restart the session";
        return error(StatusCode::BAD_REQUEST, msg);
    }
    let req: Call = match serde_json::from_value(req) {
        Ok(c) => c,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("not a hive request: {e}")),
    };
    // In a task of its own: a container that dies or waits too long must not leave the command
    // half done.
    let limit = api.limits.call;
    let running = api.svc.hive_calls.clone();
    let task = tokio::spawn(async move {
        let _permit = permit;
        let done = tokio::time::timeout(
            MAX_RUN,
            hive_on_host_tracked(&api.svc, who.role.as_str(), Arc::new(who), None, &[], &json!(req), running),
        )
        .await;
        done.unwrap_or_else(|_| Err("hive on the host took too long and was stopped".into()))
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(Ok(answer))) => Json(answer).into_response(),
        Ok(Ok(Err(e))) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "hive on the host took too long; check before you repeat it"),
    }
}

impl Api {
    fn may_call(&self, session: &str) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, (since, _)| since.elapsed() < Duration::from_secs(60));
        let (_, n) = seen.entry(session.into()).or_insert((Instant::now(), 0));
        *n += 1;
        *n <= self.limits.per_minute
    }
}

/// `hive` in the main checkout `main`, without the variables of a session around hived.
pub(crate) fn hive_in(main: &Path) -> std::process::Command {
    let hive = hive_core::which("hive").unwrap_or_else(|| "hive".into());
    let mut cmd = crate::child_start::command(hive);
    for k in ["HIVE_ROLE", "HIVE_SLICE", "HIVE_PROJECT", "HIVE_RUNNER", "HIVE_CONFIG", "HC_TERMINAL_ID"] {
        cmd.env_remove(k);
    }
    cmd.current_dir(main).env("HIVE_MAIN", main);
    cmd
}

fn hive_rpc(settings: &Settings, main: &Path) -> std::process::Command {
    let mut cmd = hive_in(main);
    cmd.arg("rpc").env("HIVE_HOME", &settings.hive_home);
    cmd
}

/// Writes the settings that `hive` and its hooks read in a container of the project.
pub(crate) fn write_config(settings: &Settings, main: &Path) -> Result<(), String> {
    let mut cmd = hive_rpc(settings, main);
    cmd.arg("--config");
    let out = hive_core::run_command_with_timeout(cmd, Some(CONFIG_TIMEOUT)).map_err(|e| e.to_string())?;
    let ok = out.status_code == 0 && !out.timed_out;
    ok.then_some(()).ok_or_else(|| out.stderr.trim().to_string())
}

/// Runs `hive rpc` with `args` on the host. While it runs, it can ask hived for what `reply` does.
pub(crate) async fn hive_on_host(
    svc: &AppState,
    who: Arc<Caller>,
    args: &[&str],
    req: &Value,
) -> Result<Value, String> {
    hive_on_host_tracked(svc, who.role.as_str(), who, None, args, req, svc.hive_calls.clone()).await
}

/// A command that the signed-in founder gives in the app, in a container round. `hive` sees the role
/// `founder`, which no token of a session has; what it asks of hived is what a Queen may ask.
pub(crate) async fn founder_on_host(svc: &AppState, project: &str, main: &Path, cmd: &str, args: &[String]) -> Result<Value, String> {
    let who = Caller { session: "founder".into(), project: project.into(), role: SessionRole::Queen, slice: None, worktree: String::new() };
    let req = json!(Call { cmd: cmd.into(), args: args.into(), texts: BTreeMap::new() });
    let run = hive_on_host_tracked(svc, "founder", Arc::new(who), Some(main.to_path_buf()), &[], &req, svc.hive_calls.clone());
    tokio::time::timeout(MAX_RUN, run).await.map_err(|_| "hive on the host took too long and was stopped")?
}

/// `role`: as `hive` sees it. `main`: already validated main checkout (if any).
async fn hive_on_host_tracked(
    svc: &AppState,
    role: &str,
    who: Arc<Caller>,
    main: Option<PathBuf>,
    args: &[&str],
    req: &Value,
    _running: Arc<()>,
) -> Result<Value, String> {
    let settings = svc.role_box.clone().ok_or("hived has no settings for role containers")?;
    let (store, w) = (svc.store.clone(), who.clone());
    let main = match main {
        Some(m) => m,
        None => tokio::task::spawn_blocking(move || main_checkout(&store, &w.project, Path::new(&w.worktree), None))
            .await.map_err(|e| e.to_string())??,
    };

    let mut cmd = hive_rpc(&settings, &main);
    cmd.args(args).env("HIVE_PROJECT", &who.project).env("HIVE_ROLE", role);
    if let Some(slice) = &who.slice {
        cmd.env("HIVE_SLICE", slice);
    }
    struct KillGroup(Option<u32>);
    impl Drop for KillGroup {
        fn drop(&mut self) {
            if let Some(pid) = self.0 {
                crate::chat::kill_group(pid, "-KILL");
            }
        }
    }
    let broken = |e: std::io::Error| format!("hive on the host failed: {e}");
    let mut child = tokio::process::Command::from(cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(broken)?;
    let mut group = KillGroup(child.id());
    let mut input = child.stdin.take().ok_or("hive on the host has no input")?;
    let output = child.stdout.take().ok_or("hive on the host has no output")?;
    input.write_all(format!("{req}\n").as_bytes()).await.map_err(broken)?;
    let mut reader = BufReader::new(output);
    let mut buf = Vec::new();
    while read_line_limited(&mut reader, &mut buf).await.map_err(broken)? {
        let line = std::str::from_utf8(&buf).map_err(|_| "hive on the host gave no valid answer")?;
        let msg: Value = serde_json::from_str(line).map_err(|_| "hive on the host gave no valid answer")?;
        if !msg["code"].is_null() {
            let _ = child.wait().await;
            group.0 = None;
            return Ok(msg);
        }
        let (sup, w) = (svc.clone(), who.clone());
        let answer = tokio::task::spawn_blocking(move || reply(&sup, &w, &msg));
        let answer = answer.await.unwrap_or_else(|e| json!({ "error": e.to_string() }));
        input.write_all(format!("{answer}\n").as_bytes()).await.map_err(broken)?;
    }
    Err("hive on the host gave no answer: is it as new as hived?".into())
}

async fn read_line_limited<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    buf.clear();
    let n = r.take((MAX_RPC_LINE + 1) as u64).read_until(b'\n', buf).await?;
    if n > MAX_RPC_LINE {
        return Err(std::io::Error::other("hive on the host wrote too much"));
    }
    Ok(n > 0)
}

/// The answer to a line of `hive rpc`; `cmd_rpc` in `bin/hive` lists them.
fn reply(svc: &AppState, who: &Caller, msg: &Value) -> Value {
    if let Some(text) = msg["prompt"].as_str() {
        if who.role != SessionRole::Queen && msg["to"]["role"] != "queen" {
            return json!({ "sent": false, "error": "only the Queen can message a slice" });
        }
        let lock = deliver_lock(svc, &who.project);
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        return json!({ "sent": deliver(svc, &who.project, &msg["to"], text, msg["once"] == true) });
    }
    if let Some(answer) = round_watch::reply(svc, who, msg).or_else(|| role_preview::reply(svc, who, msg)) {
        return answer;
    }
    if let Some(answer) = founder_notes::reply(svc, &who.project, who.role, who.slice.as_deref(), msg) {
        return answer;
    }
    let answer = if let Some(slice) = msg["stop_worker"].as_str() {
        if who.role != SessionRole::Queen {
            Err("only the Queen stops a worker".into())
        } else {
            stop_role(svc, &who.project, slice, SessionRole::Worker).map(|()| json!({ "stopped": true }))
        }
    } else if let Some(slice) = msg["stop_guard"].as_str() {
        if who.role != SessionRole::Queen {
            Err("only the Queen stops a guard".into())
        } else {
            stop_role(svc, &who.project, slice, SessionRole::Guard).map(|()| json!({ "stopped": true }))
        }
    } else if msg["start"].is_object() {
        start_role(svc, who, &msg["start"])
    } else {
        agents(svc, &who.project).map_err(|e| e.to_string()).map(|all| {
            let live = all.iter().filter(|s| s.slice.is_some() && s.role != SessionRole::Queen && is_live(s));
            let line = |s: &Session| json!({"slice": s.slice, "role": s.role.as_str(), "status": s.status.as_str()});
            json!({ "sessions": live.map(line).collect::<Vec<_>>() })
        })
    };
    answer.unwrap_or_else(|e| json!({ "error": e }))
}

/// Starts the worker or guard of a slice, with the CLI, model and effort of the project's role
/// settings, and gives it its first prompt. A start that fails leaves no live session.
fn start_role(svc: &AppState, who: &Caller, req: &Value) -> Result<Value, String> {
    let (Some(slice), Some(tree), Some(prompt)) =
        (req["slice"].as_str(), req["worktree"].as_str(), req["prompt"].as_str())
    else {
        return Err("a start needs a slice, a worktree and a prompt".into());
    };
    let role = match req["role"].as_str() {
        Some("worker") => SessionRole::Worker,
        Some("guard") => SessionRole::Guard,
        _ => return Err("a start needs the role worker or guard".into()),
    };
    if who.role != SessionRole::Queen {
        return Err("only the Queen starts a worker or guard".into());
    }
    if role == SessionRole::Guard {
        stop_role(svc, &who.project, slice, SessionRole::Worker).map_err(|e| format!("cannot stop the worker of {slice}: {e}"))?;
    }
    let before: std::collections::HashSet<String> = agents(svc, &who.project)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let started = svc.start_session(StartSessionRequest {
        project: who.project.clone(),
        slice: Some(slice.into()),
        role,
        worktree: tree.into(),
        command: vec![],
        env: Default::default(),
        cli: None,
        model: None,
        effort: None,
        // The container is the sandbox, as for the Queen (M6-R14).
        permission_mode: Some("full".into()),
    });
    let sent = started.and_then(|s| svc.send_prompt(&s.id, prompt).map(|()| s));
    sent.map(|s| json!({"session": s.id, "cli": s.cli})).map_err(|e| {
        let all = agents(svc, &who.project).unwrap_or_default();
        let ours = |s: &&Session| s.slice.as_deref() == Some(slice) && s.role == role && !before.contains(&s.id);
        for s in all.iter().filter(ours).filter(|s| s.status != SessionStatus::Archived) {
            let _ = svc.archive_session(&s.id);
        }
        e.to_string()
    })
}

/// Ends the worker's or the guard's session, its token and its container: worker and guard never write in the
/// worktree at the same time.
fn stop_role(svc: &AppState, project: &str, slice: &str, role: SessionRole) -> Result<(), String> {
    let all = agents(svc, project).map_err(|e| e.to_string())?;
    let ended = [SessionStatus::Stopped, SessionStatus::Archived];
    for s in all.iter().filter(|s| s.role == role && s.slice.as_deref() == Some(slice)) {
        if !ended.contains(&s.status) {
            svc.stop_session(&s.id, "another session of its slice starts").map_err(|e| e.to_string())?;
        }
        // `stop_session` does not say whether the container is gone.
        svc.runtime.stop_and_delete(&s.container)?;
    }
    Ok(())
}

/// Queues `text` for the live Queen (`{"role": "queen"}`) or the live session of a slice
/// (`{"slice": …}`) of the project, and wakes it. False: there is none. `once`: not if it had
/// the same text before.
fn deliver(svc: &AppState, project: &str, to: &Value, text: &str, once: bool) -> bool {
    let sent = agents(svc, project).and_then(|all| {
        let target = match to["slice"].as_str() {
            Some(slice) => (all.iter())
                .filter(|s| s.role != SessionRole::Queen && s.slice.as_deref() == Some(slice) && is_live(s))
                .max_by_key(|s| (s.status != SessionStatus::Sleeping, s.created_at)),
            None if to["role"] == "queen" => queen_of(&all).filter(|q| is_live(q)),
            None => None,
        };
        let Some(s) = target else { return Ok(None) };
        if once && svc.store.had_prompt(&s.id, text)? {
            return Ok(Some(()));
        }
        svc.send_prompt(&s.id, text).map(Some)
    });
    match sent {
        Ok(sent) => sent.is_some(),
        Err(e) => {
            eprintln!("hived: cannot deliver a message of hive in {project}: {e}");
            false
        }
    }
}
