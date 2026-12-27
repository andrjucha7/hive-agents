use crate::chat::{
    drain_prompt_queue_guarded, ChatDriver, CliChatDriver, QueuedPrompt, SendPromptRequest,
    SleepMode,
};
use crate::events::EventHub;
use crate::incus::{ContainerRuntime, ContainerSpec};
use crate::loops::{LoopRunner, LoopScheduler, SystemLoopRunner};
use crate::passkey::AuthConfig;
use crate::permissions::approvals::ApprovalHub;
use crate::role_box::{RoleBox, Settings};
use crate::store::{unix_now, Session, SessionEvent, SessionRole, SessionStatus, Store, StoreResult};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct RestartPolicy {
    pub max_restarts: usize,
    pub window_secs: i64,
    pub backoff_secs: Vec<i64>,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max_restarts: 3,
            window_secs: 15 * 60,
            backoff_secs: vec![0, 120, 240],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartSessionRequest {
    pub project: String,
    pub slice: Option<String>,
    pub role: SessionRole,
    pub worktree: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The mode it starts in, also in the terminal view (M6-R169).
    pub permission_mode: Option<String>,
}

#[derive(Debug)]
pub enum SupervisorError {
    NotFound(String),
    BadRequest(String),
    Conflict(String),
    Runtime(String),
    Store(String),
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupervisorError::NotFound(m) => write!(f, "not found: {m}"),
            SupervisorError::BadRequest(m) => write!(f, "bad request: {m}"),
            SupervisorError::Conflict(m) => write!(f, "{m}"),
            SupervisorError::Runtime(m) => write!(f, "runtime error: {m}"),
            SupervisorError::Store(m) => write!(f, "store error: {m}"),
        }
    }
}

impl From<rusqlite::Error> for SupervisorError {
    fn from(e: rusqlite::Error) -> Self {
        SupervisorError::Store(e.to_string())
    }
}

/// What runs a session's CLI now: a headless turn or the CLI's own screen.
pub(crate) enum Driver {
    Turn,
    /// `None` while it starts.
    Tui(Option<Arc<crate::tui::Tui>>),
}

pub struct Supervisor {
    pub store: Arc<Store>,
    pub runtime: Arc<dyn ContainerRuntime>,
    pub loops: Arc<LoopScheduler>,
    pub chat_driver: Arc<dyn ChatDriver>,
    pub events: Arc<EventHub>,
    pub approvals: Arc<ApprovalHub>,
    /// Who drives each busy session. Holding an entry is the one-driver lock (M6-R143).
    pub(crate) drivers: Arc<Mutex<HashMap<String, Driver>>>,
    pub(crate) terminals: Arc<crate::terminal::Registry>,
    /// Held while a TUI starts, so a second start or a stop sees it whole.
    pub(crate) tui_start: Mutex<()>,
    pub auth: AuthConfig,
    pub policy: RestartPolicy,
    /// How role containers are made; `None` only in tests: a container then has `/work` only.
    pub(crate) role_box: Option<Arc<Settings>>,
    /// `hive rpc` and CLI installs that run: each keeps a clone until it ends, however it ends.
    /// An update waits for them.
    pub(crate) hive_calls: Arc<()>,
    pub(crate) installs: Arc<()>,
    /// By session id: held while one start, stop, sleep, wake, restart, archive or check of the
    /// session runs. Taken before `tui_start`, `drivers` and the store, never after them.
    actions: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    /// Each check of all sessions in the background keeps a clone while it runs.
    ticks: Arc<()>,
    pub started_at: i64,
}

fn container_name(project: &str, role: SessionRole, slice: Option<&str>, id: &str) -> String {
    let p = hive_core::slug(project);
    let p_short: String = p.chars().take(12).collect();
    let id_short: String = id.chars().take(8).collect();
    let mid = match slice {
        Some(s) if !s.is_empty() => {
            let ss: String = hive_core::slug(s).chars().take(12).collect();
            format!("{}-{ss}", role.as_str())
        }
        _ => role.as_str().to_string(),
    };
    // Incus container names must be valid DNS labels (lowercase alnum + hyphen, <= 63 chars).
    format!("hive-{p_short}-{mid}-{id_short}")
        .trim_matches('-')
        .chars()
        .take(63)
        .collect()
}

/// How long Stop and Archive wait for the running turn of a chat to end.
const TURN_END: Duration = Duration::from_secs(5);

/// How many checks of all sessions run at once, when containers hang.
const MAX_TICKS: usize = 4;

