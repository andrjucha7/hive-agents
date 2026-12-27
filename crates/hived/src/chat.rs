use crate::handoff::{self, Handoff};
use crate::incus::ContainerSpec;
use crate::role_box::Settings;
use crate::mcp::adapters::{prepare_turn, McpLaunch, TurnCtx};
use crate::permissions::approvals::{ApprovalHub, Decision};
use crate::policy::ALLOWED_CLIS;
use crate::providers::usage_policy;
use crate::store::{unix_now, Session, SessionRole, SessionStatus, Store};
use crate::stream::{control_of, read_lines, ControlLine, OutLine, TurnParser, TurnPiece};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SleepMode {
    Auto,
    Manual,
    Disabled,
}

impl SleepMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SleepMode::Auto => "auto",
            SleepMode::Manual => "manual",
            SleepMode::Disabled => "disabled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(SleepMode::Auto),
            "manual" => Some(SleepMode::Manual),
            "disabled" => Some(SleepMode::Disabled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepSettings {
    pub mode: SleepMode,
    pub idle_minutes: i64,
}

impl Default for SleepSettings {
    fn default() -> Self {
        Self {
            mode: SleepMode::Auto,
            idle_minutes: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub session_id: String,
    pub turn: i64,
    pub role: String,
    pub kind: String,
    pub content: String,
    pub meta: Option<Value>,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: i64,
    pub session_id: String,
    pub prompt: String,
    pub cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub position: i64,
    pub permission_mode: Option<String>,
    /// When the usage limit that holds the prompt resets; shown in `paused`.
    #[serde(skip)]
    pub resets_at: Option<String>,
    /// Set when the item is a handoff, not a prompt of the user.
    #[serde(skip)]
    pub handoff: Option<Handoff>,
    /// True once a CLI-switch handoff was already inserted for this prompt.
    #[serde(skip)]
    pub skip_handoff: bool,
}

const QUEUE_COLS: &str =
    "id, session_id, prompt, cli, model, effort, status, created_at, position, permission_mode, resets_at, handoff";

fn queued_from_row(r: &rusqlite::Row) -> rusqlite::Result<QueuedPrompt> {
    let raw_handoff: Option<String> = r.get(11)?;
    let skip_handoff = raw_handoff.as_deref() == Some("skip");
    let handoff = raw_handoff
        .filter(|_| !skip_handoff)
        .and_then(|h| serde_json::from_str(&h).ok());
    Ok(QueuedPrompt {
        id: r.get(0)?,
        session_id: r.get(1)?,
        prompt: r.get(2)?,
        cli: r.get(3)?,
        model: r.get(4)?,
        effort: r.get(5)?,
        status: r.get(6)?,
        created_at: r.get(7)?,
        position: r.get(8)?,
        permission_mode: r.get(9)?,
        resets_at: r.get(10)?,
        handoff,
        skip_handoff,
    })
}

/// Why a queued prompt could not be edited or reordered.
#[derive(Debug)]
pub enum QueueEditError {
    NotFound,
    /// The prompt runs or ran already.
    NotQueued,
    BadRequest(String),
    Store(String),
}

impl From<rusqlite::Error> for QueueEditError {
    fn from(e: rusqlite::Error) -> Self {
        QueueEditError::Store(e.to_string())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SendPromptRequest {
    pub prompt: String,
    pub cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// plan | ask | auto_edit | full; None keeps the session's.
    #[serde(default)]
    pub permission_mode: Option<String>,
}

/// How one turn runs, besides its prompt and CLI.
#[derive(Debug, Clone, Default)]
pub struct TurnOpts {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    /// The session's effective value per permission category.
    pub permissions: BTreeMap<String, String>,
    /// The turn's MCP flags; its config file lives as long as this value.
    pub mcp: McpLaunch,
    /// The first turn of a fork resumes this parent claude session with `--fork-session`.
    pub fork_resume: Option<String>,
    pub cli_session: CliSession,
    /// Whether this turn writes a handoff document instead of a normal chat reply.
    pub is_handoff: bool,
}

/// The CLI session of a codex, pi or agy turn; claude's comes with the `Session`.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum CliSession {
    /// A new one with an id the CLI picks.
    #[default]
    Unnamed,
    /// A new one with this id: pi's text output does not name its session.
    New(String),
    Resume(String),
}

impl CliSession {
    fn fresh(cli: &str) -> Self {
        match cli {
            "pi" => Self::New(uuid::Uuid::new_v4().to_string()),
            _ => Self::Unnamed,
        }
    }
}

impl TurnOpts {
    pub(crate) fn launch(
        &self,
        cli: &str,
        role: SessionRole,
    ) -> Result<crate::cli_perms::LaunchPerms, String> {
        let mode = self.permission_mode.as_deref().unwrap_or_default();
        let mut p = crate::cli_perms::launch_args(cli, mode, &self.permissions);
        p.add_mcp_args(&self.mcp.args);
        p.unsupported.extend_from_slice(&self.mcp.unsupported);
        if cli == "agy" && role == SessionRole::Chat {
            p.keep_agy_denies()?;
        }
        Ok(p)
    }
}

#[derive(Debug, Clone)]
pub struct TurnOutput {
    pub assistant_text: String,
    pub native_session_id: Option<String>,
    pub exit_code: i32,
}

pub trait ChatDriver: Send + Sync {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput;

    /// Ends the session's running turn soon: `run_turn` then returns what it has.
    /// From the start of `run_turn` on, one call is enough; before that it does nothing,
    /// so callers repeat it until the turn ends.
    fn cancel(&self, _session: &Session) {}

    /// Like `cancel`, for a chat that is stopped or archived: also ends what the turn
    /// started outside its process group.
    fn end(&self, session: &Session) {
        self.cancel(session);
    }
}

/// Signals the whole process group, so the CLI and its children die together.
/// For a role session the group is the host `incus exec` client only: the CLI in the
/// container gets its signal through `CliChatDriver::kill_role_group`.
pub(crate) fn kill_group(pid: u32, sig: &str) {
    let Some(pgid) = i32::try_from(pid).ok().filter(|&p| p > 1).and_then(rustix::process::Pid::from_raw) else { return };
    let sig = if matches!(sig, "-TERM" | "TERM") { rustix::process::Signal::TERM } else { rustix::process::Signal::KILL };
    let _ = rustix::process::kill_process_group(pgid, sig);
}

/// True once `pid` exited (keeping the zombie so `pid`/PGID stays pinned until `child.wait()`).
fn child_exited(pid: u32, block: bool) -> bool {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let Some(p) = i32::try_from(pid).ok().and_then(Pid::from_raw) else { return true };
    let opts = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | if block { WaitIdOptions::empty() } else { WaitIdOptions::NOHANG };
    loop {
        match waitid(WaitId::Pid(p), opts) {
            Ok(res) => return res.is_some(),
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return true,
        }
    }
}

/// How long a cancelled CLI gets to exit on SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_millis(1500);

/// How long one `incus exec` of Stop may take before it is given up.
const IN_CONTAINER_TIMEOUT: Duration = Duration::from_secs(2);

/// The most stdout Stop reads from one `incus exec`: a pid needs a few bytes.
const IN_CONTAINER_OUTPUT: u64 = 64;

/// Runs a role turn's CLI in the container as a child of a new session's leader, so
/// the turn has a process group of its own. The leader's pid goes to the pid file
/// (`$1`), which it removes when the CLI ends. The CLI does not start if Stop left its
/// mark (`$1.stop`) before: Stop writes the mark and then looks for the pid, the wrapper
/// writes the pid and then looks for the mark, so one of them always sees the other.
const ROLE_WRAPPER: &str = r#"f=$1; shift; echo $$ > "$f"; if [ -e "$f.stop" ]; then rm -f "$f" "$f.stop"; exit 143; fi; "$@"; rc=$?; rm -f "$f"; exit $rc"#;

/// Sends signal `$2` to group `$1` in the container, but only while a process of that
/// group carries `HIVE_TURN=$3`: a stale pid never reaches a process of another turn.
/// While the leader lives, the group is its own and its environ decides; only a group
/// that lost its leader (or whose leader is a zombie) is looked for in all of `/proc`.
/// `printf | xargs grep` picks the candidates in bounded batches, as the shell reads byte
/// by byte (passing `IN_CONTAINER_TIMEOUT`) and direct globbing can hit `ARG_MAX`.
const ROLE_KILL: &str = r#"p=$1; sig=$2; tok=$3; in_group() { read -r s 2>/dev/null < "/proc/$1/stat" || return 1; set -- ${s##*") "}; [ "$1" != Z ] && [ "$3" = "$p" ]; }; has_turn() { tr '\0' '\n' < "/proc/$1/environ" 2>/dev/null | grep -qx "HIVE_TURN=$tok"; }; if in_group "$p"; then has_turn "$p" && kill -"$sig" -"$p"; exit; fi; for d in $(printf '%s\n' /proc/[0-9]*/stat | xargs grep -lE "[)] [^Z] [0-9]+ $p " 2>/dev/null); do d=${d#/proc/}; d=${d%/stat}; in_group "$d" || continue; if has_turn "$d"; then kill -"$sig" -"$p"; exit; fi; done"#;

/// One `run_turn` call, known from before its CLI starts until it returns, so that a Stop
/// at any time finds it. Its lock is never held while a process starts.
#[derive(Default)]
struct Turn {
    state: Mutex<TurnState>,
    stop: Condvar,
    /// `HIVE_TURN` of a CLI on the host: what the turn starts inherits it.
    mark: String,
}

#[derive(Default)]
struct TurnState {
    stopped: bool,
    /// The end takes all that carries the turn's mark along.
    with_all: bool,
    /// Leftover host processes for this turn were already killed after the CLI exited.
    cleaned: bool,
    run: Option<Running>,
}

impl Turn {
    fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    /// After the CLI has ended: ends what it left outside its group, if the chat ends too.
    fn end_left(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.with_all || std::mem::replace(&mut state.cleaned, true) {
            return;
        }
        drop(state);
        crate::snippets::run::kill_marked(&format!("HIVE_TURN={}", self.mark));
    }

    fn kill_if_running(&self, pid: u32) {
        let state = self.state.lock().unwrap();
        if state.run.as_ref().is_some_and(|r| r.pid == pid) {
            kill_group(pid, "-KILL");
        }
    }

    /// Waits up to `dur`; returns `false` if a stop came.
    fn wait(&self, dur: Duration) -> bool {
        let state = self.state.lock().unwrap();
        let waited = self.stop.wait_timeout_while(state, dur, |s| !s.stopped);
        !waited.unwrap().0.stopped
    }
}

/// The CLI process of a turn: its host process group and, for a role session, its
/// container side.
struct Running {
    pid: u32,
    role: Option<RoleTurn>,
    cancelling: bool,
}

/// Where a role turn's CLI runs and the token that marks its processes there.
#[derive(Clone)]
struct RoleTurn {
    container: String,
    token: String,
}

impl RoleTurn {
    fn new(session: &Session) -> Self {
        let id: String = session
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        Self {
            container: session.container.clone(),
            token: format!("{id}-{nanos}"),
        }
    }

    fn pid_file(&self) -> String {
        format!("/run/hive-turn-{}.pid", self.token)
    }

    /// Keeps a CLI that has not started yet from starting, see `ROLE_WRAPPER`.
    fn stop_file(&self) -> String {
        format!("{}.stop", self.pid_file())
    }
}

type SpawnHook = Arc<dyn Fn(&Session, bool) + Send + Sync>;

/// Runs a turn with the session's CLI: a chat session's on the host in its worktree,
/// a Queen, worker or guard session's inside its container through `incus exec`.
#[derive(Clone, Default)]
pub struct CliChatDriver {
    incus_project: String,
    policy: Option<Arc<Store>>,
    /// Decides claude's `can_use_tool` asks (M6-R12).
    approvals: Option<Arc<ApprovalHub>>,
    /// The running turn of each session, by session id.
    turns: Arc<Mutex<HashMap<String, Arc<Turn>>>>,
    spawn_hook: Option<SpawnHook>,
    role_box: Option<Arc<Settings>>,
}

impl CliChatDriver {
    pub fn new(incus_project: impl Into<String>) -> Self {
        Self {
            incus_project: incus_project.into(),
            ..Self::default()
        }
    }

    /// Give role turns the same policy env (`HIVE_CLI`, gates, enabled MCPs and skills)
    /// their container gets at start.
    pub fn with_policy(mut self, store: Arc<Store>) -> Self {
        self.policy = Some(store);
        self
    }

    /// Give the turns of a Queen or guard the GitHub token of these settings.
    pub fn with_role_box(mut self, settings: Arc<Settings>) -> Self {
        self.role_box = Some(settings);
        self
    }

    /// Answer claude's tool asks through `hub`; without one every ask denies.
    pub fn with_approvals(mut self, hub: Arc<ApprovalHub>) -> Self {
        self.approvals = Some(hub);
        self
    }

    /// Test seam: called before `cmd.spawn()` (`false`) and right after it (`true`),
    /// before the process is recorded on the turn.
    #[doc(hidden)]
    pub fn with_spawn_hook(
        mut self,
        hook: impl Fn(&Session, bool) + Send + Sync + 'static,
    ) -> Self {
        self.spawn_hook = Some(Arc::new(hook));
        self
    }

    fn incus(&self) -> Command {
        let mut cmd = crate::child_start::command("incus");
        if !self.incus_project.is_empty() && self.incus_project != "default" {
            cmd.args(["--project", &self.incus_project]);
        }
        cmd
    }

    /// Runs `argv` in the turn's container and returns the start of its stdout. The
    /// container is untrusted: a call that hangs is killed after `IN_CONTAINER_TIMEOUT`
    /// and at most `IN_CONTAINER_OUTPUT` bytes are read, so Stop always goes on.
    fn in_container(&self, turn: &RoleTurn, argv: &[&str]) -> String {
        let Ok(mut child) = self
            .incus()
            .args(["exec", &turn.container, "--"])
            .args(argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return String::new();
        };
        let deadline = Instant::now() + IN_CONTAINER_TIMEOUT;
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.wait();
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let _ = stdout.take(IN_CONTAINER_OUTPUT).read_to_end(&mut out);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The turn's process group in the container, from its pid file.
    fn role_group(&self, turn: &RoleTurn) -> Option<u32> {
        self.in_container(turn, &["cat", &turn.pid_file()])
            .trim()
            .parse()
            .ok()
    }

    fn kill_role_group(&self, turn: &RoleTurn, group: u32, sig: &str) {
        let group = group.to_string();
        let argv = ["sh", "-c", ROLE_KILL, "hive-kill", &group, sig, &turn.token];
        self.in_container(turn, &argv);
    }

    /// Where the CLI runs: never on the host for a Hive-role session.
    fn place(
        &self,
        session: &Session,
        argv: Vec<String>,
    ) -> Result<(Command, Option<RoleTurn>), String> {
        if session.role == SessionRole::Chat {
            let mut cmd = crate::child_start::command(&argv[0]);
            cmd.args(&argv[1..]);
            if !session.worktree.is_empty() && std::path::Path::new(&session.worktree).is_dir() {
                cmd.current_dir(&session.worktree);
            } else if session.project == crate::director::runner::PROJECT {
                return Err("the folder of this Director scan is missing".into());
            }
            return Ok((cmd, None));
        }
        if session.container.is_empty() {
            return Err(format!(
                "{} session has no container; its prompts never run on the host",
                session.role.as_str()
            ));
        }
        let mut cmd = self.incus();
        let cwd = match &self.policy {
            Some(store) => Settings::cwd(store, session)?,
            None => "/work".into(),
        };
        cmd.args(["exec", &session.container, "--cwd", &cwd]);
        let spec = ContainerSpec {
            name: session.container.clone(),
            project: session.project.clone(),
            slice: session.slice.clone(),
            role: session.role,
            worktree: session.worktree.clone(),
            command: vec![],
            role_box: None,
            env: match &self.policy {
                Some(store) => store
                    .resolve_session_policy_env(session.role, &hive_core::hostname())
                    .map_err(|e| format!("cannot resolve the {} policy: {e}", session.role.as_str()))?,
                None => HashMap::new(),
            },
        };
        let mut env: Vec<_> = spec.role_env().into_iter().collect();
        env.sort();
        for (k, v) in env {
            cmd.args(["--env", &format!("{k}={v}")]);
        }
        let turn = RoleTurn::new(session);
        cmd.args(["--env", &format!("HIVE_TURN={}", turn.token)]);
        cmd.arg("--");
        cmd.args([
            "setsid",
            "sh",
            "-c",
            ROLE_WRAPPER,
            "hive-turn",
            &turn.pid_file(),
        ]);
        cmd.args(argv);
        Ok((cmd, Some(turn)))
    }
}

/// A CLI's argv, built up like a `Command` before it is placed.
struct Argv(Vec<String>);

impl Argv {
    fn new(program: &str) -> Self {
        Self(vec![program.to_string()])
    }
    fn arg(&mut self, a: impl Into<String>) -> &mut Self {
        self.0.push(a.into());
        self
    }
    fn args<I: IntoIterator<Item = S>, S: Into<String>>(&mut self, a: I) -> &mut Self {
        self.0.extend(a.into_iter().map(Into::into));
        self
    }
}

/// How long a codex session that another process still holds gets before the one retry.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Ends the message of an agy turn in which agy refused a tool.
const AGY_REFUSED: &str =
    "agy cannot ask for permission in a chat. Choose Full access or use Terminal view.";

/// Records any tool kinds that agy's JSON output says it refused; it ends with code 0 then.
fn collect_agy_refused(line: &str, kinds: &mut Vec<&'static str>) {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let Some(list) = v["denied_actions"].as_array() else {
        return;
    };
    for denied in list {
        let kind = match denied["action"].as_str().unwrap_or_default() {
            "command" | "unsandboxed" => "a shell command",
            "write_file" => "a file edit",
            "read_file" => "a file read",
            "mcp" => "an MCP tool",
            "read_url" | "execute_url" => "a web request",
            _ => "a tool",
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
}

/// Whether `out`, of a turn that showed nothing, says that the CLI cannot find `id`.
fn session_lost(cli: &str, id: &str, out: &TurnOutput) -> bool {
    let text = &out.assistant_text;
    match cli {
        "codex" => text.contains(&format!("no rollout found for thread id {id}")),
        // pi asks whether to fork a session of another folder; without an answer it ends.
        "pi" => {
            text.contains(&format!("No session found matching '{id}'"))
                || text.contains("Session found in different project")
        }
        "agy" => text.contains(&format!("conversation \"{id}\" not found")),
        _ => false,
    }
}

impl CliChatDriver {
    /// Runs the CLI once in `target`, which claude ignores.
    #[allow(clippy::too_many_arguments)]
    fn run_once(
        &self,
        turn: &Arc<Turn>,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        target: &CliSession,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let director = session.project == crate::director::runner::PROJECT;
        let resume = match target {
            CliSession::Resume(id) => Some(id.as_str()),
            _ => None,
        };
        let (model, effort) = (opts.model.as_deref(), opts.effort.as_deref());
        let perms = if director {
            let Some(args) = crate::cli_perms::scan_args(cli, &opts.mcp.args) else {
                return TurnOutput {
                    assistant_text: format!("{cli} cannot run a Director scan without tools"),
                    native_session_id: None,
                    exit_code: 126,
                };
            };
            args
        } else {
            match opts.launch(cli, session.role) {
                Ok(p) => p.args,
                Err(e) => {
                    return TurnOutput {
                        assistant_text: e,
                        native_session_id: None,
                        exit_code: 126,
                    };
                }
            }
        };
        let argv = match cli {
            "claude" => {
                let mut c = Argv::new("claude");
                c.args([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    "--permission-prompt-tool",
                    "stdio",
                ]);
                if let Some(m) = model.filter(|s| !s.is_empty()) {
                    c.args(["--model", m]);
                }
                if let Some(e) = effort.filter(|s| !s.is_empty()) {
                    c.args(["--effort", e]);
                }
                let fork_resume = opts.fork_resume.as_deref().filter(|s| !s.is_empty());
                let resume = fork_resume.or_else(|| {
                    session
                        .native_session_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                });
                if let Some(sid) = resume {
                    c.args(["--resume", sid]);
                    if fork_resume.is_some() {
                        c.arg("--fork-session");
                    }
                }
                // The prompt goes to stdin, so it never shows in `ps` (M6-R12).
                c.args(perms);
                c
            }
            "pi" => {
                let mut c = Argv::new("pi");
                c.arg("-p");
                if let Some(m) = model.filter(|s| !s.is_empty()) {
                    let full = match effort.filter(|e| !e.is_empty()) {
                        Some(e) if !m.contains(':') => format!("{m}:{e}"),
                        _ => m.to_string(),
                    };
                    c.args(["--model", &full]);
                }
                c.args(perms);
                match target {
                    CliSession::Unnamed => {}
                    CliSession::New(id) => {
                        c.args(["--session-id", id]);
                    }
                    CliSession::Resume(id) => {
                        c.args(["--session", id]);
                    }
                }
                if prompt.starts_with('-') {
                    c.arg("--");
                }
                c.arg(prompt);
                c
            }
            "codex" => {
                let mut c = Argv::new("codex");
                c.args(["exec", "--json"]);
                // The user chose the folder in Hive (M6-R172); a scan has the flag already.
                if !director {
                    c.arg("--skip-git-repo-check");
                }
                if let Some(m) = model.filter(|s| !s.is_empty()) {
                    c.args(["-m", m]);
                }
                if let Some(e) = effort.filter(|s| !s.is_empty()) {
                    c.args(["-c", &format!("model_reasoning_effort=\"{e}\"")]);
                }
                c.args(perms);
                // `codex exec resume` itself knows no `--sandbox`: all flags go before it.
                if let Some(id) = resume {
                    c.args(["resume", id]);
                }
                if prompt.starts_with('-') {
                    c.arg("--");
                }
                c.arg(prompt);
                c
            }
            "agy" => {
                let mut c = Argv::new("agy");
                c.args(["--output-format", "json"]);
                if let Some(m) = model.filter(|s| !s.is_empty()) {
                    c.args(["--model", m]);
                }
                if let Some(e) = effort.filter(|s| !s.is_empty()) {
                    c.args(["--effort", e]);
                }
                c.args(perms);
                if let Some(id) = resume {
                    c.args(["--conversation", id]);
                }
                c.arg(format!("--print={prompt}"));
                c
            }
            other => {
                return TurnOutput {
                    assistant_text: format!("unsupported CLI: {other}"),
                    native_session_id: None,
                    exit_code: 127,
                };
            }
        };

        let (mut cmd, role) = match self.place(session, argv.0) {
            Ok(placed) => placed,
            Err(e) => {
                return TurnOutput {
                    assistant_text: e,
                    native_session_id: None,
                    exit_code: 126,
                };
            }
        };
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if role.is_none() {
            cmd.env("HIVE_TURN", &turn.mark);
        }
        if cli == "agy" && role.is_none() {
            cmd.envs(crate::providers::detect::agy_env());
        }
        cmd.envs(&opts.mcp.env);
        if cli == "claude" {
            cmd.stdin(Stdio::piped());
        } else if director || resume.is_some() {
            cmd.stdin(Stdio::null());
        }
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);

        if let Some(hook) = &self.spawn_hook {
            hook(session, false);
        }
        if turn.stopped() {
            return TurnOutput {
                assistant_text: String::new(),
                native_session_id: None,
                exit_code: -1,
            };
        }
        let Ok(mut child) = cmd.spawn() else {
            return TurnOutput {
                assistant_text: format!("failed to launch `{cli}`"),
                native_session_id: None,
                exit_code: 127,
            };
        };
        if let Some(hook) = &self.spawn_hook {
            hook(session, true);
        }
        let running = Running {
            pid: child.id(),
            role,
            cancelling: false,
        };
        let stopped = {
            let mut state = turn.state.lock().unwrap();
            state.run = Some(running);
            state.stopped
        };
        // A stop that came while the process started found nothing to signal.
        if stopped {
            self.kill_run(turn);
        }

        // Each pipe has a thread that reads it to its end: a CLI that fills one would
        // otherwise block, and a child that stays may hold it for longer than the turn.
        let tail = Arc::new(Mutex::new(Vec::new()));
        let (err_open, err_end) = mpsc::channel::<()>();
        if let Some(mut err) = child.stderr.take() {
            let tail = tail.clone();
            std::thread::spawn(move || {
                let _open = err_open;
                let mut buf = [0u8; 8192];
                while let Ok(n @ 1..) = err.read(&mut buf) {
                    let mut tail = tail.lock().unwrap();
                    tail.extend_from_slice(&buf[..n]);
                    let cut = tail.len().saturating_sub(STDERR_TAIL);
                    tail.drain(..cut);
                }
            });
        }
        let (line_tx, lines) = mpsc::sync_channel(4);
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || read_lines(out, |line| line_tx.send(line).is_ok()));
        }

        let mut control = child.stdin.take().map(|stdin| {
            let mode = opts.permission_mode.as_deref();
            let mode = mode.unwrap_or(crate::cli_perms::DEFAULT_MODE);
            Control::start(stdin, prompt, self.approvals.clone(), session, mode)
        });
        let mut parser = TurnParser::default();
        let mut refused = Vec::new();
        let mut too_long: Vec<usize> = Vec::new();
        let mut ended: Option<(Option<ExitStatus>, Instant)> = None;
        let pid = child.id();
        // Ends what the CLI left in its group before reaping, so the zombie still pins `pid`/PGID.
        let over = |child: &mut std::process::Child| {
            let mut state = turn.state.lock().unwrap();
            state.run = None;
            kill_group(pid, "-KILL");
            drop(state);
            let status = child.wait().ok();
            turn.end_left();
            Some((status, Instant::now()))
        };
        loop {
            let got = lines.recv_timeout(Duration::from_millis(20));
            match &got {
                Ok(OutLine::Text(line)) => {
                    if let Some(c) = control.as_mut() {
                        c.on_line(line);
                    }
                    parser.feed(line, emit);
                    if cli == "agy" {
                        collect_agy_refused(line, &mut refused);
                    }
                }
                Ok(OutLine::TooLong(size)) => too_long.push(*size),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            match &ended {
                None => {
                    if child_exited(pid, false) {
                        ended = over(&mut child);
                    }
                }
                Some((_, at)) => {
                    turn.end_left();
                    if at.elapsed() >= PIPE_WAIT && (got.is_err() || at.elapsed() >= 5 * PIPE_WAIT) {
                        break;
                    }
                }
            }
        }
        let status = match ended {
            Some((status, _)) => status,
            None => {
                let _ = child_exited(pid, true);
                over(&mut child).and_then(|(status, _)| status)
            }
        };
        if let Some(c) = control {
            c.finish();
        }
        if let Some(usage) = parser.usage() {
            emit(TurnPiece::Usage(usage.clone()));
        }
        let mut exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
        // Nothing is sent: the thread drops its end once stderr is closed.
        let _ = err_end.recv_timeout(PIPE_WAIT);
        let stderr = String::from_utf8_lossy(&tail.lock().unwrap()).trim().to_string();
        for note in left_out(&too_long, parser.cut()) {
            emit(TurnPiece::Message { kind: "notice".into(), content: note, meta: Some(json!({"cli": cli})) });
        }
        let mut assistant_text = parser.reply();
        if !refused.is_empty() {
            let note = format!("agy did not run {}: {AGY_REFUSED}", refused.join(", "));
            let gap = if assistant_text.is_empty() { "" } else { "\n\n" };
            if !opts.is_handoff {
                emit(TurnPiece::Text(format!("{gap}{note}")));
                emit(TurnPiece::Flush);
            }
            assistant_text.push_str(&format!("{gap}{note}"));
            if opts.is_handoff {
                assistant_text = format!("The handoff failed. {assistant_text}");
                if exit_code == 0 {
                    exit_code = 1;
                }
            }
        }
        TurnOutput {
            assistant_text: if !assistant_text.is_empty() {
                assistant_text
            } else if stderr.is_empty() {
                format!("({cli} exited with status {exit_code})")
            } else {
                format!("({cli} exited with status {exit_code})\n{stderr}")
            },
            native_session_id: match (cli, target) {
                // pi prints no id in text mode; keep the generated one only on a clean exit.
                ("pi", CliSession::New(id)) if exit_code == 0 => Some(id.clone()),
                ("pi", _) => None,
                _ => parser.native_session_id().map(str::to_string),
            },
            exit_code,
        }
    }

    /// Runs the turn, with the retries its CLI session may need.
    fn run_tries(
        &self,
        turn: &Arc<Turn>,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        // A try that showed something may have done work: it never runs again.
        let mut run = || {
            let mut shown = false;
            let target = &opts.cli_session;
            let out = self.run_once(turn, session, prompt, cli, opts, target, &mut |p| {
                shown |= p != TurnPiece::Flush;
                emit(p)
            });
            (out, shown)
        };
        let (mut out, mut worked) = run();
        let CliSession::Resume(id) = &opts.cli_session else {
            return out;
        };
        if cli == "codex" && !worked && out.assistant_text.contains("already has an active writer") {
            if !turn.wait(LOCK_WAIT) {
                return out;
            }
            (out, worked) = run();
        }
        if worked || turn.stopped() || !session_lost(cli, id, &out) {
            return out;
        }
        emit(TurnPiece::Message {
            kind: "notice".into(),
            content: format!(
                "{cli} could not find its earlier session. This turn runs in a new session, \
                 which does not know the earlier messages."
            ),
            meta: Some(json!({"cli": cli, "session_lost": true})),
        });
        let fresh = CliSession::fresh(cli);
        self.run_once(turn, session, prompt, cli, opts, &fresh, emit)
    }

    /// Signals the turn's CLI, if it runs, once per process, and returns at once.
    fn kill_run(&self, turn: &Arc<Turn>) {
        let mut state = turn.state.lock().unwrap();
        let Some(run) = state.run.as_mut() else {
            return;
        };
        if std::mem::replace(&mut run.cancelling, true) {
            return;
        }
        let pid = run.pid;
        let this = turn.clone();
        let Some(role) = run.role.clone() else {
            kill_group(pid, "-TERM");
            drop(state);
            std::thread::spawn(move || {
                std::thread::sleep(KILL_GRACE);
                this.kill_if_running(pid);
            });
            return;
        };
        // A role turn's CLI runs in the container, out of reach of the host group:
        // signal its group there first (M6-R9), once per turn.
        drop(state);
        let driver = self.clone();
        std::thread::spawn(move || {
            let mut group = driver.role_group(&role);
            let marked = group.is_none();
            if marked {
                driver.in_container(&role, &["touch", &role.stop_file()]);
                group = driver.role_group(&role);
            }
            if let Some(g) = group {
                driver.kill_role_group(&role, g, "TERM");
            }
            std::thread::sleep(KILL_GRACE);
            let (pid_file, stop_file) = (role.pid_file(), role.stop_file());
            let mut done = vec!["rm", "-f", &pid_file];
            if let Some(g) = group.or_else(|| driver.role_group(&role)) {
                driver.kill_role_group(&role, g, "KILL");
                if marked {
                    done.push(&stop_file);
                }
            }
            this.kill_if_running(pid);
            // The mark of a CLI that never started stays: it may still be about to.
            driver.in_container(&role, &done);
        });
    }
}

impl ChatDriver for CliChatDriver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let turn = Arc::new(Turn { mark: uuid::Uuid::new_v4().to_string(), ..Turn::default() });
        let sid = session.id.clone();
        self.turns.lock().unwrap().insert(sid, turn.clone());
        let out = self.run_tries(&turn, session, prompt, cli, opts, emit);
        // A stop counts for this turn only.
        self.turns.lock().unwrap().remove(&session.id);
        // One that came after the CLI had ended.
        turn.end_left();
        out
    }

    fn cancel(&self, session: &Session) {
        let Some(turn) = self.turns.lock().unwrap().get(&session.id).cloned() else {
            return;
        };
        turn.state.lock().unwrap().stopped = true;
        turn.stop.notify_all();
        self.kill_run(&turn);
    }

    fn end(&self, session: &Session) {
        if let Some(turn) = self.turns.lock().unwrap().get(&session.id) {
            turn.state.lock().unwrap().with_all = true;
        }
        self.cancel(session);
    }
}

/// claude's side of the stdio control protocol: a writer thread owns stdin, and
/// each `can_use_tool` ask waits on the hub in a thread of its own, so the
/// stdout reader never blocks on an approval. `None` on the channel closes stdin.
struct Control {
    tx: Option<mpsc::Sender<Option<String>>>,
    writer: std::thread::JoinHandle<()>,
    asks: Vec<std::thread::JoinHandle<()>>,
    hub: Option<Arc<ApprovalHub>>,
    session: Session,
    mode: String,
}

impl Control {
    fn start(
        mut stdin: std::process::ChildStdin,
        prompt: &str,
        hub: Option<Arc<ApprovalHub>>,
        session: &Session,
        mode: &str,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Option<String>>();
        let first = json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "text", "text": prompt}]}});
        let _ = tx.send(Some(first.to_string()));
        let writer = std::thread::spawn(move || {
            while let Ok(Some(line)) = rx.recv() {
                if writeln!(stdin, "{line}")
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            tx: Some(tx),
            writer,
            asks: Vec::new(),
            hub,
            session: session.clone(),
            mode: mode.into(),
        }
    }

    fn on_line(&mut self, line: &str) {
        let Some(tx) = &self.tx else { return };
        match control_of(line) {
            // claude reads nothing more, even while an ask it gave up still waits.
            Some(ControlLine::End) => {
                let _ = tx.send(None);
                self.tx = None;
            }
            Some(ControlLine::Other {
                request_id,
                subtype,
            }) => {
                let error = format!("unsupported control request: {subtype}");
                let _ = tx.send(Some(control_reply(
                    &request_id,
                    "error",
                    json!({"error": error}),
                )));
            }
            Some(ControlLine::Ask {
                request_id,
                tool,
                input,
            }) => {
                let (hub, s, mode) = (self.hub.clone(), self.session.clone(), self.mode.clone());
                let tx = tx.clone();
                self.asks.push(std::thread::spawn(move || {
                    let decision = match hub {
                        Some(hub) => hub.decide(&s, &tool, input, &mode),
                        None => Decision::Deny {
                            message: "hived has no approval hub".into(),
                        },
                    };
                    let response = json!({"response": decision});
                    let _ = tx.send(Some(control_reply(&request_id, "success", response)));
                }));
            }
            None => {}
        }
    }

    /// After the CLI exited: an ask nobody can use any more is cancelled, also
    /// one whose thread reaches the hub only after the first cancel.
    fn finish(self) {
        drop(self.tx);
        while self.asks.iter().any(|a| !a.is_finished()) {
            if let Some(hub) = &self.hub {
                hub.cancel_session(&self.session.id);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for a in self.asks {
            let _ = a.join();
        }
        let _ = self.writer.join();
    }
}

/// A `control_response` line: `body`'s fields go next to subtype and request_id.
fn control_reply(request_id: &str, subtype: &str, body: Value) -> String {
    let mut response = json!({"subtype": subtype, "request_id": request_id});
    if let (Some(r), Value::Object(b)) = (response.as_object_mut(), body) {
        r.extend(b);
    }
    json!({"type": "control_response", "response": response}).to_string()
}

/// How long the output of a CLI that has ended is still read, if a child holds the pipe.
const PIPE_WAIT: Duration = Duration::from_secs(2);

/// What the chat says about output over the limits, `too_long` being the sizes of lines.
fn left_out(too_long: &[usize], cut: bool) -> Vec<String> {
    let mb = |bytes: usize| format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0));
    let limit = mb(crate::stream::MAX_LINE_BYTES);
    let mut notes = Vec::new();
    match too_long {
        [] => {}
        [size] => notes.push(format!("Hive left out one line of the output: it had {}, the limit is {limit}.", mb(*size))),
        all => notes.push(format!(
            "Hive left out {} lines of the output: the largest had {}, the limit is {limit}.",
            all.len(),
            mb(all.iter().copied().max().unwrap_or_default())
        )),
    }
    if cut {
        notes.push(format!("The reply was too long: Hive kept the first {}.", mb(crate::stream::MAX_TEXT_BYTES)));
    }
    notes
}

