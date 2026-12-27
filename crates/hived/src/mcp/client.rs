//! The MCP test connection (M6 S6b): `initialize`, `notifications/initialized`
//! and `tools/list` over stdio or streamable HTTP (ureq, M6-R32). Hive stores no
//! OAuth tokens (M6-R33): an oauth server only reports `auth_required`. Every
//! secret value is replaced by `***` in the logs and the error.

use super::{Auth, McpError, ServerInput, Transport, changed};
use crate::server::AppState;
use crate::store::unix_now;
use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Error,
    AuthRequired,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Error => "error",
            Status::AuthRequired => "auth_required",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tool {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub error: Option<String>,
    pub tools: Vec<Tool>,
}

/// One log row before it is stored: stderr, info (a request or answer) or error.
#[derive(Debug, Clone)]
pub struct LogLine {
    pub level: String,
    pub line: String,
}

impl LogLine {
    pub fn new(level: &str, line: impl Into<String>) -> Self {
        LogLine {
            level: level.into(),
            line: line.into(),
        }
    }
}

type Log = Arc<Mutex<VecDeque<LogLine>>>;

/// A stored line keeps this many characters. Read lines keep twice as many bytes,
/// so a secret cut at the read limit falls past the stored limit.
const MAX_LINE: usize = 4096;

/// Keeps the newest lines only: the store keeps no more per server.
fn note(log: &Log, level: &str, line: impl Into<String>) {
    let mut log = log.lock().unwrap();
    log.push_back(LogLine::new(level, line));
    if log.len() > super::logs::KEEP as usize {
        log.pop_front();
    }
}

/// The lines of a pipe, each cut at `2 * MAX_LINE` bytes.
fn capped_lines(r: impl Read) -> impl Iterator<Item = String> {
    let mut r = BufReader::new(r);
    std::iter::from_fn(move || {
        let mut buf = Vec::new();
        let n = (&mut r)
            .take(2 * MAX_LINE as u64)
            .read_until(b'\n', &mut buf);
        if n.ok()? == 0 {
            return None;
        }
        if buf.last() != Some(&b'\n') {
            let _ = r.skip_until(b'\n');
        }
        Some(
            String::from_utf8_lossy(&buf)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        )
    })
}

enum Fail {
    Error(String),
    Auth(String),
}

type Res<T> = Result<T, Fail>;

static TIMEOUT_MS: AtomicU64 = AtomicU64::new(20_000);

/// The limit for one test (20 s). Tests shorten it.
pub fn set_timeout(d: Duration) {
    TIMEOUT_MS.store(d.as_millis() as u64, Ordering::Relaxed);
}

/// The texts to hide: each secret value and, as stderr is split into lines, each
/// line of 8 or more characters of a value that spans lines. The longest first.
fn secret_values(secrets: &BTreeMap<String, String>) -> Vec<String> {
    let lines = secrets.values().filter(|v| v.contains('\n'));
    let lines = lines.flat_map(|v| v.lines().map(str::trim).filter(|l| l.len() >= 8));
    let all = secrets.values().map(String::as_str).chain(lines);
    let mut values: Vec<String> = all.filter(|v| !v.is_empty()).map(String::from).collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values
}

/// Replaces every secret value by `***`.
fn redact(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .fold(text.to_string(), |t, s| t.replace(s.as_str(), "***"))
}

/// Connects, lists the tools and disconnects. Blocking: call it off the runtime.
pub fn probe(
    def: &ServerInput,
    secrets: &BTreeMap<String, String>,
    timeout: Duration,
) -> (Outcome, Vec<LogLine>) {
    let log: Log = Arc::default();
    let deadline = Instant::now() + timeout;
    let result = match (def.auth, def.transport) {
        (Auth::Oauth, _) => Err(Fail::Auth(
            "this server uses OAuth: log in through the CLI".into(),
        )),
        (_, Transport::Stdio) => stdio(def, secrets, deadline, &log),
        (_, Transport::Http) => handshake(&mut Http::new(def, secrets, deadline), &log),
        (_, Transport::Sse) => Err(Fail::Error(
            "legacy SSE servers cannot be tested yet: use streamable HTTP".into(),
        )),
    };
    let (status, error, tools) = match result {
        Ok(tools) => (Status::Ok, None, tools),
        Err(Fail::Error(e)) => (Status::Error, Some(e), Vec::new()),
        Err(Fail::Auth(e)) => (Status::AuthRequired, Some(e), Vec::new()),
    };
    let values = secret_values(secrets);
    let error = error.map(|e| redact(&e, &values));
    let mut lines: Vec<LogLine> = std::mem::take(&mut *log.lock().unwrap()).into();
    if let Some(e) = &error {
        lines.push(LogLine::new("error", e.clone()));
    }
    for l in &mut lines {
        l.line = redact(&l.line, &values).chars().take(MAX_LINE).collect();
    }
    (
        Outcome {
            status,
            error,
            tools,
        },
        lines,
    )
}

