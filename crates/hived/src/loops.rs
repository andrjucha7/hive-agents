pub mod schedule;
pub use schedule::{Trigger, next_run_at, retry_backoff};

use crate::events::EventHub;
use crate::loop_targets::Target;
use crate::store::{Store, unix_now};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const LOOP_CLIS: &[&str] = &["claude", "pi", "codex", "agy", "shell"];

/// A run's timeout when the loop sets none: 15 minutes.
pub const DEFAULT_TIMEOUT_SECS: i64 = 900;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalLoop {
    pub id: String,
    pub name: String,
    pub machine: String,
    pub cli: String,
    pub prompt_or_cmd: String,
    pub trigger: Trigger,
    pub timeout_secs: i64,
    /// Retries after a failed scheduled run, with backoff 30 s, 2 min, 10 min.
    pub max_retries: u32,
    /// Runs per local day, retries included; 0 means no cap.
    pub daily_cap: u32,
    /// Failed runs in a row (after retries) that pause the loop; 0 never pauses.
    pub pause_after_failures: u32,
    pub consecutive_failures: u32,
    /// The attempt of the run that failed last while a retry waits, else 0.
    pub retry_attempt: u32,
    pub paused_reason: Option<String>,
    pub enabled: bool,
    pub status: String,
    pub last_run_at: Option<i64>,
    /// `NEVER` (`null` in JSON) when the trigger never runs the loop again on its own.
    #[serde(with = "never_as_null")]
    pub next_run_at: i64,
    pub run_count: u32,
    pub last_output: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Where a run goes; `None` for a loop that runs `cli` with `prompt_or_cmd`.
    pub target: Option<Target>,
    /// The session a `persistent` target made on its first run.
    pub target_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRun {
    pub id: i64,
    pub loop_id: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub exit_code: i32,
    pub output: String,
    /// running, ok, failed, timed_out, cancelled, skipped_overlap, skipped_cap or skipped_stopped.
    /// While running, `finished_at` equals `started_at` and `exit_code` is -1.
    pub status: String,
    /// schedule, manual or event.
    pub trigger: String,
    /// 1 for a run, 2 and up for its retries.
    pub attempt: u32,
    /// The chat session a session target ran in.
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateLoopRequest {
    pub name: String,
    pub machine: Option<String>,
    pub cli: String,
    pub prompt_or_cmd: String,
    pub interval_secs: i64,
    #[serde(default)]
    pub timeout_secs: Option<i64>,
}

/// A loop's fields to create or edit; an edit changes only the fields given.
/// `interval_secs` stands for an `interval` trigger.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LoopSpec {
    pub name: Option<String>,
    pub machine: Option<String>,
    pub cli: Option<String>,
    pub prompt_or_cmd: Option<String>,
    pub interval_secs: Option<i64>,
    pub trigger: Option<Trigger>,
    pub target: Option<Target>,
    pub timeout_secs: Option<i64>,
    pub max_retries: Option<u32>,
    pub daily_cap: Option<u32>,
    pub pause_after_failures: Option<u32>,
}

impl From<&CreateLoopRequest> for LoopSpec {
    fn from(r: &CreateLoopRequest) -> Self {
        Self {
            name: Some(r.name.clone()),
            machine: r.machine.clone(),
            cli: Some(r.cli.clone()),
            prompt_or_cmd: Some(r.prompt_or_cmd.clone()),
            interval_secs: Some(r.interval_secs),
            timeout_secs: r.timeout_secs,
            ..Self::default()
        }
    }
}

impl LoopSpec {
    /// Applies the spec to `item` and checks the result.
    fn apply(&self, item: &mut GlobalLoop) -> Result<(), String> {
        let set = |dst: &mut String, src: &Option<String>| {
            if let Some(v) = src {
                *dst = v.trim().to_string();
            }
        };
        let loose = self.cli.is_some() || self.prompt_or_cmd.is_some();
        if loose && self.target.is_none() && item.target.is_some() {
            return Err("this loop has a target: change `target`, not cli or prompt_or_cmd".into());
        }
        set(&mut item.name, &self.name);
        set(&mut item.cli, &self.cli);
        if let Some(m) = self.machine.as_deref().filter(|m| !m.is_empty()) {
            item.machine = m.to_string();
        }
        if let Some(p) = &self.prompt_or_cmd {
            item.prompt_or_cmd = p.clone();
        }
        if let Some(t) = &self.target {
            (item.cli, item.prompt_or_cmd) = t.cli_and_prompt();
            item.target = Some(t.clone());
        }
        if let Some(t) = self.trigger.clone() {
            item.trigger = t;
        } else if let Some(secs) = self.interval_secs {
            item.trigger = Trigger::Interval { secs };
        }
        item.timeout_secs = self.timeout_secs.unwrap_or(item.timeout_secs);
        item.max_retries = self.max_retries.unwrap_or(item.max_retries);
        item.daily_cap = self.daily_cap.unwrap_or(item.daily_cap);
        item.pause_after_failures = self
            .pause_after_failures
            .unwrap_or(item.pause_after_failures);
        if item.name.is_empty() {
            return Err("loop name is required".into());
        }
        let session = item.target.as_ref().is_some_and(Target::is_session);
        if !session && !LOOP_CLIS.contains(&item.cli.as_str()) {
            return Err(format!(
                "invalid cli {:?}; expected one of: {}",
                item.cli,
                LOOP_CLIS.join(", ")
            ));
        }
        if item.prompt_or_cmd.trim().is_empty() {
            return Err("prompt_or_cmd is required".into());
        }
        if item.timeout_secs < 1 {
            return Err("timeout_secs must be >= 1".into());
        }
        item.trigger.validate()
    }
}

/// Runs a loop's CLI once. Returns when the CLI ends or `ctl` stops the run.
pub trait LoopRunner: Send + Sync {
    fn execute(&self, item: &GlobalLoop, ctl: &RunControl) -> (i32, String);
}

/// One run's stop switch: cancel, or the timeout. The runner ends the run on it.
pub struct RunControl {
    started: Mutex<Instant>,
    timeout: Duration,
    /// Why the run was stopped, if it was.
    reason: Mutex<Option<&'static str>>,
}

impl RunControl {
    pub fn new(timeout: Duration) -> Self {
        Self {
            started: Mutex::new(Instant::now()),
            timeout,
            reason: Mutex::default(),
        }
    }

    /// Why the run was stopped, if it was. Past the timeout it stops the run
    /// as `timed_out` first.
    pub fn stopped(&self) -> Option<&'static str> {
        if self.started.lock().unwrap().elapsed() >= self.timeout {
            self.stop("timed_out");
        }
        self.reason()
    }

    pub(crate) fn reason(&self) -> Option<&'static str> {
        *self.reason.lock().unwrap()
    }

    /// Starts the timeout again: a run waiting in a session's queue counts from its turn.
    pub(crate) fn restart(&self) {
        *self.started.lock().unwrap() = Instant::now();
    }

    /// Stops the run: the first reason wins.
    pub fn stop(&self, why: &'static str) {
        self.reason.lock().unwrap().get_or_insert(why);
    }
}

