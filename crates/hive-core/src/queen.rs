use crate::board::{board_drop, board_post};
use crate::config::{prompt_file, queen_settings, Project};
use crate::status::{inbox_count, queen_read};
use crate::{
    hc, hostname, in_a_slice, now, self_exe_path, term_info, ts_age, CmdOutput, HiveError, Result,
};
use serde_json::{Map, Value};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::Command;
use uuid::Uuid;

pub const QUEEN_RESTART_CAP: usize = 3;
pub const QUEEN_RESTART_WINDOW: f64 = 15.0 * 60.0;
const QUEEN_BACKOFF: &[f64] = &[0.0, 120.0, 240.0];
const QUEEN_INBOX_IN_PROMPT: usize = 20;
const SESSION_FLAGS: &[&str] = &[
    "-r",
    "--resume",
    "-c",
    "--continue",
    "--session-id",
    "--fork-session",
];

pub struct QueenLockGuard {
    _file: File,
}

pub fn queen_lock(pr: &Project) -> Result<QueenLockGuard> {
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(pr.state_dir.join("queen.lock"))
        .map_err(|e| HiveError::new(format!("cannot open queen.lock: {e}")))?;
    unsafe {
        libc::flock(f.as_raw_fd(), libc::LOCK_EX);
    }
    Ok(QueenLockGuard { _file: f })
}

pub fn as_session(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    if s.is_empty() {
        return None;
    }
    Uuid::parse_str(s).ok().map(|u| u.to_string())
}

pub fn queen_write(pr: &Project, q: &Map<String, Value>) -> Result<()> {
    let f = pr.state_dir.join("queen.json");
    let tmp = f.with_extension("tmp");
    let body = format!("{}\n", serde_json::to_string(&Value::Object(q.clone())).unwrap());
    fs::write(&tmp, body)
        .map_err(|e| HiveError::new(format!("cannot write queen.tmp: {e}")))?;
    fs::rename(&tmp, &f)
        .map_err(|e| HiveError::new(format!("cannot replace queen.json: {e}")))?;
    Ok(())
}

pub fn hc_run_hive(pr: &Project, name: &str, role: &str, cmd: &[&str]) -> Result<CmdOutput> {
    let main_str = pr.main.to_string_lossy().into_owned();
    let label_proj = format!("hive.project={}", pr.name);
    let label_role = format!("hive.role={role}");
    let env_main = format!("HIVE_MAIN={main_str}");
    let env_path = format!("PATH={}", env::var("PATH").unwrap_or_default());
    let me = self_exe_path().to_string_lossy().into_owned();

    let mut args = vec![
        "run",
        "--bg",
        "--json",
        "--name",
        name,
        "--cwd",
        &main_str,
        "--no-parent",
        "--label",
        &label_proj,
        "--label",
        &label_role,
        "env",
        &env_main,
        &env_path,
        &me,
    ];
    args.extend_from_slice(cmd);
    hc(&args, false)
}

pub fn ensure_watcher(pr: &Project) -> Option<String> {
    let label_proj = format!("hive.project={}", pr.name);
    if let Ok(res) = hc(&["ls", "--json", "--label", &label_proj], false)
        && res.status_code == 0
        && let Ok(data) = serde_json::from_str::<Value>(if res.stdout.trim().is_empty() {
            "{}"
        } else {
            &res.stdout
        })
        && let Some(arr) = data.get("terminals").and_then(|v| v.as_array())
    {
        for t in arr {
            if let Some(addr) = t.get("address").and_then(|v| v.as_str())
                && let Some(info) = term_info(Some(addr))
                && info
                    .get("labels")
                    .and_then(|l| l.get("hive.role"))
                    .and_then(|v| v.as_str())
                    == Some("watch")
            {
                return Some(addr.to_string());
            }
        }
    }
    let short_name: String = pr.name.chars().take(20).collect();
    let wname = format!("{short_name}-watch");
    let Ok(res) = hc_run_hive(pr, &wname, "watch", &["watch"]) else {
        return None;
    };
    if res.status_code != 0 {
        eprintln!("hive: could not start the watcher: {}", res.stderr.trim());
        return None;
    }
    serde_json::from_str::<Value>(&res.stdout)
        .ok()
        .and_then(|v| v.get("address").and_then(|a| a.as_str()).map(|s| s.to_string()))
}

