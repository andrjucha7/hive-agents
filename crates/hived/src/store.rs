use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::TryLockError;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionRole {
    Queen,
    Worker,
    Guard,
    Chat,
}

impl SessionRole {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionRole::Queen => "queen",
            SessionRole::Worker => "worker",
            SessionRole::Guard => "guard",
            SessionRole::Chat => "chat",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queen" => Some(SessionRole::Queen),
            "worker" => Some(SessionRole::Worker),
            "guard" => Some(SessionRole::Guard),
            "chat" => Some(SessionRole::Chat),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Running,
    Idle,
    Sleeping,
    Stopped,
    Failed,
    GaveUp,
    Archived,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Starting => "starting",
            SessionStatus::Running => "running",
            SessionStatus::Idle => "idle",
            SessionStatus::Sleeping => "sleeping",
            SessionStatus::Stopped => "stopped",
            SessionStatus::Failed => "failed",
            SessionStatus::GaveUp => "gave_up",
            SessionStatus::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "starting" => SessionStatus::Starting,
            "running" => SessionStatus::Running,
            "idle" => SessionStatus::Idle,
            "sleeping" => SessionStatus::Sleeping,
            "stopped" => SessionStatus::Stopped,
            "failed" => SessionStatus::Failed,
            "gave_up" => SessionStatus::GaveUp,
            "archived" => SessionStatus::Archived,
            _ => SessionStatus::Stopped,
        }
    }

    pub fn should_supervise(self) -> bool {
        matches!(self, SessionStatus::Starting | SessionStatus::Running)
    }

    pub fn is_visible_in_sidebar(self) -> bool {
        !matches!(self, SessionStatus::Archived)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project: String,
    pub slice: Option<String>,
    pub role: SessionRole,
    pub container: String,
    pub worktree: String,
    pub command: Vec<String>,
    pub status: SessionStatus,
    pub stop_reason: Option<String>,
    pub restart_count: u32,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub cli: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub last_activity_at: i64,
    /// The hive permission mode the last turn ran with (plan | ask | auto_edit | full).
    #[serde(default)]
    pub permission_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEvent {
    pub seq: i64,
    pub session_id: String,
    pub kind: String,
    pub message: String,
    pub ts: i64,
}

pub struct Store {
    conn: Mutex<Connection>,
    /// Agents restarted during a turn, which must not store its old CLI and model.
    /// Lock it after `conn`.
    pub(crate) restarted_in_turn: Mutex<HashSet<String>>,
}

/// How long `Store::open` waits for another process that sets up the same database.
const SETUP_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

pub type StoreResult<T> = std::result::Result<T, rusqlite::Error>;

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Lets one process at a time set up the database: two on a new file fail with "database is
/// locked" or add the same column. The lock ends with the file handle, also when hived dies.
fn lock_setup(path: &Path) -> StoreResult<std::fs::File> {
    let error = |code, why: String| {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), Some(why))
    };
    let mut name = path.as_os_str().to_owned();
    name.push(".setup-lock");
    let file = std::fs::File::options().create(true).append(true).open(&name).map_err(|e| {
        error(rusqlite::ffi::SQLITE_CANTOPEN, format!("cannot open {}: {e}", name.display()))
    })?;
    let give_up = std::time::Instant::now() + SETUP_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if std::time::Instant::now() < give_up => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                let why = "another hived sets up this database and does not finish";
                return Err(error(rusqlite::ffi::SQLITE_BUSY, why.into()));
            }
            Err(TryLockError::Error(e)) => {
                let why = format!("cannot lock {}: {e}", name.display());
                return Err(error(rusqlite::ffi::SQLITE_CANTOPEN, why));
            }
        }
    }
}

