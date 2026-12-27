//! A CLI that the user starts in a Hive shell becomes a session (M6-R175), but only when its
//! conversation is certain: claude names it in a file per process, codex and agy hold a file
//! of it open. Nothing else counts, such as the folder or the time.
//!
//! claude can go on with another conversation in the same process (M6-R217). Seen with claude
//! 2.1.358 against a local stand-in for its API:
//! - `/clear`, `/resume <id>` and `/branch` (a fork) write the new `sessionId` in the same pid
//!   file, in place, so a read can find it half-written. `pid`, `procStart` and `cwd` stay.
//!   `/compact` keeps the id. `/resume` by id finds only conversations of the same folder.
//! - Each conversation has its own `.jsonl`; the old one gets no more messages. `/resume` appends
//!   to the file that is there.
//! - `/clear` makes the new file at once, with only the command in it, and names the old
//!   conversation nowhere (earlier versions wrote a `derived-from` line).
//! - `/branch` makes the new file at once with a copy of all lines: same `uuid` and
//!   `timestamp`, the new `sessionId`, and `forkedFrom`.

use super::super::{Found, Osc, Tui, TuiState};
use super::{Follower, claude, first_line, held, open_safe, root_of, session_file};
use crate::events::EventHub;
use crate::store::{SessionRole, SessionStatus, Store, StoreResult};
use crate::supervisor::{Driver, Supervisor};
use crate::terminal::Terminal;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the shells are looked at: one pass over the process list for all of them.
const EVERY: Duration = Duration::from_secs(1);
const QUIT_GRACE: Duration = Duration::from_secs(5);
const CLIS: [&str; 4] = ["claude", "codex", "agy", "pi"];

const NO_MESSAGE: &str = "no message yet";
const BUSY: &str = "something else drives this session now";
const CLOSED: &str = "the session of this conversation is archived or runs in a container";
const DAEMON: &str = "this codex runs in its shared background process, where Hive cannot tell its conversation: start it with 'codex --no-daemon' to get the chat";
const PI: &str = "pi does not tell which conversation it has open";
const MANY: &str = "the CLI has more than one conversation open";
const HEADLESS: &str = "this is not an interactive conversation";

/// `codex` as typed in a Hive shell (M6-R177): only a process of its own shows its
/// conversation. Scripts, other programs and the user's own alias get the plain command.
const CODEX: &str = r#"() { if [[ $- == *i* && -t 0 ]] && ! alias codex &>/dev/null; then
  case " $* " in *" --no-daemon "*|*" --remote"*) ;; *)
    case "${1-}" in ""|-*|resume|fork|*" "*) set -- --no-daemon "$@";; esac;;
  esac; fi; command codex "$@"; }"#;

/// What a host shell gets in its environment. The user's own function stays.
pub(crate) fn shell_env() -> Vec<(String, String)> {
    let name = "BASH_FUNC_codex%%";
    let own = std::env::var_os(name).is_some();
    (!own).then(|| (name.to_string(), CODEX.to_string())).into_iter().collect()
}

/// One process as `/proc/<pid>/stat` shows it.
struct Stat {
    comm: String,
    zombie: bool,
    ppid: u32,
    pgrp: u32,
    /// The process group in the foreground of its terminal.
    front: Option<u32>,
    start: String,
}

fn stat(pid: u32) -> Option<Stat> {
    let all = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (head, rest) = all.rsplit_once(')')?;
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some(Stat {
        comm: head.split_once('(')?.1.to_string(),
        zombie: *f.first()? == "Z",
        ppid: f.get(1)?.parse().ok()?,
        pgrp: f.get(2)?.parse().ok()?,
        front: f.get(5)?.parse().ok(),
        start: f.get(19)?.to_string(),
    })
}

/// One process, told from a later one with the same pid by its start time.
#[derive(Clone, PartialEq)]
pub(crate) struct Proc {
    pub pid: u32,
    pub start: String,
}

impl Proc {
    pub fn runs(&self) -> bool {
        stat(self.pid).is_some_and(|s| s.start == self.start && !s.zombie)
    }