/// How much of a failed CLI's stderr is kept for the reply.
const STDERR_TAIL: usize = 4 * 1024;

/// prompt, cli, model, effort, permission mode.
pub type RecordedCall = (String, String, Option<String>, Option<String>, Option<String>);

#[derive(Default)]
pub struct FakeChatDriver {
    pub calls: Mutex<Vec<RecordedCall>>,
    pub reply_prefix: Mutex<String>,
}

impl FakeChatDriver {
    pub fn calls_snapshot(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl ChatDriver for FakeChatDriver {
    fn run_turn(
        &self,
        _session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let (model, effort) = (opts.model.as_deref(), opts.effort.as_deref());
        self.calls.lock().unwrap().push((
            prompt.to_string(),
            cli.to_string(),
            opts.model.clone(),
            opts.effort.clone(),
            opts.permission_mode.clone(),
        ));
        let prefix = self.reply_prefix.lock().unwrap().clone();
        emit(TurnPiece::Message {
            kind: "tool_use".into(),
            content: "bash".into(),
            meta: Some(json!({"command": "git status"})),
        });
        let assistant_text = format!(
            "{}[{cli}/{}/{}] echo: {prompt}",
            prefix,
            model.unwrap_or("default"),
            effort.unwrap_or("default")
        );
        emit(TurnPiece::Text(assistant_text.clone()));
        TurnOutput {
            assistant_text,
            native_session_id: Some("native-sess-1".into()),
            exit_code: 0,
        }
    }
}

#[derive(serde::Serialize)]
pub struct TurnActivity {
    pub state: String,
    pub cli: Option<String>,
}

impl Store {
    // One indexed query for the entire sidebar, without returning prompt text.
    pub fn turn_activity(&self) -> rusqlite::Result<std::collections::HashMap<String, TurnActivity>> {
        self.with_conn(|conn| {
            let mut query = conn.prepare(
                "SELECT s.id, CASE WHEN q.id IS NOT NULL THEN 'working'
                    WHEN m.kind = 'error' THEN 'error'
                    WHEN m.kind = 'assistant' THEN 'finished' ELSE 'ready' END, q.cli
                 FROM sessions s
                 LEFT JOIN prompt_queue q ON q.id = (
                    SELECT id FROM prompt_queue WHERE session_id = s.id
                    AND status IN ('queued','running') AND NOT EXISTS (
                      SELECT 1 FROM prompt_queue WHERE session_id = s.id
                      AND status IN ('failed','stopped','usage','usage_fallback'))
                    ORDER BY id LIMIT 1)
                 LEFT JOIN chat_messages m ON m.id = (
                    SELECT id FROM chat_messages WHERE session_id = s.id ORDER BY id DESC LIMIT 1)
                 WHERE s.status != 'archived' AND s.project != '__director'",
            )?;
            query.query_map([], |row| {
                Ok((row.get(0)?, TurnActivity { state: row.get(1)?, cli: row.get(2)? }))
            })?.collect()
        })
    }

    pub fn init_chat_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS chat_messages (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   turn INTEGER NOT NULL,
                   role TEXT NOT NULL,
                   kind TEXT NOT NULL,
                   content TEXT NOT NULL,
                   meta_json TEXT,
                   ts INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS prompt_queue (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   prompt TEXT NOT NULL,
                   cli TEXT,
                   model TEXT,
                   effort TEXT,
                   status TEXT NOT NULL DEFAULT 'queued',
                   created_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS chat_latest ON chat_messages(session_id, id);
                 CREATE INDEX IF NOT EXISTS queue_pending ON prompt_queue(session_id, id)
                    WHERE status IN ('queued','running');
                 CREATE TABLE IF NOT EXISTS daemon_settings (
                   key TEXT PRIMARY KEY,
                   value TEXT NOT NULL
                 );",
            )?;
            // Queues from before the position column keep their id order.
            let has_position = conn
                .prepare("SELECT 1 FROM pragma_table_info('prompt_queue') WHERE name = 'position'")?
                .exists([])?;
            if !has_position {
                conn.execute_batch(
                    "ALTER TABLE prompt_queue ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
                     UPDATE prompt_queue SET position = id;",
                )?;
            }
            let has_mode = conn
                .prepare("SELECT 1 FROM pragma_table_info('prompt_queue') WHERE name = 'permission_mode'")?
                .exists([])?;
            if !has_mode {
                conn.execute_batch("ALTER TABLE prompt_queue ADD COLUMN permission_mode TEXT")?;
            }
            let has_resets_at = conn
                .prepare("SELECT 1 FROM pragma_table_info('prompt_queue') WHERE name = 'resets_at'")?
                .exists([])?;
            if !has_resets_at {
                conn.execute_batch("ALTER TABLE prompt_queue ADD COLUMN resets_at TEXT")?;
            }
            let has_handoff = conn
                .prepare("SELECT 1 FROM pragma_table_info('prompt_queue') WHERE name = 'handoff'")?
                .exists([])?;
            if !has_handoff {
                conn.execute_batch("ALTER TABLE prompt_queue ADD COLUMN handoff TEXT")?;
            }
            Ok(())
        })
    }