pub fn register_queen(
    pr: &Project,
    restarted: bool,
    pid: Option<u32>,
    session: Option<String>,
) -> Result<String> {
    let term = {
        let _lock = queen_lock(pr)?;
        let old = queen_read(pr);
        let mut q = if restarted { old.clone() } else { Map::new() };
        let term = env::var("HC_TERMINAL_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if restarted {
                    q.get("terminal")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                } else {
                    None
                }
            });
        let Some(term) = term else {
            return Err(HiveError::new(
                "start the queen inside a Herdr tab (it needs Herdr to run workers)",
            ));
        };
        q.insert("terminal".into(), Value::String(term.clone()));
        q.insert("started_at".into(), Value::String(now()));
        q.insert("state".into(), Value::String("running".into()));
        for k in ["stop_reason", "stopped_at", "pid", "host", "session"] {
            q.remove(k);
        }
        if let Some(p) = pid {
            q.insert("pid".into(), Value::Number(p.into()));
            q.insert("host".into(), Value::String(hostname()));
        }
        let sess_candidate = if pid.is_none() {
            session.or_else(|| {
                old.get("session")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
        } else {
            session
        };
        if let Some(valid) = as_session(sess_candidate.as_deref()) {
            q.insert("session".into(), Value::String(valid));
        }
        if !restarted {
            board_drop(pr, "queen", "blocked")?;
        }
        queen_write(pr, &q)?;
        term
    };
    let label_proj = format!("hive.project={}", pr.name);
    let _ = hc(&["label", &term, &label_proj, "hive.role=queen"], false);
    if !restarted {
        ensure_watcher(pr);
    }
    Ok(term)
}

pub fn queen_stop(pr: &Project, reason: &str) -> Result<()> {
    {
        let _lock = queen_lock(pr)?;
        let mut q = queen_read(pr);
        q.insert("state".into(), Value::String("stopped".into()));
        q.insert("stop_reason".into(), Value::String(reason.to_string()));
        q.insert("stopped_at".into(), Value::String(now()));
        queen_write(pr, &q)?;
    }
    pr.log(&format!("queen stopped: {reason}"));
    Ok(())
}

pub fn deny_stop_from_a_slice() -> Result<()> {
    if in_a_slice() {
        return Err(HiveError::new("only the founder or the queen stops the queen"));
    }
    Ok(())
}

pub fn cmd_stop(_args: &[String]) -> Result<()> {
    deny_stop_from_a_slice()?;
    let pr = Project::find()?;
    queen_stop(&pr, "round ended (hive stop)")?;
    println!(
        "round ended: the watcher will not restart the queen. Exit her session when you like; \
         `hive` starts the next round."
    );
    Ok(())
}

fn session_args(args: &[String]) -> (bool, Option<String>) {
    let has_fork = args.iter().any(|a| a == "--fork-session");
    for (i, a) in args.iter().enumerate() {
        if SESSION_FLAGS.contains(&a.as_str()) {
            let nxt = args.get(i + 1).map(|s| s.as_str()).unwrap_or("");
            let named = matches!(a.as_str(), "-r" | "--resume" | "--session-id") && !has_fork;
            return (true, if named { as_session(Some(nxt)) } else { None });
        }
        if let Some(val) = a
            .strip_prefix("--resume=")
            .or_else(|| a.strip_prefix("--session-id="))
        {
            return (true, as_session(Some(val)));
        }
    }
    (false, None)
}