    pub fn signal(&self, sig: &str) {
        if self.pid > 1 && self.runs() {
            let mut kill = crate::child_start::command("kill");
            let _ = kill.args([sig, "--", &self.pid.to_string()]).status();
        }
    }

    /// Asks it to quit, and ends it if it does not, unless `cancel` is set first.
    pub fn end(&self, cancel: &Arc<AtomicBool>) {
        let (proc, stop) = (self.clone(), cancel.clone());
        let spawned = std::thread::Builder::new().spawn(move || {
            if stop.load(Ordering::Acquire) {
                return;
            }
            proc.signal("-TERM");
            let until = std::time::Instant::now() + QUIT_GRACE;
            while proc.runs()
                && !stop.load(Ordering::Acquire)
                && std::time::Instant::now() < until
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            if !stop.load(Ordering::Acquire) {
                proc.signal("-KILL");
            }
        });
        if spawned.is_err() && !cancel.load(Ordering::Acquire) {
            self.signal("-TERM");
        }
    }
}

type Sink = Box<dyn FnMut(&TuiState) + Send>;

/// The CLI that is tied to a session.
struct Tied {
    job: u32,
    /// Where its states go.
    sink: Sink,
    cli: &'static str,
    proc: Proc,
    /// Set when it goes on with another conversation: the session is free then.
    left: Arc<AtomicBool>,
}

/// The conversation that claude has open.
struct Seen {
    proc: Proc,
    id: String,
    /// Its lines from this time on are new, in epoch milliseconds.
    since: Option<i64>,
    /// When it was last seen.
    at: i64,
}

#[derive(Default)]
struct Inner {
    osc: Osc,
    /// The last job whose question about OSC 7501 was answered: once each, as an echo of the
    /// answer reads like a question.
    answered: u32,
    /// The last state, and the job that reported it.
    last: Option<(u32, TuiState)>,
    tied: Option<Tied>,
    seen: Option<Seen>,
    /// A CLI that found its session busy.
    late: Option<Proc>,
    cli: Option<&'static str>,
    session_id: Option<String>,
    reason: Option<String>,
}

/// A host shell, and what hived knows about the CLI in it.
pub(crate) struct Shell {
    pid: u32,
    inner: Mutex<Inner>,
}

impl Shell {
    pub fn new(pid: u32) -> Self {
        let inner = Mutex::default();
        Self { pid, inner }
    }

    /// Reads the shell's output for what a CLI reports; returns what goes to it as input.
    pub fn output(&self, data: &[u8]) -> Option<Vec<u8>> {
        let found = self.inner.lock().unwrap().osc.feed(data);
        if found.is_empty() {
            return None;
        }
        if found.iter().any(|f| matches!(f, Found::State(_)))
            && let Some(home) = std::env::var_os("HOME")
        {
            self.check(Path::new(&home));
        }
        let mut inner = self.inner.lock().unwrap();
        let job = stat(self.pid)?.front.filter(|&job| job != self.pid)?;
        let mut answer = None;
        for f in found {
            match f {
                Found::Query if inner.answered != job => {
                    inner.answered = job;
                    answer = Some(b"\x1b]7501;?\x1b\\".to_vec());
                }
                Found::Query => {}
                Found::State(s) => {
                    if let Some(tied) = inner
                        .tied
                        .as_mut()
                        .filter(|t| t.job == job && !t.left.load(Ordering::Acquire))
                    {
                        (tied.sink)(&s);
                    }
                    inner.last = Some((job, s));
                }
            }
        }
        answer
    }

    pub fn json(&self, terminal: &str) -> Value {
        let i = self.inner.lock().unwrap();
        json!({"terminal_id": terminal, "session_id": i.session_id, "cli": i.cli, "reason": i.reason})
    }

    /// Keeps what is known about the CLI, and tells clients when it changed.
    pub fn show(
        &self,
        events: &EventHub,
        terminal: &str,
        cli: Option<&'static str>,
        session_id: Option<&str>,
        reason: Option<&str>,
    ) {
        let mut i = self.inner.lock().unwrap();
        if (i.cli, i.session_id.as_deref(), i.reason.as_deref()) == (cli, session_id, reason) {
            return;
        }
        (i.cli, i.session_id, i.reason) =
            (cli, session_id.map(str::to_string), reason.map(str::to_string));
        drop(i);
        let mut event = self.json(terminal);
        event["type"] = "terminal_session".into();
        events.publish(event);
    }