/// Waits for the session's lock. A panic under it leaves nothing half done in memory.
fn hold(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// The session's lock, unless something holds it.
fn try_hold(lock: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match lock.try_lock() {
        Ok(held) => Some(held),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Why no turn runs in this role session: it was ended, and its container with it.
pub(crate) fn refuse_ended(s: &Session) -> Result<(), SupervisorError> {
    let what = match s.status {
        _ if s.role == SessionRole::Chat => return Ok(()),
        SessionStatus::Stopped => "The session is stopped.",
        SessionStatus::Failed => "The session has failed.",
        SessionStatus::GaveUp => "Hive gave up on the session.",
        _ => return Ok(()),
    };
    Err(SupervisorError::Conflict(format!("{what} Restart it first.")))
}

impl Supervisor {
    pub fn new(
        store: Arc<Store>,
        runtime: Arc<dyn ContainerRuntime>,
        policy: RestartPolicy,
    ) -> Self {
        Self::with_loop_runner(store, runtime, Arc::new(SystemLoopRunner), policy)
    }

    pub fn with_loop_runner(
        store: Arc<Store>,
        runtime: Arc<dyn ContainerRuntime>,
        loop_runner: Arc<dyn LoopRunner>,
        policy: RestartPolicy,
    ) -> Self {
        let loops = Arc::new(LoopScheduler::new(
            store.clone(),
            loop_runner,
            hive_core::hostname(),
        ));
        let events = Arc::new(EventHub::new());
        Self {
            chat_driver: Arc::new(CliChatDriver::default().with_policy(store.clone())),
            approvals: Arc::new(ApprovalHub::new(store.clone(), events.clone())),
            store,
            runtime,
            loops,
            events,
            drivers: Arc::default(),
            terminals: Arc::default(),
            tui_start: Mutex::default(),
            auth: AuthConfig::disabled_for_tests(),
            policy,
            role_box: None,
            hive_calls: Arc::default(),
            installs: Arc::default(),
            actions: Mutex::default(),
            ticks: Arc::default(),
            started_at: unix_now(),
        }
    }

    pub fn with_chat_driver(mut self, driver: Arc<dyn ChatDriver>) -> Self {
        self.chat_driver = driver;
        self
    }

    /// How long a pending approval waits before it denies (M6-R15).
    pub fn with_approval_timeout(mut self, timeout: std::time::Duration) -> Self {
        let hub = ApprovalHub::new(self.store.clone(), self.events.clone());
        self.approvals = Arc::new(hub.with_timeout(timeout));
        self
    }

    pub fn with_role_box(mut self, settings: Arc<Settings>) -> Self {
        self.role_box = Some(settings);
        self
    }

    /// What the container of `s` gets, with `cli` as its CLI.
    fn plan_box(&self, s: &Session, cli: Option<&str>) -> Result<Option<RoleBox>, String> {
        let Some(settings) = &self.role_box else {
            return Ok(None);
        };
        // Without a passkey anyone who reaches the port can register the first one.
        let passkeys = self.store.list_passkeys().map_err(|e| e.to_string())?;
        let port_open = self.auth.require_auth && !passkeys.is_empty();
        let plan = settings.plan(&self.store, s.role, &s.project, &s.worktree, cli, port_open);
        plan.map(Some)
    }

    /// Starts the container with a token of its own and keeps the folder its commands run in.
    fn start_box(&self, s: &Session, mut spec: ContainerSpec) -> Result<(), String> {
        let (Some(settings), Some(b)) = (&self.role_box, &mut spec.role_box) else {
            return self.runtime.start_container(&spec);
        };
        let main = b.vars.get("HIVE_MAIN").map(std::path::PathBuf::from).unwrap_or_default();
        let config = crate::role_api::write_config(settings, &main);
        let cwd = b.cwd.clone();
        b.token = Some(self.store.issue_role_token(s)?);
        if let Err(e) = self.runtime.start_container(&spec) {
            let _ = self.store.revoke_role_token(&s.id);
            return Err(e);
        }
        if let Err(e) = config {
            let note = format!("cannot write the settings for the container, hive's rules there are old or refuse every command: {e}");
            self.store.append_event(&s.id, "note", &note).map_err(|e| e.to_string())?;
        }
        self.store.set_role_cwd(&s.id, &cwd).map_err(|e| e.to_string())
    }

    fn action(&self, id: &str) -> Arc<Mutex<()>> {
        let mut map = self.actions.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.strong_count() > 0);
        if let Some(lock) = map.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        map.insert(id.into(), Arc::downgrade(&lock));
        lock
    }

    #[doc(hidden)]
    pub fn action_lock_count(&self) -> usize {
        self.actions.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Runs `act` on a thread where it may wait for a session's lock or for Incus.
    pub(crate) async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        act: impl FnOnce(&Self) -> Result<T, SupervisorError> + Send + 'static,
    ) -> Result<T, SupervisorError> {
        let sup = self.clone();
        let done = tokio::task::spawn_blocking(move || act(&sup)).await;
        done.unwrap_or_else(|e| Err(SupervisorError::Runtime(e.to_string())))
    }

    /// Whether the container of `s` runs, and its own command if it has one.
    fn alive(&self, s: &Session) -> Result<bool, String> {
        match s.command.is_empty() {
            true => self.runtime.is_up(&s.container),
            false => self.runtime.is_alive(&s.container),
        }
    }

    /// Sets the status unless the session was stopped or archived; false if it was.
    fn set_unless_ended(&self, id: &str, status: SessionStatus, reason: Option<&str>) -> StoreResult<bool> {
        let sql = "UPDATE sessions SET status = ?2, stop_reason = ?3, updated_at = ?4
             WHERE id = ?1 AND status NOT IN ('stopped', 'archived')";
        let args = params![id, status.as_str(), reason, unix_now()];
        self.store.with_conn(|c| c.execute(sql, args)).map(|n| n > 0)
    }

    /// Ends the session's token and its container.
    fn end_box(&self, s: &Session) -> Result<(), SupervisorError> {
        if !s.container.is_empty() {
            self.store.revoke_role_token(&s.id)?;
            let _ = self.runtime.stop_and_delete(&s.container);
        }
        Ok(())
    }

    pub fn with_auth_config(mut self, auth: AuthConfig) -> Self {
        self.auth = auth;
        self
    }

    pub fn start_session(&self, req: StartSessionRequest) -> Result<Session, SupervisorError> {
        if req.project.trim().is_empty() {
            return Err(SupervisorError::BadRequest("project is required".into()));
        }
        if req.project.trim() == crate::director::runner::PROJECT {
            return Err(SupervisorError::BadRequest("project name is reserved".into()));
        }
        if let Some(m) = &req.permission_mode
            && !crate::cli_perms::MODES.contains(&m.as_str())
        {
            let modes = crate::cli_perms::MODES.join(", ");
            return Err(SupervisorError::BadRequest(format!("invalid permission_mode {m:?}; expected one of: {modes}")));
        }
        self.start_session_inner(req)
    }

    pub(crate) fn start_director_session(&self) -> Result<Session, SupervisorError> {
        self.start_session_inner(StartSessionRequest {
            project: crate::director::runner::PROJECT.into(), slice: Some("Director".into()),
            role: SessionRole::Chat, worktree: String::new(), command: Vec::new(),
            env: Default::default(), cli: None, model: None, effort: None,
            permission_mode: None,
        })
    }

    fn start_session_inner(&self, req: StartSessionRequest) -> Result<Session, SupervisorError> {
        let id = Uuid::new_v4().to_string();
        let host_chat = req.role == SessionRole::Chat;
        let cname = if host_chat {
            String::new()
        } else {
            container_name(&req.project, req.role, req.slice.as_deref(), &id)
        };
        let lock = self.action(&id);
        let _held = hold(&lock);
        let now = unix_now();
        let session = Session {
            id: id.clone(),
            project: req.project.clone(),
            slice: req.slice.clone(),
            role: req.role,
            container: cname.clone(),
            worktree: req.worktree.clone(),
            command: req.command.clone(),
            status: if host_chat { SessionStatus::Idle } else { SessionStatus::Starting },
            stop_reason: None,
            restart_count: 0,
            created_at: now,
            updated_at: now,
            cli: req.cli.clone(),
            model: req.model.clone(),
            effort: req.effort.clone(),
            native_session_id: None,
            last_activity_at: now,
            permission_mode: req.permission_mode.clone(),
        };
        self.store.insert_session(&session)?;
        let start = (!host_chat).then(|| self.store.resolve_start(&session)).transpose()?;
        if let Some(start) = &start {
            self.store.commit_start(&id, start, false)?;
        }
        // M6-R42: the activity history records the start (except the hidden Director).
        if req.project != crate::director::runner::PROJECT {
            self.events.publish(
                serde_json::json!({"type": "session_created", "session_id": id, "project": req.project}),
            );
        }
        if host_chat {
            self.store.append_event(&id, "created", "host chat ready")?;
            return Ok(session);
        }
        self.store.append_event(
            &id,
            "created",
            &format!("starting {} container {cname}", req.role.as_str()),
        )?;

        let mut env = self
            .store
            .resolve_session_policy_env(req.role, &hive_core::hostname())?;
        if let Some(start) = &start {
            start.config.set_env(&mut env);
        }
        env.extend(req.env);

        let cli = start.as_ref().and_then(|s| s.config.cli.as_deref());
        let planned = self.plan_box(&session, cli);
        let notes = planned.iter().flatten().flat_map(|b| b.notes.clone()).collect::<Vec<_>>();
        let spec = planned.map(|role_box| ContainerSpec {
            role_box,
            name: cname,
            project: req.project,
            slice: req.slice,
            role: req.role,
            worktree: req.worktree,
            command: req.command,
            env,
        });

        if let Err(e) = spec.and_then(|spec| self.start_box(&session, spec)) {
            self.not_ended(&id, "start")?;
            self.set_unless_ended(&id, SessionStatus::Failed, Some(&e))?;
            self.store.append_event(&id, "failed", &e)?;
            return Err(SupervisorError::Runtime(e));
        }

        self.set_unless_ended(&id, SessionStatus::Running, None)?;
        let cur = self.come_back(&session, "start", false)?;
        self.store
            .append_event(&id, "started", "container running")?;
        for note in notes {
            self.store.append_event(&id, "note", &note)?;
        }
        Ok(cur)
    }

    /// Starts the container of an existing agent with the CLI, model and effort set for
    /// it now, its next-start override included. The inner error is the runtime's.
    fn start_again(&self, s: &Session) -> Result<Result<(), String>, SupervisorError> {
        let start = self.store.resolve_start(s)?;
        let mut env = self
            .store
            .resolve_session_policy_env(s.role, &hive_core::hostname())?;
        start.config.set_env(&mut env);
        let role_box = match self.plan_box(s, start.config.cli.as_deref()) {
            Ok(b) => b,
            Err(e) => return Ok(Err(e)),
        };
        let spec = ContainerSpec {
            role_box,
            name: s.container.clone(),
            project: s.project.clone(),
            slice: s.slice.clone(),
            role: s.role,
            worktree: s.worktree.clone(),
            command: s.command.clone(),
            env,
        };
        if let Err(e) = self.start_box(s, spec) {
            return Ok(Err(e));
        }
        let active = self.drivers.lock().unwrap();
        self.store
            .commit_start(&s.id, &start, active.contains_key(&s.id))?;
        Ok(Ok(()))
    }

    fn has_live_guard(&self, s: &Session) -> Result<bool, SupervisorError> {
        let Some(slice) = s.slice.as_deref() else { return Ok(false); };
        let ended = [SessionStatus::Stopped, SessionStatus::Archived, SessionStatus::Failed];
        Ok(self.store.list_sessions()?.into_iter().any(|o| {
            o.project == s.project && o.slice.as_deref() == Some(slice)
                && o.role == SessionRole::Guard && !ended.contains(&o.status)
        }))
    }

    /// Refuses to start a worker beside the guard of its slice.
    fn no_live_guard(&self, s: &Session) -> Result<(), SupervisorError> {
        match s.role == SessionRole::Worker && self.has_live_guard(s)? {
            true => Err(SupervisorError::BadRequest(
                "cannot restart a worker while a guard runs on the same slice".into(),
            )),
            false => Ok(()),
        }
    }

    /// The session, unless it is archived: that is its end. `act` is what the caller wants to do.
    fn not_archived(&self, id: &str, act: &str) -> Result<Session, SupervisorError> {
        match self.store.get_session(id)? {
            None => Err(SupervisorError::NotFound(id.to_string())),
            Some(s) if s.status == SessionStatus::Archived => Err(SupervisorError::Conflict(
                format!("The session is archived. You cannot {act} it."),
            )),
            Some(s) => Ok(s),
        }
    }

    /// Like `not_archived`, for a session that `act` has started: a stop meanwhile wins too.
    fn not_ended(&self, id: &str, act: &str) -> Result<Session, SupervisorError> {
        let s = self.not_archived(id, act)?;
        match s.status {
            SessionStatus::Stopped => Err(SupervisorError::Conflict("The session was stopped meanwhile.".into())),
            _ => Ok(s),
        }
    }

    /// Sets a session that comes back to running while a turn runs, else to `rest`, and tells
    /// clients. A session that was stopped or archived meanwhile stays as it is.
    fn settle(&self, id: &str, rest: SessionStatus) -> StoreResult<()> {
        let drivers = self.drivers.lock().unwrap();
        let turn = matches!(drivers.get(id), Some(Driver::Turn));
        self.store.with_conn(|c| {
            let sql = "UPDATE sessions SET stop_reason = NULL, updated_at = ?2,
                   status = CASE WHEN ?3 AND EXISTS (SELECT 1 FROM prompt_queue
                     WHERE session_id = ?1 AND status IN ('running', 'stopping', 'steering'))
                     THEN 'running' ELSE ?4 END
                 WHERE id = ?1 AND status NOT IN ('stopped', 'archived') RETURNING status";
            let args = params![id, unix_now(), turn, rest.as_str()];
            let now: Option<String> = c.query_row(sql, args, |r| r.get(0)).optional()?;
            // Told while the store is locked: the end of the turn is then told after it.
            if let Some(now) = now {
                self.events.session_status(id, SessionStatus::parse(&now));
            }
            Ok(())
        })
    }

    /// After `settle`: optionally goes on with the queue, or ends the new container if a stop
    /// or an archive came in between.
    fn come_back(&self, s: &Session, act: &str, drain: bool) -> Result<Session, SupervisorError> {
        let now = self.not_ended(&s.id, act);
        match now {
            Ok(_) if drain => self.continue_queues(vec![s.id.clone()]),
            Ok(_) => {}
            Err(_) => self.end_box(s)?,
        }
        now
    }

    /// Ends the running turn of a chat that was stopped or archived, with all it started, and
    /// waits until it has ended. What it wrote stays and the queue pauses, as after a stop of
    /// the turn. The turn of a role ends with its container. The caller holds the session's
    /// lock, so no new prompt comes in between.
    fn end_turn(&self, s: &Session) -> StoreResult<()> {
        let began = Instant::now();
        let mut tick = 0;
        let turn = || matches!(self.drivers.lock().unwrap().get(&s.id), Some(Driver::Turn));
        while s.role == SessionRole::Chat && turn() && began.elapsed() < TURN_END {
            // Again each time: the turn may be about to start, its prompt still queued.
            self.store.mark_interrupt(&s.id, "stopping", None)?;
            if tick % 10 == 0 {
                self.approvals.cancel_session(&s.id);
                self.chat_driver.end(s);
            }
            tick += 1;
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    pub fn stop_session(&self, id: &str, reason: &str) -> Result<Session, SupervisorError> {
        self.not_archived(id, "stop")?;
        let set = || {
            self.close_tui(id, || {
                self.store
                    .update_status(id, SessionStatus::Stopped, Some(reason))
            })
        };
        // At once, so that a start or wake that runs ends what it made. Then again under the
        // lock: a restart may have been before this stop.
        set()?;
        self.events.session_status(id, SessionStatus::Stopped);
        let lock = self.action(id);
        let _held = hold(&lock);
        let s = self.not_archived(id, "stop")?;
        // First: a turn that was about to start sets the status of a chat too.
        self.end_turn(&s)?;
        set()?;
        self.events.session_status(id, SessionStatus::Stopped);
        self.end_box(&s)?;
        let s = self.not_archived(id, "stop")?;
        self.store
            .append_event(id, "stopped", &format!("deliberate stop: {reason}"))?;
        Ok(s)
    }

    pub fn manual_restart(&self, id: &str) -> Result<Session, SupervisorError> {
        let lock = self.action(id);
        let _held = hold(&lock);
        let s = self.not_archived(id, "restart")?;
        self.no_live_guard(&s)?;
        // From here on `stopped` means a stop that came after this restart.
        self.store.update_status(id, SessionStatus::Starting, None)?;
        self.end_box(&s)?;
        self.store.clear_restarts(id)?;
        if s.role == SessionRole::Chat {
            self.close_tui(id, || self.settle(id, SessionStatus::Idle))?;
            self.store.touch_session_activity(id, unix_now())?;
            let s = self.come_back(&s, "restart", true)?;
            self.store.append_event(id, "restarted", "host chat ready")?;
            return Ok(s);
        }
        if let Err(e) = self.start_again(&s)? {
            self.not_ended(id, "restart")?;
            self.set_unless_ended(id, SessionStatus::Failed, Some(&e))?;
            self.store.append_event(id, "failed", &e)?;
            return Err(SupervisorError::Runtime(e));
        }
        if let Err(e) = self.no_live_guard(&s) {
            self.end_box(&s)?;
            return Err(e);
        }
        self.settle(id, SessionStatus::Running)?;
        let s = self.come_back(&s, "restart", true)?;
        self.store
            .append_event(id, "restarted", "manual restart")?;
        Ok(s)
    }

    pub fn get_session(
        &self,
        id: &str,
    ) -> Result<(Session, Vec<SessionEvent>), SupervisorError> {
        let s = self
            .store
            .get_session(id)?
            .filter(|s| s.project != crate::director::runner::PROJECT)
            .ok_or_else(|| SupervisorError::NotFound(id.to_string()))?;
        let events = self.store.events(id)?;
        Ok((s, events))
    }

    /// Every session but the Director's own, which stays hidden (M6-R95).
    pub fn list_sessions(&self) -> Result<Vec<Session>, SupervisorError> {
        let mut all = self.store.list_sessions()?;
        all.retain(|s| s.project != crate::director::runner::PROJECT);
        Ok(all)
    }

    pub fn sleep_session(&self, id: &str, reason: &str) -> Result<Session, SupervisorError> {
        let settings = self.store.get_sleep_settings()?;
        if settings.mode == SleepMode::Disabled {
            return Err(SupervisorError::BadRequest(
                "sleep is disabled in settings".into(),
            ));
        }
        let lock = self.action(id);
        let _held = hold(&lock);
        self.sleep_held(id, reason)
    }

    /// Puts the session to sleep; the caller holds its lock.
    fn sleep_held(&self, id: &str, reason: &str) -> Result<Session, SupervisorError> {
        let s = self.not_archived(id, "sleep")?;
        refuse_ended(&s)?;
        self.close_tui(id, || {
            self.store
                .update_status(id, SessionStatus::Sleeping, Some(reason))
        })?;
        self.end_box(&s)?;
        let s = self.not_ended(id, "sleep")?;
        self.store
            .append_event(id, "sleeping", &format!("session sleeping: {reason}"))?;
        self.events.session_status(id, SessionStatus::Sleeping);
        Ok(s)
    }

    pub fn wake_session(&self, id: &str) -> Result<Session, SupervisorError> {
        self.wake_inner(id, true)
    }

    /// Wakes a sleeping session without starting its queue yet, for callers that enqueue first.
    pub(crate) fn wake_without_drain(&self, id: &str) -> Result<Session, SupervisorError> {
        self.wake_inner(id, false)
    }

    fn wake_inner(&self, id: &str, drain: bool) -> Result<Session, SupervisorError> {
        let lock = self.action(id);
        let _held = hold(&lock);
        self.wake_held(id, drain)
    }

    /// Starts the container of a sleeping or idle-dead role, settles it and logs `event`.
    fn bring_back(&self, s: &Session, act: &str, drain: bool, touch: bool, event: (&str, &str)) -> Result<Session, SupervisorError> {
        if s.role != SessionRole::Chat {
            self.no_live_guard(s)?;
            if let Err(e) = self.start_again(s)? {
                self.not_ended(&s.id, act)?;
                return Err(SupervisorError::Runtime(e));
            }
            if let Err(e) = self.no_live_guard(s) {
                self.end_box(s)?;
                return Err(e);
            }
        }
        let settled = self.settle(&s.id, SessionStatus::Idle)
            .and_then(|()| if touch { self.store.touch_session_activity(&s.id, unix_now()) } else { Ok(()) });
        if let Err(e) = settled {
            let _ = self.end_box(s);
            return Err(e.into());
        }
        let cur = self.come_back(s, act, drain)?;
        self.store.append_event(&s.id, event.0, event.1)?;
        Ok(cur)
    }

    /// Wakes a sleeping session, and starts an idle role whose container is gone; the caller
    /// holds the session's lock.
    fn wake_held(&self, id: &str, drain: bool) -> Result<Session, SupervisorError> {
        let s = self
            .store
            .get_session(id)?
            .ok_or_else(|| SupervisorError::NotFound(id.to_string()))?;
        if s.status == SessionStatus::Sleeping {
            return self.bring_back(&s, "wake", drain, true, ("woken", "session woken from sleep"));
        }
        // Only a clear answer counts: a container at which nobody could look may be alive.
        let gone = s.role != SessionRole::Chat && s.status == SessionStatus::Idle && self.alive(&s) == Ok(false);
        if gone {
            return self.bring_back(&s, "start", drain, false, ("restarted", "its container was gone"));
        }
        Ok(self.store.get_session(id)?.unwrap_or(s))
    }

    pub fn archive_session(&self, id: &str) -> Result<Session, SupervisorError> {
        let s = self
            .store
            .get_session(id)?
            .ok_or_else(|| SupervisorError::NotFound(id.to_string()))?;
        if s.status == SessionStatus::Archived {
            return Ok(s);
        }
        // Before the lock: a start or wake that runs then ends what it made.
        self.close_tui(id, || {
            self.store
                .update_status(id, SessionStatus::Archived, Some("archived"))
        })?;
        self.events.session_status(id, SessionStatus::Archived);
        let lock = self.action(id);
        let _held = hold(&lock);
        self.end_turn(&s)?;
        self.end_box(&s)?;
        self.store
            .append_event(id, "archived", "session archived")?;
        Ok(self.store.get_session(id)?.unwrap_or(s))
    }

    /// Auto-sleep idle sessions when `sleep_mode == Auto` and `now - last_activity_at >= idle_minutes * 60`.
    pub fn sleep_idle_tick_at(&self, now: i64) -> Result<usize, SupervisorError> {
        let settings = self.store.get_sleep_settings()?;
        if settings.mode != SleepMode::Auto {
            return Ok(0);
        }
        let threshold_secs = settings.idle_minutes * 60;
        let mut slept = 0;
        for s in self.list_sessions()? {
            // A prompt takes the lock too: none comes between these looks and the sleep.
            let lock = self.action(&s.id);
            let Some(_held) = try_hold(&lock) else { continue };
            let Some(s) = self.store.get_session(&s.id)? else { continue };
            if !matches!(s.status, SessionStatus::Idle | SessionStatus::Running) {
                continue;
            }
            if self.turn_active(&s.id) {
                continue;
            }
            if !self.store.list_queued_prompts(&s.id)?.is_empty() {
                continue;
            }
            if now - s.last_activity_at >= threshold_secs {
                match self.sleep_held(&s.id, "auto-slept after idle timeout") {
                    Ok(_) => slept += 1,
                    Err(e) => eprintln!("hived: session {} does not sleep: {e}", s.id),
                }
            }
        }
        Ok(slept)
    }

    pub fn submit_prompt(
        &self,
        id: &str,
        req: &SendPromptRequest,
    ) -> Result<(QueuedPrompt, bool), SupervisorError> {
        self.submit_prompt_inner(id, req, false)
    }

    /// Like `submit_prompt`, but atomically refuses with `Conflict` while a TUI holds the session.
    pub fn submit_gui_prompt(
        &self,
        id: &str,
        req: &SendPromptRequest,
    ) -> Result<(QueuedPrompt, bool), SupervisorError> {
        self.submit_prompt_inner(id, req, true)
    }

    fn submit_prompt_inner(
        &self,
        id: &str,
        req: &SendPromptRequest,
        reject_tui: bool,
    ) -> Result<(QueuedPrompt, bool), SupervisorError> {
        let lock = self.action(id);
        let _held = hold(&lock);
        let s = self
            .store
            .get_session(id)?
            .ok_or_else(|| SupervisorError::NotFound(id.to_string()))?;
        if s.status == SessionStatus::Archived {
            return Err(SupervisorError::BadRequest(
                "cannot send prompt to an archived session".into(),
            ));
        }
        refuse_ended(&s)?;
        let s = self.wake_held(id, false)?;
        if s.status == SessionStatus::Archived {
            return Err(SupervisorError::BadRequest(
                "cannot send prompt to an archived session".into(),
            ));
        }
        refuse_ended(&s)?;
        let (queued, started_now) = {
            let mut drivers = self.drivers.lock().unwrap();
            if reject_tui && matches!(drivers.get(id), Some(Driver::Tui(_))) {
                return Err(SupervisorError::Conflict(crate::tui::TUI_OPEN_MSG.into()));
            }
            let queued = self
                .store
                .enqueue_prompt(id, req)
                .map_err(SupervisorError::BadRequest)?;
            let started_now = match drivers.entry(id.to_string()) {
                Entry::Vacant(slot) => {
                    slot.insert(Driver::Turn);
                    true
                }
                Entry::Occupied(_) => false,
            };
            (queued, started_now)
        };
        self.events
            .publish(serde_json::json!({"type": "queue_updated", "session_id": id}));
        Ok((queued, started_now))
    }

    /// Queues a prompt of hive itself and runs it in the background; a sleeping session wakes.
    pub(crate) fn send_prompt(self: &Arc<Self>, id: &str, text: &str) -> Result<(), SupervisorError> {
        let prompt = SendPromptRequest {
            prompt: text.into(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        };
        if self.submit_prompt(id, &prompt)?.1 {
            let (sup, id) = (self.clone(), id.to_string());
            std::thread::spawn(move || {
                if let Err(e) = sup.drain_session_queue(&id) {
                    eprintln!("hived: chat queue error for {id}: {e}");
                }
            });
        }
        Ok(())
    }

    /// Makes `driver` the session's one driver, unless it has one.
    pub(crate) fn take_slot(&self, id: &str, driver: Driver) -> bool {
        match self.drivers.lock().unwrap().entry(id.to_string()) {
            Entry::Vacant(slot) => {
                slot.insert(driver);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Whether a turn or a TUI of the session runs or is about to.
    pub fn turn_active(&self, id: &str) -> bool {
        self.drivers.lock().unwrap().contains_key(id)
    }
}

/// How many queues go on at once after a start of hived, so that not all sessions start together.
const MAX_CONTINUED: usize = 4;

/// Runs a session's queue; it holds all it needs, so a thread can own it.
struct Drain {
    store: Arc<Store>,
    chat_driver: Arc<dyn ChatDriver>,
    events: Arc<EventHub>,
    drivers: Arc<Mutex<HashMap<String, Driver>>>,
    id: String,
}

impl Drain {
    /// Runs what waits in the queue, unless it is paused, something drives the session, or
    /// the session was stopped, put to sleep or archived.
    fn go_on(&self, lock: Arc<Mutex<()>>) -> Result<usize, SupervisorError> {
        if !self.store.has_runnable_prompt(&self.id)? {
            return Ok(0);
        }
        {
            let _held = hold(&lock);
            let mut drivers = self.drivers.lock().unwrap();
            let live = self.store.get_session(&self.id)?.is_some_and(|s| {
                matches!(s.status, SessionStatus::Idle | SessionStatus::Running)
            });
            if !live || drivers.contains_key(&self.id) || !self.store.has_runnable_prompt(&self.id)? {
                return Ok(0);
            }
            drivers.insert(self.id.clone(), Driver::Turn);
        }
        drop(lock);
        self.run()
    }

    fn run(&self) -> Result<usize, SupervisorError> {
        /// Frees the session's turn slot however the drain ends, a panic included.
        struct TurnSlot<'a>(&'a Drain, &'a str, bool);
        impl Drop for TurnSlot<'_> {
            fn drop(&mut self) {
                let (drain, id) = (self.0, self.1);
                if std::thread::panicking() {
                    let _ = drain.store.update_status(id, SessionStatus::Failed, None);
                    drain.events.finish_turn(id, None);
                    drain.events.session_status(id, SessionStatus::Failed);
                }
                if !self.2 {
                    drain.free(&mut drain.drivers.lock().unwrap_or_else(|e| e.into_inner()));
                }
                drain
                    .events
                    .publish(serde_json::json!({"type": "queue_updated", "session_id": id}));
            }
        }
        let id = self.id.as_str();
        let mut slot = TurnSlot(self, id, false);
        let mut processed = 0;
        self.store.restarted_in_turn.lock().unwrap().remove(id);
        loop {
            processed += drain_prompt_queue_guarded(
                &self.store,
                &self.chat_driver,
                &self.events,
                id,
                &|sid| self.drivers.lock().unwrap().contains_key(sid),
            )
            .map_err(SupervisorError::Runtime)?;
            // A prompt queued after the last pop saw the slot held: run it before freeing.
            let mut active = self.drivers.lock().unwrap();
            if !self.store.has_runnable_prompt(id)? {
                self.free(&mut active);
                slot.2 = true;
                return Ok(processed);
            }
        }
    }

    /// Frees the slot. A chat that came back while a turn was prepared shows running; if that
    /// turn did not start, it is idle. The status of a role also stands for its container.
    fn free(&self, drivers: &mut HashMap<String, Driver>) {
        if matches!(drivers.get(&self.id), Some(Driver::Tui(_))) {
            return;
        }
        let sql = "UPDATE sessions SET status = 'idle', updated_at = ?2
             WHERE id = ?1 AND role = 'chat' AND status = 'running'";
        let idle = self.store.with_conn(|c| c.execute(sql, params![self.id, unix_now()]));
        if idle.is_ok_and(|n| n > 0) {
            self.events.session_status(&self.id, SessionStatus::Idle);
        }
        drivers.remove(&self.id);
    }
}

impl Supervisor {
    fn drain(&self, id: &str) -> Drain {
        Drain {
            store: self.store.clone(),
            chat_driver: self.chat_driver.clone(),
            events: self.events.clone(),
            drivers: self.drivers.clone(),
            id: id.to_string(),
        }
    }

    pub fn drain_session_queue(&self, id: &str) -> Result<usize, SupervisorError> {
        {
            let mut drivers = self.drivers.lock().unwrap();
            match drivers.get(id) {
                Some(Driver::Tui(_)) => return Ok(0),
                Some(Driver::Turn) => {}
                None => {
                    drivers.insert(id.to_string(), Driver::Turn);
                }
            }
        }
        self.drain(id).run()
    }

    /// Starts draining the session's queue in the background unless a drain runs.
    pub fn kick_queue(&self, id: &str) -> bool {
        if !self.take_slot(id, Driver::Turn) {
            return false;
        }
        let drain = self.drain(id);
        std::thread::spawn(move || {
            if let Err(e) = drain.run() {
                eprintln!("hived: chat queue error for {}: {e}", drain.id);
            }
        });
        true
    }

    /// Goes on with the queues of these sessions in the background, `MAX_CONTINUED` at a time.
    pub(crate) fn continue_queues(&self, ids: Vec<String>) {
        let threads = ids.len().min(MAX_CONTINUED);
        let drains: Vec<_> = ids.iter().map(|id| (self.drain(id), self.action(id))).collect();
        let next = Arc::new(Mutex::new(drains.into_iter()));
        for _ in 0..threads {
            let next = next.clone();
            std::thread::spawn(move || {
                loop {
                    let Some((d, lock)) = next.lock().unwrap().next() else { return };
                    if let Err(e) = d.go_on(lock) {
                        eprintln!("hived: chat queue error for {}: {e}", d.id);
                    }
                }
            });
        }
    }

    /// Called once on daemon startup: re-attaches to still-running containers, or
    /// restarts sessions that died while `hived` was down.
    pub fn recover(&self) -> Result<usize, SupervisorError> {
        let mut recovered = 0;
        let mut waiting = Vec::new();
        let now = unix_now();
        self.store.end_interrupted_prompts()?;
        self.approvals.expire_left_pending()?;
        self.store.end_left_tuis()?;
        for s in self.store.list_sessions()? {
            // The containers can call hived already, and with that act on a session.
            let lock = self.action(&s.id);
            let Some(_held) = try_hold(&lock) else { continue };
            let Some(s) = self.store.get_session(&s.id)? else { continue };
            let chat = s.role == SessionRole::Chat;
            if chat && s.status.should_supervise() {
                self.settle(&s.id, SessionStatus::Idle)?;
            }
            let looked = match !chat && (s.status == SessionStatus::Idle || s.status.should_supervise()) {
                true => self.alive(&s),
                false => Ok(false),
            };
            let alive = looked == Ok(true);
            // The Director's runner looks after its own prompts.
            let ready = chat && (s.status == SessionStatus::Idle || s.status.should_supervise())
                || (s.status == SessionStatus::Idle && alive);
            if ready && s.project != crate::director::runner::PROJECT {
                waiting.push(s.id.clone());
            }
            if chat || !s.status.should_supervise() {
                continue;
            }
            if let Err(e) = &looked {
                // The next checks look again.
                eprintln!("hived: cannot look at the container of {}: {e}", s.id);
                continue;
            }
            if alive {
                if !self.set_unless_ended(&s.id, SessionStatus::Running, None)? {
                    self.end_box(&s)?;
                    continue;
                }
                self.store.append_event(
                    &s.id,
                    "recovered",
                    "re-attached to running container after daemon restart",
                )?;
                waiting.push(s.id);
                recovered += 1;
            } else if self.maybe_restart(&s, now)? {
                waiting.push(s.id);
                recovered += 1;
            }
        }
        self.continue_queues(waiting);
        Ok(recovered)
    }

    /// One supervision pass: detects dead containers for supervised sessions and
    /// restarts them from persisted state (respecting caps and backoff).
    pub fn tick(&self) -> Result<usize, SupervisorError> {
        self.tick_at(unix_now())
    }

    /// Runs `tick` on a thread of its own. A container that hangs holds only that check, and
    /// the next one skips it; false if `MAX_TICKS` run already.
    pub fn tick_in_background(self: &Arc<Self>) -> bool {
        if Arc::strong_count(&self.ticks) > MAX_TICKS {
            return false;
        }
        let (sup, runs) = (self.clone(), self.ticks.clone());
        std::thread::spawn(move || {
            let _runs = runs;
            if let Err(e) = sup.tick() {
                eprintln!("hived: supervision tick error: {e}");
            }
        });
        true
    }

    pub fn tick_at(&self, now: i64) -> Result<usize, SupervisorError> {
        let mut restarted = 0;
        let mut waiting = Vec::new();
        for s in self.store.list_sessions()? {
            if s.role == SessionRole::Chat || !s.status.should_supervise() {
                continue;
            }
            let lock = self.action(&s.id);
            let Some(_held) = try_hold(&lock) else { continue };
            // What the list says can be old: an action may have ended since.
            let Some(s) = self.store.get_session(&s.id)?.filter(|s| s.status.should_supervise()) else {
                continue;
            };
            match self.alive(&s) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("hived: cannot look at the container of {}: {e}", s.id);
                    continue;
                }
            }
            if self.maybe_restart(&s, now)? {
                restarted += 1;
                waiting.push(s.id);
            }
        }
        self.continue_queues(waiting);
        Ok(restarted)
    }

    /// Starts a dead container again within the limits; the caller holds the session's lock.
    fn maybe_restart(&self, s: &Session, now: i64) -> Result<bool, SupervisorError> {
        let Some(cur) = self.store.get_session(&s.id)? else {
            return Ok(false);
        };
        if !cur.status.should_supervise() || (cur.role == SessionRole::Worker && self.has_live_guard(&cur)?) {
            return Ok(false);
        }
        let window_start = now - self.policy.window_secs;
        let recent = self.store.recent_restarts(&s.id, window_start)?;
        if recent.len() >= self.policy.max_restarts {
            let reason = format!(
                "gave up after {} restarts in {}s",
                recent.len(),
                self.policy.window_secs
            );
            let gave_up = self.set_unless_ended(&s.id, SessionStatus::GaveUp, Some(&reason))?;
            self.end_box(s)?;
            if !gave_up {
                return Ok(false);
            }
            self.store.append_event(&s.id, "gave_up", &reason)?;
            return Ok(false);
        }
        if let Some(&last_ts) = recent.last() {
            let backoff = self
                .policy
                .backoff_secs
                .get(recent.len())
                .copied()
                .or_else(|| self.policy.backoff_secs.last().copied())
                .unwrap_or(0);
            if now - last_ts < backoff {
                return Ok(false);
            }
        }

        let count = self.store.record_restart(&s.id, now)?;
        match self.start_again(s)? {
            Ok(()) => {
                if (s.role == SessionRole::Worker && self.has_live_guard(s)?)
                    || !self.set_unless_ended(&s.id, SessionStatus::Running, None)?
                {
                    self.end_box(s)?;
                    return Ok(false);
                }
                self.store.append_event(
                    &s.id,
                    "restarted",
                    &format!(
                        "restarted dead container (restart {count} of {})",
                        self.policy.max_restarts
                    ),
                )?;
                Ok(true)
            }
            Err(e) => {
                self.store.append_event(
                    &s.id,
                    "restart_failed",
                    &format!("restart {count} failed: {e}"),
                )?;
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
    use crate::incus::FakeRuntime;
    use crate::stream::TurnPiece;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountDriver(AtomicUsize);
    impl ChatDriver for CountDriver {
        fn run_turn(&self, _: &Session, _: &str, _: &str, _: &TurnOpts, _: &mut dyn FnMut(TurnPiece)) -> TurnOutput {
            self.0.fetch_add(1, Ordering::SeqCst);
            TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
        }
    }

    #[test]
    fn continue_queues_waits_for_session_action_lock() {
        let store = Arc::new(Store::memory().unwrap());
        let driver = Arc::new(CountDriver(AtomicUsize::new(0)));
        let sup = Supervisor::new(
            store.clone(),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_chat_driver(driver.clone());
        let s = sup
            .start_session(StartSessionRequest {
                project: "p".into(),
                slice: None,
                role: SessionRole::Chat,
                worktree: "/tmp".into(),
                command: vec![],
                env: Default::default(),
                cli: Some("claude".into()),
                model: None,
                effort: None,
                permission_mode: None,
            })
            .unwrap();
        store
            .enqueue_prompt(
                &s.id,
                &SendPromptRequest {
                    prompt: "next".into(),
                    cli: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                },
            )
            .unwrap();
        let lock = sup.action(&s.id);
        let held = hold(&lock);
        sup.continue_queues(vec![s.id.clone()]);
        std::thread::sleep(Duration::from_millis(120));
        store.update_status(&s.id, SessionStatus::Stopped, Some("user")).unwrap();
        drop(held);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(driver.0.load(Ordering::SeqCst), 0, "continue_queues raced past the session action lock");
        assert_eq!(store.get_session(&s.id).unwrap().unwrap().status, SessionStatus::Stopped);
    }
}