fn restart_prompt(pr: &Project, n: usize, fresh: bool) -> String {
    let fresh_note = if fresh {
        "This is a new conversation: rebuild your picture from hive's state and the build plan. "
    } else {
        ""
    };
    let note = format!(
        "hive: you were restarted by the watcher (your tab or process was gone; restart {n} of at most \
         {QUEEN_RESTART_CAP} in {} min). {fresh_note}Before anything else read `hive status`, `hive inbox` \
         and `hive board`, then tell the founder where things stand.",
        (QUEEN_RESTART_WINDOW as u64) / 60
    );
    let f = pr.state_dir.join("queen-inbox.md");
    let lines: Vec<String> = fs::read_to_string(&f)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|s| s.to_string())
        .collect();
    if lines.len() > QUEEN_INBOX_IN_PROMPT {
        return format!("{note} {} missed messages wait in `hive inbox`.", lines.len());
    }
    if !lines.is_empty() {
        let delivered = pr.state_dir.join("queen-inbox-delivered.md");
        if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&delivered) {
            let _ = writeln!(fh, "{}", lines.join("\n"));
        }
        let _ = fs::write(&f, "");
        pr.log(&format!(
            "queen inbox delivered after restart ({} message(s))",
            lines.len()
        ));
        return format!(
            "{note} Messages you missed while you were gone: {}",
            lines.join(" | ")
        );
    }
    note
}

pub fn cmd_queen(args: &[String]) -> Result<()> {
    let pr = Project::find()?;
    if let Ok(cwd) = env::current_dir()
        && fs::canonicalize(&cwd).ok() != fs::canonicalize(&pr.main).ok()
    {
        let _ = env::set_current_dir(&pr.main);
    }
    if args.iter().any(|a| a == "--stop") {
        deny_stop_from_a_slice()?;
        queen_stop(&pr, "the founder ran hive queen --stop")?;
        println!(
            "queen stopped: the watcher will not restart her. Exit her session; `hive` or `hive -r` starts her again."
        );
        return Ok(());
    }
    if args.iter().any(|a| a == "--here") {
        let term = register_queen(&pr, false, None, None)?;
        pr.log(&format!("queen registered here ({term})"));
        println!("queen is now {term}; messages from workers, guards and the watcher come here.");
        if env::var("HIVE_ROLE").ok().as_deref() != Some("queen") {
            println!(
                "WARNING: this session was not started by hive, so the queen's safety hook is off. \
                 When convenient, exit and run `hive queen -r` in this tab."
            );
        }
        let n = inbox_count(&pr);
        if n > 0 {
            println!("{n} missed message(s): run `hive inbox`.");
        }
        return Ok(());
    }

    let restarted = args.iter().any(|a| a == "--restarted");
    let clean_args: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--restarted")
        .cloned()
        .collect();
    let (picked, mut session) = session_args(&clean_args);

    let tail: Vec<String> = if restarted {
        let q = queen_read(&pr);
        let prev = as_session(q.get("session").and_then(|v| v.as_str()));
        let is_fresh = prev.is_none();
        let s = prev.unwrap_or_else(|| Uuid::new_v4().to_string());
        let restarts_len = q
            .get("restarts")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        session = Some(s.clone());
        vec![
            if is_fresh { "--session-id" } else { "-r" }.to_string(),
            s,
            restart_prompt(&pr, restarts_len, is_fresh),
        ]
    } else {
        let mut t = if clean_args.is_empty() {
            vec![
                "hive: start. Rebuild your picture (hive status, open PRs, BUILD-PLAN) and tell me where we are."
                    .to_string(),
            ]
        } else {
            clean_args
        };
        if !picked {
            let s = Uuid::new_v4().to_string();
            session = Some(s.clone());
            let mut prefixed = vec!["--session-id".to_string(), s];
            prefixed.append(&mut t);
            prefixed
        } else {
            t
        }
    };

    register_queen(&pr, restarted, Some(std::process::id()), session)?;
    let settings_path = pr.state_dir.join("queen-settings.json");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&queen_settings(&pr)).unwrap(),
    )
    .map_err(|e| HiveError::new(format!("cannot write queen-settings.json: {e}")))?;

    let prompt = prompt_file(&pr, "queen")?;
    let mut argv = vec![
        "--permission-mode".to_string(),
        "auto".into(),
        "--append-system-prompt-file".into(),
        prompt.to_string_lossy().into_owned(),
        "--settings".into(),
        settings_path.to_string_lossy().into_owned(),
        "-n".into(),
        format!("queen-{}", pr.name),
    ];
    if let Some(model) = pr.cfg["project"]["model"].as_str().filter(|s| !s.is_empty()) {
        argv.push("--model".into());
        argv.push(model.to_string());
    }
    argv.extend(tail);

    pr.log(if restarted {
        "queen restarted by the watcher"
    } else {
        "queen started"
    });

    let err = Command::new("claude")
        .args(&argv)
        .env("HIVE_PROJECT", &pr.name)
        .env("HIVE_MAIN", pr.main.to_string_lossy().as_ref())
        .env("HIVE_ROLE", "queen")
        .exec();
    Err(HiveError::new(format!("failed to exec claude: {err}")))
}

