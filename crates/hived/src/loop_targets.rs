//! Where a loop run goes (M6 S7e): a shell command, or a prompt that runs as a
//! visible turn in a chat session (M6-R17), and the session events that start runs.

use crate::chat::{ResumeAction, SendPromptRequest, publish_queue};
use crate::loops::{GlobalLoop, LOOP_CLIS, RunControl, Trigger};
use crate::store::{SessionRole, SessionStatus, Store, unix_now};
use crate::supervisor::{StartSessionRequest, Supervisor};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// `cmd` in bash, in `cwd` if given.
    Shell {
        cmd: String,
        #[serde(default)]
        cwd: Option<String>,
    },
    /// A new chat session per run, named "<loop> #n".
    Fresh(SessionSpec),
    /// One chat session, made on the first run and reused.
    Persistent(SessionSpec),
    /// A chat session that already exists.
    Existing { session_id: String, prompt: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpec {
    /// A workspace folder id: the session's project name and folder.
    pub workspace: String,
    pub cli: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub prompt: String,
}

impl Target {
    pub fn is_session(&self) -> bool {
        !matches!(self, Target::Shell { .. })
    }

    /// The loop's `cli` and `prompt_or_cmd` for this target.
    pub fn cli_and_prompt(&self) -> (String, String) {
        match self {
            Target::Shell { cmd, .. } => ("shell".into(), cmd.clone()),
            Target::Fresh(s) | Target::Persistent(s) => (
                s.cli.clone().unwrap_or_else(|| "claude".into()),
                s.prompt.clone(),
            ),
            Target::Existing { prompt, .. } => ("session".into(), prompt.clone()),
        }
    }
}

/// Checks `item`'s target against the store: session loops run on the host,
/// in a chat session or a known workspace.
pub fn check(store: &Store, item: &GlobalLoop) -> Result<(), String> {
    let Some(t) = item.target.as_ref().filter(|t| t.is_session()) else {
        return Ok(());
    };
    if item.machine != hive_core::hostname() {
        return Err("a session loop runs on the host only".into());
    }
    match t {
        Target::Existing { session_id, .. } => {
            let s = store.get_session(session_id).map_err(|e| e.to_string())?;
            match s {
                None => Err(format!("target session not found: {session_id}")),
                Some(s) if s.project == crate::director::runner::PROJECT => {
                    Err(format!("target session not found: {session_id}"))
                }
                Some(s) if s.role != SessionRole::Chat => {
                    Err("the target session must be a chat session".into())
                }
                Some(_) => Ok(()),
            }
        }
        Target::Fresh(s) | Target::Persistent(s) => {
            if s.cli
                .as_deref()
                .is_some_and(|c| c == "shell" || !LOOP_CLIS.contains(&c))
            {
                return Err(format!("invalid cli {:?} for a session", s.cli));
            }
            match store
                .get_workspace(&s.workspace)
                .map_err(|e| e.to_string())?
            {
                Some(_) => Ok(()),
                None => Err(format!("workspace not found: {}", s.workspace)),
            }
        }
        Target::Shell { .. } => Ok(()),
    }
}

impl Store {
    fn loop_sql(&self, sql: &str, a: &dyn rusqlite::ToSql, b: &str) -> Result<(), String> {
        self.with_conn(|c| c.execute(sql, params![a, b]))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Whether a loop made session `sid` or ran in it, or it is the Director's own:
    /// neither starts loops (M6-R23).
    pub fn loop_session(&self, sid: &str) -> bool {
        self.with_conn(|c| {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM loop_runs WHERE session_id = ?1)
                   OR EXISTS (SELECT 1 FROM loops WHERE target_session_id = ?1)
                   OR EXISTS (SELECT 1 FROM sessions WHERE id = ?1 AND project = ?2)",
                params![sid, crate::director::runner::PROJECT],
                |r| r.get(0),
            )
        })
        .unwrap_or(false)
    }
}

/// Runs `item`'s session target as one turn; ends when the turn ends.
pub fn run(
    sup: &Arc<Supervisor>,
    item: &GlobalLoop,
    run_id: i64,
    ctl: &RunControl,
) -> (i32, String) {
    turn(sup, item, run_id, ctl).unwrap_or_else(|e| (1, e))
}

