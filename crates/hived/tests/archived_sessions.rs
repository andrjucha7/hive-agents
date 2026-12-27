//! An archived session stays archived, and a session that comes back (wake, restart, start
//! of hived) shows whether a turn runs and goes on with its queue.

use hived::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::incus::{ContainerRuntime, ContainerSpec, FakeRuntime};
use hived::providers::usage_policy::{Block, hold};
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor, SupervisorError};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Long enough for a turn to start that must not start.
const QUIET: Duration = Duration::from_millis(200);
const WAIT: Duration = Duration::from_secs(10);
const ROLES: [SessionRole; 2] = [SessionRole::Chat, SessionRole::Worker];

/// Reports each prompt it starts, then ends the turn when the test says go.
struct HeldDriver(Mutex<Sender<String>>, Mutex<Receiver<()>>);

impl ChatDriver for HeldDriver {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.0.lock().unwrap().send(prompt.into()).unwrap();
        self.1.lock().unwrap().recv_timeout(WAIT).unwrap();
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

type OnStart = Box<dyn Fn() + Send>;

/// A runtime that calls `on_start` while it starts a container.
#[derive(Default)]
struct HookRuntime {
    fake: FakeRuntime,
    on_start: Mutex<Option<OnStart>>,
}

impl ContainerRuntime for HookRuntime {
    fn runtime_name(&self) -> &'static str {
        "hook"
    }
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        self.fake.start_container(spec)?;
        if let Some(f) = self.on_start.lock().unwrap().take() {
            f();
        }
        Ok(())
    }
    fn is_alive(&self, name: &str) -> Result<bool, String> {
        self.fake.is_alive(name)
    }
    fn stop_and_delete(&self, name: &str) -> Result<(), String> {
        self.fake.stop_and_delete(name)
    }
}

