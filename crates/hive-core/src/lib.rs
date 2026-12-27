pub mod board;
pub mod config;
pub mod doctor;
pub mod done;
pub mod findings;
pub mod help;
pub mod hooks;
pub mod merge;
pub mod preview;
pub mod queen;
pub mod simple;
pub mod size;
pub mod spawn;
pub mod status;
pub mod watch;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

pub const EXIT_QUEUED: i32 = 75;

#[derive(Debug)]
pub struct HiveError {
    pub message: String,
    pub code: i32,
}

impl HiveError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            code: 1,
        }
    }

    pub fn with_code(msg: impl Into<String>, code: i32) -> Self {
        Self {
            message: msg.into(),
            code,
        }
    }
}

impl fmt::Display for HiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HiveError {}

pub type Result<T> = std::result::Result<T, HiveError>;

pub fn now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn ts_age(ts: &str) -> Option<f64> {
    let dt = DateTime::parse_from_rfc3339(ts).ok()?;
    let dur = Utc::now().signed_duration_since(dt.with_timezone(&Utc));
    Some(dur.num_milliseconds() as f64 / 1000.0)
}

pub fn slug(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    re.replace_all(&text.to_lowercase(), "-")
        .trim_matches('-')
        .to_string()
}

pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn hive_home() -> PathBuf {
    match env::var_os("HIVE_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home_dir().join(".hive"),
    }
}

pub fn self_exe_path() -> PathBuf {
    env::current_exe()
        .and_then(|p| fs::canonicalize(&p).or(Ok(p)))
        .unwrap_or_else(|_| PathBuf::from("bin/hive"))
}

pub fn hive_root() -> PathBuf {
    let exe = self_exe_path();
    if let Some(parent) = exe.parent() {
        if matches!(
            parent.file_name().and_then(|s| s.to_str()),
            Some("debug" | "release")
        ) && let Some(gp) = parent.parent()
            && gp.file_name().and_then(|s| s.to_str()) == Some("target")
            && let Some(root) = gp.parent()
        {
            return root.to_path_buf();
        }
        if let Some(gp) = parent.parent() {
            return gp.to_path_buf();
        }
    }
    exe
}

pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        home_dir()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(raw)
    }
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..len]).into_owned()
}

pub fn in_a_slice() -> bool {
    env::var_os("HIVE_SLICE").is_some()
        || matches!(
            env::var("HIVE_ROLE").ok().as_deref(),
            Some("worker" | "guard")
        )
}

pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')
    }) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

pub fn shlex_join(args: &[String]) -> String {
    args.iter()
        .map(|s| shlex_quote(s))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn shlex_split(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return None,
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => {
                            if let Some(&next) = chars.peek() {
                                if matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                                    chars.next();
                                    if next != '\n' {
                                        cur.push(next);
                                    }
                                } else {
                                    cur.push('\\');
                                }
                            } else {
                                return None;
                            }
                        }
                        Some(ch) => cur.push(ch),
                        None => return None,
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some('\n') => {}
                    Some(ch) => cur.push(ch),
                    None => return None,
                }
            }
            ch => {
                in_word = true;
                cur.push(ch);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Some(words)
}

pub struct CmdOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

pub fn run_with_timeout(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    extra_env: Option<&[(&str, &str)]>,
    timeout: Option<Duration>,
) -> std::io::Result<CmdOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if let Some(envs) = extra_env {
        for (k, v) in envs {
            cmd.env(k, v);
        }
    }
    run_command_with_timeout(cmd, timeout)
}

