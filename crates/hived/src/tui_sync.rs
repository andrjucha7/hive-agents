//! Turns typed in a session's TUI show in the chat: read from the CLI's own session file,
//! from where it ended when the TUI started. File content is untrusted plain text.

#[path = "tui_sync/agy.rs"]
pub mod agy;
#[path = "tui_sync/claude.rs"]
pub mod claude;
#[path = "tui_sync/codex.rs"]
pub mod codex;
#[path = "tui_sync/held.rs"]
mod held;
#[path = "tui_sync/pi.rs"]
pub mod pi;
#[path = "shell_cli.rs"]
pub(crate) mod shell_cli;

use crate::events::EventHub;
use crate::store::Store;
use crate::stream::{MAX_BLOCK_BYTES, TurnUsage};
use cap_std::fs::{Dir, OpenOptions};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, SystemTime};
use tokio::sync::oneshot;

const MAX_LINE: usize = 1 << 20;
const MAX_READ: u64 = 16 << 20;
const MAX_ITEMS: usize = 64;
const MISSING_READS: u32 = 5;
/// Hive's own conversation preambles (M6-R129): never stored as user text.
const PREAMBLES: [&str; 3] = [
    "This chat was forked from another one.",
    "This is the conversation to hand off:",
    "Continue the work described in this handoff document",
];

/// What one line of a session file says.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    Text(String),
    /// Tool name and input.
    ToolUse(String, Value),
    /// Output text and whether it failed.
    ToolResult(String, bool),
    Usage(i64),
    /// Model, effort and mode.
    Settings(Option<String>, Option<String>, Option<String>),
}

/// One line of a session file. Lines with a `key` are imported once; `parent` links
/// make the active branch (claude, pi).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    pub key: Option<String>,
    pub parent: Option<String>,
    pub model: Option<String>,
    pub items: Vec<Item>,
    active: bool,
}

fn root_of(home: &Path, cli: &str) -> PathBuf {
    home.join(match cli {
        "claude" => ".claude/projects",
        "pi" => ".pi/agent/sessions",
        "codex" => ".codex/sessions",
        _ => ".gemini/antigravity-cli/brain",
    })
}

/// The CLI's session file for `id`, built from the validated id and the known folder.
pub fn session_file(home: &Path, cli: &str, id: &str, cwd: &Path) -> Option<PathBuf> {
    if !super::valid_id(id) {
        return None;
    }
    let root = root_of(home, cli);
    let path = match cli {
        "claude" => {
            let dir: String = cwd
                .to_string_lossy()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            root.join(dir).join(format!("{id}.jsonl"))
        }
        "pi" => {
            let cwd = cwd.to_string_lossy();
            let dir = root.join(format!(
                "--{}--",
                cwd.trim_start_matches('/').replace(['/', ':'], "-")
            ));
            let tail = format!("{id}.jsonl");
            // pi writes the file only with the first message.
            find(&dir, |n| n.split_once('_').is_some_and(|(_, r)| r == tail))
                .unwrap_or_else(|| dir.join(format!("_{tail}")))
        }
        "codex" => {
            let want = format!("-{id}.jsonl");
            days(&root)
                .into_iter()
                .rev()
                .find_map(|d| find(&d, |n| n.starts_with("rollout-") && n.ends_with(&want)))?
        }
        "agy" => root
            .join(id)
            .join(".system_generated/logs/transcript.jsonl"),
        _ => return None,
    };
    inside(&root, &path).then_some(path)
}

/// No symlink out of the CLI's own folder; a file not there yet passes.
fn inside(root: &Path, path: &Path) -> bool {
    let Ok(croot) = root.canonicalize() else {
        return !path.is_symlink();
    };
    if let Ok(real) = path.canonicalize() {
        return real.starts_with(&croot);
    }
    let mut anc = path.ancestors();
    !anc.by_ref()
        .take_while(|a| *a != root)
        .any(Path::is_symlink)
        && path
            .ancestors()
            .skip(1)
            .find_map(|a| a.canonicalize().ok())
            .is_some_and(|a| a.starts_with(&croot))
}

