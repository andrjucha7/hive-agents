//! `POST /api/providers/{cli}/install|update` and `GET /api/providers/jobs/{id}`:
//! install or update a provider CLI on the daemon host (M6-R24), from a fixed
//! recipe table (M6-R26), only after the caller confirms a single-use token.

use super::detect::{self, USAGE_READER};
use super::{CACHE, Checked, usage};
use crate::server::AppState;
use crate::store::{SessionRole, SessionStatus, unix_now};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const TOKEN_TTL: Duration = Duration::from_secs(300);
const OUTPUT_CAP: usize = 64 * 1024;
/// How often a job checks whether its command has exited.
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct Recipe {
    pub cli: String,
    pub install: Vec<String>,
    pub update: Vec<String>,
}

impl Recipe {
    pub fn argv(&self, action: &str) -> Option<&[String]> {
        match action {
            "install" => Some(&self.install),
            "update" => Some(&self.update),
            _ => None,
        }
    }
}

struct Pending {
    cli: String,
    action: String,
    expires: Instant,
}

struct Job {
    cli: String,
    action: String,
    running: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    version_before: Option<String>,
    version_after: Option<String>,
    output: String,
}

pub struct Installer {
    recipes: Vec<Recipe>,
    /// PATH-style list searched for the installed CLIs.
    bin_path: String,
    timeout: Duration,
    token_ttl: Duration,
    tokens: Mutex<HashMap<String, Pending>>,
    jobs: Mutex<HashMap<String, Job>>,
}

fn words(s: &str) -> Vec<String> {
    s.split(' ').map(str::to_string).collect()
}

impl Installer {
    pub fn new(recipes: Vec<Recipe>, bin_path: String) -> Self {
        Self {
            recipes,
            bin_path,
            timeout: JOB_TIMEOUT,
            token_ttl: TOKEN_TTL,
            tokens: Mutex::default(),
            jobs: Mutex::default(),
        }
    }

    /// The fixed table (M6-R26), searching the daemon's PATH.
    pub fn system() -> Self {
        Self::system_at(std::env::var("PATH").unwrap_or_default())
    }