pub struct SystemLoopRunner;

impl SystemLoopRunner {
    /// Builds the OS command for a loop that runs directly on the host.
    pub fn command_for(item: &GlobalLoop) -> Result<Command, (i32, String)> {
        let mut cmd = match item.cli.as_str() {
            "shell" => {
                let mut c = crate::child_start::command("bash");
                c.args(["-c", &item.prompt_or_cmd]);
                c
            }
            "claude" => {
                let mut c = crate::child_start::command("claude");
                c.args(["-p", &item.prompt_or_cmd]);
                c
            }
            "pi" => {
                let mut c = crate::child_start::command("pi");
                c.args(["-p", &item.prompt_or_cmd]);
                c
            }
            "codex" => {
                let mut c = crate::child_start::command("codex");
                // A loop without a target runs in hived's own folder, often no repository (M6-R172).
                c.args(["exec", "--skip-git-repo-check"]);
                if item.prompt_or_cmd.starts_with('-') {
                    c.arg("--");
                }
                c.arg(&item.prompt_or_cmd);
                c
            }
            "agy" => {
                let mut c = crate::child_start::command("agy");
                c.envs(crate::providers::detect::agy_env());
                c.arg(format!("--print={}", item.prompt_or_cmd));
                c
            }
            other => return Err((127, format!("unsupported cli: {other}"))),
        };
        if let Some(Target::Shell { cwd: Some(dir), .. }) = &item.target {
            cmd.current_dir(dir);
        }
        Ok(cmd)
    }
}

impl LoopRunner for SystemLoopRunner {
    fn execute(&self, item: &GlobalLoop, ctl: &RunControl) -> (i32, String) {
        let cmd = match Self::command_for(item) {
            Ok(c) => c,
            Err(err) => return err,
        };
        match crate::snippets::run::run_on_host(cmd, || ctl.stopped().is_some()) {
            Ok((out, code)) => (code, out.trim().chars().take(4000).collect()),
            Err(e) => (127, format!("{}: {e}", item.cli)),
        }
    }
}

#[derive(Default)]
pub struct FakeLoopRunner {
    pub calls: Mutex<Vec<String>>,
    pub next_code: Mutex<i32>,
    pub next_output: Mutex<String>,
}

impl FakeLoopRunner {
    pub fn set_result(&self, code: i32, output: impl Into<String>) {
        *self.next_code.lock().unwrap() = code;
        *self.next_output.lock().unwrap() = output.into();
    }

    pub fn call_count(&self, loop_id: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.as_str() == loop_id)
            .count()
    }
}