    /// Notes which conversation the claude `proc` has open (observed at `at` ms): true if it had another one before.
    fn sees(&self, proc: &Proc, id: &str, at: i64) -> bool {
        let mut i = self.inner.lock().unwrap();
        let old = i.seen.take().filter(|s| s.proc == *proc);
        let moved = old.as_ref().is_some_and(|s| s.id != id);
        if moved {
            i.last = None;
        }
        // It changed at some time after the last look.
        let since = match &old {
            Some(s) if moved => Some(s.at),
            Some(s) => s.since,
            None => started_at_ms(&proc.start),
        };
        i.seen = Some(Seen { proc: proc.clone(), id: id.into(), since, at });
        moved
    }

    /// Lets go of the session when its claude has another conversation now.
    pub(crate) fn check(&self, home: &Path) {
        let tied = {
            let i = self.inner.lock().unwrap();
            let tied = i.tied.as_ref().filter(|t| t.cli == "claude");
            tied.map(|t| (t.proc.clone(), t.left.clone()))
        };
        let Some((proc, left)) = tied else { return };
        let before = chrono::Utc::now().timestamp_millis();
        // A file that is half-written or gone says nothing.
        if let Some((id, _)) = claude::of_process(home, proc.pid, &proc.start)
            && self.sees(&proc, &id, before)
        {
            left.store(true, Ordering::Release);
        }
    }

    /// The CLI has ended or left its session: the next one can be tied.
    pub fn release(&self) {
        self.inner.lock().unwrap().tied = None;
    }
}

/// Looks for CLIs in the host shells for as long as there is one.
pub(crate) fn watch(sup: Arc<Supervisor>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(EVERY).await;
            let sup = sup.clone();
            let look = tokio::task::spawn_blocking(move || {
                let shells = sup.terminals.shells();
                look(&sup, &shells);
                !shells.is_empty()
            });
            if matches!(look.await, Ok(false)) {
                return;
            }
        }
    });
}

fn look(sup: &Arc<Supervisor>, shells: &[Arc<Terminal>]) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
    shells.iter().filter_map(|t| t.shell.as_ref()).for_each(|s| s.check(&home));
    let open = |t: &&Arc<Terminal>| {
        let shell = t.shell.as_ref();
        shell.is_some_and(|s| s.inner.lock().unwrap().tied.is_none())
    };
    // A shell at its prompt runs no CLI: most looks need no process list.
    let idle = |t: &&Arc<Terminal>| {
        let Some(shell) = &t.shell else { return true };
        let idle = stat(shell.pid).is_none_or(|s| s.front == Some(shell.pid));
        if idle {
            shell.show(&sup.events, t.id(), None, None, None);
        }
        idle
    };
    let free: Vec<_> = shells.iter().filter(open).filter(|t| !idle(t)).collect();
    if free.is_empty() {
        return;
    }
    let all = Procs::read();
    for term in free {
        let Some(shell) = &term.shell else { continue };
        let Some((pid, cli)) = all.cli_in(shell.pid) else {
            shell.show(&sup.events, term.id(), None, None, None);
            continue;
        };
        let tied = all
            .conversation(&home, pid, cli, shell)
            .and_then(|c| tie(sup, term, shell, &home, c));
        if let Err(why) = tied {
            shell.show(&sup.events, term.id(), Some(cli), None, Some(&why));
        }
    }
}

struct Procs {
    procs: HashMap<u32, Stat>,
    children: HashMap<u32, Vec<u32>>,
}

/// A CLI whose conversation is certain.
struct Conversation {
    cli: &'static str,
    id: String,
    proc: Proc,
    job: u32,
    cwd: PathBuf,
    file: PathBuf,
}

/// The claude in the terminal `root`: the process that names its conversation.
pub(super) fn claude_under(home: &Path, root: &Proc) -> Option<Proc> {
    let all = Procs::read();
    if !all.procs.get(&root.pid).is_some_and(|s| s.start == root.start && !s.zombie) {
        return None;
    }
    let (pid, ..) = all.claude_holder(home, root.pid)?;
    Some(Proc { pid, start: all.procs.get(&pid)?.start.clone() })
}

