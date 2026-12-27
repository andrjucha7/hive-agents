//! Start Hive, the Queen's tree of agents and the Round section (M6 S11b).

use crate::dashboard::{self, SliceOverview};
use crate::handoff::post_handoff;
use crate::server::{ApiError, AppState};
use crate::store::{Session, SessionRole, SessionStatus, Store, StoreResult};
use crate::supervisor::{StartSessionRequest, Supervisor, SupervisorError};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};

/// How often the slice state files are read for changes (M6-R96).
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
pub(crate) struct StartHive {
    project: String,
    worktree: String,
    /// A chat to hand off; its document becomes the Queen's first prompt.
    from_session: Option<String>,
}

pub(crate) fn is_live(s: &Session) -> bool {
    use SessionStatus::*;
    matches!(s.status, Starting | Running | Idle | Sleeping)
}

fn error(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": msg }))).into_response()
}

/// `POST /api/hive/start`: starts the project's Queen with its saved defaults.
pub(crate) async fn start(State(svc): State<AppState>, Json(req): Json<StartHive>) -> Response {
    // In a task of its own: a client that goes away must not leave the start half done.
    let run = tokio::spawn(async move {
        match start_queen(svc, req).await {
            Ok(r) => r,
            Err(e) => ApiError::from(e).into_response(),
        }
    });
    run.await
        .unwrap_or_else(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))
}

async fn archive_blocking(svc: &AppState, id: &str) -> Result<(), SupervisorError> {
    let (sup, id) = (svc.clone(), id.to_string());
    tokio::task::spawn_blocking(move || sup.archive_session(&id))
        .await
        .map_err(|e| SupervisorError::Runtime(e.to_string()))??;
    Ok(())
}

fn seed_reason(queen_id: &str) -> String {
    format!("start_hive:{queen_id}")
}

async fn start_queen(svc: AppState, req: StartHive) -> Result<Response, SupervisorError> {
    let bad = |m: &str| Err(SupervisorError::BadRequest(m.into()));
    let project = req.project.trim().to_string();
    if hive_core::slug(&project).is_empty() {
        return bad("project is required");
    }
    let dir = std::path::Path::new(&req.worktree);
    let is_dir = dir.is_absolute()
        && tokio::fs::metadata(dir)
            .await
            .is_ok_and(|m| m.is_dir());
    if !is_dir {
        return bad("worktree must be the absolute path of a folder on this machine");
    }
    // Checked before the Queen starts, so that a refused chat starts nothing.
    if let Some(chat) = &req.from_session {
        let (s, _) = svc.get_session(chat)?;
        if s.role != SessionRole::Chat || s.status == SessionStatus::Archived {
            return bad("from_session must be a chat that is not archived");
        }
        if svc.store.paused_prompt(chat)?.is_some() {
            let msg = "the chat's queue is paused: resume it first";
            return Ok(error(StatusCode::CONFLICT, msg));
        }
    }

    let sup = svc.clone();
    let started = tokio::task::spawn_blocking(move || launch(&sup, project, req.worktree));
    let queen = match started.await {
        Ok(started) => match started? {
            Launch::Started(queen) => *queen,
            Launch::AlreadyLive(id) => {
                let msg = "the project has a live Queen already";
                let body = json!({"error": msg, "session_id": id});
                return Ok((StatusCode::CONFLICT, Json(body)).into_response());
            }
        },
        Err(e) => return Err(SupervisorError::Runtime(e.to_string())),
    };
    if let Some(chat) = req.from_session {
        // Read after launch() so an unrelated handoff finishing during container start is skipped.
        let last_message = svc
            .store
            .list_chat_messages(&chat)?
            .last()
            .map_or(0, |m| m.id);
        let body = Json(json!({"reason": seed_reason(&queen.id)}));
        let res = post_handoff(State(svc.clone()), Path(chat.clone()), body).await;
        if !res.status().is_success() {
            // The chat changed meanwhile: a Queen without its document is no use.
            archive_blocking(&svc, &queen.id).await?;
            return Ok(res);
        }
        if let Err(e) = svc.store.add_seed(&queen.id, &chat, last_message) {
            let _ = archive_blocking(&svc, &queen.id).await;
            return Err(e.into());
        }
    }
    Ok((StatusCode::CREATED, Json(json!({ "session": queen }))).into_response())
}