/// Runs a prepared `cmd` like [`run_with_timeout`]; stdout and stderr are captured.
/// The stdin is empty: hive's own can be an open terminal, and git waits on it
/// (`commit-tree` with an empty message).
pub fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Option<Duration>,
) -> std::io::Result<CmdOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    thread::spawn(move || { let mut b = Vec::new(); if let Some(ref mut p) = stdout_pipe { let _ = p.read_to_end(&mut b); } let _ = out_tx.send(b); });
    let (err_tx, err_rx) = std::sync::mpsc::channel();
    thread::spawn(move || { let mut b = Vec::new(); if let Some(ref mut p) = stderr_pipe { let _ = p.read_to_end(&mut b); } let _ = err_tx.send(b); });

    let mut timed_out = false;
    let status = match timeout {
        None => child.wait()?,
        Some(limit) => {
            let start = Instant::now();
            loop {
                if let Some(st) = child.try_wait()? {
                    break st;
                }
                if start.elapsed() >= limit {
                    timed_out = true;
                    #[cfg(unix)]
                    if let Ok(pgid) = libc::pid_t::try_from(child.id()) && pgid > 1 {
                        // SAFETY: child is not reaped yet, so its process group is still pinned.
                        unsafe { libc::kill(-pgid, libc::SIGKILL) };
                    }
                    let _ = child.kill();
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };

    let take = |rx: std::sync::mpsc::Receiver<Vec<u8>>| if timed_out { rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default() } else { rx.recv().unwrap_or_default() };
    let stdout_bytes = take(out_rx);
    let stderr_bytes = take(err_rx);

    Ok(CmdOutput {
        status_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

pub fn run_shell(
    cmd_str: &str,
    cwd: Option<&Path>,
    extra_env: Option<&[(&str, &str)]>,
    timeout: Option<Duration>,
) -> std::io::Result<CmdOutput> {
    run_with_timeout("bash", &["-c", cmd_str], cwd, extra_env, timeout)
}

pub fn git(args: &[&str], cwd: Option<&Path>, check: bool) -> Result<String> {
    let out = run_with_timeout("git", args, cwd, None, None)
        .map_err(|e| HiveError::new(format!("command failed: git {}: {e}", args.join(" "))))?;
    if check && out.status_code != 0 {
        return Err(HiveError::new(format!(
            "command failed ({}): git {}\n{}",
            out.status_code,
            args.join(" "),
            out.stderr.trim()
        )));
    }
    Ok(out.stdout.trim().to_string())
}

pub fn hive_push(cwd: &Path, refspec: &str, lease: bool) -> Result<CmdOutput> {
    let mut args = vec!["push", "-q"];
    if lease {
        args.push("--force-with-lease");
    }
    args.push("origin");
    args.push(refspec);
    run_with_timeout("git", &args, Some(cwd), Some(&[("HIVE_PUSH", "1")]), None)
        .map_err(|e| HiveError::new(format!("git push failed: {e}")))
}

pub fn hc(args: &[&str], check: bool) -> Result<CmdOutput> {
    match run_with_timeout("hc", args, None, None, None) {
        Ok(res) => {
            if check && res.status_code != 0 {
                return Err(HiveError::new(format!(
                    "command failed ({}): hc {}\n{}",
                    res.status_code,
                    args.join(" "),
                    res.stderr.trim()
                )));
            }
            Ok(res)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if check {
                return Err(HiveError::new("hc (Herdr) is not on PATH"));
            }
            Ok(CmdOutput {
                status_code: 127,
                stdout: String::new(),
                stderr: "hc is not on PATH".into(),
                timed_out: false,
            })
        }
        Err(e) => Err(HiveError::new(format!("hc failed: {e}"))),
    }
}

pub fn term_info(addr: Option<&str>) -> Option<Value> {
    let addr = addr.filter(|s| !s.is_empty())?;
    let res = hc(&["get", addr, "--json"], false).ok()?;
    if res.status_code != 0 {
        return None;
    }
    let t: Value = serde_json::from_str(&res.stdout).ok()?;
    if t.get("state").and_then(|v| v.as_str()) == Some("live") {
        Some(t)
    } else {
        None
    }
}

pub fn notify(addr: Option<&str>, text: &str) -> bool {
    let Some(a) = addr.filter(|s| !s.is_empty()) else {
        return false;
    };
    if term_info(Some(a)).is_none() {
        return false;
    }
    hc(&["send", a, text], false)
        .map(|r| r.status_code == 0)
        .unwrap_or(false)
}

pub fn queen_gone_msg(t: &str) -> String {
    format!(
        "the queen's terminal {t} is gone. The watcher restarts her within a minute while the round \
         runs; or in the queen's tab run `hive queen --here` (or start a new queen with `hive queen -r`); \
         then `hive inbox` shows the missed messages."
    )
}

pub fn notify_queen(pr: &config::Project, text: &str) -> bool {
    let q = pr.queen();
    if notify(q.as_deref(), text) {
        return true;
    }
    let inbox = pr.state_dir.join("queen-inbox.md");
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&inbox) {
        let _ = writeln!(fh, "{} {text}", now());
    }
    let preview: String = text.chars().take(120).collect();
    pr.log(&format!("queen unreachable, kept in inbox: {preview}"));
    eprintln!(
        "hive: WARNING: {}",
        queen_gone_msg(q.as_deref().unwrap_or("(none)"))
    );
    false
}

pub fn port_free(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err()
}

pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable(&p).then_some(p);
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

/// Match `text` against a Python `fnmatch.fnmatch`-compatible glob pattern.
pub fn fnmatch(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    fnmatch_inner(&t, &p)
}

fn fnmatch_inner(t: &[char], p: &[char]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '?' {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_bracket(t[ti], p, pi) {
                if matched {
                    ti += 1;
                    pi = next_pi;
                    continue;
                }
            } else if t[ti] == '[' {
                ti += 1;
                pi += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            ti += 1;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_bracket(ch: char, p: &[char], start: usize) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negate = if p[i] == '!' {
        i += 1;
        true
    } else {
        false
    };
    let first = i;
    let mut matched = false;
    while i < p.len() {
        if p[i] == ']' && i > first {
            return Some((if negate { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let lo = p[i];
            let hi = p[i + 2];
            if lo <= ch && ch <= hi {
                matched = true;
            }
            i += 3;
        } else {
            if p[i] == ch {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

pub fn matches(files: &[String], pats: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for f in files {
        for p in pats {
            if fnmatch(f, p) {
                out.insert(f.clone());
            }
        }
    }
    out.into_iter().collect()
}

pub fn globs_overlap(a: &str, b: &str) -> bool {
    let a = a.trim().trim_matches('/');
    let b = b.trim().trim_matches('/');
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || fnmatch(a, b) || fnmatch(b, a) {
        return true;
    }
    let da = a.trim_end_matches('*').trim_end_matches('/');
    let db = b.trim_end_matches('*').trim_end_matches('/');
    !da.is_empty()
        && !db.is_empty()
        && (da == db || db.starts_with(&format!("{da}/")) || da.starts_with(&format!("{db}/")))
}

pub fn files_overlap(xs: &[String], ys: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for x in xs {
        for y in ys {
            if globs_overlap(x, y) {
                out.insert(x.clone());
            }
        }
    }
    out.into_iter().collect()
}

#[derive(Debug, Default)]
pub struct ParsedOpts {
    pub flags: HashMap<String, bool>,
    pub values: HashMap<String, String>,
    pub positionals: Vec<String>,
}

impl ParsedOpts {
    pub fn flag(&self, key: &str) -> bool {
        self.flags.get(key).copied().unwrap_or(false)
    }

    pub fn value(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(|s| s.as_str())
    }
}

pub fn parse_opts(args: &[String], spec: &[(&str, bool)]) -> Result<ParsedOpts> {
    let spec_map: HashMap<&str, bool> = spec.iter().copied().collect();
    let mut out = ParsedOpts::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(rest) = a.strip_prefix("--") {
            let key = rest.split('=').next().unwrap_or("");
            if let Some(&takes_val) = spec_map.get(key) {
                if takes_val {
                    if let Some((_, val)) = a.split_once('=') {
                        out.values.insert(key.to_string(), val.to_string());
                    } else {
                        i += 1;
                        if i >= args.len() {
                            return Err(HiveError::new(format!("--{key} needs a value")));
                        }
                        out.values.insert(key.to_string(), args[i].clone());
                    }
                } else {
                    out.flags.insert(key.to_string(), true);
                }
                i += 1;
                continue;
            }
        }
        out.positionals.push(a.clone());
        i += 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slug() {
        assert_eq!(slug("S1: Hello World!"), "s1-hello-world");
        assert_eq!(slug("  foo__bar--baz  "), "foo-bar-baz");
    }

    #[test]
    fn test_fnmatch() {
        assert!(fnmatch("test_app.py", "test_*.py"));
        assert!(fnmatch("handler_test.go", "*_test.go"));
        assert!(fnmatch("Form.test.tsx", "*.test.*"));
        assert!(!fnmatch("app.py", "test_*.py"));
        assert!(fnmatch("a.lock", "*.lock"));
        assert!(fnmatch("foo1", "foo[0-9]"));
        assert!(!fnmatch("fooa", "foo[0-9]"));
        assert!(fnmatch("fooa", "foo[!0-9]"));
    }

    #[test]
    fn test_globs_overlap() {
        assert!(globs_overlap("src/a.py", "src/*"));
        assert!(globs_overlap("src/", "src/sub/a.py"));
        assert!(!globs_overlap("src/a.py", "docs/b.md"));
    }

    #[test]
    fn test_shlex_split() {
        assert_eq!(
            shlex_split("FOO=1 make test 'a b'").unwrap(),
            vec!["FOO=1", "make", "test", "a b"]
        );
        assert!(shlex_split("unclosed 'quote").is_none());
    }
}