impl Procs {
    fn read() -> Self {
        let mut procs = HashMap::new();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let pid = e.file_name().to_str().and_then(|n| n.parse().ok());
            if let Some((pid, s)) = pid.and_then(|pid| Some((pid, stat(pid)?))) {
                children.entry(s.ppid).or_default().push(pid);
                procs.insert(pid, s);
            }
        }
        Self { procs, children }
    }

    fn known(&self, pid: u32) -> Option<&'static str> {
        let comm = self.procs.get(&pid)?.comm.trim_end_matches(".exe");
        CLIS.into_iter().find(|c| *c == comm)
    }

    fn descend(&self, level: &[u32], seen: &mut HashSet<u32>, keep: impl Fn(u32) -> bool) -> Vec<u32> {
        level
            .iter()
            .flat_map(|p| self.children.get(p))
            .flatten()
            .copied()
            .filter(|&c| keep(c) && seen.insert(c))
            .collect()
    }

    /// The first CLI down from the shell, in the foreground job. What runs below it is its own.
    fn cli_in(&self, shell: u32) -> Option<(u32, &'static str)> {
        let front = self.procs.get(&shell)?.front?;
        let (mut seen, mut level) = (HashSet::from([shell]), vec![shell]);
        // A tree has no cycle, but the list was not read at one moment.
        for _ in 0..16 {
            level = self.descend(&level, &mut seen, |_| true);
            let found = level.iter().find_map(|p| {
                let cli = self.known(*p)?;
                (self.procs[p].pgrp == front).then_some((*p, cli))
            });
            if found.is_some() || level.is_empty() {
                return found;
            }
        }
        None
    }

    fn claude_holder(&self, home: &Path, pid: u32) -> Option<(u32, String, PathBuf)> {
        // A launcher has no file of its own.
        let (mut seen, mut level) = (HashSet::from([pid]), vec![pid]);
        for _ in 0..16 {
            for &p in &level {
                if let Some((id, cwd)) =
                    self.procs.get(&p).and_then(|s| claude::of_process(home, p, &s.start))
                {
                    return Some((p, id, cwd));
                }
            }
            level = self.descend(&level, &mut seen, |c| self.known(c) == Some("claude"));
            if level.is_empty() {
                break;
            }
        }
        None
    }

    fn conversation(&self, home: &Path, pid: u32, cli: &'static str, shell: &Shell) -> Result<Conversation, String> {
        let (holder, id, cwd) = match cli {
            "pi" => return Err(PI.into()),
            "claude" => {
                let before = chrono::Utc::now().timestamp_millis();
                let (holder, id, cwd) = self.claude_holder(home, pid).ok_or(NO_MESSAGE)?;
                let s = self.procs.get(&holder).ok_or(NO_MESSAGE)?;
                let proc = Proc { pid: holder, start: s.start.clone() };
                if !proc.runs() {
                    return Err(NO_MESSAGE.into());
                }
                // Track even before the first message so idle `/clear` advances `seen.at`.
                shell.sees(&proc, &id, before);
                (holder, id, cwd)
            }
            _ => {
                let mut held = held::held_by(pid, home, cli, &self.children).into_iter();
                let Some((holder, id)) = held.next() else {
                    let daemon = cli == "codex" && !has_flag(pid, &["--no-daemon"]);
                    return Err(if daemon { DAEMON } else { NO_MESSAGE }.into());
                };
                if held.next().is_some() {
                    return Err(MANY.into());
                }
                if cli == "agy" && has_flag(holder, &["-p", "--print", "--prompt"]) {
                    return Err(HEADLESS.into());
                }
                let cwd = std::fs::read_link(format!("/proc/{holder}/cwd"));
                (holder, id, cwd.map_err(|_| NO_MESSAGE)?)
            }
        };
        let file = session_file(home, cli, &id, &cwd).filter(|f| f.is_file()).ok_or(NO_MESSAGE)?;
        // After `/clear` the file is there, but only with the command.
        if cli == "claude" && !claude::has_message(&root_of(home, cli), &file) {
            return Err(NO_MESSAGE.into());
        }
        let mut cwd = cwd;
        if cli == "codex" {
            let first = first_line(&root_of(home, cli), &file).ok_or(NO_MESSAGE)?;
            let meta = &first["payload"];
            if meta["source"].as_str().is_none_or(|s| s == "exec") {
                return Err(HEADLESS.into());
            }
            // `codex -C` works in another folder than its process.
            if let Some(dir) = meta["cwd"].as_str().map(Path::new).filter(|p| p.is_absolute()) {
                cwd = dir.to_path_buf();
            }
        }
        let cwd = clean_dir(&cwd);
        let s = &self.procs.get(&holder).ok_or(NO_MESSAGE)?;
        let proc = Proc { pid: holder, start: s.start.clone() };
        // The signs were read after the list: they count only if it is still this process.
        if !proc.runs() {
            return Err(NO_MESSAGE.into());
        }
        Ok(Conversation { cli, id, proc, job: s.pgrp, cwd, file })
    }
}