enum Launch {
    Started(Box<Session>),
    AlreadyLive(String),
}

type LockMap = HashMap<(usize, String), Weak<Mutex<()>>>;

/// One lock per `(supervisor, project slug)` so unrelated projects launch concurrently
/// while simultaneous starts of the same project serialize cleanly.
fn project_lock(svc: &Supervisor, project: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<LockMap>> = OnceLock::new();
    let key = (std::ptr::from_ref(svc) as usize, hive_core::slug(project));
    let mut map = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.strong_count() > 0);
    if let Some(lock) = map.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    map.insert(key, Arc::downgrade(&lock));
    lock
}

/// Starts the Queen, or returns the id of the one that is live (M6-R90).
fn launch(
    svc: &Supervisor,
    project: String,
    worktree: String,
) -> Result<Launch, SupervisorError> {
    // Two starts at once for the same project must not both find no Queen.
    let lock = project_lock(svc, &project);
    let _one = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(q) = queen_of(&agents(svc, &project)?).filter(|q| is_live(q)) {
        return Ok(Launch::AlreadyLive(q.id.clone()));
    }
    let queen = svc.start_session(StartSessionRequest {
        project,
        slice: None,
        role: SessionRole::Queen,
        worktree,
        command: Vec::new(),
        env: Default::default(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    })?;
    // Her container is the sandbox (M6-R14).
    let store = &svc.store;
    store.update_session_runtime_opts(&queen.id, None, None, None, Some("full"), None)?;
    Ok(Launch::Started(Box::new(
        store.get_session(&queen.id)?.unwrap_or(queen),
    )))
}

/// The project's Queens, workers and guards, oldest first.
pub(crate) fn agents(svc: &Supervisor, project: &str) -> Result<Vec<Session>, SupervisorError> {
    let project = hive_core::slug(project);
    let mut all = svc.list_sessions()?;
    all.retain(|s| s.role != SessionRole::Chat && hive_core::slug(&s.project) == project);
    all.sort_by_key(|s| (s.created_at, s.updated_at, s.last_activity_at));
    Ok(all)
}

/// The live Queen, else the newest one.
pub(crate) fn queen_of(agents: &[Session]) -> Option<&Session> {
    let queens = agents.iter().filter(|s| s.role == SessionRole::Queen);
    queens.max_by_key(|s| (is_live(s), s.created_at, s.updated_at, s.last_activity_at))
}

/// `GET /api/hive/{project}/tree`: the Queen and her workers and guards by slice.
pub(crate) async fn tree(
    State(svc): State<AppState>,
    Path(project): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let agents = agents(&svc, &project)?;
    let view = |s: &Session| {
        let mut v = json!(s);
        v["read_only"] = json!(s.status == SessionStatus::Archived);
        v
    };
    let mut slices: BTreeMap<_, Vec<Value>> = BTreeMap::new();
    for s in agents.iter().filter(|s| s.role != SessionRole::Queen) {
        slices.entry(&s.slice).or_default().push(view(s));
    }
    let slices: Vec<_> = (slices.iter())
        .map(|(slice, sessions)| json!({"slice": slice, "sessions": sessions}))
        .collect();
    let queen = queen_of(&agents).map(view);
    Ok(Json(
        json!({"project": project, "queen": queen, "slices": slices}),
    ))
}

/// `GET /api/hive/{project}/round`: the project's slices from Hive's state files.
pub(crate) async fn round(State(svc): State<AppState>, Path(project): Path<String>) -> Json<Value> {
    let view = |s: SliceOverview, repo: Option<&str>| {
        let pr = s.pr.as_ref().and_then(Value::as_u64);
        let pr_url = repo.zip(pr).map(|(repo, n)| format!("{repo}/pull/{n}"));
        json!({
            "slice": s.slice, "status": s.status, "role": s.role, "lane": s.lane,
            "merge": s.merge, "after": s.after, "pr": s.pr, "pr_url": pr_url,
            "preview": s.preview_url.map(|url| json!({"url": url, "slot": s.preview_slot})),
            "founder_signed_off": s.founder_signed_off,
            "founder_signed_off_old": s.founder_signed_off_old, "bugs_open": s.bugs_open, "size": s.size,
        })
    };
    let key = project.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let mut slices = dashboard::scan_slices(&key);
        dashboard::add_box_previews(&svc, slices.iter_mut());
        let repo = repo_url(&svc.store, &slices);
        (slices, repo)
    });
    let (slices, repo) = scan.await.unwrap_or_default();
    let slices: Vec<_> = (slices.into_iter())
        .map(|s| view(s, repo.as_deref()))
        .collect();
    Json(json!({"project": project, "slices": slices}))
}