impl Store {
    pub fn open(path: &Path) -> StoreResult<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _one_at_a_time = lock_setup(path)?;
        Self::init(Connection::open(path)?)
    }

    pub fn memory() -> StoreResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> StoreResult<Self> {
        // A transaction that reads and then writes gets "database is locked" at once while
        // another connection writes. One that starts as a write waits (rusqlite: 5 s).
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS sessions (
               id TEXT PRIMARY KEY,
               project TEXT NOT NULL,
               slice TEXT,
               role TEXT NOT NULL,
               container TEXT NOT NULL,
               worktree TEXT NOT NULL,
               command_json TEXT NOT NULL,
               status TEXT NOT NULL,
               stop_reason TEXT,
               restart_count INTEGER NOT NULL DEFAULT 0,
               created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_events (
               seq INTEGER PRIMARY KEY AUTOINCREMENT,
               session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
               kind TEXT NOT NULL,
               message TEXT NOT NULL,
               ts INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_restarts (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
               ts INTEGER NOT NULL
             );",
        )?;
        // Idempotent schema migrations for existing hived.db files.
        for (col, def) in [
            ("cli", "TEXT"),
            ("model", "TEXT"),
            ("effort", "TEXT"),
            ("native_session_id", "TEXT"),
            ("last_activity_at", "INTEGER NOT NULL DEFAULT 0"),
            // The CLI session of codex, pi or agy; claude's id is in `native_session_id`.
            ("resume_cli", "TEXT"),
            ("resume_id", "TEXT"),
            ("permission_mode", "TEXT"),
        ] {
            let has = conn
                .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = ?1")?
                .exists([col])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE sessions ADD COLUMN {col} {def}"))?;
            }
        }
        let store = Self {
            conn: Mutex::new(conn),
            restarted_in_turn: Mutex::default(),
        };
        store.init_policy_tables()?;
        store.init_loop_tables()?;
        store.init_director_tables()?;
        store.init_passkey_tables()?;
        store.init_snippet_tables()?;
        store.init_workspace_tables()?;
        store.init_chat_tables()?;
        Ok(store)
    }

    pub(crate) fn with_conn<F, T>(&self, f: F) -> StoreResult<T>
    where
        F: FnOnce(&Connection) -> StoreResult<T>,
    {
        let conn = self.conn();
        f(&conn)
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn insert_session(&self, s: &Session) -> StoreResult<()> {
        let cmd_json = serde_json::to_string(&s.command).unwrap_or_else(|_| "[]".into());
        let last_act = if s.last_activity_at > 0 {
            s.last_activity_at
        } else {
            s.created_at
        };
        self.conn().execute(
            "INSERT INTO sessions (id, project, slice, role, container, worktree, command_json, status, stop_reason, restart_count, created_at, updated_at, cli, model, effort, native_session_id, last_activity_at, permission_mode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                s.id,
                s.project,
                s.slice,
                s.role.as_str(),
                s.container,
                s.worktree,
                cmd_json,
                s.status.as_str(),
                s.stop_reason,
                s.restart_count,
                s.created_at,
                s.updated_at,
                s.cli,
                s.model,
                s.effort,
                s.native_session_id,
                last_act,
                s.permission_mode,
            ],
        )?;
        Ok(())
    }

    pub fn update_session_runtime_opts(
        &self,
        id: &str,
        cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        permission_mode: Option<&str>,
        native_session_id: Option<&str>,
    ) -> StoreResult<()> {
        let now = unix_now();
        let conn = self.conn();
        // Only the end of a turn passes a CLI.
        let restarted = cli.is_some() && self.restarted_in_turn.lock().unwrap().remove(id);
        let [cli, model, effort] = [cli, model, effort].map(|v| v.filter(|_| !restarted));
        conn.execute(
            "UPDATE sessions
             SET cli = COALESCE(?1, cli),
                 model = CASE WHEN COALESCE(?1, cli, 'claude') = COALESCE(cli, 'claude')
                   THEN COALESCE(?2, model) ELSE ?2 END,
                 effort = COALESCE(?3, effort),
                 native_session_id = COALESCE(?4, native_session_id),
                 last_activity_at = ?5,
                 updated_at = ?5,
                 permission_mode = COALESCE(?7, permission_mode)
             WHERE id = ?6",
            params![cli, model, effort, native_session_id, now, id, permission_mode],
        )?;
        Ok(())
    }

    /// The id with which `cli` (codex, pi or agy) continues this chat, if it ran last.
    pub fn cli_resume_id(&self, id: &str, cli: &str) -> StoreResult<Option<String>> {
        let sql = "SELECT resume_id FROM sessions WHERE id = ?1 AND resume_cli = ?2";
        let found = self.conn().query_row(sql, [id, cli], |r| r.get(0));
        Ok(found.optional()?.flatten())
    }

    /// Records that `cli` ran a turn: its new id replaces the old one, and the id of
    /// another CLI is dropped. Without a CLI, no session is continued.
    pub fn set_cli_resume_id(
        &self,
        id: &str,
        cli: Option<&str>,
        resume_id: Option<&str>,
    ) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE sessions SET resume_cli = ?2,
               resume_id = CASE WHEN resume_cli = ?2 THEN COALESCE(?3, resume_id) ELSE ?3 END
             WHERE id = ?1",
            params![id, cli, resume_id],
        )?;
        Ok(())
    }

    pub fn touch_session_activity(&self, id: &str, ts: i64) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE sessions SET last_activity_at = ?1, updated_at = ?1 WHERE id = ?2",
            params![ts, id],
        )?;
        Ok(())
    }

    /// An archived session stays archived, whatever `status` is.
    pub fn update_status(
        &self,
        id: &str,
        status: SessionStatus,
        stop_reason: Option<&str>,
    ) -> StoreResult<()> {
        self.conn().execute(
            "UPDATE sessions SET status = ?1, stop_reason = ?2, updated_at = ?3
             WHERE id = ?4 AND (status != 'archived' OR ?1 = 'archived')",
            params![status.as_str(), stop_reason, unix_now(), id],
        )?;
        Ok(())
    }

    pub fn record_restart(&self, id: &str, ts: i64) -> StoreResult<u32> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO session_restarts (session_id, ts) VALUES (?1, ?2)",
            params![id, ts],
        )?;
        conn.execute(
            "UPDATE sessions SET restart_count = restart_count + 1, updated_at = ?1 WHERE id = ?2",
            params![ts, id],
        )?;
        let count: u32 = conn.query_row(
            "SELECT restart_count FROM sessions WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    pub fn clear_restarts(&self, id: &str) -> StoreResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM session_restarts WHERE session_id = ?1",
            params![id],
        )?;
        conn.execute(
            "UPDATE sessions SET restart_count = 0, updated_at = ?1 WHERE id = ?2",
            params![unix_now(), id],
        )?;
        Ok(())
    }

    pub fn recent_restarts(&self, id: &str, since_ts: i64) -> StoreResult<Vec<i64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT ts FROM session_restarts WHERE session_id = ?1 AND ts >= ?2 ORDER BY ts ASC",
        )?;
        let rows = stmt
            .query_map(params![id, since_ts], |r| r.get(0))?
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        Ok(rows)
    }

    pub fn append_event(&self, session_id: &str, kind: &str, message: &str) -> StoreResult<()> {
        self.conn().execute(
            "INSERT INTO session_events (session_id, kind, message, ts) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, kind, message, unix_now()],
        )?;
        Ok(())
    }

    pub fn events(&self, session_id: &str) -> StoreResult<Vec<SessionEvent>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT seq, session_id, kind, message, ts FROM session_events WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(SessionEvent {
                    seq: r.get(0)?,
                    session_id: r.get(1)?,
                    kind: r.get(2)?,
                    message: r.get(3)?,
                    ts: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
        let role_s: String = r.get(3)?;
        let cmd_json: String = r.get(6)?;
        let status_s: String = r.get(7)?;
        let created_at: i64 = r.get(10)?;
        let last_act: i64 = r.get::<_, i64>(16).unwrap_or(created_at);
        Ok(Session {
            id: r.get(0)?,
            project: r.get(1)?,
            slice: r.get(2)?,
            role: SessionRole::parse(&role_s).unwrap_or(SessionRole::Worker),
            container: r.get(4)?,
            worktree: r.get(5)?,
            command: serde_json::from_str(&cmd_json).unwrap_or_default(),
            status: SessionStatus::parse(&status_s),
            stop_reason: r.get(8)?,
            restart_count: r.get(9)?,
            created_at,
            updated_at: r.get(11)?,
            cli: r.get(12)?,
            model: r.get(13)?,
            effort: r.get(14)?,
            native_session_id: r.get(15)?,
            last_activity_at: if last_act > 0 { last_act } else { created_at },
            permission_mode: r.get(17)?,
        })
    }

    pub fn get_session(&self, id: &str) -> StoreResult<Option<Session>> {
        self.conn()
            .query_row(
                "SELECT id, project, slice, role, container, worktree, command_json, status, stop_reason, restart_count, created_at, updated_at, cli, model, effort, native_session_id, last_activity_at, permission_mode
                 FROM sessions WHERE id = ?1",
                params![id],
                Self::row_to_session,
            )
            .optional()
    }

    pub fn list_sessions(&self) -> StoreResult<Vec<Session>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, project, slice, role, container, worktree, command_json, status, stop_reason, restart_count, created_at, updated_at, cli, model, effort, native_session_id, last_activity_at, permission_mode
             FROM sessions ORDER BY last_activity_at DESC, created_at DESC",
        )?;
        let rows = stmt
            .query_map([], Self::row_to_session)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