    pub fn get_sleep_settings(&self) -> rusqlite::Result<SleepSettings> {
        let mut s = SleepSettings::default();
        self.with_conn(|conn| {
            if let Some(m) = conn
                .query_row(
                    "SELECT value FROM daemon_settings WHERE key = 'sleep_mode'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                && let Some(parsed) = SleepMode::parse(&m)
            {
                s.mode = parsed;
            }
            if let Some(mins) = conn
                .query_row(
                    "SELECT value FROM daemon_settings WHERE key = 'sleep_idle_minutes'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                && let Ok(n) = mins.parse::<i64>()
                && n >= 1
            {
                s.idle_minutes = n;
            }
            Ok(())
        })?;
        Ok(s)
    }

    pub fn set_sleep_settings(&self, s: &SleepSettings) -> Result<SleepSettings, String> {
        if s.idle_minutes < 1 {
            return Err("idle_minutes must be >= 1".into());
        }
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO daemon_settings (key, value) VALUES ('sleep_mode', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![s.mode.as_str()],
            )?;
            conn.execute(
                "INSERT INTO daemon_settings (key, value) VALUES ('sleep_idle_minutes', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![s.idle_minutes.to_string()],
            )?;
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        Ok(s.clone())
    }

    pub fn append_chat_message(
        &self,
        session_id: &str,
        turn: i64,
        role: &str,
        kind: &str,
        content: &str,
        meta: Option<&Value>,
    ) -> rusqlite::Result<ChatMessage> {
        let ts = unix_now();
        let meta_json = meta.map(|v| v.to_string());
        let id = self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_messages (session_id, turn, role, kind, content, meta_json, ts)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![session_id, turn, role, kind, content, meta_json, ts],
            )?;
            Ok(conn.last_insert_rowid())
        })?;
        Ok(ChatMessage {
            id,
            session_id: session_id.to_string(),
            turn,
            role: role.to_string(),
            kind: kind.to_string(),
            content: content.to_string(),
            meta: meta.cloned(),
            ts,
        })
    }

    pub fn next_turn_number(&self, session_id: &str) -> rusqlite::Result<i64> {
        self.with_conn(|conn| {
            let max: i64 = conn.query_row(
                "SELECT COALESCE(MAX(turn), 0) FROM chat_messages WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )?;
            Ok(max + 1)
        })
    }

    pub fn list_chat_messages(&self, session_id: &str) -> rusqlite::Result<Vec<ChatMessage>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, session_id, turn, role, kind, content, meta_json, ts
                 FROM chat_messages WHERE session_id = ?1 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![session_id], |r| {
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
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    }

    pub fn enqueue_prompt(
        &self,
        session_id: &str,
        req: &SendPromptRequest,
    ) -> Result<QueuedPrompt, String> {
        if req.prompt.trim().is_empty() {
            return Err("prompt cannot be empty".into());
        }
        if let Some(ref cli) = req.cli
            && !cli.is_empty()
            && !ALLOWED_CLIS.contains(&cli.as_str())
        {
            return Err(format!(
                "invalid cli {cli:?}; expected one of: {}",
                ALLOWED_CLIS.join(", ")
            ));
        }
        if let Some(ref m) = req.permission_mode
            && !crate::cli_perms::MODES.contains(&m.as_str())
        {
            return Err(format!(
                "invalid permission_mode {m:?}; expected one of: {}",
                crate::cli_perms::MODES.join(", ")
            ));
        }
        let now = unix_now();
        let id = self
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO prompt_queue (session_id, prompt, cli, model, effort, status, created_at, position, permission_mode)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6,
                       (SELECT COALESCE(MAX(position), 0) + 1 FROM prompt_queue WHERE session_id = ?1), ?7)",
                    params![
                        session_id,
                        req.prompt.trim(),
                        req.cli,
                        req.model,
                        req.effort,
                        now,
                        req.permission_mode
                    ],
                )?;
                conn.query_row(
                    &format!("SELECT {QUEUE_COLS} FROM prompt_queue WHERE id = ?1"),
                    params![conn.last_insert_rowid()],
                    queued_from_row,
                )
            })
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub fn list_queued_prompts(&self, session_id: &str) -> rusqlite::Result<Vec<QueuedPrompt>> {
        self.with_conn(|conn| list_queue(conn, session_id))
    }

    pub fn pop_next_queued_prompt(&self, session_id: &str) -> rusqlite::Result<Option<QueuedPrompt>> {
        self.with_conn(|conn| {
            let item: Option<QueuedPrompt> = conn
                .query_row(
                    &format!(
                        "SELECT {QUEUE_COLS} FROM prompt_queue
                         WHERE session_id = ?1 AND status = 'queued' AND NOT EXISTS (
                           SELECT 1 FROM prompt_queue WHERE session_id = ?1
                           AND status IN ('failed', 'stopped', 'usage', 'usage_fallback'))
                         ORDER BY position, id LIMIT 1"
                    ),
                    params![session_id],
                    queued_from_row,
                )
                .optional()?;
            if let Some(ref q) = item {
                conn.execute(
                    "UPDATE prompt_queue SET status = 'running' WHERE id = ?1",
                    params![q.id],
                )?;
            }
            Ok(item)
        })
    }

    pub fn complete_queued_prompt(&self, id: i64) -> rusqlite::Result<()> {
        self.set_queued_status(id, "done")
    }

    fn set_queued_status(&self, id: i64, status: &str) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE prompt_queue SET status = ?2 WHERE id = ?1",
                params![id, status],
            )?;
            Ok(())
        })
    }

    /// Ends the pause that `p` made, unless it ended meanwhile: usage pauses lift
    /// by themselves, and their prompt may already run.
    pub fn end_pause(&self, p: &QueuedPrompt, status: &str) -> Result<(), QueueEditError> {
        let n = self.with_conn(|conn| {
            conn.execute(
                "UPDATE prompt_queue SET status = ?2 WHERE id = ?1 AND status = ?3",
                params![p.id, status, p.status],
            )
        })?;
        (n > 0).then_some(()).ok_or(QueueEditError::NotQueued)
    }

    /// Ends prompt `id`'s run with `end`, or `stopped` if a stop marked it, or `done`
    /// if a steer did. Reads the mark and writes in one step, so a stop cannot land
    /// between them. Returns the status the prompt had.
    pub fn finish_queued_prompt(&self, id: i64, end: &str) -> rusqlite::Result<Option<String>> {
        self.with_conn(|conn| {
            let mark: Option<String> = conn
                .query_row(
                    "SELECT status FROM prompt_queue WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let status = match mark.as_deref() {
                Some("stopping") => "stopped",
                Some("steering") => "done",
                _ => end,
            };
            conn.execute(
                "UPDATE prompt_queue SET status = ?2 WHERE id = ?1",
                params![id, status],
            )?;
            Ok(mark)
        })
    }

    /// Marks the session as running a turn, unless it is sleeping, archived, a role that was
    /// ended (it has no container), or was stopped since `seen` was read. When it refuses, pauses prompt `id` as stopped so the drain
    /// exits cleanly instead of looping on a halted session.
    fn begin_turn(&self, session_id: &str, seen: SessionStatus, id: i64) -> rusqlite::Result<bool> {
        self.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE sessions SET status = 'running', stop_reason = NULL, updated_at = ?2
                 WHERE id = ?1 AND status NOT IN ('sleeping', 'archived')
                   AND (role = 'chat' OR status NOT IN ('stopped', 'failed', 'gave_up'))
                   AND (status <> 'stopped' OR (?3 = 'stopped'
                     AND EXISTS (SELECT 1 FROM prompt_queue WHERE id = ?4 AND status = 'running')))",
                params![session_id, unix_now(), seen.as_str(), id],
            )?;
            if n == 0 {
                conn.execute(
                    "UPDATE prompt_queue SET status = 'stopped'
                     WHERE id = ?1 AND status IN ('running', 'stopping', 'steering')",
                    params![id],
                )?;
            }
            Ok(n > 0)
        })
    }

    /// Pauses prompt `id` if the session is sleeping or archived, without touching its status.
    fn pause_if_sleeping_or_archived(&self, session_id: &str, id: i64) -> rusqlite::Result<bool> {
        self.with_conn(|conn| {
            let n = conn.execute(
                "UPDATE prompt_queue SET status = 'stopped'
                 WHERE id = ?2 AND status IN ('running', 'stopping', 'steering')
                   AND EXISTS (SELECT 1 FROM sessions WHERE id = ?1
                     AND status IN ('sleeping', 'archived'))",
                params![session_id, id],
            )?;
            Ok(n > 0)
        })
    }

    /// Sets the session idle after the turn of prompt `id` and returns true. A session that
    /// was stopped, put to sleep or archived meanwhile keeps its state, and the prompts that
    /// wait in its queue pause as after Stop: the next one would start it again.
    fn end_turn(&self, session_id: &str, id: i64) -> rusqlite::Result<bool> {
        self.with_conn(|conn| {
            let idle = conn.execute(
                "UPDATE sessions SET status = 'idle', stop_reason = NULL, updated_at = ?2
                 WHERE id = ?1 AND status = 'running'",
                params![session_id, unix_now()],
            )?;
            if idle == 0 {
                conn.execute(
                    "UPDATE prompt_queue SET status = 'stopped' WHERE id = ?2 AND status = 'done'
                     AND EXISTS (SELECT 1 FROM sessions WHERE id = ?1
                       AND status IN ('stopped', 'sleeping', 'archived'))
                     AND EXISTS (SELECT 1 FROM prompt_queue WHERE session_id = ?1 AND status = 'queued')",
                    params![session_id, id],
                )?;
            }
            Ok(idle > 0)
        })
    }

    pub fn queued_status(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT status FROM prompt_queue WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
        })
    }

    /// Marks the session's running prompt `stopping` or `steering`, only if it is
    /// `only` when given; the drain reads the mark when the turn ends. Returns its
    /// id, or None if no such turn runs.
    pub fn mark_interrupt(
        &self,
        session_id: &str,
        mark: &str,
        only: Option<i64>,
    ) -> rusqlite::Result<Option<i64>> {
        self.with_conn(|conn| {
            conn.query_row(
                "UPDATE prompt_queue SET status = ?2
                 WHERE session_id = ?1 AND status = 'running' AND (?3 IS NULL OR id = ?3)
                 RETURNING id",
                params![session_id, mark, only],
                |r| r.get(0),
            )
            .optional()
        })
    }

    /// After a daemon restart no turn runs: a prompt left mid-turn ends `failed`,
    /// or `stopped` if a stop was under way, so its queue pauses.
    /// A turn of a loop leaves no pause: its next run would find it.
    pub fn end_interrupted_prompts(&self) -> rusqlite::Result<usize> {
        self.with_conn(|conn| {
            let ended = conn.execute(
                "UPDATE prompt_queue SET status = CASE status
                   WHEN 'stopping' THEN 'stopped' WHEN 'steering' THEN 'done' ELSE 'failed' END
                 WHERE status IN ('running', 'stopping', 'steering')",
                [],
            )?;
            // The run of a loop drops the pause its turn made; that run is gone too.
            conn.execute(
                "UPDATE prompt_queue SET status = 'cancelled' WHERE status = 'failed'
                   AND id IN (SELECT prompt_id FROM director_loop_prompts)",
                [],
            )?;
            Ok(ended)
        })
    }

    /// Whether a queued prompt can run now: one is queued and nothing holds the queue.
    pub fn has_runnable_prompt(&self, session_id: &str) -> rusqlite::Result<bool> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM prompt_queue WHERE session_id = ?1 AND status = 'queued')
                 AND NOT EXISTS (SELECT 1 FROM prompt_queue WHERE session_id = ?1
                   AND status IN ('failed', 'stopped', 'usage', 'usage_fallback'))",
                params![session_id],
                |r| r.get(0),
            )
        })
    }

    /// The prompt that failed or was stopped, which holds the queue, if any.
    pub fn paused_prompt(&self, session_id: &str) -> rusqlite::Result<Option<QueuedPrompt>> {
        self.with_conn(|conn| paused_prompt(conn, session_id))
    }

    /// Runs `id` next: before every other queued prompt.
    pub fn move_to_front(&self, session_id: &str, id: i64) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE prompt_queue SET position = (SELECT MIN(position) - 1
                   FROM prompt_queue WHERE session_id = ?1) WHERE id = ?2",
                params![session_id, id],
            )?;
            Ok(())
        })
    }

    /// Ends a pause. retry and edit run the paused prompt again first, continue
    /// runs "continue" first, cancel drops the paused prompt.
    pub fn resume_queue(
        &self,
        session_id: &str,
        action: &ResumeAction,
    ) -> Result<(), QueueEditError> {
        let Some(p) = self.paused_prompt(session_id)? else {
            return Err(QueueEditError::NotQueued);
        };
        match action {
            ResumeAction::Edit { .. } if p.handoff.is_some() => {
                return Err(QueueEditError::BadRequest("a handoff has no text to edit".into()));
            }
            // "continue" is no answer to a failed handoff: it runs again.
            ResumeAction::Continue if p.handoff.is_some() => self.end_pause(&p, "queued")?,
            ResumeAction::Retry => self.end_pause(&p, "queued")?,
            ResumeAction::Edit { prompt } => {
                if prompt.trim().is_empty() {
                    return Err(QueueEditError::BadRequest("prompt cannot be empty".into()));
                }
                self.end_pause(&p, "queued")?;
                self.edit_queued_prompt(session_id, p.id, prompt)?;
            }
            // A prompt held by a usage limit never ran: continue must not drop it (M6-R47).
            ResumeAction::Continue if p.status.starts_with("usage") => {
                self.end_pause(&p, "queued")?
            }
            ResumeAction::Continue => {
                self.end_pause(&p, "done")?;
                let req = SendPromptRequest {
                    prompt: "continue".into(),
                    cli: p.cli,
                    model: p.model,
                    effort: p.effort,
                    permission_mode: p.permission_mode,
                };
                let q = self
                    .enqueue_prompt(session_id, &req)
                    .map_err(QueueEditError::Store)?;
                self.move_to_front(session_id, q.id)?;
                return Ok(());
            }
            ResumeAction::Cancel => return self.end_pause(&p, "cancelled"),
            ResumeAction::Handoff { cli } => {
                return handoff::resume(self, session_id, cli.as_deref());
            }
        }
        Ok(self.move_to_front(session_id, p.id)?)
    }

    pub fn cancel_queued_prompt(&self, session_id: &str, id: i64) -> rusqlite::Result<bool> {
        let n = self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM prompt_queue WHERE id = ?1 AND session_id = ?2 AND status = 'queued'",
                params![id, session_id],
            )
        })?;
        Ok(n > 0)
    }

    /// Sets the text of a prompt that has not started yet.
    pub fn edit_queued_prompt(
        &self,
        session_id: &str,
        id: i64,
        prompt: &str,
    ) -> Result<(), QueueEditError> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err(QueueEditError::BadRequest("prompt cannot be empty".into()));
        }
        self.with_conn(|conn| {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT status, handoff FROM prompt_queue WHERE id = ?1 AND session_id = ?2",
                    params![id, session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok(match row {
                None => Err(QueueEditError::NotFound),
                Some((_, Some(ref h))) if h != "skip" => Err(QueueEditError::BadRequest(
                    "a handoff has no text to edit".into(),
                )),
                Some((ref s, _)) if s == "queued" => {
                    conn.execute(
                        "UPDATE prompt_queue SET prompt = ?1 WHERE id = ?2",
                        params![prompt, id],
                    )?;
                    Ok(())
                }
                Some(_) => Err(QueueEditError::NotQueued),
            })
        })?
    }

    /// Runs the queued prompts in the order of `ids`, which must name each of them once.
    pub fn reorder_queued_prompts(
        &self,
        session_id: &str,
        ids: &[i64],
    ) -> Result<(), QueueEditError> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut queued: Vec<i64> = tx
                .prepare("SELECT id FROM prompt_queue WHERE session_id = ?1 AND status = 'queued'")?
                .query_map(params![session_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut wanted = ids.to_vec();
            queued.sort_unstable();
            wanted.sort_unstable();
            if queued != wanted {
                return Ok(Err(QueueEditError::BadRequest(
                    "ids must name each queued prompt exactly once".into(),
                )));
            }
            for (pos, id) in ids.iter().enumerate() {
                tx.execute(
                    "UPDATE prompt_queue SET position = ?1 WHERE id = ?2",
                    params![pos as i64 + 1, id],
                )?;
            }
            tx.commit()?;
            Ok(Ok(()))
        })?
    }
}