impl LoopRunner for FakeLoopRunner {
    fn execute(&self, item: &GlobalLoop, _ctl: &RunControl) -> (i32, String) {
        self.calls.lock().unwrap().push(item.id.clone());
        let code = *self.next_code.lock().unwrap();
        let out = self.next_output.lock().unwrap().clone();
        (code, if out.is_empty() { "ok".into() } else { out })
    }
}

/// `next_run_at` when the trigger never runs the loop again on its own.
pub const NEVER: i64 = i64::MAX;

mod never_as_null {
    use super::NEVER;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &i64, s: S) -> Result<S::Ok, S::Error> {
        if *t == NEVER {
            s.serialize_none()
        } else {
            s.serialize_i64(*t)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
        Ok(Option::<i64>::deserialize(d)?.unwrap_or(NEVER))
    }
}

const LOOP_COLS: &str = "id, name, machine, cli, prompt_or_cmd, trigger_json, enabled, status,
    last_run_at, next_run_at, run_count, last_output, created_at, updated_at, timeout_secs,
    max_retries, daily_cap, pause_after_failures, consecutive_failures, retry_attempt, paused_reason,
    target_json, target_session_id";

/// Scheduled runs a loop started under its current trigger: retries and skips
/// do not count.
fn scheduled_runs(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<u32> {
    conn.query_row(
        "SELECT COUNT(*) FROM loop_runs WHERE loop_id = ?1 AND trigger = 'schedule'
         AND attempt = 1 AND status NOT LIKE 'skipped%'
         AND id > (SELECT trigger_from_run FROM loops WHERE id = ?1)",
        params![id],
        |r| r.get(0),
    )
}

/// Runs, retries included, that `id` started since `since`.
fn runs_since(conn: &rusqlite::Connection, id: &str, since: i64) -> rusqlite::Result<u32> {
    conn.query_row(
        "SELECT COUNT(*) FROM loop_runs WHERE loop_id = ?1 AND started_at >= ?2
         AND status NOT LIKE 'skipped%'",
        params![id, since],
        |r| r.get(0),
    )
}

/// The next scheduled run after a run (or skip) at `now`. A loop that has not
/// run yet stays due.
fn next_scheduled(
    conn: &rusqlite::Connection,
    item: &GlobalLoop,
    now: i64,
) -> rusqlite::Result<i64> {
    let runs = scheduled_runs(conn, &item.id)?;
    Ok(next_run_at(&item.trigger, now, runs).unwrap_or(NEVER))
}

impl Store {
    pub fn init_loop_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS loops (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   machine TEXT NOT NULL,
                   cli TEXT NOT NULL,
                   prompt_or_cmd TEXT NOT NULL,
                   interval_secs INTEGER NOT NULL,
                   enabled INTEGER NOT NULL DEFAULT 1,
                   status TEXT NOT NULL DEFAULT 'idle',
                   last_run_at INTEGER,
                   next_run_at INTEGER NOT NULL,
                   run_count INTEGER NOT NULL DEFAULT 0,
                   last_output TEXT,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS loop_runs (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   loop_id TEXT NOT NULL REFERENCES loops(id) ON DELETE CASCADE,
                   started_at INTEGER NOT NULL,
                   finished_at INTEGER NOT NULL,
                   exit_code INTEGER NOT NULL,
                   output TEXT NOT NULL
                 );",
            )?;
            add_column(
                conn,
                "loops",
                "timeout_secs",
                "INTEGER NOT NULL DEFAULT 900",
            )?;
            if add_column(conn, "loop_runs", "status", "TEXT NOT NULL DEFAULT 'ok'")? {
                conn.execute(
                    "UPDATE loop_runs SET status = 'failed' WHERE exit_code != 0",
                    [],
                )?;
            }
            add_column(
                conn,
                "loop_runs",
                "trigger",
                "TEXT NOT NULL DEFAULT 'schedule'",
            )?;
            add_column(conn, "loops", "trigger_json", "TEXT")?;
            // Unconditional, so a boot cut off after the ALTER still finishes it.
            conn.execute(
                "UPDATE loops SET trigger_json = json_object('kind', 'interval', 'secs', interval_secs)
                 WHERE trigger_json IS NULL",
                [],
            )?;
            for col in ["max_retries", "daily_cap", "consecutive_failures", "retry_attempt"] {
                add_column(conn, "loops", col, "INTEGER NOT NULL DEFAULT 0")?;
            }
            add_column(conn, "loops", "pause_after_failures", "INTEGER NOT NULL DEFAULT 3")?;
            add_column(conn, "loops", "paused_reason", "TEXT")?;
            add_column(conn, "loop_runs", "attempt", "INTEGER NOT NULL DEFAULT 1")?;
            // Runs up to this id belong to an earlier trigger.
            add_column(conn, "loops", "trigger_from_run", "INTEGER NOT NULL DEFAULT 0")?;
            add_column(conn, "loops", "target_json", "TEXT")?;
            add_column(conn, "loops", "target_session_id", "TEXT")?;
            add_column(conn, "loop_runs", "session_id", "TEXT")?;
            // This runs at boot: a run still marked running died with the old daemon.
            conn.execute(
                "UPDATE loop_runs SET status = 'failed', output = 'daemon restarted'
                 WHERE status = 'running'",
                [],
            )?;
            conn.execute(
                "UPDATE loops SET status = 'error' WHERE status = 'running'",
                [],
            )?;
            Ok(())
        })
    }

    fn row_to_loop(r: &rusqlite::Row<'_>) -> rusqlite::Result<GlobalLoop> {
        let trigger: String = r.get(5)?;
        let json_err = |i, e: serde_json::Error| {
            rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, e.into())
        };
        let target: Option<String> = r.get(21)?;
        Ok(GlobalLoop {
            id: r.get(0)?,
            name: r.get(1)?,
            machine: r.get(2)?,
            cli: r.get(3)?,
            prompt_or_cmd: r.get(4)?,
            trigger: serde_json::from_str(&trigger).map_err(|e| json_err(5, e))?,
            enabled: r.get::<_, i64>(6)? != 0,
            status: r.get(7)?,
            last_run_at: r.get(8)?,
            next_run_at: r.get(9)?,
            run_count: r.get(10)?,
            last_output: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
            timeout_secs: r.get(14)?,
            max_retries: r.get(15)?,
            daily_cap: r.get(16)?,
            pause_after_failures: r.get(17)?,
            consecutive_failures: r.get(18)?,
            retry_attempt: r.get(19)?,
            paused_reason: r.get(20)?,
            target: target
                .map(|t| serde_json::from_str(&t).map_err(|e| json_err(21, e)))
                .transpose()?,
            target_session_id: r.get(22)?,
        })
    }

    pub fn create_loop(&self, req: &CreateLoopRequest) -> Result<GlobalLoop, String> {
        self.create_loop_spec(&req.into())
    }

    pub fn create_loop_spec(&self, spec: &LoopSpec) -> Result<GlobalLoop, String> {
        let now = unix_now();
        let mut item = GlobalLoop {
            id: Uuid::new_v4().to_string(),
            name: String::new(),
            machine: hive_core::hostname(),
            cli: String::new(),
            prompt_or_cmd: String::new(),
            trigger: Trigger::Manual,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_retries: 0,
            daily_cap: 0,
            pause_after_failures: 3,
            consecutive_failures: 0,
            retry_attempt: 0,
            paused_reason: None,
            enabled: true,
            status: "idle".into(),
            last_run_at: None,
            next_run_at: NEVER,
            run_count: 0,
            last_output: None,
            created_at: now,
            updated_at: now,
            target: None,
            target_session_id: None,
        };
        if spec.trigger.is_none() && spec.interval_secs.is_none() {
            return Err("trigger or interval_secs is required".into());
        }
        spec.apply(&mut item)?;
        crate::loop_targets::check(self, &item)?;
        item.next_run_at = next_run_at(&item.trigger, now, 0).unwrap_or(NEVER);
        self.save_loop(&item, true)?;
        Ok(item)
    }

    /// Edits loop `id`; `Ok(None)` when it does not exist. A changed trigger
    /// starts the schedule fresh and drops a waiting retry.
    pub fn update_loop(&self, id: &str, spec: &LoopSpec) -> Result<Option<GlobalLoop>, String> {
        let Some(mut item) = self.get_loop(id).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let (old, old_target) = (item.trigger.clone(), item.target.clone());
        spec.apply(&mut item)?;
        crate::loop_targets::check(self, &item)?;
        if item.target != old_target {
            item.target_session_id = None;
        }
        item.updated_at = unix_now();
        self.save_loop(&item, false)?;
        if item.trigger != old {
            // As on create: runs of the earlier trigger do not count.
            let next = next_run_at(&item.trigger, item.updated_at, 0).unwrap_or(NEVER);
            self.with_conn(|c| {
                c.execute(
                    "UPDATE loops SET next_run_at = ?1, retry_attempt = 0,
                       trigger_from_run = (SELECT COALESCE(MAX(id), 0) FROM loop_runs)
                     WHERE id = ?2",
                    params![next, id],
                )
            })
            .map_err(|e| e.to_string())?;
        }
        self.get_loop(id).map_err(|e| e.to_string())
    }

    fn save_loop(&self, l: &GlobalLoop, insert: bool) -> Result<(), String> {
        let trigger = serde_json::to_string(&l.trigger).map_err(|e| e.to_string())?;
        let target = l.target.as_ref().map(|t| json!(t).to_string());
        let secs = match l.trigger {
            Trigger::Interval { secs } | Trigger::Times { secs, .. } => secs,
            _ => 0,
        };
        let sql = if insert {
            "INSERT INTO loops (id, name, machine, cli, prompt_or_cmd, interval_secs, trigger_json,
               timeout_secs, max_retries, daily_cap, pause_after_failures, retry_attempt,
               next_run_at, enabled, status, run_count, created_at, updated_at, target_json,
               target_session_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, 'idle', 0, ?14, ?14,
               ?15, ?16)"
        } else {
            "UPDATE loops SET name = ?2, machine = ?3, cli = ?4, prompt_or_cmd = ?5,
               interval_secs = ?6, trigger_json = ?7, timeout_secs = ?8, max_retries = ?9,
               daily_cap = ?10, pause_after_failures = ?11, updated_at = ?14, target_json = ?15,
               target_session_id = ?16
             WHERE id = ?1"
        };
        self.with_conn(|conn| {
            conn.execute(
                sql,
                params![
                    l.id,
                    l.name,
                    l.machine,
                    l.cli,
                    l.prompt_or_cmd,
                    secs,
                    trigger,
                    l.timeout_secs,
                    l.max_retries,
                    l.daily_cap,
                    l.pause_after_failures,
                    l.retry_attempt,
                    l.next_run_at,
                    l.updated_at,
                    target,
                    l.target_session_id,
                ],
            )
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    pub fn get_loop(&self, id: &str) -> rusqlite::Result<Option<GlobalLoop>> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {LOOP_COLS} FROM loops WHERE id = ?1"),
                params![id],
                Self::row_to_loop,
            )
            .optional()
        })
    }

    pub fn list_loops(&self, machine: Option<&str>) -> rusqlite::Result<Vec<GlobalLoop>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {LOOP_COLS} FROM loops WHERE ?1 IS NULL OR machine = ?1
                 ORDER BY created_at DESC"
            ))?;
            let rows = stmt.query_map(params![machine], Self::row_to_loop)?;
            rows.collect()
        })
    }

    /// Pauses or resumes loop `id`. Either clears the failure count and the
    /// reason for an automatic pause. A cron loop whose set time passed during the pause
    /// waits for its next one.
    pub fn set_loop_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> rusqlite::Result<Option<GlobalLoop>> {
        let status = if enabled { "idle" } else { "paused" };
        let now = unix_now();
        self.with_conn(|conn| {
            let Some(cur) = conn
                .query_row(
                    &format!("SELECT {LOOP_COLS} FROM loops WHERE id = ?1"),
                    params![id],
                    Self::row_to_loop,
                )
                .optional()?
            else {
                return Ok(None);
            };
            let reset = enabled
                && !cur.enabled
                && cur.next_run_at <= now
                && matches!(cur.trigger, Trigger::Cron { .. });
            let (next, retry) = if reset {
                (next_scheduled(conn, &cur, now)?, 0)
            } else {
                (cur.next_run_at, cur.retry_attempt)
            };
            conn.query_row(
                &format!(
                    "UPDATE loops SET enabled = ?1, status = ?2, updated_at = ?3,
                            next_run_at = ?4, retry_attempt = ?5,
                            consecutive_failures = 0, paused_reason = NULL
                     WHERE id = ?6 RETURNING {LOOP_COLS}"
                ),
                params![enabled as i64, status, now, next, retry, id],
                Self::row_to_loop,
            )
            .optional()
        })
    }

    pub fn delete_loop(&self, id: &str) -> rusqlite::Result<bool> {
        let n =
            self.with_conn(|conn| conn.execute("DELETE FROM loops WHERE id = ?1", params![id]))?;
        Ok(n > 0)
    }

    /// Writes a `running` run row. A scheduled run is attempt `retry_attempt + 1`
    /// and moves the loop's next run on.
    pub fn begin_loop_run(
        &self,
        item: &GlobalLoop,
        trigger: &str,
        now: i64,
    ) -> rusqlite::Result<i64> {
        let scheduled = trigger == "schedule";
        let attempt = if scheduled { item.retry_attempt + 1 } else { 1 };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO loop_runs (loop_id, started_at, finished_at, exit_code, output, status, trigger, attempt)
                 VALUES (?1, ?2, ?2, -1, '', 'running', ?3, ?4)",
                params![item.id, now, trigger, attempt],
            )?;
            let run_id = conn.last_insert_rowid();
            conn.execute(
                "UPDATE loops SET status = 'running', last_run_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![now, item.id],
            )?;
            if scheduled {
                conn.execute(
                    "UPDATE loops SET next_run_at = ?1 WHERE id = ?2",
                    params![next_scheduled(conn, item, now)?, item.id],
                )?;
            }
            Ok(run_id)
        })
    }

    /// Finishes a run row with its result and updates the loop: a failed
    /// scheduled run with retries left waits for its retry; a final failure
    /// counts towards the pause. Returns the pause reason when it paused the loop.
    pub fn finish_loop_run(
        &self,
        item: &GlobalLoop,
        run_id: i64,
        status: &str,
        exit_code: i32,
        output: &str,
    ) -> rusqlite::Result<Option<String>> {
        let now = unix_now();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE loop_runs SET finished_at = ?1, exit_code = ?2, output = ?3, status = ?4
                 WHERE id = ?5",
                params![now, exit_code, output, status, run_id],
            )?;
            let (trigger, attempt, stale): (String, u32, bool) = conn.query_row(
                "SELECT trigger, attempt,
                   id <= (SELECT trigger_from_run FROM loops WHERE id = loop_id)
                 FROM loop_runs WHERE id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let cur = conn.query_row(
                &format!("SELECT {LOOP_COLS} FROM loops WHERE id = ?1"),
                params![item.id],
                Self::row_to_loop,
            )?;
            // A run of an earlier trigger leaves the new schedule alone.
            let scheduled = trigger == "schedule" && !stale;
            let failed = matches!(status, "failed" | "timed_out");
            let retry = failed && scheduled && attempt <= cur.max_retries;
            let mut failures = cur.consecutive_failures;
            if status == "ok" {
                failures = 0;
            } else if failed && !retry {
                failures += 1;
            }
            let (next, retry_attempt) = if retry {
                (now + retry_backoff(attempt), attempt)
            } else if scheduled {
                (next_scheduled(conn, &cur, now)?, 0)
            } else {
                (cur.next_run_at, cur.retry_attempt)
            };
            let limit = cur.pause_after_failures;
            let pause = (failed && !retry && limit > 0 && failures >= limit)
                .then(|| format!("paused after {failures} failed runs in a row"));
            let loop_status = if status == "ok" { "idle" } else { "error" };
            conn.execute(
                "UPDATE loops SET
                   enabled = CASE WHEN ?1 IS NULL THEN enabled ELSE 0 END,
                   paused_reason = COALESCE(?1, paused_reason),
                   status = CASE WHEN ?1 IS NOT NULL OR enabled = 0 THEN 'paused' ELSE ?2 END,
                   next_run_at = ?3, retry_attempt = ?4, consecutive_failures = ?5,
                   run_count = run_count + 1, last_output = ?6, updated_at = ?7
                 WHERE id = ?8",
                params![
                    pause,
                    loop_status,
                    next,
                    retry_attempt,
                    failures,
                    output,
                    now,
                    item.id
                ],
            )?;
            Ok(pause)
        })
    }

    /// Records a scheduled run that did not start: `skipped_overlap` while the
    /// previous run still goes, `skipped_cap` once per local day at the daily
    /// cap. Both move the next run on; a waiting retry stays the next attempt.
    pub fn skip_loop_run(
        &self,
        item: &GlobalLoop,
        trigger: &str,
        now: i64,
    ) -> rusqlite::Result<()> {
        self.record_skip(
            item,
            trigger,
            now,
            "skipped_overlap",
            "previous run still going",
        )
    }

    fn record_skip(
        &self,
        item: &GlobalLoop,
        trigger: &str,
        now: i64,
        status: &str,
        why: &str,
    ) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            let today = schedule::local_day_start(now);
            let seen: bool = conn.query_row(
                "SELECT COUNT(*) > 0 FROM loop_runs WHERE loop_id = ?1 AND status = 'skipped_cap'
                 AND started_at >= ?2",
                params![item.id, today],
                |r| r.get(0),
            )?;
            if status != "skipped_cap" || !seen {
                conn.execute(
                    "INSERT INTO loop_runs (loop_id, started_at, finished_at, exit_code, output, status, trigger)
                     VALUES (?1, ?2, ?2, -1, ?3, ?4, ?5)",
                    params![item.id, now, why, status, trigger],
                )?;
            }
            if trigger == "schedule" {
                let next = match status {
                    // Counts as its turn: a loop that has not run yet would stay due and
                    // record a skip at each look.
                    "skipped_stopped" => {
                        let runs = scheduled_runs(conn, &item.id)?.max(1);
                        next_run_at(&item.trigger, now, runs).unwrap_or(NEVER)
                    }
                    _ => next_scheduled(conn, item, now)?,
                };
                conn.execute("UPDATE loops SET next_run_at = ?1 WHERE id = ?2", params![next, item.id])?;
            }
            Ok(())
        })
    }

    /// True when a `trigger` run at `now` would pass the loop's daily cap;
    /// records the skip.
    pub fn capped(&self, item: &GlobalLoop, trigger: &str, now: i64) -> rusqlite::Result<bool> {
        if item.daily_cap == 0 {
            return Ok(false);
        }
        let today = schedule::local_day_start(now);
        let n = self.with_conn(|c| runs_since(c, &item.id, today))?;
        if n < item.daily_cap {
            return Ok(false);
        }
        let why = format!("daily cap of {} runs reached", item.daily_cap);
        self.record_skip(item, trigger, now, "skipped_cap", &why)?;
        Ok(true)
    }

    pub fn loop_runs(&self, loop_id: &str, limit: usize) -> rusqlite::Result<Vec<LoopRun>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, loop_id, started_at, finished_at, exit_code, output, status, trigger, attempt,
                   session_id
                 FROM loop_runs WHERE loop_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![loop_id, limit as i64], |r| {
                    Ok(LoopRun {
                        id: r.get(0)?,
                        loop_id: r.get(1)?,
                        started_at: r.get(2)?,
                        finished_at: r.get(3)?,
                        exit_code: r.get(4)?,
                        output: r.get(5)?,
                        status: r.get(6)?,
                        trigger: r.get(7)?,
                        attempt: r.get(8)?,
                        session_id: r.get(9)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }
}

/// Adds `col` to `table` unless it is there; true when it was added.
fn add_column(
    conn: &rusqlite::Connection,
    table: &str,
    col: &str,
    def: &str,
) -> rusqlite::Result<bool> {
    let has: bool = conn.query_row(
        &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
        params![col],
        |r| r.get::<_, i64>(0).map(|n| n > 0),
    )?;
    if !has {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}"))?;
    }
    Ok(!has)
}