/// Whether the process was started with one of `flags`. Its arguments go nowhere else.
fn has_flag(pid: u32, flags: &[&str]) -> bool {
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    args.split(|b| *b == 0).any(|a| {
        let flag = a.split(|b| *b == b'=').next().unwrap_or_default();
        flags.iter().any(|f| f.as_bytes() == flag)
    })
}

/// Resolves symlinks and `..` so workspace prefix checks cannot be fooled by lexical paths.
fn clean_dir(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| {
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::ParentDir => drop(out.pop()),
                std::path::Component::CurDir => {}
                other => out.push(other),
            }
        }
        out
    })
}

/// When the process started, in epoch milliseconds (slightly early for tick rounding).
fn started_at_ms(start: &str) -> Option<i64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    epoch_ms(now, since_boot(), start)
}

/// The kernel's own clock: a container may see its own time in `/proc/uptime`, but start ticks
/// always count from the boot of the host.
fn since_boot() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

fn epoch_ms(now: Duration, since_boot: Duration, start: &str) -> Option<i64> {
    // Linux counts in hundredths of a second here.
    let start = start.parse::<f64>().ok()? / 100.0;
    let ms = ((now.as_secs_f64() - since_boot.as_secs_f64() + start) * 1000.0) as i64;
    Some(ms - 50)
}

/// Where the lines begin that the file got since `since_ms`: they tell their own time.
fn new_from(root: &Path, file: &Path, since_ms: i64) -> Option<(u64, u64)> {
    let mut f = open_safe(root, file).ok()?;
    let meta = f.metadata().ok()?;
    let skipped = meta.len().saturating_sub(super::MAX_READ);
    f.seek(SeekFrom::Start(skipped)).ok()?;
    let mut buf = Vec::new();
    f.take(super::MAX_READ).read_to_end(&mut buf).ok()?;
    let (mut at, mut old_end) = (skipped, skipped);
    let mut partial = skipped > 0;
    for line in buf.split_inclusive(|b| *b == b'\n') {
        at += line.len() as u64;
        if std::mem::take(&mut partial) || line.len() > super::MAX_LINE {
            old_end = at;
            continue;
        }
        let time = serde_json::from_slice::<Value>(line).ok().and_then(|v| {
            let time = v["timestamp"].as_str().or(v["created_at"].as_str())?;
            Some(chrono::DateTime::parse_from_rfc3339(time).ok()?.timestamp_millis())
        });
        match time {
            Some(t) if t >= since_ms => return Some((old_end, meta.ino())),
            Some(_) => old_end = at,
            None => {}
        }
    }
    Some((skipped + buf.len() as u64, meta.ino()))
}

enum Target {
    Owned(String),
    Empty(String),
    New { sid: String, project: String },
}

impl Target {
    fn sid(&self) -> &str {
        match self {
            Target::Owned(id) | Target::Empty(id) | Target::New { sid: id, .. } => id,
        }
    }
}