/// Opens a regular file strictly beneath `root` without symlink escape or blocking on FIFOs.
fn open_safe(root: &Path, path: &Path) -> io::Result<std::fs::File> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
    let dir = Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, 0x800);
    let file = dir.open_with(rel, &opts)?.into_std();
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

fn find(dir: &Path, want: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut hits: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().is_some_and(&want))
        .map(|e| e.path())
        .collect();
    hits.sort();
    hits.pop()
}

/// codex's `YYYY/MM/DD` folders, oldest first; skips symlinks.
fn days(root: &Path) -> Vec<PathBuf> {
    let digits = |e: &std::fs::DirEntry| {
        e.file_type().is_ok_and(|t| t.is_dir())
            && e.file_name()
                .to_str()
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut level = vec![root.to_path_buf()];
    for _ in 0..3 {
        level = level
            .iter()
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
            .filter(digits)
            .map(|e| e.path())
            .collect();
        level.sort();
    }
    level
}

fn mtime_ge(meta: io::Result<std::fs::Metadata>, since: SystemTime) -> bool {
    meta.and_then(|m| m.modified()).is_ok_and(|t| t >= since)
}

fn parse(cli: &str, v: &Value) -> Option<Entry> {
    match cli {
        "claude" => claude::entry(v),
        "codex" => codex::entry(v),
        "pi" => pi::entry(v),
        "agy" => agy::entry(v),
        _ => None,
    }
}

fn ensure(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS tui_sync (session_id TEXT PRIMARY KEY, cli TEXT NOT NULL,
           cli_id TEXT NOT NULL, cwd TEXT NOT NULL, start INTEGER NOT NULL,
           ino INTEGER NOT NULL, active INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS tui_sync_keys (session_id TEXT NOT NULL, key TEXT NOT NULL,
           PRIMARY KEY (session_id, key));",
    )
}

#[derive(Default)]
struct State {
    start: u64,
    pos: u64,
    ino: u64,
    entries: Vec<Entry>,
    key_index: HashMap<String, usize>,
    claimed: HashSet<String>,
    skip_line: bool,
    turn: Option<i64>,
    /// The mode claude's file reported last in this terminal view.
    mode: Option<String>,
    noticed: HashSet<&'static str>,
    reads: u32,
    /// Reads without a session file since a turn ended.
    missing: u32,
    /// Whether the follower last saw claude in another conversation.
    away: bool,
}

struct ClaudeView {
    home: PathBuf,
    id: String,
    root: shell_cli::Proc,
    claude: Option<shell_cli::Proc>,
}

/// Whether the CLI reported a turn in this terminal view: 1 once one began, 2 once one ended.
/// And whether it has another conversation open now.
#[derive(Default)]
pub struct Turns(AtomicU8, AtomicBool, std::sync::Mutex<Option<ClaudeView>>);

impl Turns {
    pub fn report(&self, state: &str) {
        match state {
            "working" => drop(self.0.fetch_max(1, Ordering::Relaxed)),
            "blocked" => {}
            _ => drop((self.0).compare_exchange(1, 2, Ordering::Relaxed, Ordering::Relaxed)),
        }
    }

    fn elsewhere(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }

    /// Whether claude in the terminal view has another conversation open than the session's.
    /// Its pid file tells; one that is half-written or gone changes nothing.
    pub(crate) fn check_elsewhere(&self) -> bool {
        let mut view = self.2.lock().unwrap();
        let Some(v) = view.as_mut() else {
            return false;
        };
        if v.claude.is_none() {
            v.claude = shell_cli::claude_under(&v.home, &v.root);
        }
        let open = v
            .claude
            .as_ref()
            .and_then(|p| claude::of_process(&v.home, p.pid, &p.start));
        if let Some((id, _)) = open {
            let now = id != v.id;
            self.1.store(now, Ordering::Release);
            return now;
        }
        self.elsewhere()
    }

    fn began(&self) -> bool {
        self.0.load(Ordering::Relaxed) > 0
    }

    fn ended(&self) -> bool {
        self.0.load(Ordering::Relaxed) > 1
    }
}

/// Reads one TUI run's new turns from the CLI's session file into the chat.
pub struct Follower {
    store: Arc<Store>,
    events: Arc<EventHub>,
    home: PathBuf,
    sid: String,
    cli: String,
    id: String,
    cwd: PathBuf,
    path: Option<PathBuf>,
    since: SystemTime,
    st: State,
    turns: Arc<Turns>,
    /// Set when the CLI started without a session id.
    fresh: Option<held::Fresh>,
    /// The user started the CLI: the session takes the model that the transcript shows.
    takes_model: bool,
}

impl Follower {
    /// Where the terminal says what the CLI reports.
    pub fn turns(&self) -> Arc<Turns> {
        self.turns.clone()
    }

    /// Captures the current end of the file, before the TUI writes to it.
    fn capture(mut self) -> Self {
        let (start, ino) = self
            .path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map_or((0, 0), |m| (m.len(), m.ino()));
        (self.st.start, self.st.pos, self.st.ino) = (start, start, ino);
        self
    }

    /// Starts at the current end of the file and marks the sync active.
    pub fn begin(self) -> Self {
        let f = self.capture();
        f.save(true);
        f
    }

    pub fn new(
        store: Arc<Store>,
        events: Arc<EventHub>,
        home: PathBuf,
        sid: &str,
        cli: &str,
        id: &str,
        cwd: &Path,
    ) -> Self {
        // The CLIs name and compare the real folder, not how it was written (M6-R170).
        let cwd = (cwd.canonicalize()).unwrap_or_else(|_| cwd.components().collect());
        let path = session_file(&home, cli, id, &cwd);
        Self {
            store,
            events,
            home,
            path,
            sid: sid.into(),
            cli: cli.into(),
            id: id.into(),
            cwd,
            since: SystemTime::now(),
            st: State::default(),
            turns: Arc::default(),
            fresh: None,
            takes_model: false,
        }
    }

    /// Finds the id of a CLI that started without one. Only the one session that the CLI's own
    /// process holds counts, if it is new and no other Hive session has it (M6-R168).
    fn identify(&mut self) {
        let Some((fresh, pid, start)) = self
            .fresh
            .as_ref()
            .and_then(|f| f.proc.as_ref().map(|(p, s)| (f, *p, s.as_str())))
        else {
            return;
        };
        let mut held = held::ids_if_same(pid, start, &self.home, &self.cli).into_iter();
        let (Some(id), None) = (held.next(), held.next()) else {
            return;
        };
        if fresh.before.contains(&id) {
            return;
        }
        // Without its file there was no message so far.
        let Some(path) = session_file(&self.home, &self.cli, &id, &self.cwd).filter(|p| p.is_file())
        else {
            return;
        };
        match self.store.claim_cli_resume_id(&self.sid, &self.cli, &id) {
            Ok(true) => {
                (self.id, self.path) = (id, Some(path));
                self.save(true);
            }
            Ok(false) => {}
            Err(e) => eprintln!("hived: cannot store the {} session of {}: {e}", self.cli, self.sid),
        }
    }

    fn save(&self, active: bool) {
        if self.id.is_empty() {
            return;
        }
        let r = self.store.with_conn(|c| {
            ensure(c)?;
            c.execute(
                "INSERT OR REPLACE INTO tui_sync VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    self.sid,
                    self.cli,
                    self.id,
                    self.cwd.to_string_lossy(),
                    self.st.start as i64,
                    self.st.ino as i64,
                    active
                ],
            )?;
            Ok(())
        });
        if let Err(e) = r {
            eprintln!("hived: tui sync of {}: {e}", self.sid);
        }
    }

    /// Imports what the file got since the last read. Blocking: run it off the async tasks.
    pub fn read(&mut self) {
        let (was, now) = (self.st.away, self.turns.check_elsewhere());
        self.st.away = now;
        if was && now {
            return;
        }
        // When claude has just left, this reads what it wrote before.
        self.read_step(false);
        if now {
            self.moved();
        } else if was {
            self.st.noticed.remove("moved");
        }
        if !self.id.is_empty() && self.st.ino == 0 && self.turns.ended() {
            self.st.missing += 1;
            // The file may come a moment after the turn's end.
            if self.st.missing > MISSING_READS {
                self.no_file();
            }
        }
    }

    fn no_file(&mut self) {
        if !self.st.noticed.contains("moved") {
            self.notice(
                "file_err",
                "Hive cannot find the terminal view's session file: its turns do not show here.",
            );
        }
    }

    fn read_step(&mut self, final_read: bool) {
        if self.id.is_empty() {
            if !final_read {
                self.identify();
            }
            if self.id.is_empty() {
                return;
            }
        }
        self.st.reads += 1;
        if self.path.is_none() || self.st.ino == 0 {
            self.path = session_file(&self.home, &self.cli, &self.id, &self.cwd);
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        for _ in 0..if final_read { 4 } else { 1 } {
            match self.take_lines(&path) {
                Ok(Some((fresh, more))) => {
                    self.import(fresh);
                    if !more {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(_) => {
                    self.notice(
                        "file_err",
                        "Hive cannot read the terminal view's session file: its turns do not show here.",
                    );
                    break;
                }
            }
        }
        if final_read || self.st.reads % 5 == 1 {
            self.switched(&path, final_read);
        }
    }

    /// A /clear or /new in the TUI starts another session file next to this one.
    fn switched(&mut self, path: &Path, final_read: bool) {
        if self.cli == "claude" {
            return;
        }
        if let Some(fresh) = &self.fresh {
            if !final_read
                && let Some((pid, start)) = &fresh.proc
            {
                let held = held::ids_if_same(*pid, start, &self.home, &self.cli);
                if held.iter().any(|h| h != &self.id) {
                    self.moved();
                }
            }
            return;
        }
        let root = root_of(&self.home, &self.cli);
        let since = self
            .since
            .checked_sub(Duration::from_secs(2))
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if self.cli == "agy" {
            let root = root.parent().unwrap_or(&root);
            if agy::moved(root, &self.id, &self.cwd, since) {
                self.moved();
            }
            return;
        }
        let dirs: Vec<PathBuf> = if self.cli == "codex" {
            days(&root)
                .into_iter()
                .rev()
                .filter(|d| mtime_ge(d.metadata(), since))
                .collect()
        } else {
            path.parent().map(Path::to_path_buf).into_iter().collect()
        };
        let others = dirs
            .into_iter()
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
            .filter(|e| mtime_ge(e.metadata(), since))
            .map(|e| e.path())
            .filter(|p| p != path && p.extension().is_some_and(|x| x == "jsonl"));
        for other in others {
            let Some(first) = first_line(&root, &other) else {
                continue;
            };
            match self.cli.as_str() {
                "pi" if pi::started_here(&first, &self.cwd, since) => {}
                "codex" if codex::same_tui(&first, &self.cwd) => {}
                _ => continue,
            }
            self.moved();
            return;
        }
    }

    fn moved(&mut self) {
        self.notice(
            "moved",
            "The terminal view moved to another session: Hive does not show its turns here.",
        );
    }

    fn reset(&mut self, pos: u64, ino: u64) {
        (self.st.start, self.st.pos, self.st.ino, self.st.skip_line) = (pos, pos, ino, false);
        self.st.entries.clear();
        self.st.key_index.clear();
        self.save(true);
    }

    /// The new complete lines; a half-written last line waits for the next read.
    fn take_lines(&mut self, path: &Path) -> io::Result<Option<(usize, bool)>> {
        let mut file = open_safe(&root_of(&self.home, &self.cli), path)?;
        let meta = file.metadata()?;
        if meta.len() < self.st.pos || (self.st.ino != 0 && meta.ino() != self.st.ino) {
            // Cut or replaced: what it held before is unknown, so only what comes next counts.
            self.reset(meta.len(), meta.ino());
            return Ok(None);
        }
        let all = self.st.entries.len();
        if self.st.ino == 0 {
            self.st.ino = meta.ino();
            self.save(true);
        }
        file.seek(SeekFrom::Start(self.st.pos))?;
        let mut buf = Vec::new();
        file.take(MAX_READ).read_to_end(&mut buf)?;
        let more = buf.len() as u64 == MAX_READ;
        let Some(end) = buf.iter().rposition(|b| *b == b'\n') else {
            if more {
                (self.st.pos, self.st.skip_line) = (self.st.pos + MAX_READ, true);
            }
            return Ok(None);
        };
        self.st.pos += end as u64 + 1;
        let mut added = false;
        let mut agy_models: Option<Vec<crate::providers::detect::Model>> = None;
        for line in buf[..end].split(|b| *b == b'\n') {
            if std::mem::take(&mut self.st.skip_line) || line.len() > MAX_LINE {
                continue;
            }
            let Some(mut e) = serde_json::from_slice::<Value>(line).ok().and_then(|v| {
                if self.cli == "agy" {
                    let models = if v["type"] == "PLANNER_RESPONSE" {
                        agy_models
                            .get_or_insert_with(crate::providers::detect::agy_models)
                            .as_slice()
                    } else {
                        &[]
                    };
                    agy::entry_with(&v, models)
                } else {
                    parse(&self.cli, &v)
                }
            }) else {
                continue;
            };
            e.active = !e.items.is_empty();
            e.items.truncate(MAX_ITEMS);
            // A line written again replaces the old one.
            if let Some(k) = e.key.clone()
                && let Some(at) = self.st.key_index.insert(k, self.st.entries.len())
            {
                self.st.entries[at] = Entry::default();
            }
            self.st.entries.push(e);
            added = true;
        }
        Ok(added.then_some((all, more)))
    }

    /// Stores the entries on the active branch that are not stored yet, in file order.
    fn import(&mut self, fresh: usize) {
        let keep = branch(&self.st.entries);
        let mut entries = std::mem::take(&mut self.st.entries);
        let states: Vec<Option<bool>> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| match e.key.as_deref() {
                Some(k) if keep[i] && !self.st.claimed.contains(k) => self.claim(k),
                Some(_) => None,
                None => (i >= fresh).then_some(true),
            })
            .collect();
        // Keyless entries before an already-claimed entry were imported before a daemon
        // restart: still advance mode state, do not re-store stale modes.
        let last_replayed = states.iter().rposition(|s| *s == Some(false));
        for (i, (e, state)) in entries.iter_mut().zip(states).enumerate() {
            let Some(mut new) = state else { continue };
            if e.key.is_none() && last_replayed.is_some_and(|last| i < last) {
                new = false;
            }
            self.st.claimed.extend(e.key.clone());
            let model = e.model.as_deref();
            for mut item in std::mem::take(&mut e.items) {
                if let Item::Settings(_, _, mode) = &mut item {
                    *mode = self.mode_change(mode.take());
                }
                if new {
                    self.store_item(&item, model);
                }
            }
        }
        if entries.iter().any(|e| e.parent.is_some()) {
            self.st.entries = entries;
        } else {
            self.st.key_index.clear();
        }
    }

    /// claude's file can name another mode than its screen, so the first one is only the
    /// start: a mode counts when it differs from the one before (M6-R163).
    fn mode_change(&mut self, mode: Option<String>) -> Option<String> {
        if self.cli != "claude" {
            return mode;
        }
        let before = self.st.mode.replace(mode.clone()?)?;
        mode.filter(|m| *m != before)
    }

    /// Whether `key` is new; false when it was stored before a daemon restart.
    fn claim(&self, key: &str) -> Option<bool> {
        let r = self.store.with_conn(|c| {
            ensure(c)?;
            c.execute(
                "INSERT OR IGNORE INTO tui_sync_keys VALUES (?1, ?2)",
                params![self.sid, key],
            )
        });
        r.ok().map(|n| n == 1)
    }

    fn store_item(&mut self, item: &Item, model: Option<&str>) {
        let meta = json!({"cli": self.cli, "tui": true, "model": model});
        if self.takes_model && model.is_some() {
            self.settings(model, None, None);
        }
        match item {
            Item::User(text) if !PREAMBLES.iter().any(|p| text.starts_with(p)) => {
                self.st.turn = Some(self.store.next_turn_number(&self.sid).unwrap_or(1));
                self.add("user", "user", text, meta);
            }
            Item::Text(text) => self.add("assistant", "assistant", text, meta),
            Item::ToolUse(name, input) => {
                let input = if input.to_string().len() > MAX_BLOCK_BYTES {
                    json!({"truncated": true})
                } else {
                    input.clone()
                };
                self.add("assistant", "tool_use", name, input);
            }
            Item::ToolResult(text, err) => {
                self.add("assistant", "tool_result", text, json!({"is_error": err}))
            }
            Item::Usage(tokens) => {
                let u = TurnUsage {
                    tokens: *tokens,
                    model: model.map(str::to_string),
                };
                crate::context::record(&self.store, &self.events, &self.sid, Some(&u));
            }
            Item::Settings(m, e, p) => self.settings(m.as_deref(), e.as_deref(), p.as_deref()),
            Item::User(_) => {}
        }
    }

    fn add(&mut self, role: &str, kind: &str, content: &str, meta: Value) {
        let turn = *self.st.turn.get_or_insert_with(|| {
            (self.store.next_turn_number(&self.sid).unwrap_or(1) - 1).max(1)
        });
        let content = bounded(content);
        match (self.store).append_chat_message(&self.sid, turn, role, kind, &content, Some(&meta)) {
            Ok(m) => drop(
                self.events
                    .publish(json!({"type": "chat_message", "message": m})),
            ),
            Err(e) => eprintln!("hived: tui sync of {}: {e}", self.sid),
        }
    }

    /// Takes over what the TUI changed; never Full access for claude (M6-R146).
    fn settings(&self, model: Option<&str>, effort: Option<&str>, mode: Option<&str>) {
        let Ok(Some(s)) = self.store.get_session(&self.sid) else {
            return;
        };
        let model = changed(
            model.filter(|m| !m.is_empty() && super::valid_model(m)),
            &s.model,
        );
        let effort = changed(
            effort.filter(|e| !e.is_empty() && super::valid_effort(e)),
            &s.effort,
        );
        let mode = changed(
            mode.filter(|m| {
                crate::cli_perms::MODES.contains(m) && !(self.cli == "claude" && *m == "full")
            }),
            &s.permission_mode,
        );
        if model.or(effort).or(mode).is_some() {
            let _ = self
                .store
                .update_session_runtime_opts(&self.sid, None, model, effort, mode, None);
        }
    }

    fn notice(&mut self, what: &'static str, text: &str) {
        if self.st.noticed.insert(what) {
            self.add(
                "assistant",
                "notice",
                text,
                json!({"cli": self.cli, "tui": true}),
            );
        }
    }

    /// The last read, once the TUI has ended.
    pub fn end(mut self) {
        self.read_step(true);
        if self.id.is_empty() {
            if self.turns.began() {
                self.notice(
                    "no_id",
                    "Hive could not tell for certain which session the terminal view made: its turns do not show here, and the next message starts a new session.",
                );
            }
            return;
        }
        let gone = self
            .path
            .as_deref()
            .is_none_or(|p| matches!(p.try_exists(), Ok(false)));
        if gone && (self.st.ino != 0 || self.turns.began()) {
            self.no_file();
        }
        self.save(false);
    }
}

/// Captures the file position before the TUI starts, without persisting or spawning yet.
pub(crate) fn prepare(
    sup: &crate::supervisor::Supervisor,
    sid: &str,
    cli: &str,
    id: &str,
    cwd: Option<&Path>,
) -> Option<Follower> {
    let home: PathBuf = std::env::var_os("HOME")?.into();
    let fresh = id.is_empty().then(|| held::Fresh {
        proc: None,
        before: held::all(&home, cli),
    });
    let mut f = Follower::new(
        sup.store.clone(),
        sup.events.clone(),
        home,
        sid,
        cli,
        id,
        cwd?,
    )
    .capture();
    f.fresh = fresh;
    Some(f)
}

/// The stop signal and the task of a sync that runs.
pub(crate) type Running = (oneshot::Sender<()>, tokio::task::JoinHandle<()>);

/// Persists `active = 1` and spawns the polling task once the TUI process `pid` has started.
pub(crate) fn start(
    mut f: Follower,
    pid: Option<u32>,
) -> Running {
    if let Some(fresh) = &mut f.fresh
        && fresh.proc.is_none()
    {
        fresh.proc = pid
            .filter(|&p| p > 1)
            .and_then(|p| Some((p, super::started(p)?)));
    }
    if f.cli == "claude"
        && !f.takes_model
        && let Some(p) = pid.filter(|&p| p > 1)
        && let Some(start) = super::started(p)
    {
        *f.turns.2.lock().unwrap() = Some(ClaudeView {
            home: f.home.clone(),
            id: f.id.clone(),
            root: shell_cli::Proc { pid: p, start },
            claude: None,
        });
    }
    f.save(true);
    let (stop, rx) = oneshot::channel();
    (stop, tokio::spawn(run(f, rx)))
}

/// Reads while the TUI runs, at most once a second, and once more when `stop` fires. Looks
/// more often for an id: it can be seen only while the CLI runs.
pub async fn run(mut f: Follower, mut stop: oneshot::Receiver<()>) {
    loop {
        let wait = if f.id.is_empty() { 250 } else { 1000 };
        let last = tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(wait)) => false,
            _ = &mut stop => true,
        };
        let task = tokio::task::spawn_blocking(move || {
            if last {
                f.end();
                return None;
            }
            f.read();
            Some(f)
        });
        match task.await {
            Ok(Some(next)) => f = next,
            _ => return,
        }
    }
}