/// The session and request of `item`'s run; makes the session if needed.
fn session_for(sup: &Supervisor, item: &GlobalLoop) -> Result<(String, SendPromptRequest), String> {
    let (spec, persistent) = match item.target.as_ref() {
        Some(Target::Existing { session_id, prompt }) => {
            return Ok((session_id.clone(), request(prompt, None)));
        }
        Some(Target::Fresh(s)) => (s, false),
        Some(Target::Persistent(s)) => (s, true),
        _ => return Err("not a session target".into()),
    };
    let req = request(&spec.prompt, Some(spec));
    let store = &sup.store;
    let kept = store
        .get_loop(&item.id)
        .ok()
        .flatten()
        .and_then(|l| l.target_session_id);
    if let Some(sid) = kept.filter(|_| persistent)
        && store.get_session(&sid).ok().flatten().is_some()
    {
        return Ok((sid, req));
    }
    let ws = store
        .get_workspace(&spec.workspace)
        .map_err(|e| e.to_string())?;
    let ws = ws.ok_or_else(|| format!("workspace not found: {}", spec.workspace))?;
    let name = match persistent {
        true => item.name.clone(),
        false => format!("{} #{}", item.name, item.run_count + 1),
    };
    let s = sup
        .start_session(StartSessionRequest {
            project: ws.name,
            slice: Some(name),
            role: SessionRole::Chat,
            worktree: ws.path,
            command: Vec::new(),
            env: Default::default(),
            cli: req.cli.clone(),
            model: req.model.clone(),
            effort: req.effort.clone(),
            permission_mode: None,
        })
        .map_err(|e| e.to_string())?;
    if persistent {
        let sql = "UPDATE loops SET target_session_id = ?1 WHERE id = ?2";
        store.loop_sql(sql, &s.id, &item.id)?;
    }
    Ok((s.id, req))
}

/// Whether the chat that `item` would go on with was stopped: only the user wakes it again.
pub(crate) fn chat_stopped(store: &Store, item: &GlobalLoop) -> rusqlite::Result<bool> {
    let sid = match &item.target {
        Some(Target::Existing { session_id, .. }) => Some(session_id.clone()),
        Some(Target::Persistent(_)) => store.get_loop(&item.id)?.and_then(|l| l.target_session_id),
        _ => None,
    };
    let Some(sid) = sid else { return Ok(false) };
    Ok(store.get_session(&sid)?.is_some_and(|s| s.status == SessionStatus::Stopped))
}

fn request(prompt: &str, spec: Option<&SessionSpec>) -> SendPromptRequest {
    SendPromptRequest {
        prompt: prompt.to_string(),
        cli: spec.and_then(|s| s.cli.clone()),
        model: spec.and_then(|s| s.model.clone()),
        effort: spec.and_then(|s| s.effort.clone()),
        permission_mode: spec.and_then(|s| s.permission_mode.clone()),
    }
}