fn queen_alive(q: &Map<String, Value>) -> bool {
    if let Some(pid) = q.get("pid").and_then(|v| v.as_i64())
        && pid > 0
        && q.get("host").and_then(|v| v.as_str()) == Some(hostname().as_str())
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        return err.raw_os_error() == Some(libc::EPERM);
    }
    term_info(q.get("terminal").and_then(|v| v.as_str())).is_some()
}

pub fn queen_supervise(pr: &Project) -> Result<()> {
    let n_opt: Option<usize> = {
        let _lock = queen_lock(pr)?;
        let mut q = queen_read(pr);
        let term = q.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
        let state = q.get("state").and_then(|v| v.as_str()).unwrap_or("");
        if term.is_empty() || state == "stopped" || state == "gave_up" {
            return Ok(());
        }
        if queen_alive(&q) {
            return Ok(());
        }
        if hc(&["ls", "--json"], false)
            .map(|r| r.status_code != 0)
            .unwrap_or(true)
        {
            return Ok(());
        }
        let window: Vec<String> = q
            .get("restarts")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .filter(|t| ts_age(t).is_some_and(|age| age < QUEEN_RESTART_WINDOW))
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();

        if window.len() >= QUEEN_RESTART_CAP {
            q.insert("state".into(), Value::String("gave_up".into()));
            q.insert(
                "restarts".into(),
                Value::Array(window.iter().cloned().map(Value::String).collect()),
            );
            queen_write(pr, &q)?;
            let why = format!(
                "queen gave up: {} restarts in {} min; start her with `hive -r`",
                window.len(),
                (QUEEN_RESTART_WINDOW as u64) / 60
            );
            board_post(pr, "queen", "blocked", &why, None, true)?;
            pr.log(&why);
            println!("[hive] {why}");
            return Ok(());
        }
        if let Some(latest) = window.iter().max() {
            let backoff = QUEEN_BACKOFF
                .get(window.len())
                .copied()
                .unwrap_or(240.0);
            if ts_age(latest).is_some_and(|age| age < backoff) {
                return Ok(());
            }
        }
        let n = window.len() + 1;
        let mut next_restarts = window;
        next_restarts.push(now());
        q.insert(
            "restarts".into(),
            Value::Array(next_restarts.into_iter().map(Value::String).collect()),
        );
        q.remove("pid");
        queen_write(pr, &q)?;
        Some(n)
    };

    if let Some(n) = n_opt {
        let short_name: String = pr.name.chars().take(20).collect();
        let tname = format!("{short_name}-queen-{n}");
        let res = hc_run_hive(pr, &tname, "queen", &["queen", "--restarted"])?;
        let addr = if res.status_code == 0 {
            serde_json::from_str::<Value>(if res.stdout.trim().is_empty() {
                "{}"
            } else {
                &res.stdout
            })
            .ok()
            .and_then(|v| v.get("address").and_then(|a| a.as_str()).map(|s| s.to_string()))
        } else {
            None
        };
        if let Some(ref a) = addr {
            let _lock = queen_lock(pr)?;
            let mut q = queen_read(pr);
            if q.get("pid").is_none() {
                q.insert("terminal".into(), Value::String(a.clone()));
                queen_write(pr, &q)?;
            }
        }
        let msg = match addr {
            Some(a) => format!("queen restarted in {a} (restart {n} of at most {QUEEN_RESTART_CAP})"),
            None => {
                let err: String = res.stderr.trim().chars().take(200).collect();
                format!("queen restart {n} failed: {err}")
            }
        };
        pr.log(&msg);
        println!("[hive] {msg}");
    }
    Ok(())
}