/// Ties the CLI in `term` to its session. The driver lock comes before every change.
fn tie(
    sup: &Arc<Supervisor>,
    term: &Arc<Terminal>,
    shell: &Shell,
    home: &Path,
    c: Conversation,
) -> Result<(), String> {
    let failed = |e: &dyn std::fmt::Display| format!("Hive cannot store the session: {e}");
    let claude = c.cli == "claude";
    let since = || match &shell.inner.lock().unwrap().seen {
        Some(seen) if claude => seen.since,
        _ => started_at_ms(&c.proc.start),
    };
    let late = shell.inner.lock().unwrap().late.as_ref().is_some_and(|p| *p == c.proc);
    // Compute file offset before taking the global `tui_start` lock.
    let start_pos = (!late || claude)
        .then(since)
        .flatten()
        .and_then(|since| new_from(&root_of(home, c.cli), &c.file, since));
    let _starting = sup.tui_start.lock().unwrap();
    let owner = sup.store.owner_of(c.cli, &c.id).map_err(|e| failed(&e))?;
    let empty = term.opened_for().filter(|_| owner.is_none());
    let empty = empty.filter(|id| sup.store.is_unused(id, c.cli).unwrap_or(false));
    let target = match (owner, empty) {
        (Some((_, false)), _) => return Err(CLOSED.into()),
        (Some((id, true)), _) => Target::Owned(id),
        (None, Some(id)) => Target::Empty(id.to_string()),
        (None, None) => Target::New {
            sid: uuid::Uuid::new_v4().to_string(),
            project: project_of(&sup.store, &c.cwd),
        },
    };
    let sid = target.sid().to_string();
    if !sup.take_slot(&sid, Driver::Tui(None)) {
        shell.inner.lock().unwrap().late = Some(c.proc);
        return Err(BUSY.into());
    }
    let tied = take(sup, term, shell, home, &target, start_pos, c);
    if tied.is_err() {
        sup.free_tui(&sid);
    }
    tied
}

/// The part of `tie` under the driver lock of `sid`.
fn take(
    sup: &Arc<Supervisor>,
    term: &Arc<Terminal>,
    shell: &Shell,
    home: &Path,
    target: &Target,
    start_pos: Option<(u64, u64)>,
    c: Conversation,
) -> Result<(), String> {
    let sid = target.sid();
    let ok = match target {
        // A prompt can have come before the lock.
        Target::Empty(id) if !sup.store.is_unused(id, c.cli).unwrap_or(false) => Ok(false),
        Target::Owned(id) => sup.store.tie_cli(id, c.cli, &c.id, None),
        Target::Empty(id) => sup.store.tie_cli(id, c.cli, &c.id, Some(&c.cwd)),
        Target::New { sid, project } => {
            let r = sup.store.create_tied_chat(sid, project, c.cli, &c.id, &c.cwd);
            if matches!(r, Ok(true)) {
                sup.events.publish(json!({"type": "session_created", "session_id": sid, "project": project}));
            }
            r
        }
    };
    match ok {
        Ok(true) => {}
        Ok(false) => return Err(BUSY.into()),
        Err(e) => return Err(format!("Hive cannot store the session: {e}")),
    }
    let mut f = Follower::new(sup.store.clone(), sup.events.clone(), home.to_path_buf(), sid, c.cli, &c.id, &c.cwd);
    f.path = Some(c.file.clone());
    f.takes_model = true;
    f = f.capture();
    let _ = shell.inner.lock().unwrap().late.take();
    // Beside a turn of the chat, only claude's lines tell which of the two wrote them.
    if let Some((at, ino)) = start_pos {
        (f.st.start, f.st.pos, f.st.ino) = (at, at, ino);
    }
    f.fresh = (c.cli != "claude").then(|| held::Fresh {
        proc: Some((c.proc.pid, c.proc.start.clone())),
        before: HashSet::new(),
    });
    let turns = f.turns();

    let mut inner = shell.inner.lock().unwrap();
    let starting = TuiState { state: "starting".into(), kind: None, msg: None };
    let last = inner.last.take().filter(|(job, _)| *job == c.job).map(|(_, s)| s);
    let state = last.unwrap_or(starting);
    turns.report(&state.state);
    let state = Arc::new(Mutex::new(state));
    let (s, id, cur, term_id) = (sup.clone(), sid.to_string(), state.clone(), term.id().to_string());
    let sink = move |now: &TuiState| s.tui_says(&id, Some(&term_id), &cur, Some(&*turns), now, || {});
    let left = Arc::new(AtomicBool::new(false));
    let (proc, sink) = (c.proc.clone(), Box::new(sink));
    inner.tied = Some(Tied { job: c.job, sink, cli: c.cli, proc, left: left.clone() });
    drop(inner);

    let sync = super::start(f, Some(c.proc.pid));
    let tui = Arc::new(Tui {
        term: term.clone(),
        cli: c.cli.into(),
        // The user's own settings: Hive does not know the mode.
        perms: json!({"mode": null, "unsupported": []}),
        state,
        proc: Some(c.proc),
        ending: AtomicBool::new(false),
        left,
    });
    shell.show(&sup.events, term.id(), Some(c.cli), Some(sid), None);
    sup.hold_tui(sid, tui, Some(sync), None);
    Ok(())
}