fn turn(
    sup: &Arc<Supervisor>,
    item: &GlobalLoop,
    run_id: i64,
    ctl: &RunControl,
) -> Result<(i32, String), String> {
    let (sid, req) = session_for(sup, item)?;
    let store = &sup.store;
    let s = store.get_session(&sid).map_err(|e| e.to_string())?;
    let s = s.ok_or_else(|| format!("target session not found: {sid}"))?;
    if s.status == SessionStatus::Archived {
        return Err(format!("the target session {sid} is archived"));
    }
    store.loop_sql(
        "UPDATE loop_runs SET session_id = ?2 WHERE id = ?1",
        &run_id,
        &sid,
    )?;
    let seen = store.list_chat_messages(&sid).map_err(|e| e.to_string())?;
    let seen = seen.last().map_or(0, |m| m.id);
    let (q, started_now) = sup.submit_prompt(&sid, &req).map_err(|e| e.to_string())?;
    crate::director::scan::mark_loop_prompt(store, q.id).map_err(|e| e.to_string())?;
    publish_queue(store, &sup.events, &sid);
    if started_now {
        let (bg, id) = (sup.clone(), sid.clone());
        std::thread::spawn(move || bg.drain_session_queue(&id));
    }
    let mut stopping = 0;
    let end = loop {
        let st = store.queued_status(q.id).map_err(|e| e.to_string())?;
        match st.as_deref().unwrap_or("cancelled") {
            "queued" => {
                // A run waiting behind another turn counts from its own turn.
                let paused = store
                    .paused_prompt(&sid)
                    .map_err(|e| e.to_string())?
                    .is_some();
                if ctl.reason().is_some() || paused {
                    store
                        .cancel_queued_prompt(&sid, q.id)
                        .map_err(|e| e.to_string())?;
                    publish_queue(store, &sup.events, &sid);
                    if paused {
                        return Err("the target session's queue is paused".into());
                    }
                    break "stopped";
                }
                ctl.restart();
            }
            "running" | "stopping" | "steering" => {
                // The m6-s2b stop path: mark, release a waiting approval, cancel until it ends.
                if ctl.stopped().is_some() && stopping == 0 {
                    store
                        .mark_interrupt(&sid, "stopping", Some(q.id))
                        .map_err(|e| e.to_string())?;
                    sup.approvals.cancel_session(&sid);
                }
                if ctl.reason().is_some() {
                    if stopping % 10 == 0 {
                        sup.chat_driver.cancel(&s);
                    }
                    stopping += 1;
                    // A turn that ignores the stop must not hold the loop for ever.
                    if stopping >= STOP_GRACE_POLLS {
                        break "stopped";
                    }
                }
            }
            "done" => break "done",
            "failed" => break "failed",
            _ => break "stopped",
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if end == "stopped" {
        ctl.stop("cancelled");
    }
    if end != "done" {
        // Leave the session's queue running: drop the pause this run's turn made.
        if store
            .paused_prompt(&sid)
            .ok()
            .flatten()
            .is_some_and(|p| p.id == q.id)
        {
            let _ = store.resume_queue(&sid, &ResumeAction::Cancel);
            publish_queue(store, &sup.events, &sid);
            // Not in a chat that was stopped meanwhile: it waits for the user.
            sup.continue_queues(vec![sid.clone()]);
        }
    }
    Ok((
        if end == "done" { 0 } else { 1 },
        reply(store, &sid, seen, req.prompt.trim()),
    ))
}

/// Polls (50 ms each) a stopped turn gets to end before the run gives up on it: 5 s.
const STOP_GRACE_POLLS: u32 = 100;

/// The final reply of the run's turn: the first one after `seen` that `prompt` started.
fn reply(store: &Store, sid: &str, seen: i64, prompt: &str) -> String {
    for _ in 0..100 {
        let msgs = store.list_chat_messages(sid).unwrap_or_default();
        let msgs = msgs.into_iter().filter(|m| m.id > seen);
        let mut turn = None;
        let last = msgs.into_iter().find(|m| {
            if m.role == "user" && m.content == prompt {
                turn = turn.or(Some(m.turn));
            }
            Some(m.turn) == turn && m.role == "assistant" && ends_turn(&m.kind, m.meta.as_ref())
        });
        if let Some(m) = last {
            return m.content.chars().take(4000).collect();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    String::new()
}

/// Whether an assistant message is its turn's last one: the reply or the error
/// the drain stores with the exit code. A codex command result also has one.
fn ends_turn(kind: &str, meta: Option<&Value>) -> bool {
    matches!(kind, "assistant" | "error") && meta.is_some_and(|x| x.get("exit_code").is_some())
}

/// The `event` trigger kind and session an EventHub event stands for.
fn session_event(v: &Value) -> Option<(&'static str, &str)> {
    match v["type"].as_str()? {
        "session_status" if v["status"] == "idle" => {
            Some(("session_idle", v["session_id"].as_str()?))
        }
        "chat_message" => {
            let m = &v["message"];
            let kind = m["kind"].as_str()?;
            if m["role"] != "assistant" || !ends_turn(kind, m.get("meta")) {
                return None;
            }
            let failed = kind == "error" || m["meta"]["status"] == "stopped";
            Some((
                if failed {
                    "turn_failed"
                } else {
                    "turn_finished"
                },
                m["session_id"].as_str()?,
            ))
        }
        _ => None,
    }
}

/// Starts this host's enabled loops whose event trigger matches. An event from
/// a session a loop made or ran in starts none, so loops never trigger loops (M6-R23).
pub fn fire(sup: &Arc<Supervisor>, kind: &str, sid: &str) {
    let Ok(items) = sup.store.list_loops(Some(&sup.loops.machine)) else {
        return;
    };
    let mut from_loop = None;
    for item in items {
        let Trigger::Event { event, session_id } = &item.trigger else {
            continue;
        };
        let wanted = event == kind && session_id.as_deref().is_none_or(|s| s == sid);
        let own = matches!(&item.target, Some(Target::Existing { session_id: s, .. }) if s == sid);
        if !item.enabled
            || !wanted
            || own
            || *from_loop.get_or_insert_with(|| sup.store.loop_session(sid))
        {
            continue;
        }
        if let Err(e) = sup.loops.start(&sup.events, item, "event", unix_now()) {
            eprintln!("hived: event loop error: {e}");
        }
    }
}

/// Watches the EventHub and starts the loops that event triggers wait for.
pub fn spawn_event_triggers(sup: Arc<Supervisor>) -> tokio::task::JoinHandle<()> {
    sup.loops.attach(&sup);
    let (_, _, mut rx) = sup.events.subscribe(None, None);
    tokio::spawn(async move {
        loop {
            let text = match rx.recv().await {
                Ok((_, text)) => text,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if let Some((kind, sid)) = session_event(&v) {
                let (s, sid) = (sup.clone(), sid.to_string());
                tokio::task::spawn_blocking(move || fire(&s, kind, &sid));
            }
        }
    })
}
