//! One session has one start, stop, sleep, wake or restart at a time, and a look at a
//! container that fails or hangs is not a dead container.

use hived::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::incus::{ContainerRuntime, ContainerSpec};
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor, SupervisorError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

/// Like Incus: a start deletes what has the name, takes `slow` and then needs its own container.
#[derive(Default)]
struct Slow {
    boxes: Mutex<HashMap<String, (usize, bool)>>,
    starts: Mutex<Vec<String>>,
    slow: Mutex<Duration>,
    /// Containers at which a look fails, and at which it hangs until they are taken off.
    fails: Mutex<Vec<String>>,
    hangs: Mutex<Vec<String>>,
    /// The looks that run now, and the most there were at once.
    looks: Mutex<(Vec<String>, usize)>,
    /// Counts of `is_up` vs `is_alive` calls, and optional delay on `stop_and_delete`.
    up_calls: Mutex<usize>,
    alive_calls: Mutex<usize>,
    stop_slow: Mutex<Duration>,
}

impl ContainerRuntime for Slow {
    fn runtime_name(&self) -> &'static str {
        "slow"
    }
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        let me = {
            let mut starts = self.starts.lock().unwrap();
            starts.push(spec.name.clone());
            starts.len()
        };
        self.boxes.lock().unwrap().insert(spec.name.clone(), (me, false));
        let slow = *self.slow.lock().unwrap();
        sleep(slow);
        match self.boxes.lock().unwrap().get_mut(&spec.name) {
            Some(b) if b.0 == me => b.1 = true,
            _ => return Err("Instance not found".into()),
        }
        Ok(())
    }
    fn is_up(&self, name: &str) -> Result<bool, String> {
        *self.up_calls.lock().unwrap() += 1;
        self.look(name)
    }
    fn is_alive(&self, name: &str) -> Result<bool, String> {
        *self.alive_calls.lock().unwrap() += 1;
        self.look(name)
    }
    fn stop_and_delete(&self, name: &str) -> Result<(), String> {
        let slow = *self.stop_slow.lock().unwrap();
        if !slow.is_zero() {
            sleep(slow);
        }
        self.boxes.lock().unwrap().remove(name);
        Ok(())
    }
}

impl Slow {
    fn look(&self, name: &str) -> Result<bool, String> {
        let has = |list: &Mutex<Vec<String>>| list.lock().unwrap().iter().any(|n| n == name);
        {
            let mut looks = self.looks.lock().unwrap();
            assert!(!looks.0.iter().any(|n| n == name), "two looks at {name} at once");
            looks.0.push(name.into());
            looks.1 = looks.1.max(looks.0.len());
        }
        while has(&self.hangs) {
            sleep(Duration::from_millis(5));
        }
        self.looks.lock().unwrap().0.retain(|n| n != name);
        if has(&self.fails) {
            return Err("cannot connect to incus".into());
        }
        Ok(self.boxes.lock().unwrap().get(name).is_some_and(|b| b.1))
    }
}

/// Keeps the prompts that ran; "hold" runs until it is taken off `held`.
#[derive(Default)]
struct Turns {
    ran: Mutex<Vec<String>>,
    held: Mutex<bool>,
}