/// The project of a folder: the workspace it is in, else its own name.
fn project_of(store: &Store, cwd: &Path) -> String {
    let sql = "SELECT name, path FROM workspace_folders";
    let all: Vec<(String, String)> = store
        .with_conn(|c| {
            let mut q = c.prepare(sql)?;
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        })
        .unwrap_or_default();
    let cwd = clean_dir(cwd);
    let around = all.into_iter().filter_map(|(name, path)| {
        let base = clean_dir(Path::new(&path));
        cwd.starts_with(&base).then_some((name, base.as_os_str().len()))
    });
    let name = around.max_by_key(|(_, len)| *len).map(|(name, _)| name);
    let own = || cwd.file_name().map(|n| n.to_string_lossy().into_owned());
    name.or_else(own)
        .filter(|n| !n.is_empty() && n != crate::director::runner::PROJECT)
        .unwrap_or_else(|| "shell".into())
}

impl Store {
    /// The session that has the CLI's conversation, and whether a CLI in a shell can take it.
    fn owner_of(&self, cli: &str, cli_id: &str) -> StoreResult<Option<(String, bool)>> {
        let sql = "SELECT id, role = ?3 AND status != ?4 AND project != ?5 AS open FROM sessions
           WHERE CASE ?1 WHEN 'claude' THEN native_session_id = ?2
             ELSE resume_cli = ?1 AND resume_id = ?2 END
           ORDER BY open DESC, last_activity_at DESC LIMIT 1";
        let args = [cli, cli_id, SessionRole::Chat.as_str(), SessionStatus::Archived.as_str(), crate::director::runner::PROJECT];
        self.with_conn(|c| c.query_row(sql, args, |r| Ok((r.get(0)?, r.get(1)?))).optional())
    }

    /// Whether the chat session has no message, no CLI session and no earlier conversation.
    fn is_unused(&self, sid: &str, cli: &str) -> StoreResult<bool> {
        let sql = "SELECT 1 FROM sessions WHERE id = ?1 AND role = ?2 AND status != ?3 AND project != ?4
             AND COALESCE(native_session_id, '') = '' AND COALESCE(resume_id, '') = ''";
        let args = [sid, SessionRole::Chat.as_str(), SessionStatus::Archived.as_str(), crate::director::runner::PROJECT];
        let free = self.with_conn(|c| c.query_row(sql, args, |_| Ok(())).optional())?;
        Ok(free.is_some()
            && self.list_chat_messages(sid)?.is_empty()
            && crate::handoff::tui_prompt(self, sid, cli)?.is_none())
    }