type Running = HashMap<String, (i64, Arc<RunControl>)>;

/// Starts loop runs, at most one per loop at a time, and cancels them.
pub struct LoopScheduler {
    pub store: Arc<Store>,
    pub runner: Arc<dyn LoopRunner>,
    pub machine: String,
    running: Mutex<Running>,
    /// The daemon, which session targets run their turns in.
    sup: OnceLock<Weak<Supervisor>>,
}

impl LoopScheduler {
    pub fn new(store: Arc<Store>, runner: Arc<dyn LoopRunner>, machine: impl Into<String>) -> Self {
        Self {
            store,
            runner,
            machine: machine.into(),
            running: Mutex::new(HashMap::new()),
            sup: OnceLock::new(),
        }
    }

    /// Lets session targets run their turns in `sup`.
    pub fn attach(&self, sup: &Arc<Supervisor>) {
        let _ = self.sup.set(Arc::downgrade(sup));
    }

    /// Writes the run row and registers the run; `None` when the loop's
    /// previous run still goes or a scheduled run hits the daily cap or
    /// finds its chat stopped (the skip is recorded).
    fn begin(
        &self,
        item: &GlobalLoop,
        trigger: &str,
        now: i64,
        events: Option<&EventHub>,
    ) -> Result<Option<(i64, Arc<RunControl>)>, String> {
        let mut running = self.running.lock().unwrap();
        if running.contains_key(&item.id) {
            self.store
                .skip_loop_run(item, trigger, now)
                .map_err(|e| e.to_string())?;
            return Ok(None);
        }
        if trigger != "manual"
            && self
                .store
                .capped(item, trigger, now)
                .map_err(|e| e.to_string())?
        {
            return Ok(None);
        }
        if trigger != "manual"
            && crate::loop_targets::chat_stopped(&self.store, item).map_err(|e| e.to_string())?
        {
            let why = "The chat is stopped. Send it a message or run the loop by hand to go on.";
            self.store
                .record_skip(item, trigger, now, "skipped_stopped", why)
                .map_err(|e| e.to_string())?;
            return Ok(None);
        }
        let run_id = self
            .store
            .begin_loop_run(item, trigger, now)
            .map_err(|e| e.to_string())?;
        let timeout = Duration::from_secs(item.timeout_secs.max(1) as u64);
        let ctl = Arc::new(RunControl::new(timeout));
        running.insert(item.id.clone(), (run_id, ctl.clone()));
        if let Some(ev) = events {
            ev.publish(json!({"type": "loop_run_started", "loop_id": item.id,
                              "run_id": run_id, "trigger": trigger}));
        }
        Ok(Some((run_id, ctl)))
    }