/// The GitHub address of the slices' project, from the origin of a worktree that still
/// exists. Git runs once per project: its answer is kept, also when there is no address.
fn repo_url(store: &Store, slices: &[SliceOverview]) -> Option<String> {
    static KNOWN: Mutex<BTreeMap<String, Option<String>>> = Mutex::new(BTreeMap::new());
    let known = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let project = &slices.iter().find(|s| s.pr.is_some())?.project;
    if let Some(url) = known().get(project) {
        return url.clone();
    }
    let state_dir = hive_core::hive_home().join("state");
    let dir = state_dir.join(project).join("slices");
    for s in slices {
        let state = std::fs::read_to_string(dir.join(&s.slice).join("state.json"));
        let state: Value = serde_json::from_str(&state.unwrap_or_default()).unwrap_or_default();
        let tree = std::path::Path::new(state["worktree"].as_str().unwrap_or_default());
        if !tree.is_absolute() || !tree.is_dir() {
            continue;
        }
        let limit = Some(Duration::from_secs(5));
        let Ok(host) = crate::role_box::HostGit::at(store, tree) else {
            continue;
        };
        let mut cmd = host.command();
        cmd.args(["remote", "get-url", "origin"]);
        let Ok(out) = hive_core::run_command_with_timeout(cmd, limit) else {
            continue;
        };
        // 2: the repository has no origin. Any other failure says nothing about the project.
        if !out.timed_out && matches!(out.status_code, 0 | 2) {
            let url = github_url(out.stdout.trim());
            known().insert(project.clone(), url.clone());
            return url;
        }
    }
    None
}