/// After a daemon restart: the last read of each TUI that was still running.
pub fn finish_left(store: &Arc<Store>, events: &Arc<EventHub>, home: &Path) {
    type Row = ([String; 4], [i64; 2]);
    let rows = store.with_conn(|c| {
        ensure(c)?;
        let mut q = c.prepare(
            "SELECT session_id, cli, cli_id, cwd, start, ino FROM tui_sync WHERE active = 1",
        )?;
        q.query_map([], |r| {
            Ok((
                [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?],
                [r.get(4)?, r.get(5)?],
            ))
        })?
        .collect::<rusqlite::Result<Vec<Row>>>()
    });
    for ([sid, cli, id, cwd], [start, ino]) in rows.unwrap_or_default() {
        let mut f = Follower::new(
            store.clone(),
            events.clone(),
            home.into(),
            &sid,
            &cli,
            &id,
            Path::new(&cwd),
        );
        (f.st.start, f.st.pos, f.st.ino) = (start as u64, start as u64, ino as u64);
        f.end();
    }
}

/// The first line of a file beneath `root`, if it is whole and not too long.
fn first_line(root: &Path, path: &Path) -> Option<Value> {
    let mut buf = Vec::new();
    open_safe(root, path)
        .ok()?
        .take(MAX_LINE as u64)
        .read_to_end(&mut buf)
        .ok()?;
    serde_json::from_slice(&buf[..buf.iter().position(|b| *b == b'\n')?]).ok()
}