    /// Creates a new chat session already tied to `cli_id`, unless another active session owns it.
    fn create_tied_chat(&self, sid: &str, project: &str, cli: &str, cli_id: &str, folder: &Path) -> StoreResult<bool> {
        let now = crate::store::unix_now();
        let (native, rcli, rid) = if cli == "claude" { (Some(cli_id), None, None) } else { (None, Some(cli), Some(cli_id)) };
        let sql = "INSERT INTO sessions
            (id, project, slice, role, container, worktree, command_json, status, stop_reason,
             restart_count, created_at, updated_at, cli, model, effort, native_session_id,
             last_activity_at, resume_cli, resume_id, permission_mode)
          SELECT ?1, ?2, NULL, 'chat', '', ?3, '[]', 'idle', NULL, 0, ?4, ?4, ?5, NULL, NULL, ?6, ?4, ?7, ?8, NULL
          WHERE NOT EXISTS (SELECT 1 FROM sessions
            WHERE status != 'archived' AND (resume_id = ?9 OR native_session_id = ?9))";
        self.with_conn(|c| {
            let tx = c.unchecked_transaction()?;
            let n = tx.execute(sql, params![sid, project, folder.to_string_lossy(), now, cli, native, rcli, rid, cli_id])?;
            if n == 1 {
                tx.execute(
                    "INSERT INTO session_events (session_id, kind, message, ts) VALUES (?1, 'created', 'host chat ready', ?2)",
                    params![sid, now],
                )?;
            }
            tx.commit()?;
            Ok(n == 1)
        })
    }

    /// Makes `cli_id` the session's conversation, unless another session has it. With a
    /// `folder` the session is new: what it was set to before is not what the CLI runs with.
    fn tie_cli(&self, sid: &str, cli: &str, cli_id: &str, folder: Option<&Path>) -> StoreResult<bool> {
        let folder = folder.map(|f| f.to_string_lossy());
        let sql = "UPDATE sessions SET
             native_session_id = CASE ?2 WHEN 'claude' THEN ?3 ELSE native_session_id END,
             resume_cli = CASE ?2 WHEN 'claude' THEN NULL ELSE ?2 END,
             resume_id = CASE ?2 WHEN 'claude' THEN NULL ELSE ?3 END,
             model = CASE WHEN ?4 IS NULL AND COALESCE(cli, 'claude') = ?2 THEN model END,
             effort = CASE WHEN ?4 IS NULL THEN effort END,
             permission_mode = CASE WHEN ?4 IS NULL THEN permission_mode END,
             worktree = COALESCE(?4, worktree), cli = ?2
           WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM sessions
             WHERE id != ?1 AND status != 'archived' AND (resume_id = ?3 OR native_session_id = ?3))";
        self.with_conn(|c| c.execute(sql, params![sid, cli, cli_id, folder])).map(|n| n == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a container `/proc/uptime` counts from the start of the container, but the start tick
    /// from the boot of the host. Here the boot was `EARLIER` than uptime says.
    #[test]
    fn the_start_time_counts_from_the_boot_and_not_from_uptime() {
        const EARLIER: Duration = Duration::from_secs(9 * 24 * 3600);
        let mut child = crate::child_start::command("sleep").arg("30").spawn().unwrap();
        let start = stat(child.id()).unwrap().start;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let real = started_at_ms(&start).unwrap();
        let _ = (child.kill(), child.wait());
        let ticks = start.parse::<u64>().unwrap() + EARLIER.as_secs() * 100;
        let shifted = epoch_ms(now, since_boot() + EARLIER, &ticks.to_string()).unwrap();
        for got in [real, shifted] {
            let off = now.as_millis() as i64 - got;
            assert!(off.abs() <= 2000, "{off} ms away from now");
        }
    }

    #[test]
    fn claude_launcher_handles_pid_wraparound_and_cycles() {
        let root = std::env::temp_dir().join(format!("hived-wrap-{}", uuid::Uuid::new_v4()));
        let (sess_dir, cwd, id) = (root.join(".claude/sessions"), root.join("work"), uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&sess_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let meta = json!({"pid": 120, "procStart": "99", "sessionId": id, "cwd": cwd, "kind": "interactive", "entrypoint": "cli"});
        std::fs::write(sess_dir.join("120.json"), meta.to_string()).unwrap();
        let mk = |ppid, start: &str| Stat { comm: "claude".into(), zombie: false, ppid, pgrp: 32700, front: Some(32700), start: start.into() };
        let all = Procs {
            procs: HashMap::from([(32700, mk(10, "50")), (120, mk(32700, "99"))]),
            children: HashMap::from([(32700, vec![120]), (120, vec![32700])]),
        };
        assert_eq!(all.claude_holder(&root, 32700), Some((120, id, cwd)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