impl ChatDriver for Turns {
    fn run_turn(&self, _: &Session, p: &str, _: &str, _: &TurnOpts, _: &mut dyn FnMut(TurnPiece)) -> TurnOutput {
        self.ran.lock().unwrap().push(p.into());
        while p == "hold" && *self.held.lock().unwrap() {
            sleep(Duration::from_millis(5));
        }
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

struct Rig {
    sup: Arc<Supervisor>,
    rt: Arc<Slow>,
    turns: Arc<Turns>,
}

fn until(what: &str, ok: impl Fn() -> bool) {
    let began = Instant::now();
    while !ok() {
        assert!(began.elapsed() < Duration::from_secs(10), "never: {what}");
        sleep(Duration::from_millis(5));
    }
}

impl Rig {
    fn new() -> Self {
        let (rt, turns) = (Arc::new(Slow::default()), Arc::new(Turns::default()));
        let sup = Supervisor::new(Arc::new(Store::memory().unwrap()), rt.clone(), RestartPolicy::default());
        Self { sup: Arc::new(sup.with_chat_driver(turns.clone())), rt, turns }
    }
    fn start(&self, role: SessionRole, slice: &str) -> Result<Session, SupervisorError> {
        self.sup.start_session(StartSessionRequest {
            project: "demo".into(), slice: Some(slice.into()), role, worktree: "/tmp".into(), command: vec![],
            env: HashMap::new(), cli: None, model: None, effort: None, permission_mode: None,
        })
    }
    fn send(&self, id: &str, text: &str) -> Result<(), SupervisorError> {
        let req = SendPromptRequest { prompt: text.into(), cli: None, model: None, effort: None, permission_mode: None };
        if self.sup.submit_prompt(id, &req)?.1 {
            let (sup, id) = (self.sup.clone(), id.to_string());
            spawn(move || sup.drain_session_queue(&id));
        }
        Ok(())
    }
    fn now(&self, id: &str) -> SessionStatus {
        self.sup.store.get_session(id).unwrap().unwrap().status
    }
    fn alive(&self, s: &Session) -> bool {
        self.rt.boxes.lock().unwrap().get(&s.container).is_some_and(|b| b.1)
    }
    fn starts(&self, s: &Session) -> usize {
        self.rt.starts.lock().unwrap().iter().filter(|n| **n == s.container).count()
    }
    fn ran(&self) -> Vec<String> {
        self.turns.ran.lock().unwrap().clone()
    }
    fn slow(&self, ms: u64) {
        *self.rt.slow.lock().unwrap() = Duration::from_millis(ms);
    }
    /// An idle role: its first turn is over.
    fn idle(&self, role: SessionRole, slice: &str) -> Session {
        let s = self.start(role, slice).unwrap();
        self.send(&s.id, "first").unwrap();
        until("idle", || !self.sup.turn_active(&s.id));
        self.turns.ran.lock().unwrap().clear();
        assert_eq!(self.now(&s.id), SessionStatus::Idle);
        s
    }
    /// The one session, once its container is in work.
    fn starting(&self) -> Session {
        until("a start", || !self.rt.starts.lock().unwrap().is_empty());
        self.sup.store.list_sessions().unwrap().remove(0)
    }
}

#[test]
fn the_check_leaves_a_container_that_starts_alone() {
    let r = Rig::new();
    r.slow(400);
    std::thread::scope(|t| {
        let started = t.spawn(|| r.start(SessionRole::Worker, "s"));
        let s = r.starting();
        for _ in 0..3 {
            assert_eq!(r.sup.tick().unwrap(), 0);
        }
        assert_eq!(started.join().unwrap().unwrap().status, SessionStatus::Running);
        assert_eq!((r.starts(&s), r.alive(&s)), (1, true));
    });
}

#[test]
fn two_prompts_wake_a_role_once_and_both_run() {
    let r = Rig::new();
    let s = r.idle(SessionRole::Queen, "s");
    r.sup.sleep_session(&s.id, "test").unwrap();
    r.slow(300);
    std::thread::scope(|t| {
        let sent = ["a", "b"].map(|p| t.spawn({ let (r, s) = (&r, &s); move || r.send(&s.id, p) }));
        for one in sent {
            one.join().unwrap().unwrap();
        }
    });
    until("both ran", || r.ran().len() == 2);
    assert_eq!(r.starts(&s), 2, "one first start and one wake");
}

#[test]
fn stop_or_archive_during_a_start_or_wake_wins() {
    for end in [SessionStatus::Stopped, SessionStatus::Archived] {
        for act in ["start", "wake", "restart"] {
            let r = Rig::new();
            let old = (act != "start").then(|| r.idle(SessionRole::Worker, "s"));
            if let Some(s) = &old {
                r.sup.sleep_session(&s.id, "test").unwrap();
                r.rt.starts.lock().unwrap().clear();
            }
            r.slow(400);
            std::thread::scope(|t| {
                let started = t.spawn(|| match (&old, act) {
                    (Some(s), "wake") => r.sup.wake_session(&s.id),
                    (Some(s), _) => r.sup.manual_restart(&s.id),
                    _ => r.start(SessionRole::Worker, "s"),
                });
                let s = r.starting();
                let halted = t.spawn({ let (r, s) = (&r, s.clone()); move || match end {
                    SessionStatus::Stopped => r.sup.stop_session(&s.id, "user"),
                    _ => r.sup.archive_session(&s.id),
                } });
                sleep(Duration::from_millis(150));
                assert_eq!(r.now(&s.id), end, "{act}: not shown at once");
                assert!(started.join().unwrap().is_err(), "{act}");
                halted.join().unwrap().unwrap();
                assert_eq!((r.now(&s.id), r.alive(&s)), (end, false), "{act}");
            });
        }
    }
}

#[test]
fn a_failed_look_starts_nothing_again() {
    let r = Rig::new();
    *r.turns.held.lock().unwrap() = true;
    let s = r.start(SessionRole::Worker, "s").unwrap();
    r.send(&s.id, "hold").unwrap();
    until("the turn", || r.ran().len() == 1);
    r.rt.fails.lock().unwrap().push(s.container.clone());
    assert_eq!(r.sup.tick().unwrap(), 0);
    assert_eq!(r.sup.recover().unwrap(), 0);
    assert_eq!((r.starts(&s), r.now(&s.id)), (1, SessionStatus::Running));
    *r.turns.held.lock().unwrap() = false;
}

#[test]
fn a_container_that_hangs_does_not_stop_the_check_of_the_others() {
    let r = Rig::new();
    let all: Vec<_> = (0..8).map(|i| r.start(SessionRole::Worker, &format!("s{i}")).unwrap()).collect();
    // The list has the newest first: the dead one comes after the one that hangs.
    let (dead, hung) = (&all[0], &all[7]);
    r.rt.hangs.lock().unwrap().push(hung.container.clone());
    r.rt.stop_and_delete(&dead.container).unwrap();
    until("the dead one starts again", || {
        r.sup.tick_in_background();
        r.starts(dead) == 2
    });
    // All of Incus hangs: the checks do not pile up.
    *r.rt.hangs.lock().unwrap() = all.iter().map(|s| s.container.clone()).collect();
    for _ in 0..50 {
        r.sup.tick_in_background();
        sleep(Duration::from_millis(5));
    }
    assert!(r.rt.looks.lock().unwrap().1 <= 4, "{:?}", r.rt.looks.lock().unwrap());
    r.rt.hangs.lock().unwrap().clear();
}

#[test]
fn a_role_that_was_ended_takes_no_prompt() {
    for (status, says) in [
        (SessionStatus::Stopped, "The session is stopped. Restart it first."),
        (SessionStatus::Failed, "The session has failed. Restart it first."),
        (SessionStatus::GaveUp, "Hive gave up on the session. Restart it first."),
    ] {
        let r = Rig::new();
        let s = r.idle(SessionRole::Guard, "s");
        r.sup.stop_session(&s.id, "user").unwrap();
        r.sup.store.update_status(&s.id, status, None).unwrap();
        assert_eq!(r.send(&s.id, "hello").unwrap_err().to_string(), says);
        // One that waits already, as after the end of a pause, does not run either.
        let req = SendPromptRequest { prompt: "x".into(), cli: None, model: None, effort: None, permission_mode: None };
        r.sup.store.enqueue_prompt(&s.id, &req).unwrap();
        r.sup.kick_queue(&s.id);
        until("the queue ends", || !r.sup.turn_active(&s.id));
        assert_eq!((r.now(&s.id), r.ran().len(), r.starts(&s)), (status, 0, 1));
    }
}

#[test]
fn an_idle_role_without_its_container_starts_with_the_next_prompt() {
    let r = Rig::new();
    let s = r.idle(SessionRole::Worker, "s");
    // Nobody could look: the prompt runs as if it were there.
    r.rt.fails.lock().unwrap().push(s.container.clone());
    r.send(&s.id, "unknown").unwrap();
    until("the turn", || !r.sup.turn_active(&s.id));
    assert_eq!(r.starts(&s), 1);
    r.rt.fails.lock().unwrap().clear();
    r.rt.stop_and_delete(&s.container).unwrap();
    r.send(&s.id, "again").unwrap();
    until("the turn", || !r.sup.turn_active(&s.id));
    assert_eq!((r.starts(&s), r.alive(&s), r.ran()), (2, true, vec!["unknown".into(), "again".into()]));
}

#[test]
fn role_without_command_uses_is_up_not_is_alive() {
    let r = Rig::new();
    let _no_cmd = r.start(SessionRole::Worker, "s1").unwrap();
    assert_eq!(r.sup.tick().unwrap(), 0);
    assert_eq!((*r.rt.up_calls.lock().unwrap(), *r.rt.alive_calls.lock().unwrap()), (1, 0));
    let _with_cmd = r.sup.start_session(StartSessionRequest {
        project: "demo".into(), slice: Some("s2".into()), role: SessionRole::Worker,
        worktree: "/tmp".into(), command: vec!["sleep".into(), "60".into()],
        env: HashMap::new(), cli: None, model: None, effort: None, permission_mode: None,
    }).unwrap();
    assert_eq!(r.sup.tick().unwrap(), 0);
    assert_eq!((*r.rt.up_calls.lock().unwrap(), *r.rt.alive_calls.lock().unwrap()), (2, 1));
}

#[test]
fn a_stopped_role_cannot_be_slept_and_woken_or_woken_beside_a_guard() {
    // 1. Sleep refuses an ended role (otherwise sleep + wake would bypass refuse_ended).
    for status in [SessionStatus::Stopped, SessionStatus::Failed, SessionStatus::GaveUp] {
        let r = Rig::new();
        let w = r.idle(SessionRole::Worker, "s1");
        r.sup.stop_session(&w.id, "user").unwrap();
        r.sup.store.update_status(&w.id, status, None).unwrap();
        assert!(matches!(r.sup.sleep_session(&w.id, "user"), Err(SupervisorError::Conflict(_))), "{status:?}");
        assert_eq!(r.now(&w.id), status);
    }
    // 2. A sleeping worker cannot wake while a guard is live on the same slice.
    let r = Rig::new();
    let w = r.idle(SessionRole::Worker, "s1");
    r.sup.sleep_session(&w.id, "user").unwrap();
    let _g = r.start(SessionRole::Guard, "s1").unwrap();
    assert!(matches!(r.sup.wake_session(&w.id), Err(SupervisorError::BadRequest(_))));
    assert!(matches!(r.send(&w.id, "hi"), Err(SupervisorError::BadRequest(_))));
    assert!(!r.alive(&w));
    // 3. If a guard starts while the worker wakes, the worker cleans up and refuses.
    let r = Rig::new();
    let w = r.idle(SessionRole::Worker, "s2");
    r.sup.sleep_session(&w.id, "user").unwrap();
    r.rt.starts.lock().unwrap().clear();
    r.slow(300);
    std::thread::scope(|t| {
        let waking = t.spawn(|| r.sup.wake_session(&w.id));
        until("worker wakes", || !r.rt.starts.lock().unwrap().is_empty());
        r.slow(0);
        let _g = r.start(SessionRole::Guard, "s2").unwrap();
        assert!(matches!(waking.join().unwrap(), Err(SupervisorError::BadRequest(_))));
    });
    assert!(!r.alive(&w));
}

#[test]
fn stop_wins_during_recover_idle_prompt_and_sleep() {
    // 1. Stop during recover's `alive` check must not be overwritten back to Running.
    let r = Rig::new();
    let s = r.start(SessionRole::Worker, "s1").unwrap();
    r.rt.hangs.lock().unwrap().push(s.container.clone());
    std::thread::scope(|t| {
        let rec = t.spawn(|| r.sup.recover().unwrap());
        until("recover looks", || !r.rt.looks.lock().unwrap().0.is_empty());
        let stopped = t.spawn(|| r.sup.stop_session(&s.id, "user").unwrap());
        until("stopped shown", || r.now(&s.id) == SessionStatus::Stopped);
        r.rt.hangs.lock().unwrap().clear();
        assert_eq!(rec.join().unwrap(), 0);
        stopped.join().unwrap();
    });
    assert_eq!((r.now(&s.id), r.alive(&s)), (SessionStatus::Stopped, false));

    // 2. Stop during an idle role's prompt (while `wake_held` calls `alive`) must refuse the prompt.
    let r = Rig::new();
    let s = r.idle(SessionRole::Worker, "s2");
    r.rt.hangs.lock().unwrap().push(s.container.clone());
    std::thread::scope(|t| {
        let sent = t.spawn(|| r.send(&s.id, "late"));
        until("prompt looks", || !r.rt.looks.lock().unwrap().0.is_empty());
        let stopped = t.spawn(|| r.sup.stop_session(&s.id, "user").unwrap());
        until("stopped shown", || r.now(&s.id) == SessionStatus::Stopped);
        r.rt.hangs.lock().unwrap().clear();
        assert!(matches!(sent.join().unwrap(), Err(SupervisorError::Conflict(_))));
        stopped.join().unwrap();
    });
    assert!(r.sup.store.list_queued_prompts(&s.id).unwrap().is_empty());
    assert_eq!(r.now(&s.id), SessionStatus::Stopped);

    // 3. Stop during sleep's `end_box` must win and leave the last broadcast status as Stopped.
    let r = Rig::new();
    let s = r.idle(SessionRole::Worker, "s3");
    let (_, _, mut rx) = r.sup.events.subscribe(None, None);
    *r.rt.stop_slow.lock().unwrap() = Duration::from_millis(300);
    std::thread::scope(|t| {
        let sleeping = t.spawn(|| r.sup.sleep_session(&s.id, "user"));
        until("sleeping in db", || r.now(&s.id) == SessionStatus::Sleeping);
        let stopped = t.spawn(|| r.sup.stop_session(&s.id, "user").unwrap());
        until("stopped in db", || r.now(&s.id) == SessionStatus::Stopped);
        assert!(matches!(sleeping.join().unwrap(), Err(SupervisorError::Conflict(_))));
        stopped.join().unwrap();
    });
    assert_eq!(r.now(&s.id), SessionStatus::Stopped);
    let mut last_status = None;
    while let Ok((_, raw)) = rx.try_recv() {
        let ev: serde_json::Value = serde_json::from_str(&raw).unwrap();
        if ev["type"] == "session_status" {
            last_status = ev["status"].as_str().map(str::to_string);
        }
    }
    assert_eq!(last_status.as_deref(), Some("stopped"));
}

#[tokio::test]
async fn handoff_and_resume_refuse_ended_roles_and_map_conflicts() {
    use axum::extract::{Path, State};
    use axum::Json;
    use serde_json::json;

    let r = Rig::new();
    let w = r.idle(SessionRole::Worker, "s1");
    r.sup.stop_session(&w.id, "user").unwrap();
    let resp = hived::handoff::post_handoff(
        State(r.sup.clone()),
        Path(w.id.clone()),
        Json(json!({"reason": "next"})),
    ).await;
    assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
    assert!(r.sup.store.list_queued_prompts(&w.id).unwrap().is_empty());

    // Resume queue when wake hits a live guard must return 400 (not 500).
    let r = Rig::new();
    let w = r.idle(SessionRole::Worker, "s2");
    r.sup.sleep_session(&w.id, "user").unwrap();
    let req = SendPromptRequest { prompt: "p".into(), cli: None, model: None, effort: None, permission_mode: None };
    r.sup.store.enqueue_prompt(&w.id, &req).unwrap();
    r.sup.kick_queue(&w.id);
    until("prompt paused on sleeping session", || !r.sup.turn_active(&w.id));
    let _g = r.start(SessionRole::Guard, "s2").unwrap();
    let resp = hived::turn_control::resume_queue(
        State(r.sup.clone()),
        Path(w.id.clone()),
        Json(json!({"action": "retry"})),
    ).await;
    assert_eq!(resp.status(), axum::http::StatusCode::BAD_REQUEST);
}

#[test]
fn action_locks_do_not_accumulate_for_dropped_or_missing_sessions() {
    let r = Rig::new();
    for i in 0..50 {
        let _ = r.sup.wake_session(&format!("missing-{i}"));
    }
    assert!(r.sup.action_lock_count() <= 1, "leaked {} action locks", r.sup.action_lock_count());
}