/// What the user picks to end a pause.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum ResumeAction {
    Retry,
    Continue,
    Cancel,
    Edit { prompt: String },
    Handoff { cli: Option<String> },
}

/// The `paused` field of the queue: `{reason, prompt_id}`, or null. A usage pause
/// adds `resets_at`, the `cli` that is low and the `prompt`, which is not in the chat yet.
pub fn pause_json(paused: Option<QueuedPrompt>) -> Value {
    paused.map_or(Value::Null, |p| {
        let mut v = json!({"reason": p.status, "prompt_id": p.id});
        if p.status.starts_with("usage") {
            v["resets_at"] = json!(p.resets_at);
            v["prompt"] = json!(p.prompt);
            v["cli"] = json!(p.cli);
        }
        v
    })
}

/// The prompt that holds the queue. One held by a usage limit always names its CLI:
/// its own, else the one of the session (M6-R78).
fn paused_prompt(
    conn: &rusqlite::Connection,
    session_id: &str,
) -> rusqlite::Result<Option<QueuedPrompt>> {
    let mut paused = conn.query_row(
        &format!(
            "SELECT {QUEUE_COLS} FROM prompt_queue
             WHERE session_id = ?1 AND status IN ('failed', 'stopped', 'usage', 'usage_fallback') LIMIT 1"
        ),
        params![session_id],
        queued_from_row,
    )
    .optional()?;
    if let Some(p) = paused
        .as_mut()
        .filter(|p| p.status.starts_with("usage") && p.cli.is_none())
    {
        p.cli = conn.query_row(
            "SELECT COALESCE(cli, 'claude') FROM sessions WHERE id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
    }
    Ok(paused)
}

fn list_queue(
    conn: &rusqlite::Connection,
    session_id: &str,
) -> rusqlite::Result<Vec<QueuedPrompt>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {QUEUE_COLS} FROM prompt_queue
         WHERE session_id = ?1 AND status IN ('queued', 'running', 'stopping', 'steering')
         ORDER BY status = 'queued', position, id"
    ))?;
    let rows = stmt.query_map(params![session_id], queued_from_row)?;
    rows.collect()
}