/// A small JSON file beneath `root`.
fn small_json(root: &Path, path: &Path) -> Option<Value> {
    let mut buf = Vec::new();
    let file = open_safe(root, path).ok()?;
    file.take(64 << 10).read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn changed<'a>(new: Option<&'a str>, old: &Option<String>) -> Option<&'a str> {
    new.filter(|n| old.as_deref() != Some(*n))
}

/// Which entries are on the active branch: with parent links, the chain back from the last.
fn branch(entries: &[Entry]) -> Vec<bool> {
    if !entries.iter().any(|e| e.parent.is_some()) {
        return vec![true; entries.len()];
    }
    let by_key: HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.key.as_deref().map(|k| (k, i)))
        .collect();
    let tip = |e: &Entry| {
        e.key.is_some() && (e.active || e.parent.as_deref().is_some_and(|p| by_key.contains_key(p)))
    };
    let Some(mut at) = entries.iter().rposition(tip) else {
        return vec![true; entries.len()];
    };
    let mut keep = vec![false; entries.len()];
    while !keep[at] {
        keep[at] = true;
        let Some(&p) = entries[at]
            .parent
            .as_deref()
            .and_then(|p| by_key.get(p))
            .filter(|&&p| p < at)
        else {
            break;
        };
        at = p;
    }
    keep
}