    /// Executes a begun run to its end and records the result.
    fn finish(&self, item: &GlobalLoop, run_id: i64, ctl: &RunControl, events: Option<&EventHub>) {
        let sup = self.sup.get().and_then(Weak::upgrade);
        let (code, out) = match (&item.target, sup) {
            (Some(t), Some(sup)) if t.is_session() => {
                crate::loop_targets::run(&sup, item, run_id, ctl)
            }
            (Some(t), None) if t.is_session() => (1, "session targets need the daemon".into()),
            _ => self.runner.execute(item, ctl),
        };
        let status = match ctl.reason() {
            Some(why) => why,
            None if code == 0 => "ok",
            None => "failed",
        };
        let paused = match self.store.finish_loop_run(item, run_id, status, code, &out) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("hived: loop run {run_id} not recorded: {e}");
                None
            }
        };
        self.running.lock().unwrap().remove(&item.id);
        if let Some(ev) = events {
            ev.publish(json!({"type": "loop_run_finished", "loop_id": item.id,
                              "run_id": run_id, "status": status, "exit_code": code}));
            if let Some(reason) = paused {
                ev.publish(json!({"type": "loop_paused", "loop_id": item.id, "reason": reason}));
            }
        }
    }

    /// Begins a run and executes it on its own thread. Returns the run id,
    /// or `None` when the run was skipped as an overlap.
    pub fn start(
        self: &Arc<Self>,
        events: &Arc<EventHub>,
        item: GlobalLoop,
        trigger: &str,
        now: i64,
    ) -> Result<Option<i64>, String> {
        let Some((run_id, ctl)) = self.begin(&item, trigger, now, Some(events))? else {
            return Ok(None);
        };
        let (me, ev) = (self.clone(), events.clone());
        std::thread::spawn(move || me.finish(&item, run_id, &ctl, Some(&ev)));
        Ok(Some(run_id))
    }

    /// Starts a manual run of loop `id`; see `start`.
    pub fn run_now(
        self: &Arc<Self>,
        events: &Arc<EventHub>,
        id: &str,
    ) -> Result<Option<i64>, String> {
        let item = self
            .store
            .get_loop(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("loop not found: {id}"))?;
        self.start(events, item, "manual", unix_now())
    }

    /// Cancels loop `id`'s running run; false when none runs.
    pub fn cancel(&self, id: &str) -> bool {
        match self.running.lock().unwrap().get(id) {
            Some((_, ctl)) => {
                ctl.stop("cancelled");
                true
            }
            None => false,
        }
    }

    fn due(&self, now: i64) -> Result<Vec<GlobalLoop>, String> {
        let items = self
            .store
            .list_loops(Some(&self.machine))
            .map_err(|e| e.to_string())?;
        Ok(items
            .into_iter()
            .filter(|i| i.enabled && i.next_run_at <= now)
            .collect())
    }

    /// Starts every due loop on its own thread; returns how many it looked at.
    pub fn start_due(self: &Arc<Self>, events: &Arc<EventHub>, now: i64) -> Result<usize, String> {
        let due = self.due(now)?;
        let n = due.len();
        for item in due {
            self.start(events, item, "schedule", now)?;
        }
        Ok(n)
    }

    /// Runs every due loop inline, one after another. For tests.
    pub fn tick_at(&self, now: i64) -> Result<usize, String> {
        self.tick_with(now, None)
    }

    /// `tick_at`, publishing the run events to `events`. For tests.
    pub fn tick_with(&self, now: i64, events: Option<&EventHub>) -> Result<usize, String> {
        let mut ran = 0;
        for item in self.due(now)? {
            if let Some((run_id, ctl)) = self.begin(&item, "schedule", now, events)? {
                self.finish(&item, run_id, &ctl, events);
                ran += 1;
            }
        }
        Ok(ran)
    }
}