/// Publishes the session's current queue as one `queue_changed` event. The store
/// stays locked until the event has its seq, so events come in the order of the
/// changes and the last one always shows the current queue. Returns the items sent.
pub fn publish_queue(
    store: &Store,
    events: &crate::events::EventHub,
    session_id: &str,
) -> Vec<QueuedPrompt> {
    store
        .with_conn(|conn| {
            let items = list_queue(conn, session_id)?;
            let paused = pause_json(paused_prompt(conn, session_id)?);
            events.publish(json!({"type": "queue_changed", "session_id": session_id, "items": items, "paused": paused}));
            Ok(items)
        })
        .unwrap_or_default()
}

/// Text deltas closer together than this are sent as one `chat_delta`, so a long
/// reply does not flood the replay buffer.
const DELTA_FLUSH: Duration = Duration::from_millis(50);

/// Fails a prompt whose turn could not be prepared and says why in the chat (M6-R66).
/// Returns the reason, or Ok if a steer ended the turn: its prompt runs next.
fn fail_unstarted(
    store: &Store,
    events: &crate::events::EventHub,
    item: &QueuedPrompt,
    cli: &str,
    reason: String,
) -> Result<(), String> {
    let sid = &item.session_id;
    let mark = store.finish_queued_prompt(item.id, "failed").ok().flatten();
    let text = format!("The turn did not start. {reason}");
    let meta = json!({"cli": cli});
    if let Ok(m) = store.next_turn_number(sid).and_then(|turn| {
        store.append_chat_message(sid, turn, "assistant", "error", &text, Some(&meta))
    }) {
        let _ = events.publish(json!({"type": "chat_message", "message": m}));
    }
    publish_queue(store, events, sid);
    match mark.as_deref() {
        Some("steering") => Ok(()),
        _ => Err(reason),
    }
}