    /// The fixed table, searching `bin_path`.
    pub fn system_at(bin_path: String) -> Self {
        let r = |cli: &str, install: Vec<String>, update: &str| Recipe {
            cli: cli.into(),
            install,
            update: words(update),
        };
        let claude = vec![
            "bash".into(),
            "-c".into(),
            "curl -fsSL https://claude.ai/install.sh | bash".into(),
        ];
        let recipes = vec![
            r("claude", claude, "claude update"),
            r("codex", words("npm i -g @openai/codex"), "codex update"),
            r(
                "pi",
                words("npm i -g @earendil-works/pi-coding-agent"),
                "pi update self",
            ),
            r("agy", words("snap install antigravity-cli"), "agy update"),
            // Not `quota-axi update`: with an npm prefix of its own it changes nothing (M6-R212).
            r(
                USAGE_READER,
                words("npm i -g quota-axi"),
                "npm i -g quota-axi",
            ),
        ];
        Self::new(recipes, bin_path)
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_token_ttl(mut self, ttl: Duration) -> Self {
        self.token_ttl = ttl;
        self
    }

    pub fn recipe(&self, cli: &str) -> Option<&Recipe> {
        self.recipes.iter().find(|r| r.cli == cli)
    }

    /// The first line `cli --version` prints; None when the CLI is not on the path.
    fn version(&self, cli: &str) -> Option<Option<String>> {
        let path = detect::locate(cli, &self.bin_path)?;
        let out = crate::child_start::run_with_timeout(
            path.to_str()?,
            &["--version"],
            None,
            None,
            Some(detect::CHECK_TIMEOUT),
        );
        Some(out.ok().filter(|o| !o.timed_out).and_then(|o| {
            let line = o.stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
            Some(detect::scrub(line))
        }))
    }

    /// Why npm would not install to a folder that hived searches (M6-R212).
    fn npm_refusal(&self) -> Option<String> {
        let Some(npm) = detect::locate("npm", &self.bin_path) else {
            return Some("npm is not installed on this machine".into());
        };
        let out = detect::run(
            &npm,
            &["prefix", "-g"],
            Instant::now() + detect::CHECK_TIMEOUT,
        );
        let Some(out) = out.filter(|o| o.ok && !o.stdout.trim().is_empty()) else {
            return Some("npm does not tell its global folder".into());
        };
        let normalize = |p: &std::path::Path| -> std::path::PathBuf {
            std::fs::canonicalize(p)
                .or_else(|_| {
                    let name = p.file_name().ok_or(())?;
                    let parent = p
                        .parent()
                        .and_then(|d| std::fs::canonicalize(d).ok())
                        .ok_or(())?;
                    Ok::<_, ()>(parent.join(name))
                })
                .unwrap_or_else(|_| p.to_path_buf())
        };
        let bin = std::path::Path::new(out.stdout.trim()).join("bin");
        let norm_bin = normalize(&bin);
        let searched = std::env::split_paths(&self.bin_path)
            .any(|d| d == bin || normalize(&d) == norm_bin);
        (!searched).then(|| {
            format!(
                "npm installs to {}, but Hive does not look there. Add this folder to the PATH of the hived service.",
                bin.display()
            )
        })
    }
}

pub fn routes(installer: Arc<Installer>) -> Router<AppState> {
    Router::new()
        .route("/api/providers/{cli}/{action}", post(start))
        .route("/api/providers/jobs/{id}", get(job))
        .layer(Extension(installer))
}

fn refuse(code: StatusCode, error: &str) -> Response {
    (code, Json(json!({ "error": error }))).into_response()
}

async fn start(
    State(svc): State<AppState>,
    Extension(inst): Extension<Arc<Installer>>,
    Path((cli, action)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let Some(argv) = inst.recipe(&cli).and_then(|r| r.argv(&action)) else {
        return refuse(StatusCode::NOT_FOUND, "unknown CLI or action");
    };
    let argv = argv.to_vec();
    // Only `confirm` is read: the request can never supply a command.
    let confirm = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["confirm"].as_str().map(str::to_string));
    let check = inst.clone();
    let cli2 = cli.clone();
    let before = tokio::task::spawn_blocking(move || check.version(&cli2))
        .await
        .unwrap_or(None);
    match (action.as_str(), before.is_some()) {
        ("install", true) => return refuse(StatusCode::CONFLICT, "already installed"),
        ("update", false) => return refuse(StatusCode::CONFLICT, "not installed"),
        _ => {}
    }
    if cli == USAGE_READER {
        let check = inst.clone();
        let refusal = tokio::task::spawn_blocking(move || check.npm_refusal()).await;
        if let Some(why) = refusal.unwrap_or_else(|_| Some("npm check failed".into())) {
            return refuse(StatusCode::CONFLICT, &why);
        }
    }
    let busy = svc
        .store
        .list_sessions()
        .unwrap_or_default()
        .iter()
        .filter(|s| s.cli.as_deref() == Some(cli.as_str()) && s.status == SessionStatus::Running)
        // An agent is Running while its container is, also between turns.
        .any(|s| s.role == SessionRole::Chat || svc.turn_active(&s.id));
    if busy {
        return refuse(StatusCode::CONFLICT, "turns running");
    }
    let Some(token) = confirm else {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut tokens = inst.tokens.lock().unwrap();
        tokens.retain(|_, p| p.expires > Instant::now());
        tokens.insert(
            token.clone(),
            Pending {
                cli: cli.clone(),
                action: action.clone(),
                expires: Instant::now() + inst.token_ttl,
            },
        );
        let plan = json!({ "action": action, "argv": argv, "display": argv.join(" ") });
        let expires_at = unix_now() + inst.token_ttl.as_secs() as i64;
        return Json(json!({ "plan": plan, "confirm": token, "expires_at": expires_at }))
            .into_response();
    };
    let job_id = uuid::Uuid::new_v4().to_string();
    {
        let mut jobs = inst.jobs.lock().unwrap();
        if jobs.values().any(|j| j.cli == cli && j.running) {
            return refuse(StatusCode::CONFLICT, "a job for this CLI is running");
        }
        let mut tokens = inst.tokens.lock().unwrap();
        let valid = tokens
            .get(&token)
            .is_some_and(|p| p.cli == cli && p.action == action && p.expires > Instant::now());
        if !valid {
            return refuse(
                StatusCode::CONFLICT,
                "confirm token is used, expired or for another action",
            );
        }
        tokens.remove(&token);
        jobs.insert(
            job_id.clone(),
            Job {
                cli: cli.clone(),
                action,
                running: true,
                exit_code: None,
                timed_out: false,
                version_before: before.flatten(),
                version_after: None,
                output: String::new(),
            },
        );
    }
    let id = job_id.clone();
    let running = svc.installs.clone();
    tokio::task::spawn_blocking(move || {
        let _running = running;
        run_job(&svc, &inst, &id, &cli, &argv);
    });
    (StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))).into_response()
}