/// `https://github.com/<owner>/<repo>` of an ssh or https remote on github.com. It is built
/// from the two names only: the remote itself can hold a token.
fn github_url(remote: &str) -> Option<String> {
    let (host, path) = match remote.split_once("://") {
        Some(("https" | "ssh", rest)) => rest.split_once('/')?,
        Some(_) => return None,
        None => remote.split_once(':').filter(|(h, _)| !h.contains('/'))?,
    };
    let host = host.rsplit('@').next()?.split(':').next()?;
    let path = path.trim_matches('/');
    let (owner, repo) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    let is_name = |s: &str| {
        !matches!(s, "" | "." | "..")
            && (s.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (host.eq_ignore_ascii_case("github.com") && is_name(owner) && is_name(repo))
        .then(|| format!("https://github.com/{owner}/{repo}"))
}

/// A Queen that waits for the handoff document of a chat, from a message after `after_id`.
struct Seed {
    queen: String,
    chat: String,
    after_id: i64,
}

fn ensure_seeds(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS queen_seeds (
           queen_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           chat_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
           after_id INTEGER NOT NULL);",
    )
}

impl Store {
    fn seeds(&self) -> StoreResult<Vec<Seed>> {
        self.with_conn(|c| {
            ensure_seeds(c)?;
            let mut q = c.prepare("SELECT queen_id, chat_id, after_id FROM queen_seeds")?;
            let rows = q.query_map([], |r| {
                Ok(Seed {
                    queen: r.get(0)?,
                    chat: r.get(1)?,
                    after_id: r.get(2)?,
                })
            })?;
            rows.collect()
        })
    }

    fn add_seed(&self, queen: &str, chat: &str, after_id: i64) -> StoreResult<()> {
        let sql = "INSERT INTO queen_seeds (queen_id, chat_id, after_id) VALUES (?1, ?2, ?3)";
        self.with_conn(|c| {
            ensure_seeds(c)?;
            c.execute(sql, params![queen, chat, after_id]).map(|_| ())
        })
    }

    fn drop_seed(&self, queen: &str) -> StoreResult<()> {
        let sql = "DELETE FROM queen_seeds WHERE queen_id = ?1";
        self.with_conn(|c| {
            ensure_seeds(c)?;
            c.execute(sql, [queen]).map(|_| ())
        })
    }
}

/// Sends each finished handoff document to the Queen that waits for it. The wait is
/// stored, so it outlives a daemon restart and a handoff that failed and runs again.
fn seed_queens(svc: &Arc<Supervisor>) -> Result<(), SupervisorError> {
    for seed in svc.store.seeds()? {
        if let Err(e) = deliver_seed(svc, &seed) {
            eprintln!("hived: cannot hand the document to Queen {}: {e}", seed.queen);
        }
    }
    Ok(())
}

fn deliver_seed(svc: &Arc<Supervisor>, seed: &Seed) -> Result<(), SupervisorError> {
    let store = &svc.store;
    let reason = seed_reason(&seed.queen);
    // Read before the messages: a handoff that ends in between is then found there.
    let waits = svc.turn_active(&seed.chat)
        || (store.list_queued_prompts(&seed.chat)?.into_iter())
            .chain(store.paused_prompt(&seed.chat)?)
            .any(|p| p.handoff.as_ref().is_some_and(|h| h.reason == reason));
    let messages = store.list_chat_messages(&seed.chat)?;
    let doc = messages.into_iter().find(|m| {
        m.id > seed.after_id
            && m.kind == "handoff"
            && m.meta.as_ref().and_then(|v| v["reason"].as_str()) == Some(reason.as_str())
    });
    if doc.is_none() && waits {
        return Ok(());
    }
    let live = store.get_session(&seed.queen)?.is_some_and(|q| is_live(&q));
    if let Some(doc) = doc.filter(|_| live) {
        svc.send_prompt(&seed.queen, &doc.content)?;
    }
    store.drop_seed(&seed.queen)?;
    Ok(())
}

type Files = BTreeMap<(String, String), (SystemTime, u64)>;

/// The projects whose slice state differs between two looks at the files.
fn changed<'a>(old: &'a Files, new: &'a Files) -> BTreeSet<&'a str> {
    let differs = |a: &'a Files, b: &'a Files| {
        let only = a.iter().filter(|(k, v)| b.get(*k) != Some(*v));
        only.map(|((project, _), _)| project.as_str())
    };
    differs(old, new).chain(differs(new, old)).collect()
}

/// Publishes `round_changed` when slice state changes, seeds waiting Queens, and drops the
/// founder's messages of slices that hive has cleaned up.
pub fn spawn(svc: Arc<Supervisor>, interval: Duration) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut seen: Option<Files> = None;
        loop {
            tick.tick().await;
            let sup = svc.clone();
            let look = tokio::task::spawn_blocking(move || {
                if let Err(e) = seed_queens(&sup) {
                    eprintln!("hived: cannot hand the document to the Queen: {e}");
                }
                if let Err(e) = crate::founder_notes::drop_cleaned(&sup.store) {
                    eprintln!("hived: cannot drop the founder's messages to a cleaned slice: {e}");
                }
                dashboard::state_files()
            });
            let Ok(files) = look.await else { continue };
            for project in seen.iter().flat_map(|old| changed(old, &files)) {
                svc.events
                    .publish(json!({"type": "round_changed", "project": project}));
            }
            seen = Some(files);
        }
    });
}