/// Runs the turn of a prompt that was stopped before its CLI could start.
struct NotStarted;

impl ChatDriver for NotStarted {
    fn run_turn(
        &self,
        _: &Session,
        _: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        TurnOutput {
            assistant_text: String::new(),
            native_session_id: None,
            exit_code: -1,
        }
    }
}

/// Process all queued prompts for `session_id` sequentially, persisting structured
/// messages and updating `native_session_id` + `last_activity_at`.
pub fn drain_prompt_queue(
    store: &Arc<Store>,
    driver: &Arc<dyn ChatDriver>,
    events: &crate::events::EventHub,
    session_id: &str,
) -> Result<usize, String> {
    drain_prompt_queue_guarded(store, driver, events, session_id, &|_| false)
}

pub(crate) fn drain_prompt_queue_guarded(
    store: &Arc<Store>,
    driver: &Arc<dyn ChatDriver>,
    events: &crate::events::EventHub,
    session_id: &str,
    session_busy: &(dyn Fn(&str) -> bool + Sync),
) -> Result<usize, String> {
    let mut processed = 0;
    while let Some(item) = store
        .pop_next_queued_prompt(session_id)
        .map_err(|e| e.to_string())?
    {
        publish_queue(store, events, session_id);
        let session = store
            .get_session(session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("session not found: {session_id}"))?;
        if matches!(session.status, SessionStatus::Sleeping | SessionStatus::Archived)
            && store
                .pause_if_sleeping_or_archived(session_id, item.id)
                .map_err(|e| e.to_string())?
        {
            publish_queue(store, events, session_id);
            break;
        }

        let cli = item
            .cli
            .clone()
            .or_else(|| session.cli.clone())
            .unwrap_or_else(|| "claude".into());
        // A handoff to another CLI is the way off one whose usage is low, so it may still run.
        let leaves_cli = item
            .handoff
            .as_ref()
            .and_then(|h| h.to_cli.as_deref())
            .is_some_and(|to| to != cli);
        let gate = || usage_policy::gate(store, &cli);
        if let Some(block) = (!leaves_cli).then(gate).flatten() {
            usage_policy::hold(store, item.id, &block).map_err(|e| e.to_string())?;
            publish_queue(store, events, session_id);
            continue;
        }
        let director = session.project == crate::director::runner::PROJECT;
        if !director && handoff::before_switch(store, &item, &session, &cli).map_err(|e| e.to_string())? {
            publish_queue(store, events, session_id);
            continue;
        }
        let prompt = match if director { Ok(item.prompt.clone()) } else { handoff::turn_prompt(store, &item, &session, &cli) } {
            Ok(p) => p,
            Err(e) => {
                let reason = format!("handoff document unreadable: {e}");
                fail_unstarted(store, events, &item, &cli, reason)?;
                continue;
            }
        };
        // The first turn of a fork forks the claude session or gets the transcript.
        let seeded = if director || item.handoff.is_some() {
            Ok((prompt, None))
        } else {
            crate::fork::turn_prompt_guarded(store, session_id, &cli, &prompt, session_busy)
        };
        let (prompt, fork_resume) = match seeded {
            Ok(v) => v,
            Err(e) => {
                fail_unstarted(store, events, &item, &cli, format!("fork unreadable: {e}"))?;
                continue;
            }
        };
        // The session's model fits only the session's CLI (M6-R109).
        let is_handoff = item.handoff.is_some();
        let same_cli = cli == session.cli.as_deref().unwrap_or("claude");
        let model = (item.model.clone()).or_else(|| session.model.clone().filter(|_| same_cli));
        let effort = item.effort.clone().or_else(|| session.effort.clone());
        let (model, effort) = if cli == "agy" {
            let stored = session.model.as_deref().filter(|_| same_cli);
            crate::providers::detect::agy_pair((model, effort), (stored, session.effort.as_deref()))
        } else {
            (model, effort)
        };
        let mode = if is_handoff || director {
            "plan".into()
        } else {
            let default_mode = if cli == "agy" && session.role != SessionRole::Chat {
                "full"
            } else {
                crate::cli_perms::DEFAULT_MODE
            };
            (item.permission_mode.clone())
                .or_else(|| session.permission_mode.clone())
                .unwrap_or_else(|| default_mode.into())
        };
        // Rules that cannot be read may hold a deny: the turn must not run without them.
        let mut permissions = match store.resolve_permissions(&session, &hive_core::hostname()) {
            Ok(m) => crate::cli_perms::turn_categories(&mode, m),
            Err(e) => {
                let reason = format!("permission rules unreadable: {e:?}");
                fail_unstarted(store, events, &item, &cli, reason)?;
                continue;
            }
        };
        if director {
            permissions = ["edit", "shell", "web", "mcp"].into_iter().map(|c| (c.into(), "deny".into())).collect();
        }
        let ctx = TurnCtx {
            cli: &cli,
            session: session_id,
            machine: &hive_core::hostname(),
            role: session.role,
            mode: &mode,
        };
        let mcp = if is_handoff && !director {
            McpLaunch::default()
        } else {
            match if director { crate::mcp::adapters::prepare_no_mcp(store, &ctx) } else { prepare_turn(store, &ctx) } {
                Ok(m) => m,
                Err(e) => {
                    let reason = format!("MCP config: {e}");
                    fail_unstarted(store, events, &item, &cli, reason)?;
                    continue;
                }
            }
        };
        // A handoff turn gets the conversation in its prompt.
        let cli_session = if is_handoff || director {
            CliSession::Unnamed
        } else {
            let known = store.cli_resume_id(session_id, &cli).map_err(|e| e.to_string())?;
            known.map_or_else(|| CliSession::fresh(&cli), CliSession::Resume)
        };
        let opts = TurnOpts {
            model: model.clone(),
            effort: effort.clone(),
            permission_mode: Some(mode.clone()),
            permissions,
            mcp,
            fork_resume,
            cli_session,
            is_handoff,
        };
        let unsupported = match opts.launch(&cli, session.role) {
            Ok(p) => p.unsupported,
            Err(e) => {
                fail_unstarted(store, events, &item, &cli, e)?;
                continue;
            }
        };

        if !store
            .begin_turn(session_id, session.status, item.id)
            .map_err(|e| e.to_string())?
        {
            drop(opts);
            publish_queue(store, events, session_id);
            break;
        }

        let turn = store
            .next_turn_number(session_id)
            .map_err(|e| e.to_string())?;
        // The label of a handoff is not text of the user (M6-R129).
        let kind = item.handoff.as_ref().map_or("user", |_| "handoff_request");
        let user_msg = store
            .append_chat_message(
                session_id,
                turn,
                "user",
                kind,
                &item.prompt,
                Some(&json!({"cli": cli, "model": model, "effort": effort,
                    "permission_mode": mode, "unsupported": unsupported, "prompt_id": item.id})),
            )
            .map_err(|e| e.to_string())?;
        let _ = events.publish(json!({"type": "chat_message", "message": user_msg}));

        let _ = store.touch_session_activity(session_id, unix_now());
        // A page that loads during the turn reads its mode from the session (M6-R53).
        if !is_handoff {
            let _ = store.update_session_runtime_opts(session_id, None, None, None, Some(&mode), None);
        }
        events.session_status(session_id, SessionStatus::Running);

        let mut pending = String::new();
        // All text of the turn, kept as the reply if the turn is stopped.
        let mut streamed = String::new();
        let mut last_flush: Option<Instant> = None;
        let mut usage = None;
        let mut lost_session = false;
        let flush = |pending: &mut String, last_flush: &mut Option<Instant>| {
            *last_flush = Some(Instant::now());
            if !pending.is_empty() {
                events.publish_delta(session_id, turn, &std::mem::take(pending));
            }
        };
        // The push of the MCP config can take seconds, and a stop or steer in that time
        // finds no process to cancel: such a turn must not start.
        let mark = store.queued_status(item.id).ok().flatten();
        let driver = match mark.as_deref() {
            Some("stopping" | "steering") => &NotStarted as &dyn ChatDriver,
            _ => driver.as_ref(),
        };
        let out = driver.run_turn(
            &session,
            &prompt,
            &cli,
            &opts,
            &mut |piece| match piece {
                TurnPiece::Text(text) => {
                    streamed.push_str(&text);
                    // Handoff replies are redacted only once complete; never stream raw text.
                    if !is_handoff {
                        pending.push_str(&text);
                        if last_flush.is_none_or(|t| t.elapsed() >= DELTA_FLUSH) {
                            flush(&mut pending, &mut last_flush);
                        }
                    }
                }
                TurnPiece::Flush => {
                    flush(&mut pending, &mut last_flush);
                }
                TurnPiece::Usage(u) => usage = Some(u),
                TurnPiece::Message {
                    kind,
                    content,
                    meta,
                } => {
                    if kind == "notice"
                        && meta.as_ref().is_some_and(|m| m["session_lost"] == true)
                    {
                        lost_session = true;
                    }
                    flush(&mut pending, &mut last_flush);
                    if let Ok(m) = store.append_chat_message(
                        session_id,
                        turn,
                        "assistant",
                        &kind,
                        &content,
                        meta.as_ref(),
                    ) {
                        let _ = events.publish(json!({"type": "chat_message", "message": m}));
                    }
                }
            },
        );
        flush(&mut pending, &mut last_flush);

        // A handoff turn without a valid document failed, whatever its exit code.
        let mut text = out.assistant_text;
        let mut ok = out.exit_code == 0;
        let mut prepared = None;
        if let Some(h) = item.handoff.as_ref().filter(|_| ok) {
            match handoff::prepare(&cli, &text) {
                Ok(d) => prepared = Some((h, d)),
                Err(e) => (text, ok) = (e, false),
            }
        }
        // A stopped turn keeps its text and pauses the queue; a steered one does not pause.
        let end = if ok { "done" } else { "failed" };
        let mark = store.finish_queued_prompt(item.id, end).ok().flatten();
        let stopped = matches!(mark.as_deref(), Some("stopping" | "steering"));
        let (mut asst_kind, mut text) = match (stopped, ok) {
            (true, _) => (
                "assistant",
                if is_handoff { handoff::redact(&streamed) } else { streamed },
            ),
            (false, true) => ("assistant", text),
            _ => ("error", if is_handoff { handoff::redact(&text) } else { text }),
        };
        let mut meta =
            json!({"exit_code": out.exit_code, "cli": cli, "model": model, "effort": effort});
        if stopped {
            meta["status"] = json!("stopped");
        }
        let mut handed_off = false;
        if let Some((h, d)) = prepared.filter(|_| !stopped) {
            match handoff::write_doc(&item, &d) {
                Ok(path) => {
                    // Record usage against the source model before finish() switches it.
                    crate::context::record(store, events, session_id, usage.as_ref());
                    meta = handoff::finish(store, &session, h, &d, &path)
                        .map_err(|e| e.to_string())?;
                    (asst_kind, text) = ("handoff", d);
                    handed_off = true;
                }
                Err(e) => {
                    ok = false;
                    let _ = store.finish_queued_prompt(item.id, "failed");
                    (asst_kind, text) = ("error", e);
                }
            }
        }
        let asst_msg =
            store.append_chat_message(session_id, turn, "assistant", asst_kind, &text, Some(&meta));
        // The stored reply replaces the streamed text, so the snapshot ends with it.
        events.finish_turn(
            session_id,
            asst_msg
                .as_ref()
                .ok()
                .map(|m| json!({"type": "chat_message", "message": m})),
        );
        // Removes the turn's MCP config file, which holds secrets. In a container that
        // takes time, so the turn has ended first: a stop must not land in between.
        drop(opts);
        asst_msg.map_err(|e| e.to_string())?;

        // claude's id has its own column; the id of another CLI is kept with its name.
        let native_id = out.native_session_id.as_deref();
        let native = native_id.filter(|_| cli == "claude");
        let other = native_id.filter(|_| cli != "claude" && !is_handoff && !director);
        if !handed_off && !is_handoff && !director {
            let next_cli =
                (cli != "claude" && (!lost_session || other.is_some())).then_some(cli.as_str());
            let _ = store.set_cli_resume_id(session_id, next_cli, other);
        }
        // A handoff has set the session's next CLI already.
        if !handed_off {
            let _ = store.update_session_runtime_opts(
                session_id,
                Some(&cli),
                model.as_deref(),
                effort.as_deref(),
                (!is_handoff).then_some(mode.as_str()),
                native,
            );
            // A turn that failed before its CLI kept the document leaves it for the next.
            if (!stopped && ok) || native.is_some() || other.is_some() {
                let _ = handoff::used(store, session_id);
                let _ = crate::fork::used(store, session_id);
            }
            crate::context::record(store, events, session_id, usage.as_ref());
        } else {
            let _ = crate::fork::used(store, session_id);
        }
        if !stopped && !director {
            let error = (!ok).then_some(text.as_str());
            crate::context::policy::after_turn(store, events, &item, &cli, usage.is_some(), error);
        }
        let idle = store.end_turn(session_id, item.id).unwrap_or_else(|e| {
            eprintln!("hived: cannot set the status of {session_id}: {e}");
            false
        });
        publish_queue(store, events, session_id);
        if idle {
            events.session_status(session_id, SessionStatus::Idle);
        }
        processed += 1;
    }
    Ok(processed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventHub;
    use crate::store::Session;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingDriver(AtomicUsize);
    impl ChatDriver for CountingDriver {
        fn run_turn(
            &self,
            _: &Session,
            _: &str,
            _: &str,
            _: &TurnOpts,
            _: &mut dyn FnMut(TurnPiece),
        ) -> TurnOutput {
            self.0.fetch_add(1, Ordering::SeqCst);
            TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
        }
    }

    #[test]
    fn halt_during_turn_setup_skips_driver_and_pauses_queue() {
        for halt in [SessionStatus::Stopped, SessionStatus::Sleeping, SessionStatus::Archived] {
            let store = Arc::new(Store::memory().unwrap());
            let events = EventHub::new();
            let driver = Arc::new(CountingDriver(AtomicUsize::new(0)));
            let s = Session {
                id: "s1".into(),
                project: "demo".into(),
                slice: None,
                role: SessionRole::Chat,
                container: String::new(),
                worktree: "/tmp".into(),
                command: Vec::new(),
                status: SessionStatus::Idle,
                stop_reason: None,
                restart_count: 0,
                created_at: 1,
                updated_at: 1,
                cli: Some("claude".into()),
                model: None,
                effort: None,
                native_session_id: None,
                last_activity_at: 1,
                permission_mode: None,
            };
            store.insert_session(&s).unwrap();
            // Seed a fork row so `fork::turn_prompt_guarded` calls `session_busy` right
            // between `get_session` and `begin_turn`.
            let _ = crate::fork::turn_prompt(&store, "s1", "claude", "init").unwrap();
            store
                .with_conn(|c| {
                    c.execute(
                        "INSERT INTO session_forks (session_id, parent_id, message_id, first_turn, resume_id)
                         VALUES ('s1', 'p1', 1, 'fork_session', 'r1')",
                        [],
                    )
                })
                .unwrap();
            let q = store
                .enqueue_prompt(
                    "s1",
                    &SendPromptRequest {
                        prompt: "hi".into(),
                        cli: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                    },
                )
                .unwrap();
            let store_for_cb = store.clone();
            let dyn_driver: Arc<dyn ChatDriver> = driver.clone();
            let n = drain_prompt_queue_guarded(&store, &dyn_driver, &events, "s1", &move |_| {
                store_for_cb.update_status("s1", halt, Some("user")).unwrap();
                false
            })
            .unwrap();
            assert_eq!(n, 0, "turn must not run when halted ({halt:?}) during setup");
            assert_eq!(driver.0.load(Ordering::SeqCst), 0, "{halt:?}");
            assert_eq!(store.get_session("s1").unwrap().unwrap().status, halt);
            assert_eq!(store.queued_status(q.id).unwrap().as_deref(), Some("stopped"));
            assert!(store.list_chat_messages("s1").unwrap().is_empty());
        }
    }

    #[test]
    fn begin_turn_does_not_wake_stopped_chat_for_an_already_stopping_prompt() {
        let store = Store::memory().unwrap();
        let s = Session {
            id: "s1".into(),
            project: "demo".into(),
            slice: None,
            role: SessionRole::Chat,
            container: String::new(),
            worktree: "/tmp".into(),
            command: Vec::new(),
            status: SessionStatus::Stopped,
            stop_reason: Some("user".into()),
            restart_count: 0,
            created_at: 1,
            updated_at: 1,
            cli: Some("claude".into()),
            model: None,
            effort: None,
            native_session_id: None,
            last_activity_at: 1,
            permission_mode: None,
        };
        store.insert_session(&s).unwrap();
        let q = store
            .enqueue_prompt(
                "s1",
                &SendPromptRequest {
                    prompt: "hi".into(),
                    cli: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                },
            )
            .unwrap();
        assert!(store.pop_next_queued_prompt("s1").unwrap().is_some());
        assert_eq!(store.mark_interrupt("s1", "stopping", None).unwrap(), Some(q.id));
        assert!(!store.begin_turn("s1", SessionStatus::Stopped, q.id).unwrap());
        assert_eq!(store.get_session("s1").unwrap().unwrap().status, SessionStatus::Stopped);
        assert_eq!(store.queued_status(q.id).unwrap().as_deref(), Some("stopped"));
    }
}