/// The loop scheduler's own task: every `period` it starts the due loops,
/// each on its own thread, so a slow loop never holds up the daemon.
pub fn spawn_scheduler(sup: Arc<Supervisor>, period: Duration) -> tokio::task::JoinHandle<()> {
    sup.loops.attach(&sup);
    crate::loop_targets::spawn_event_triggers(sup.clone());
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        loop {
            interval.tick().await;
            let s = sup.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = s.loops.start_due(&s.events, unix_now()) {
                    eprintln!("hived: loop scheduler error: {e}");
                }
            })
            .await;
        }
    })
}

/// `POST /api/loops/{id}/run`: 202 with the run id at once; 409 when the
/// previous run still goes.
pub async fn run_loop_now(
    State(sup): State<Arc<Supervisor>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    sup.loops.attach(&sup);
    let s = sup.clone();
    let res = tokio::task::spawn_blocking(move || s.loops.run_now(&s.events, &id))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    match res {
        Ok(Some(run_id)) => (StatusCode::ACCEPTED, Json(json!({ "run_id": run_id }))),
        Ok(None) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "previous run still going" })),
        ),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "error": e }))),
    }
}

/// `POST /api/loops/{id}/cancel`: 202 when a running run was stopped, else 409.
pub async fn cancel_loop(
    State(sup): State<Arc<Supervisor>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if sup.loops.cancel(&id) {
        (StatusCode::ACCEPTED, Json(json!({ "cancelled": true })))
    } else {
        (
            StatusCode::CONFLICT,
            Json(json!({ "error": "no running run" })),
        )
    }
}

/// `PUT /api/loops/{id}`: edits name, target, trigger and caps; 400 on a bad
/// field, 404 when the loop does not exist.
pub async fn update_loop_api(
    State(sup): State<Arc<Supervisor>>,
    Path(id): Path<String>,
    Json(spec): Json<LoopSpec>,
) -> (StatusCode, Json<Value>) {
    match sup.store.update_loop(&id, &spec) {
        Ok(Some(item)) => (StatusCode::OK, Json(json!({ "loop": item }))),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("loop not found: {id}") })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))),
    }
}

#[derive(Deserialize)]
pub struct PreviewRequest {
    pub trigger: Trigger,
}

/// `POST /api/loops/preview`: the trigger's next three runs, or 400 with the
/// parser message. Reads nothing and writes nothing.
pub async fn preview_loop(Json(req): Json<PreviewRequest>) -> (StatusCode, Json<Value>) {
    match req.trigger.validate() {
        Ok(()) => {
            let next = schedule::preview_runs(&req.trigger, unix_now(), 3);
            (StatusCode::OK, Json(json!({ "next": next })))
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))),
    }
}