/// Appends `line` to `out`, keeping only the last `OUTPUT_CAP` bytes.
fn push_tail(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
    if out.len() > OUTPUT_CAP {
        let mut cut = out.len() - OUTPUT_CAP;
        while !out.is_char_boundary(cut) {
            cut += 1;
        }
        out.drain(..cut);
    }
}

fn kill_group(pid: u32) {
    let _ = crate::child_start::command("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stderr(Stdio::null())
        .status();
}

/// Runs `argv` with stdout and stderr as one stream of lines, then detects again.
fn run_job(svc: &AppState, inst: &Installer, id: &str, cli: &str, argv: &[String]) {
    let publish_line = |line: &str| {
        svc.events
            .publish(json!({"type": "provider_job", "job_id": id, "cli": cli, "line": line}));
        if let Some(j) = inst.jobs.lock().unwrap().get_mut(id) {
            push_tail(&mut j.output, line);
        }
    };
    let (exit_code, timed_out) = match spawn(argv, &inst.bin_path) {
        Err(e) => {
            publish_line(&format!("cannot start {}: {e}", argv[0]));
            (None, false)
        }
        Ok((mut child, lines)) => {
            let deadline = Instant::now() + inst.timeout;
            // Ends when the command exits, not when the pipe closes: a child
            // can close its output and keep running, or leave a process behind
            // that holds the pipe open.
            let timed_out = loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match lines.recv_timeout(left.min(POLL)) {
                    Ok(line) => {
                        publish_line(&line);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => std::thread::sleep(left.min(POLL)),
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if !matches!(child.try_wait(), Ok(None)) {
                    break false;
                }
                if left.is_zero() {
                    break true;
                }
            };
            if timed_out {
                kill_group(child.id());
            } else {
                // The lines the command wrote just before it exited.
                while Instant::now() < deadline
                    && let Ok(line) = lines.recv_timeout(POLL)
                {
                    publish_line(&line);
                }
            }
            let status = child.wait().ok();
            (
                status.and_then(|s| s.code()).filter(|_| !timed_out),
                timed_out,
            )
        }
    };
    let after = inst.version(cli).flatten();
    let before = {
        let mut jobs = inst.jobs.lock().unwrap();
        let j = jobs.get_mut(id).expect("job exists");
        (j.running, j.exit_code, j.timed_out) = (false, exit_code, timed_out);
        j.version_after = after.clone();
        j.version_before.clone()
    };
    svc.events.publish(
        json!({"type": "provider_job_finished", "job_id": id, "cli": cli,
        "exit_code": exit_code, "timed_out": timed_out,
        "version_before": before, "version_after": after}),
    );
    let checked = Checked::read(&inst.bin_path);
    svc.events.publish(checked.event());
    *CACHE.blocking_lock() = Some((Instant::now(), checked));
    if cli == USAGE_READER {
        usage::read_again(&svc.events, &inst.bin_path);
    }
}

type Lines = mpsc::Receiver<String>;

/// Starts the program of `argv` that `bin_path` has, else the one on the daemon's PATH.
fn spawn(argv: &[String], bin_path: &str) -> std::io::Result<(std::process::Child, Lines)> {
    use std::os::unix::process::CommandExt;
    let (reader, writer) = std::io::pipe()?;
    let err_writer = writer.try_clone()?;
    let mut cmd = match detect::locate(&argv[0], bin_path) {
        Some(program) => crate::child_start::command(program),
        None => crate::child_start::command(&argv[0]),
    };
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(err_writer)
        .process_group(0);
    let child = cmd.spawn()?;
    // Drop the parent's write ends, so the reader sees EOF when the group exits.
    drop(cmd);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // Bytes, not `lines()`: one invalid UTF-8 byte must not end the stream.
        for line in BufReader::new(reader).split(b'\n') {
            let Ok(line) = line else { break };
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if tx.send(String::from_utf8_lossy(line).into_owned()).is_err() {
                break;
            }
        }
    });
    Ok((child, rx))
}

async fn job(Extension(inst): Extension<Arc<Installer>>, Path(id): Path<String>) -> Response {
    let jobs = inst.jobs.lock().unwrap();
    let Some(j) = jobs.get(&id) else {
        return refuse(StatusCode::NOT_FOUND, "unknown job");
    };
    Json(json!({
        "job_id": id, "cli": j.cli, "action": j.action, "running": j.running,
        "exit_code": j.exit_code, "timed_out": j.timed_out,
        "version_before": j.version_before, "version_after": j.version_after,
        "output": j.output,
    }))
    .into_response()
}