/// Sends one JSON-RPC message; with an id, returns the answer that carries it.
trait Wire {
    fn call(&mut self, msg: &Value) -> Res<Option<Value>>;
}

fn rpc(w: &mut dyn Wire, log: &Log, id: Option<u64>, method: &str, params: Value) -> Res<Value> {
    note(log, "info", format!("-> {method}"));
    let mut msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    if let Some(id) = id {
        msg["id"] = json!(id);
    }
    let Some(answer) = w.call(&msg)? else {
        return Ok(Value::Null);
    };
    if let Some(e) = answer.get("error") {
        let text = e["message"].as_str().unwrap_or("error");
        return Err(Fail::Error(format!("{method} failed: {text}")));
    }
    Ok(answer["result"].clone())
}

fn handshake(w: &mut dyn Wire, log: &Log) -> Res<Vec<Tool>> {
    let params = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "hive", "version": env!("CARGO_PKG_VERSION") }
    });
    let init = rpc(w, log, Some(1), "initialize", params)?;
    let info = &init["serverInfo"];
    note(
        log,
        "info",
        format!(
            "<- initialize: {} {} (protocol {})",
            info["name"].as_str().unwrap_or("?"),
            info["version"].as_str().unwrap_or("?"),
            init["protocolVersion"].as_str().unwrap_or("?")
        ),
    );
    rpc(w, log, None, "notifications/initialized", json!({}))?;
    let mut tools = Vec::new();
    let mut cursor = None;
    for id in 2..50 {
        let params = cursor.map_or(json!({}), |c| json!({ "cursor": c }));
        let page = rpc(w, log, Some(id), "tools/list", params)?;
        let list = page["tools"].as_array().cloned().unwrap_or_default();
        tools.extend(list.iter().filter_map(|t| {
            Some(Tool {
                name: t["name"].as_str()?.to_string(),
                description: t["description"].as_str().map(String::from),
            })
        }));
        cursor = page["nextCursor"].as_str().map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    note(log, "info", format!("<- tools/list: {} tools", tools.len()));
    Ok(tools)
}

struct Pipe {
    stdin: ChildStdin,
    lines: Receiver<String>,
    deadline: Instant,
}

impl Wire for Pipe {
    fn call(&mut self, msg: &Value) -> Res<Option<Value>> {
        // A failed write means the server is gone: the caller reports its exit.
        writeln!(self.stdin, "{msg}").map_err(|_| Fail::Error(String::new()))?;
        let Some(id) = msg.get("id") else {
            return Ok(None);
        };
        loop {
            let wait = self.deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(wait) {
                Ok(line) => match serde_json::from_str::<Value>(&line) {
                    Ok(v) if v.get("id") == Some(id) => return Ok(Some(v)),
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Fail::Error("no answer before the timeout".into()));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Error(String::new())),
            }
        }
    }
}

fn stdio(
    def: &ServerInput,
    secrets: &BTreeMap<String, String>,
    deadline: Instant,
    log: &Log,
) -> Res<Vec<Tool>> {
    let cmd = def.command.as_deref().unwrap_or_default();
    note(log, "info", format!("start {cmd} {}", def.args.join(" ")));
    let env = def
        .env_keys
        .iter()
        .filter_map(|k| Some((k, secrets.get(k)?)));
    let mut command = crate::child_start::command(cmd);
    command.args(&def.args).envs(env);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .map_err(|e| Fail::Error(format!("cannot start {cmd}: {e}")))?;
    let (tx, lines) = mpsc::channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = tx.send(l);
        }
    });
    let (done_tx, done) = mpsc::channel::<()>();
    let (err, err_log) = (child.stderr.take().unwrap(), log.clone());
    std::thread::spawn(move || {
        for l in capped_lines(err) {
            note(&err_log, "stderr", l);
        }
        let _ = done_tx.send(());
    });
    let stdin = child.stdin.take().unwrap();
    let result = handshake(
        &mut Pipe {
            stdin,
            lines,
            deadline,
        },
        log,
    );
    let exited = matches!(&result, Err(Fail::Error(e)) if e.is_empty());
    let code = stop(&mut child, exited);
    let _ = done.recv_timeout(Duration::from_secs(1));
    result.map_err(|f| match f {
        Fail::Error(e) if e.is_empty() => {
            let last = log
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|l| l.level == "stderr")
                .map(|l| l.line.clone());
            let code = code.map_or("a signal".into(), |c| format!("code {c}"));
            Fail::Error(format!(
                "server exited with {code}: {}",
                last.unwrap_or_default()
            ))
        }
        f => f,
    })
}