/// Archives the session as another client does while it starts: the status is there at once,
/// the call itself ends after the start.
fn archive_meanwhile(sup: &Arc<Supervisor>, id: &str) {
    let (other, sid) = (sup.clone(), id.to_string());
    std::thread::spawn(move || other.archive_session(&sid).unwrap());
    while sup.store.get_session(id).unwrap().unwrap().status != SessionStatus::Archived {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn prompt(text: &str) -> SendPromptRequest {
    SendPromptRequest {
        prompt: text.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    }
}

struct Rig {
    sup: Arc<Supervisor>,
    rt: Arc<HookRuntime>,
    s: Session,
    started: Receiver<String>,
    go: Sender<()>,
}

impl Rig {
    fn new(role: SessionRole) -> Self {
        Self::on(role, Store::memory().unwrap())
    }

    fn on(role: SessionRole, store: Store) -> Self {
        let (tx, started) = channel();
        let (go, rx) = channel();
        let rt = Arc::new(HookRuntime::default());
        let sup = Supervisor::new(Arc::new(store), rt.clone(), RestartPolicy::default())
            .with_chat_driver(Arc::new(HeldDriver(Mutex::new(tx), Mutex::new(rx))));
        let s = Self::start(&sup, role);
        Self { sup: Arc::new(sup), rt, s, started, go }
    }

    fn start(sup: &Supervisor, role: SessionRole) -> Session {
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role,
            worktree: "/tmp".into(),
            command: Vec::new(),
            env: HashMap::new(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        sup.start_session(req).unwrap()
    }

    fn now(&self) -> Session {
        self.sup.store.get_session(&self.s.id).unwrap().unwrap()
    }

    fn queue(&self, prompt: &str) -> i64 {
        self.queue_in(&self.s.id, prompt)
    }

    fn queue_in(&self, id: &str, text: &str) -> i64 {
        self.sup.store.enqueue_prompt(id, &prompt(text)).unwrap().id
    }

    /// Waits until `prompt` runs.
    fn runs(&self, prompt: &str) {
        assert_eq!(self.started.recv_timeout(WAIT).as_deref(), Ok(prompt));
    }

    /// Lets the running turn end and waits until the session is free.
    fn finish(&self) {
        self.go.send(()).unwrap();
        let end = Instant::now() + WAIT;
        while self.sup.turn_active(&self.s.id) {
            assert!(Instant::now() < end, "the turn does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The states clients were told after event `seen`.
    fn told(&self, seen: u64) -> Vec<String> {
        let hub = &self.sup.events;
        let Start::Replay(events) = hub.subscribe(Some(seen), Some(hub.boot_id())).1 else {
            panic!("expected replay")
        };
        (events.iter())
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .filter(|e| e["type"] == "session_status")
            .map(|e| e["status"].as_str().unwrap().to_string())
            .collect()
    }
}

type Act = fn(&Supervisor, &str) -> Result<Session, SupervisorError>;

#[test]
fn an_archived_session_refuses_stop_sleep_and_restart() {
    let acts: [(&str, Act); 3] = [
        ("stop", |s, id| s.stop_session(id, "user")),
        ("sleep", |s, id| s.sleep_session(id, "user")),
        ("restart", |s, id| s.manual_restart(id)),
    ];
    for role in ROLES {
        let r = Rig::new(role);
        let archived = r.sup.archive_session(&r.s.id).unwrap();
        let events = r.sup.store.events(&r.s.id).unwrap();
        for (what, act) in acts {
            let err = act(&r.sup, &r.s.id).map(|s| s.status).unwrap_err();
            assert!(matches!(err, SupervisorError::Conflict(_)), "{role:?} {what}: {err}");
            assert_eq!(err.to_string(), format!("The session is archived. You cannot {what} it."));
        }
        assert_eq!(r.now(), archived);
        assert_eq!(r.sup.store.events(&r.s.id).unwrap().len(), events.len());
        assert!(!r.rt.is_alive(&r.s.container).unwrap());
    }
}

#[test]
fn archiving_again_changes_nothing() {
    for role in ROLES {
        let r = Rig::new(role);
        r.sup.archive_session(&r.s.id).unwrap();
        let (before, events) = (r.now(), r.sup.store.events(&r.s.id).unwrap().len());
        let deletes = r.rt.fake.delete_count(&r.s.container);
        let seen = r.sup.events.subscribe(None, None).0;
        assert_eq!(r.sup.archive_session(&r.s.id).unwrap(), before);
        assert_eq!(r.now(), before);
        assert_eq!(r.sup.store.events(&r.s.id).unwrap().len(), events);
        assert_eq!(r.rt.fake.delete_count(&r.s.container), deletes);
        assert!(r.told(seen).is_empty());
    }
}

/// The archive lands while the container starts: the session stays archived, without one.
#[test]
fn an_archive_during_a_restart_or_a_wake_wins() {
    let acts: [Act; 2] = [|s, id| s.manual_restart(id), |s, id| s.wake_session(id)];
    for act in acts {
        let r = Rig::new(SessionRole::Worker);
        r.sup.sleep_session(&r.s.id, "user").unwrap();
        let (sup, id) = (Arc::downgrade(&r.sup), r.s.id.clone());
        *r.rt.on_start.lock().unwrap() =
            Some(Box::new(move || archive_meanwhile(&sup.upgrade().unwrap(), &id)));
        let res = act(&r.sup, &r.s.id);
        assert_eq!(r.now().status, SessionStatus::Archived);
        assert!(matches!(res, Err(SupervisorError::Conflict(_))), "{res:?}");
        assert!(!r.rt.is_alive(&r.s.container).unwrap());
    }
}

const BACK: [Act; 2] = [
    |s, id| {
        s.sleep_session(id, "user")?;
        s.wake_session(id)
    },
    |s, id| {
        s.stop_session(id, "user")?;
        s.manual_restart(id)
    },
];

#[test]
fn a_session_that_comes_back_during_its_turn_shows_running_until_the_turn_ends() {
    for role in ROLES {
        for act in BACK {
            let r = Rig::new(role);
            r.queue("one");
            assert!(r.sup.kick_queue(&r.s.id));
            r.runs("one");
            let seen = r.sup.events.subscribe(None, None).0;
            assert_eq!(act(&r.sup, &r.s.id).unwrap().status, SessionStatus::Running, "{role:?}");
            assert_eq!(r.told(seen).last().map(String::as_str), Some("running"), "{role:?}");
            r.finish();
            assert_eq!(r.now().status, SessionStatus::Idle, "{role:?}");
            assert_eq!(r.told(seen).last().map(String::as_str), Some("idle"), "{role:?}");
        }
    }
}

/// Prompts that came while a terminal view was open wait when the session sleeps or stops.
#[test]
fn a_session_that_comes_back_goes_on_with_its_queue() {
    for role in ROLES {
        for act in BACK {
            let r = Rig::new(role);
            let id = r.queue("waits");
            act(&r.sup, &r.s.id).unwrap();
            r.runs("waits");
            assert_eq!(r.now().status, SessionStatus::Running);
            r.finish();
            assert_eq!(r.sup.store.queued_status(id).unwrap().as_deref(), Some("done"));
        }
    }
}

#[test]
fn the_queue_goes_on_after_a_start_of_hived_unless_it_is_paused() {
    for role in ROLES {
        for alive in [true, false] {
            let r = Rig::new(role);
            r.sup.store.update_status(&r.s.id, SessionStatus::Running, None).unwrap();
            if !alive {
                r.rt.fake.kill_container(&r.s.container);
            }
            r.queue("waits");
            r.sup.recover().unwrap();
            r.runs("waits");
            r.finish();
        }
        // An idle session too, but not after a turn that the end of hived cut off.
        let r = Rig::new(role);
        r.queue("cut off");
        r.sup.store.pop_next_queued_prompt(&r.s.id).unwrap();
        r.queue("waits");
        r.sup.recover().unwrap();
        assert!(!r.sup.turn_active(&r.s.id));
        let r = Rig::new(role);
        r.sup.store.update_status(&r.s.id, SessionStatus::Idle, None).unwrap();
        r.queue("waits");
        r.sup.recover().unwrap();
        r.runs("waits");
        r.finish();
    }
}

/// A wake can land while a turn is prepared; if that turn does not start, nothing runs.
#[test]
fn a_chat_whose_turn_did_not_start_is_idle() {
    let db = std::env::temp_dir().join(format!("hived-back-{}.db", uuid::Uuid::new_v4()));
    let r = Rig::on(SessionRole::Chat, Store::open(&db).unwrap());
    r.sup.store.update_status(&r.s.id, SessionStatus::Running, None).unwrap();
    r.queue("one");
    // Its rules cannot be read, so the turn must not run.
    r.sup.store.list_permissions("global", "").unwrap();
    let sql = "DROP TABLE permission_rules; CREATE TABLE permission_rules (x TEXT);";
    rusqlite::Connection::open(&db).unwrap().execute_batch(sql).unwrap();
    assert!(r.sup.drain_session_queue(&r.s.id).is_err());
    assert_eq!(r.now().status, SessionStatus::Idle);
}

#[test]
fn a_start_of_hived_runs_no_queue_of_an_archived_stopped_or_sleeping_session() {
    for role in ROLES {
        for status in [SessionStatus::Archived, SessionStatus::Stopped, SessionStatus::Sleeping] {
            let r = Rig::new(role);
            let id = r.queue("waits");
            r.sup.store.update_status(&r.s.id, status, None).unwrap();
            r.sup.recover().unwrap();
            assert!(r.started.recv_timeout(QUIET).is_err(), "{role:?} {status:?}");
            assert_eq!(r.now().status, status);
            assert_eq!(r.sup.store.queued_status(id).unwrap().as_deref(), Some("queued"));
        }
    }
}

#[test]
fn a_paused_queue_stays_paused_when_the_session_comes_back() {
    let recover: Act = |s, id| {
        s.recover()?;
        Ok(s.store.get_session(id)?.unwrap())
    };
    for pause in ["usage", "stopped", "failed"] {
        for act in [BACK[0], BACK[1], recover] {
            let r = Rig::new(SessionRole::Chat);
            let store = &r.sup.store;
            let first = r.queue("first");
            store.pop_next_queued_prompt(&r.s.id).unwrap();
            match pause {
                "usage" => hold(store, first, &Block { reason: "usage", resets_at: None }).unwrap(),
                "stopped" => {
                    store.mark_interrupt(&r.s.id, "stopping", None).unwrap();
                    store.finish_queued_prompt(first, "done").map(drop).unwrap();
                }
                _ => store.finish_queued_prompt(first, "failed").map(drop).unwrap(),
            }
            let second = r.queue("second");
            act(&r.sup, &r.s.id).unwrap();
            assert!(r.started.recv_timeout(QUIET).is_err(), "{pause}");
            assert_eq!(store.queued_status(first).unwrap().as_deref(), Some(pause));
            assert_eq!(store.queued_status(second).unwrap().as_deref(), Some("queued"));
        }
    }
}

/// Counts the turns that run at once, and keeps the prompts.
#[derive(Default)]
struct CountingDriver(Mutex<(usize, usize, Vec<String>)>);

impl ChatDriver for CountingDriver {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        {
            let mut c = self.0.lock().unwrap();
            c.0 += 1;
            c.1 = c.1.max(c.0);
            c.2.push(prompt.into());
        }
        std::thread::sleep(Duration::from_millis(3));
        self.0.lock().unwrap().0 -= 1;
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

#[test]
fn a_queue_that_goes_on_by_itself_never_runs_twice_at_once() {
    for _ in 0..20 {
        let driver = Arc::new(CountingDriver::default());
        let store = Arc::new(Store::memory().unwrap());
        let sup = Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default())
            .with_chat_driver(driver.clone());
        let id = Rig::start(&sup, SessionRole::Chat).id;
        let want: Vec<_> = (0..5).map(|i| i.to_string()).collect();
        for p in &want {
            sup.store.enqueue_prompt(&id, &prompt(p)).unwrap();
        }
        std::thread::scope(|t| {
            for i in 0..8 {
                let (sup, id) = (&sup, &id);
                t.spawn(move || match i % 2 {
                    0 => drop(sup.manual_restart(id).unwrap()),
                    _ => drop(sup.kick_queue(id)),
                });
            }
        });
        let end = Instant::now() + WAIT;
        while sup.turn_active(&id) || sup.store.has_runnable_prompt(&id).unwrap() {
            assert!(Instant::now() < end, "the queue does not end");
            std::thread::sleep(Duration::from_millis(2));
        }
        let c = driver.0.lock().unwrap();
        assert_eq!((c.1, &c.2), (1, &want));
    }
}

/// 4 run at once; the next one starts when one ends, unless its session was halted meanwhile.
#[test]
fn many_waiting_sessions_start_a_few_at_a_time_after_a_start_of_hived() {
    let r = Rig::new(SessionRole::Chat);
    let mut ids = vec![r.s.id.clone()];
    ids.extend((1..12).map(|_| Rig::start(&r.sup, SessionRole::Chat).id));
    for id in &ids {
        r.queue_in(id, id);
    }
    r.sup.recover().unwrap();
    let mut ran: Vec<_> = (0..4).map(|_| r.started.recv_timeout(WAIT).unwrap()).collect();
    assert!(r.started.recv_timeout(QUIET).is_err(), "more than 4 started");
    let halted: Vec<_> = ids.iter().filter(|i| !ran.contains(i)).take(3).cloned().collect();
    r.sup.stop_session(&halted[0], "user").unwrap();
    r.sup.sleep_session(&halted[1], "user").unwrap();
    r.sup.archive_session(&halted[2]).unwrap();
    for _ in 0..5 {
        r.go.send(()).unwrap();
        ran.push(r.started.recv_timeout(WAIT).unwrap());
    }
    (0..4).for_each(|_| r.go.send(()).unwrap());
    assert!(r.started.recv_timeout(QUIET).is_err());
    let mut want: Vec<_> = ids.into_iter().filter(|i| !halted.contains(i)).collect();
    want.sort();
    ran.sort();
    assert_eq!(ran, want);
}

/// An archive that lands while a role container starts must win and leave no container.
#[test]
fn an_archive_during_a_start_wins() {
    let r = Rig::new(SessionRole::Chat);
    let sup = Arc::downgrade(&r.sup);
    let seen = Arc::new(Mutex::new(None::<(String, String)>));
    let seen_cb = seen.clone();
    *r.rt.on_start.lock().unwrap() = Some(Box::new(move || {
        let sup = sup.upgrade().unwrap();
        let starting = sup
            .list_sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.role == SessionRole::Worker)
            .unwrap();
        *seen_cb.lock().unwrap() = Some((starting.id.clone(), starting.container.clone()));
        archive_meanwhile(&sup, &starting.id);
    }));
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Worker,
        worktree: "/tmp".into(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let res = r.sup.start_session(req);
    let (id, container) = seen.lock().unwrap().clone().unwrap();
    assert!(matches!(res, Err(SupervisorError::Conflict(_))), "{res:?}");
    assert_eq!(r.sup.store.get_session(&id).unwrap().unwrap().status, SessionStatus::Archived);
    assert!(!r.rt.is_alive(&container).unwrap());
}

/// An idle role session whose container died must not try to run its queue on a dead container.
#[test]
fn recover_skips_the_queue_of_an_idle_role_whose_container_is_dead() {
    let r = Rig::new(SessionRole::Worker);
    r.sup.store.update_status(&r.s.id, SessionStatus::Idle, None).unwrap();
    r.rt.fake.kill_container(&r.s.container);
    let id = r.queue("waits");
    r.sup.recover().unwrap();
    assert!(r.started.recv_timeout(QUIET).is_err(), "ran a turn on a dead container");
    assert_eq!(r.sup.store.queued_status(id).unwrap().as_deref(), Some("queued"));
}

/// Waking a sleeping session for a steer or handoff must not start an older prompt first.
#[test]
fn submit_on_a_sleeping_session_does_not_start_an_older_prompt_early() {
    let r = Rig::new(SessionRole::Chat);
    r.queue("old");
    r.sup.sleep_session(&r.s.id, "user").unwrap();
    // An empty prompt fails to enqueue; it must not have kicked the older prompt via wake.
    assert!(r.sup.submit_gui_prompt(&r.s.id, &prompt("")).is_err());
    assert!(r.started.recv_timeout(QUIET).is_err(), "older prompt started on failed submit");

    // Re-sleep and steer: the steer prompt moves to the front and runs before the older prompt.
    r.sup.sleep_session(&r.s.id, "user").unwrap();
    let (item, started_now) = r.sup.submit_gui_prompt(&r.s.id, &prompt("steer")).unwrap();
    assert!(started_now);
    assert!(r.started.recv_timeout(QUIET).is_err(), "older prompt started before steer drained");
    r.sup.store.move_to_front(&r.s.id, item.id).unwrap();
    let (sup, id) = (r.sup.clone(), r.s.id.clone());
    let handle = std::thread::spawn(move || sup.drain_session_queue(&id).unwrap());
    r.runs("steer");
    r.go.send(()).unwrap();
    r.runs("old");
    r.finish();
    handle.join().unwrap();
}

/// A direct `drain_session_queue` holds the turn slot so no second drain or TUI can enter.
#[test]
fn drain_session_queue_holds_the_turn_slot_while_it_runs() {
    let r = Rig::new(SessionRole::Chat);
    r.queue("one");
    let (sup, id) = (r.sup.clone(), r.s.id.clone());
    let handle = std::thread::spawn(move || sup.drain_session_queue(&id).unwrap());
    r.runs("one");
    assert!(r.sup.turn_active(&r.s.id), "direct drain must hold the turn slot");
    assert!(!r.sup.kick_queue(&r.s.id), "a second drain must not start");
    r.finish();
    handle.join().unwrap();
    assert!(!r.sup.turn_active(&r.s.id));
}
