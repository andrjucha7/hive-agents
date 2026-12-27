//! The MCP config of a role turn (M6 S6e). Its CLI runs in the session's container, so
//! the file goes there through `incus file push`. The secrets travel on stdin: they are
//! in no argv and in no file on the host.

use super::adapters::TurnCtx;
use crate::store::Store;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DIR: &str = "/root/.hive-mcp";
const PUSH_TIMEOUT: Duration = Duration::from_secs(20);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(2);

/// The incus project. Only the daemon sets it: a test or a tool that runs a turn never
/// reaches the real incus.
static PROJECT: Mutex<Option<String>> = Mutex::new(None);

pub fn enable(incus_project: impl Into<String>) {
    *PROJECT.lock().unwrap_or_else(|e| e.into_inner()) = Some(incus_project.into());
}

fn project() -> Option<String> {
    PROJECT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn enabled() -> bool {
    project().is_some()
}

/// A file in a container. It holds secrets: removed on drop, however the turn ends.
#[derive(Debug)]
pub(super) struct Pushed {
    container: String,
    pub path: String,
}

impl Drop for Pushed {
    fn drop(&mut self) {
        let args = ["exec", &self.container, "--", "rm", "-f", &self.path];
        if let Err(e) = incus(&args, "", REMOVE_TIMEOUT) {
            eprintln!("hived: MCP config stays in {}: {e}", self.container);
        }
    }
}

/// Writes `body` as `name` in the container of the turn's session.
pub(super) fn push(store: &Store, ctx: &TurnCtx, name: &str, body: &str) -> Result<Pushed, String> {
    let session = store.get_session(ctx.session).map_err(|e| e.to_string())?;
    let container = session.map(|s| s.container).unwrap_or_default();
    if container.is_empty() {
        let role = ctx.role.as_str();
        return Err(format!("the {role} session has no container"));
    }
    let path = format!("{DIR}/{name}");
    let target = format!("{container}{path}");
    // incus also sets the mode of a file that a crash left behind.
    let args = ["file", "push", "-", &target, "--mode", "0600", "-p"];
    incus(&args, body, PUSH_TIMEOUT)
        .map_err(|e| format!("cannot write to container {container}: {e}"))?;
    Ok(Pushed { container, path })
}

/// Runs `incus` with `stdin`. The container is untrusted: a call that hangs is killed.
fn incus(args: &[&str], stdin: &str, timeout: Duration) -> Result<(), String> {
    let mut cmd = crate::child_start::command("incus");
    if let Some(p) = project().filter(|p| !p.is_empty() && p != "default") {
        cmd.args(["--project", &p]);
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run incus: {e}"))?;
    // On threads of their own, so a full pipe cannot outlast the timeout.
    if let Some(mut pipe) = child.stdin.take() {
        let body = stdin.to_string();
        std::thread::spawn(move || pipe.write_all(body.as_bytes()));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(pipe) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.take(4096).read_to_string(&mut text);
            let _ = tx.send(text);
        });
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("incus gave no answer in {} s", timeout.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    if status.success() {
        return Ok(());
    }
    let text = rx.recv_timeout(REMOVE_TIMEOUT).unwrap_or_default();
    Err(format!("{status}: {}", text.trim()))
}