/// Kills the server's process group; returns its exit code if it had exited.
fn stop(child: &mut Child, exited: bool) -> Option<i32> {
    let until = Instant::now() + Duration::from_secs(1);
    while exited && Instant::now() < until {
        if let Ok(Some(s)) = child.try_wait() {
            return s.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = crate::child_start::command("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stderr(Stdio::null())
        .status();
    child.wait().ok().and_then(|s| s.code())
}

struct Http {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    session: Option<String>,
    deadline: Instant,
    secrets: Vec<String>,
}

impl Http {
    fn new(def: &ServerInput, secrets: &BTreeMap<String, String>, deadline: Instant) -> Self {
        // No redirects: ureq would send the secret headers on to the new host.
        let config = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false);
        let headers = def.header_keys.iter().filter_map(|k| {
            let v = secrets.get(k)?;
            let bearer = def.auth == Auth::Bearer && k.eq_ignore_ascii_case("authorization");
            match bearer && !v.starts_with("Bearer ") {
                true => Some((k.clone(), format!("Bearer {v}"))),
                false => Some((k.clone(), v.clone())),
            }
        });
        Http {
            agent: config.build().into(),
            url: def.url.clone().unwrap_or_default(),
            headers: headers.collect(),
            session: None,
            deadline,
            secrets: secret_values(secrets),
        }
    }
}

impl Wire for Http {
    fn call(&mut self, msg: &Value) -> Res<Option<Value>> {
        let wait = self.deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            return Err(Fail::Error("no answer before the timeout".into()));
        }
        let mut req = self
            .agent
            .post(&self.url)
            .config()
            .timeout_global(Some(wait))
            .build()
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let Some(s) = &self.session {
            req = req.header("Mcp-Session-Id", s);
        }
        let fail = |e: ureq::Error| Fail::Error(format!("request failed: {e}"));
        let mut resp = req.send(msg.to_string()).map_err(fail)?;
        let header = |n: &str| {
            resp.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(String::from)
        };
        if let Some(s) = header("mcp-session-id") {
            self.session = Some(s);
        }
        let sse = header("content-type").is_some_and(|c| c.starts_with("text/event-stream"));
        let code = resp.status().as_u16();
        if matches!(code, 401 | 403) {
            return Err(Fail::Auth(format!(
                "the server refused the login (HTTP {code})"
            )));
        }
        if !(200..300).contains(&code) {
            // Redact before cutting, so no part of a secret stays.
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            let text: String = redact(&body, &self.secrets).chars().take(200).collect();
            return Err(Fail::Error(format!("HTTP {code}: {text}")));
        }
        let Some(id) = msg.get("id") else {
            return Ok(None);
        };
        // An SSE stream may stay open after the answer: read event by event.
        let answer = match sse {
            true => BufReader::new(resp.body_mut().as_reader())
                .lines()
                .map_while(Result::ok)
                .find_map(|l| {
                    let data = l.strip_prefix("data:")?;
                    serde_json::from_str::<Value>(data.trim())
                        .ok()
                        .filter(|v| v.get("id") == Some(id))
                }),
            false => serde_json::from_str(&resp.body_mut().read_to_string().map_err(fail)?).ok(),
        };
        answer
            .map(Some)
            .ok_or_else(|| Fail::Error("the server sent no answer".into()))
    }
}

/// `POST /api/mcp/servers/{id}/test`: runs the test off the runtime and stores the result.
pub async fn test(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, McpError> {
    let server = svc
        .store
        .get_mcp_server(&id)?
        .ok_or_else(|| McpError::NotFound(id.clone()))?;
    let secrets = svc.store.mcp_secret_values(&id)?;
    let timeout = Duration::from_millis(TIMEOUT_MS.load(Ordering::Relaxed));
    let (out, lines) = tokio::task::spawn_blocking(move || probe(&server.def, &secrets, timeout))
        .await
        .map_err(|e| McpError::Store(e.to_string()))?;
    let checked_at = unix_now();
    svc.store.save_mcp_check(&id, &out, checked_at)?;
    svc.store.append_mcp_logs(&id, &lines)?;
    changed(&svc);
    Ok(Json(json!({
        "status": out.status, "checked_at": checked_at, "error": out.error, "tools": out.tools
    })))
}

/// `GET /api/mcp/servers/{id}/tools`: the listed tools with their rule, then
/// rules for tools no longer listed, marked `missing`.
pub async fn tools(
    State(svc): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, McpError> {
    let server = svc
        .store
        .get_mcp_server(&id)?
        .ok_or_else(|| McpError::NotFound(id.clone()))?;
    let (listed, check) = svc.store.mcp_check(&id)?;
    let rule = |n: &str| server.tools.get(n).map_or("inherit", String::as_str);
    let mut rows: Vec<Value> = listed
        .iter()
        .map(|t| json!({ "name": t.name, "description": t.description, "rule": rule(&t.name), "missing": false }))
        .collect();
    rows.extend(
        server
            .tools
            .iter()
            .filter(|(n, _)| !listed.iter().any(|t| &t.name == *n))
            .map(|(n, v)| json!({ "name": n, "description": null, "rule": v, "missing": true })),
    );
    let mut body = check.map_or(
        json!({ "status": null, "checked_at": null, "error": null }),
        |c| json!(c),
    );
    body["tools"] = json!(rows);
    Ok(Json(body))
}