/// Copies at most `MAX_BLOCK_BYTES` of `text`, cut at a character boundary.
fn bounded(text: &str) -> String {
    if text.len() <= MAX_BLOCK_BYTES {
        return text.to_string();
    }
    let mut cut = MAX_BLOCK_BYTES;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[truncated {} bytes]", &text[..cut], text.len() - cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Session, SessionRole, SessionStatus};

    fn add_session(store: &Store, id: &str, cwd: &Path) {
        store.insert_session(&Session {
            id: id.into(), project: "p".into(), slice: None, role: SessionRole::Chat,
            container: String::new(), worktree: cwd.display().to_string(), command: Vec::new(),
            status: SessionStatus::Idle, stop_reason: None, restart_count: 0, created_at: 1,
            updated_at: 1, cli: Some("codex".into()), model: None, effort: None,
            native_session_id: None, last_activity_at: 1, permission_mode: None,
        }).unwrap();
    }

    #[test]
    fn end_never_claims_a_session_held_by_a_recycled_pid() {
        let root = std::env::temp_dir().join(format!("hived-tui-pid-{}", uuid::Uuid::new_v4()));
        let (home, cwd, id) = (root.join("home"), root.join("work"), uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&cwd).unwrap();
        let file = home.join(".codex/sessions/2026/12/24").join(format!("rollout-2026-12-24T10-00-00-{id}.jsonl"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "\n").unwrap();
        let _held = std::fs::File::open(&file).unwrap();

        let store = Arc::new(Store::open(&root.join("test.db")).unwrap());
        add_session(&store, "s1", &cwd);
        let pid = std::process::id();
        let real_start = super::super::started(pid).unwrap();
        let mut f = Follower::new(store.clone(), Arc::new(EventHub::new()), home, "s1", "codex", "", &cwd);
        // Live read with wrong start time must ignore a recycled PID.
        f.fresh = Some(held::Fresh { proc: Some((pid, "0".into())), before: HashSet::new() });
        f.read();
        assert_eq!(store.cli_resume_id("s1", "codex").unwrap(), None);
        // Even with a matching start time, end() after exit must not inspect /proc.
        f.fresh.as_mut().unwrap().proc = Some((pid, real_start));
        f.end();
        assert_eq!(store.cli_resume_id("s1", "codex").unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_claim_cli_resume_id_only_lets_one_session_win() {
        let root = std::env::temp_dir().join(format!("hived-tui-claim-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(Store::open(&root.join("test.db")).unwrap());
        let cwd = root.join("work");
        for round in 0..20 {
            let cli_id = uuid::Uuid::new_v4().to_string();
            let sids: Vec<String> = (0..4).map(|i| format!("r{round}-s{i}")).collect();
            for sid in &sids { add_session(&store, sid, &cwd); }
            let barrier = Arc::new(std::sync::Barrier::new(sids.len()));
            let handles: Vec<_> = sids.iter().map(|sid| {
                let (store, barrier, sid, cli_id) = (store.clone(), barrier.clone(), sid.clone(), cli_id.clone());
                std::thread::spawn(move || { barrier.wait(); store.claim_cli_resume_id(&sid, "codex", &cli_id).unwrap() })
            }).collect();
            assert_eq!(handles.into_iter().map(|h| h.join().unwrap()).filter(|&ok| ok).count(), 1);
            let stored = sids.iter().filter(|s| store.cli_resume_id(s, "codex").unwrap().as_deref() == Some(&cli_id)).count();
            assert_eq!(stored, 1);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
