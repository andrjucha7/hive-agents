//! M6 S7e: loop targets (shell, fresh, persistent, existing session) and event triggers.

use hived::chat::{ChatDriver, SendPromptRequest, TurnOutput};
use hived::loops::schedule::next_run_at;
use hived::loops::{GlobalLoop, LoopRun, LoopSpec, Trigger};
use hived::permissions::approvals::ApprovalHub;
use hived::store::{Session, SessionRole, SessionStatus};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// "block…" waits until cancelled, "deaf…" ignores cancel for 30 s,
/// "slow…" takes 1.5 s, "ask…" waits on an
/// approval, "fail…" exits 1, "tool…" first shows a codex command result;
/// the rest answer "ok <prompt>".
#[derive(Default)]
struct ScriptedDriver {
    /// Each prompt run, with the native session id it resumed.
    ran: Mutex<Vec<(String, Option<String>)>>,
    cancelled: Mutex<bool>,
    wake: Condvar,
    hub: OnceLock<Arc<ApprovalHub>>,
}

impl ChatDriver for ScriptedDriver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let n = {
            let mut ran = self.ran.lock().unwrap();
            ran.push((prompt.to_string(), session.native_session_id.clone()));
            ran.len()
        };
        let out = |code: i32, text: String| TurnOutput {
            assistant_text: text,
            native_session_id: Some(format!("native-{n}")),
            exit_code: code,
        };
        if prompt.starts_with("ask") {
            let hub = self.hub.get().unwrap();
            hub.decide(session, "Bash", json!({"command": "ls"}), "ask");
            return out(-1, String::new());
        }
        if prompt.starts_with("tool") {
            emit(TurnPiece::Message {
                kind: "tool_result".into(),
                content: "tool out".into(),
                meta: Some(json!({"exit_code": 0})),
            });
        }
        if prompt.starts_with("deaf") {
            std::thread::sleep(Duration::from_secs(30));
        }
        if prompt.starts_with("slow") {
            std::thread::sleep(Duration::from_millis(1500));
        }
        if prompt.starts_with("block") {
            let mut c = self.cancelled.lock().unwrap();
            while !*c {
                c = self
                    .wake
                    .wait_timeout(c, Duration::from_secs(20))
                    .unwrap()
                    .0;
            }
            *c = false;
            return out(-1, String::new());
        }
        match prompt.starts_with("fail") {
            true => out(1, "boom".into()),
            false => out(0, format!("ok {prompt}")),
        }
    }

    fn cancel(&self, _session: &Session) {
        *self.cancelled.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

fn setup() -> (Arc<Supervisor>, Arc<ScriptedDriver>) {
    let driver = Arc::new(ScriptedDriver::default());
    let sup = common::supervisor(Some(driver.clone()));
    driver.hub.set(sup.approvals.clone()).ok();
    sup.loops.attach(&sup);
    (sup, driver)
}

fn session(sup: &Supervisor, role: SessionRole) -> String {
    sup.start_session(StartSessionRequest {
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
    })
    .unwrap()
    .id
}

fn workspace(sup: &Supervisor) -> String {
    let req = CreateWorkspaceRequest {
        name: "acme".into(),
        path: std::env::temp_dir().to_string_lossy().into_owned(),
        create_dir: false,
    };
    sup.store.create_workspace(&req).unwrap().id
}

fn make_loop(sup: &Supervisor, target: Value, trigger: Value, extra: Value) -> GlobalLoop {
    let mut v = json!({"name": "nightly", "machine": sup.loops.machine, "target": target,
                       "trigger": trigger, "timeout_secs": 30});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    let spec: LoopSpec = serde_json::from_value(v).unwrap();
    sup.store.create_loop_spec(&spec).unwrap()
}

/// Runs the loop by hand and waits up to 60 s for the run to end.
fn run(sup: &Arc<Supervisor>, id: &str) -> LoopRun {
    let run_id = sup.loops.run_now(&sup.events, id).unwrap().unwrap();
    wait_run(sup, id, run_id)
}

fn wait_run(sup: &Supervisor, id: &str, run_id: i64) -> LoopRun {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let r = sup.store.loop_runs(id, 50).unwrap();
        let r = r.into_iter().find(|r| r.id == run_id).unwrap();
        if r.status != "running" {
            return r;
        }
        assert!(Instant::now() < deadline, "run {run_id} still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn texts(sup: &Supervisor, sid: &str) -> Vec<String> {
    let msgs = sup.store.list_chat_messages(sid).unwrap();
    msgs.into_iter().map(|m| m.content).collect()
}

fn prompt(sup: &Arc<Supervisor>, sid: &str, text: &str) {
    let req = SendPromptRequest {
        prompt: text.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    let (_, started) = sup.submit_prompt(sid, &req).unwrap();
    if started {
        let (s, id) = (sup.clone(), sid.to_string());
        std::thread::spawn(move || s.drain_session_queue(&id));
    }
}

#[test]
fn shell_target_runs_the_command_in_its_cwd() {
    let (sup, _) = setup();
    let dir = std::env::temp_dir().canonicalize().unwrap();
    let target = json!({"kind": "shell", "cmd": "pwd", "cwd": dir});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    assert_eq!(item.cli, "shell");
    let r = run(&sup, &item.id);
    assert_eq!(
        (r.status.as_str(), r.output.as_str()),
        ("ok", dir.to_str().unwrap())
    );
}

#[test]
fn fresh_target_runs_each_time_in_a_new_named_chat_session() {
    let (sup, _) = setup();
    let ws = workspace(&sup);
    let target = json!({"kind": "fresh", "workspace": ws, "prompt": "check ci"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    let (a, b) = (run(&sup, &item.id), run(&sup, &item.id));
    assert_eq!(
        (a.status.as_str(), a.output.as_str()),
        ("ok", "ok check ci")
    );
    let (sa, sb) = (a.session_id.unwrap(), b.session_id.unwrap());
    assert_ne!(sa, sb);
    for (sid, name) in [(&sa, "nightly #1"), (&sb, "nightly #2")] {
        let s = sup.store.get_session(sid).unwrap().unwrap();
        assert_eq!(
            (s.role, s.slice.as_deref()),
            (SessionRole::Chat, Some(name))
        );
        assert_eq!(
            (s.project.as_str(), s.worktree.as_str()),
            ("acme", std::env::temp_dir().to_str().unwrap())
        );
        assert_eq!(texts(&sup, sid), ["check ci", "ok check ci"]);
    }
}

#[test]
fn persistent_target_reuses_one_session_and_resumes_it() {
    let (sup, driver) = setup();
    let ws = workspace(&sup);
    let target = json!({"kind": "persistent", "workspace": ws, "prompt": "tick"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    let (a, b) = (run(&sup, &item.id), run(&sup, &item.id));
    assert_eq!((a.status.as_str(), b.status.as_str()), ("ok", "ok"));
    let sid = a.session_id.unwrap();
    assert_eq!(b.session_id.as_deref(), Some(sid.as_str()));
    let stored = sup.store.get_loop(&item.id).unwrap().unwrap();
    assert_eq!(stored.target_session_id.as_deref(), Some(sid.as_str()));
    assert_eq!(texts(&sup, &sid), ["tick", "ok tick", "tick", "ok tick"]);
    // The second turn resumes the native session the first one left.
    let ran = driver.ran.lock().unwrap().clone();
    assert_eq!(ran[1].1.as_deref(), Some("native-1"));
}

#[test]
fn existing_target_failure_fails_the_run_and_leaves_the_queue_running() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "fail now"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    let r = run(&sup, &item.id);
    assert_eq!((r.status.as_str(), r.output.as_str()), ("failed", "boom"));
    assert_eq!(texts(&sup, &sid), ["fail now", "boom"]);
    assert!(sup.store.paused_prompt(&sid).unwrap().is_none());
}

/// Like `setup`, with a second connection to its database.
fn setup_with_db() -> (Arc<Supervisor>, rusqlite::Connection) {
    let path = std::env::temp_dir().join(format!("hived-loops-{}.db", uuid::Uuid::new_v4()));
    let store = Arc::new(hived::store::Store::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    let runtime = Arc::new(hived::incus::FakeRuntime::default());
    let sup = Supervisor::new(store, runtime, hived::supervisor::RestartPolicy::default());
    let sup = Arc::new(sup.with_chat_driver(Arc::new(ScriptedDriver::default())));
    sup.loops.attach(&sup);
    (sup, db)
}

/// Leaves a prompt in `status`, as a hived that died in its turn or a pause does.
fn left(sup: &Supervisor, db: &rusqlite::Connection, sid: &str, text: &str, status: &str, of_loop: bool) -> i64 {
    let req = SendPromptRequest { prompt: text.into(), cli: None, model: None, effort: None, permission_mode: None };
    let id = sup.store.enqueue_prompt(sid, &req).unwrap().id;
    let set = |sql: &str| assert_eq!(db.execute(sql, [id]).unwrap(), 1);
    set(&format!("UPDATE prompt_queue SET status = '{status}' WHERE id = ?1"));
    if of_loop {
        set("INSERT INTO director_loop_prompts (prompt_id) VALUES (?1)");
    }
    id
}

#[test]
fn a_loop_goes_on_after_hived_died_in_its_turn() {
    // An older hived left the prompt as `failed`. Covers both `existing` and `persistent` targets.
    for status in ["running", "failed"] {
        let (sup, db) = setup_with_db();
        let sid = session(&sup, SessionRole::Chat);
        left(&sup, &db, &sid, "tick", status, true);
        sup.recover().unwrap();
        assert!(sup.store.paused_prompt(&sid).unwrap().is_none(), "{status}");
        let target = json!({"kind": "existing", "session_id": sid, "prompt": "tick"});
        let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
        let r = run(&sup, &item.id);
        assert_eq!((r.status.as_str(), r.output.as_str()), ("ok", "ok tick"), "{status}");

        // Persistent target: first run creates its session, then crash mid-turn, recover, next run ok.
        let (sup, db) = setup_with_db();
        let ws = workspace(&sup);
        let target = json!({"kind": "persistent", "workspace": ws, "prompt": "tick"});
        let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
        let r1 = run(&sup, &item.id);
        assert_eq!(r1.status, "ok", "{status}");
        let pid = r1.session_id.unwrap();
        left(&sup, &db, &pid, "tick", status, true);
        sup.recover().unwrap();
        assert!(sup.store.paused_prompt(&pid).unwrap().is_none(), "persistent {status}");
        let r2 = run(&sup, &item.id);
        assert_eq!((r2.status.as_str(), r2.output.as_str()), ("ok", "ok tick"), "persistent {status}");
    }
}

#[test]
fn end_interrupted_prompts_returns_the_interrupted_count() {
    let (sup, db) = setup_with_db();
    let sid = session(&sup, SessionRole::Chat);
    left(&sup, &db, &sid, "user-turn", "running", false);
    left(&sup, &db, &sid, "stopping-turn", "stopping", false);
    let n = sup.store.end_interrupted_prompts().unwrap();
    assert_eq!(n, 2);
}

#[test]
fn a_restart_of_hived_keeps_the_pause_of_the_user() {
    // Stopped by the user, also in a turn of a loop, or the user's own turn that broke off.
    for (status, of_loop) in [("stopped", false), ("stopped", true), ("stopping", true), ("running", false)] {
        let (sup, db) = setup_with_db();
        let sid = session(&sup, SessionRole::Chat);
        let id = left(&sup, &db, &sid, "mine", status, of_loop);
        sup.recover().unwrap();
        let paused = sup.store.paused_prompt(&sid).unwrap().map(|p| p.id);
        assert_eq!(paused, Some(id), "{status} {of_loop}");
    }
}

#[test]
fn a_command_result_inside_the_turn_is_not_the_runs_reply() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "tool then answer"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    let r = run(&sup, &item.id);
    assert_eq!(
        (r.status.as_str(), r.output.as_str()),
        ("ok", "ok tool then answer")
    );
}

#[test]
fn a_prompt_with_surrounding_whitespace_still_returns_the_reply() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": " answer\n"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    let r = run(&sup, &item.id);
    assert_eq!((r.status.as_str(), r.output.as_str()), ("ok", "ok answer"));
}

#[test]
fn timeout_stops_the_turn_through_the_stop_path() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "block"});
    let extra = json!({"timeout_secs": 1});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), extra);
    let r = run(&sup, &item.id);
    assert_eq!(r.status, "timed_out");
    let msgs = sup.store.list_chat_messages(&sid).unwrap();
    assert_eq!(
        msgs.last().unwrap().meta.as_ref().unwrap()["status"],
        "stopped"
    );
    assert!(sup.store.paused_prompt(&sid).unwrap().is_none());
}

#[test]
fn a_turn_that_ignores_the_stop_still_ends_the_run() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "deaf"});
    let extra = json!({"timeout_secs": 1});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), extra);
    assert_eq!(run(&sup, &item.id).status, "timed_out");
}

#[test]
fn busy_existing_session_queues_and_the_timeout_counts_from_the_start() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    prompt(&sup, &sid, "slow user turn");
    std::thread::sleep(Duration::from_millis(100));
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "hello"});
    let item = make_loop(
        &sup,
        target,
        json!({"kind": "manual"}),
        json!({"timeout_secs": 1}),
    );
    let r = run(&sup, &item.id);
    assert_eq!((r.status.as_str(), r.output.as_str()), ("ok", "ok hello"));
    assert_eq!(texts(&sup, &sid)[2..], ["hello", "ok hello"]);
}

#[test]
fn archived_session_fails_the_run_with_a_clear_message() {
    let (sup, _) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let target = json!({"kind": "existing", "session_id": sid, "prompt": "hi"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    sup.store
        .update_status(&sid, SessionStatus::Archived, None)
        .unwrap();
    let r = run(&sup, &item.id);
    assert_eq!(r.status, "failed");
    assert!(r.output.contains("archived"), "{}", r.output);
}

fn stop(sup: &Supervisor, sid: &str) {
    sup.stop_session(sid, "user").unwrap();
}

#[test]
fn a_loop_skips_a_stopped_chat_until_the_user_goes_on_with_it() {
    let (sup, driver) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let ws = workspace(&sup);
    let every = json!({"kind": "interval", "secs": 300});
    let existing = json!({"kind": "existing", "session_id": sid, "prompt": "hi"});
    let persistent = json!({"kind": "persistent", "workspace": ws, "prompt": "hi"});
    for target in [existing, persistent] {
        let item = make_loop(&sup, target, every.clone(), json!({"pause_after_failures": 1}));
        // By hand it is the user who goes on.
        assert_eq!(run(&sup, &item.id).status, "ok");
        let own = sup.store.get_loop(&item.id).unwrap().unwrap().target_session_id;
        let sid = own.unwrap_or(sid.clone());
        stop(&sup, &sid);
        let ran = driver.ran.lock().unwrap().len();
        let due = sup.store.get_loop(&item.id).unwrap().unwrap().next_run_at;
        sup.loops.tick_at(due).unwrap();
        let r = &sup.store.loop_runs(&item.id, 1).unwrap()[0];
        assert_eq!(r.status, "skipped_stopped");
        assert!(r.output.contains("chat is stopped"), "{}", r.output);
        assert_eq!(driver.ran.lock().unwrap().len(), ran);
        assert_eq!(sup.store.get_session(&sid).unwrap().unwrap().status, SessionStatus::Stopped);
        let after = sup.store.get_loop(&item.id).unwrap().unwrap();
        assert!(after.enabled && after.next_run_at > due);
        assert_eq!(run(&sup, &item.id).status, "ok");
        sup.loops.tick_at(after.next_run_at).unwrap();
        assert_eq!(sup.store.loop_runs(&item.id, 1).unwrap()[0].status, "ok");
    }
}

#[test]
fn once_and_event_loops_skip_a_stopped_chat() {
    let (sup, driver) = setup();
    let sid = session(&sup, SessionRole::Chat);
    let other = session(&sup, SessionRole::Chat);
    stop(&sup, &sid);

    let now = hived::store::unix_now();
    let once = make_loop(
        &sup,
        json!({"kind": "existing", "session_id": sid, "prompt": "once"}),
        json!({"kind": "once", "at": now}),
        json!({}),
    );
    sup.loops.tick_at(now).unwrap();
    let r = &sup.store.loop_runs(&once.id, 1).unwrap()[0];
    assert_eq!(r.status, "skipped_stopped");
    assert_eq!(driver.ran.lock().unwrap().len(), 0);
    let after = sup.store.get_loop(&once.id).unwrap().unwrap();
    assert_eq!(after.next_run_at, i64::MAX, "a skipped one-time loop must not stay due");
    // Even after the chat runs again, the skipped one-time loop does not fire later.
    prompt(&sup, &sid, "wake");
    let began = Instant::now();
    while driver.ran.lock().unwrap().is_empty() || sup.turn_active(&sid) {
        assert!(began.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    sup.loops.tick_at(now + 60).unwrap();
    assert_eq!(sup.store.loop_runs(&once.id, 5).unwrap().len(), 1);

    stop(&sup, &sid);
    let before = driver.ran.lock().unwrap().len();
    let on_ev = make_loop(
        &sup,
        json!({"kind": "existing", "session_id": sid, "prompt": "from event"}),
        json!({"kind": "event", "event": "turn_finished", "session_id": other}),
        json!({}),
    );
    hived::loop_targets::fire(&sup, "turn_finished", &other);
    let r = &sup.store.loop_runs(&on_ev.id, 1).unwrap()[0];
    assert_eq!(r.status, "skipped_stopped");
    assert_eq!(driver.ran.lock().unwrap().len(), before);
    assert_eq!(sup.store.get_session(&sid).unwrap().unwrap().status, SessionStatus::Stopped);
}

#[test]
fn a_stop_of_the_chat_in_a_loops_turn_holds_the_queue() {
    let (sup, driver) = setup();
    let sid = session(&sup, SessionRole::Chat);
    // One waits for its CLI, the other for an approval.
    for prompt_of_loop in ["block", "ask"] {
        let target = json!({"kind": "existing", "session_id": sid, "prompt": prompt_of_loop});
        let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
        let before = driver.ran.lock().unwrap().len();
        let run_id = sup.loops.run_now(&sup.events, &item.id).unwrap().unwrap();
        let began = Instant::now();
        while driver.ran.lock().unwrap().len() == before {
            assert!(began.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        prompt(&sup, &sid, "next");
        stop(&sup, &sid);
        assert_eq!(wait_run(&sup, &item.id, run_id).status, "cancelled");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(driver.ran.lock().unwrap().len(), before + 1, "a queued prompt ran after Stop");
        assert_eq!(sup.store.get_session(&sid).unwrap().unwrap().status, SessionStatus::Stopped);
        // The next message of the user goes on with the queue.
        prompt(&sup, &sid, "more");
        while driver.ran.lock().unwrap().len() < before + 3 || sup.turn_active(&sid) {
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn approval_wait_counts_against_the_timeout() {
    let (sup, _) = setup();
    let ws = workspace(&sup);
    // On a busy machine the timeout can end the run before its turn asks; that run says
    // nothing about the wait, so the next one gets more time.
    for secs in [1, 4, 16] {
        let target = json!({"kind": "fresh", "workspace": ws, "prompt": "ask first",
                            "permission_mode": "ask"});
        let item = make_loop(
            &sup,
            target,
            json!({"kind": "manual"}),
            json!({"timeout_secs": secs}),
        );
        // No one answers, and the approval itself waits 30 min: only the timeout ends it.
        let r = run(&sup, &item.id);
        assert_eq!(r.status, "timed_out");
        let rows = sup.approvals.list(None, r.session_id.as_deref()).unwrap();
        if r.session_id.is_some() && !rows.is_empty() {
            assert_eq!(rows.len(), 1);
            assert_ne!(rows[0].status, "pending");
            return;
        }
    }
    panic!("the turn never asked");
}

fn wait_runs(sup: &Supervisor, id: &str, n: usize) -> Vec<LoopRun> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let runs = sup.store.loop_runs(id, 50).unwrap();
        let done = runs.iter().filter(|r| r.status != "running").count();
        if done >= n {
            return runs;
        }
        assert!(
            Instant::now() < deadline,
            "only {done} of {n} runs: {runs:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

async fn spawn_runs(sup: &Arc<Supervisor>, id: &str, n: usize) -> Vec<LoopRun> {
    let (s, id) = (sup.clone(), id.to_string());
    tokio::task::spawn_blocking(move || wait_runs(&s, &id, n))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn event_trigger_runs_when_another_sessions_turn_fails_but_never_on_itself() {
    let (sup, _) = setup();
    hived::loop_targets::spawn_event_triggers(sup.clone());
    let (other, own) = (
        session(&sup, SessionRole::Chat),
        session(&sup, SessionRole::Chat),
    );
    // Its own turn fails too, which must not start it again.
    let target = json!({"kind": "existing", "session_id": own, "prompt": "fail: summarise"});
    let item = make_loop(
        &sup,
        target,
        json!({"kind": "event", "event": "turn_failed"}),
        json!({}),
    );
    let (s, o) = (sup.clone(), other.clone());
    tokio::task::spawn_blocking(move || prompt(&s, &o, "fail build"))
        .await
        .unwrap();
    spawn_runs(&sup, &item.id, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let runs = sup.store.loop_runs(&item.id, 50).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        (runs[0].trigger.as_str(), runs[0].status.as_str()),
        ("event", "failed")
    );
    assert_eq!(texts(&sup, &own), ["fail: summarise", "boom"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn event_trigger_filters_by_session_and_keeps_the_daily_cap() {
    let (sup, _) = setup();
    hived::loop_targets::spawn_event_triggers(sup.clone());
    let (a, b) = (
        session(&sup, SessionRole::Chat),
        session(&sup, SessionRole::Chat),
    );
    let trigger = json!({"kind": "event", "event": "turn_finished", "session_id": a});
    let target = json!({"kind": "shell", "cmd": "true"});
    let item = make_loop(&sup, target, trigger, json!({"daily_cap": 1}));
    assert_eq!(item.next_run_at, hived::loops::NEVER);
    for (sid, text) in [(&b, "hi b"), (&a, "hi a"), (&a, "again")] {
        let (s, sid) = (sup.clone(), sid.clone());
        tokio::task::spawn_blocking(move || prompt(&s, &sid, text))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let runs = spawn_runs(&sup, &item.id, 2).await;
    let got: Vec<_> = runs
        .iter()
        .rev()
        .map(|r| (r.status.as_str(), r.trigger.as_str()))
        .collect();
    assert_eq!(got, [("ok", "event"), ("skipped_cap", "event")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_result_inside_a_turn_does_not_fire_turn_finished() {
    let (sup, _) = setup();
    hived::loop_targets::spawn_event_triggers(sup.clone());
    let other = session(&sup, SessionRole::Chat);
    let trigger = json!({"kind": "event", "event": "turn_finished"});
    let item = make_loop(
        &sup,
        json!({"kind": "shell", "cmd": "true"}),
        trigger,
        json!({}),
    );
    let (s, o) = (sup.clone(), other.clone());
    tokio::task::spawn_blocking(move || prompt(&s, &o, "tool run"))
        .await
        .unwrap();
    spawn_runs(&sup, &item.id, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let runs = sup.store.loop_runs(&item.id, 50).unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
}

/// M6-R23: an event from a session a loop made or ran in fires no event loop.
#[tokio::test(flavor = "multi_thread")]
async fn two_turn_finished_loops_never_start_each_other() {
    let (sup, _) = setup();
    hived::loop_targets::spawn_event_triggers(sup.clone());
    let ws = workspace(&sup);
    let user = session(&sup, SessionRole::Chat);
    let trigger = json!({"kind": "event", "event": "turn_finished"});
    let target = json!({"kind": "fresh", "workspace": ws, "prompt": "react"});
    let a = make_loop(&sup, target.clone(), trigger.clone(), json!({}));
    let b = make_loop(&sup, target, trigger, json!({}));
    let (s, u) = (sup.clone(), user.clone());
    tokio::task::spawn_blocking(move || prompt(&s, &u, "hi"))
        .await
        .unwrap();
    spawn_runs(&sup, &a.id, 1).await;
    spawn_runs(&sup, &b.id, 1).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    for id in [&a.id, &b.id] {
        let runs = sup.store.loop_runs(id, 50).unwrap();
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0].status, "ok");
    }
}

#[test]
fn event_trigger_checks_its_kind_and_never_schedules() {
    let ok = Trigger::Event {
        event: "session_idle".into(),
        session_id: None,
    };
    assert_eq!(ok.validate(), Ok(()));
    assert_eq!(next_run_at(&ok, 100, 0), None);
    let bad = Trigger::Event {
        event: "boot".into(),
        session_id: None,
    };
    assert!(bad.validate().unwrap_err().contains("turn_finished"));
}

async fn http(addr: std::net::SocketAddr, method: &str, path: &str, body: Value) -> (u16, Value) {
    let body = body.to_string();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_session_must_be_a_chat_session_on_this_host() {
    let (sup, _) = setup();
    let worker = session(&sup, SessionRole::Worker);
    let chat = session(&sup, SessionRole::Chat);
    let addr = serve(sup.clone()).await;
    let mk = |target: Value, machine: &str| json!({"name": "l", "machine": machine, "target": target, "trigger": {"kind": "manual"}});
    let host = sup.loops.machine.clone();
    let cases = [
        (
            mk(
                json!({"kind": "existing", "session_id": worker, "prompt": "x"}),
                &host,
            ),
            "chat session",
        ),
        (
            mk(
                json!({"kind": "existing", "session_id": "nope", "prompt": "x"}),
                &host,
            ),
            "not found",
        ),
        (
            mk(
                json!({"kind": "existing", "session_id": chat, "prompt": "x"}),
                "other",
            ),
            "host",
        ),
        (
            mk(
                json!({"kind": "fresh", "workspace": "nope", "prompt": "x"}),
                &host,
            ),
            "workspace",
        ),
    ];
    for (body, want) in cases {
        let (code, v) = http(addr, "POST", "/api/loops", body).await;
        assert_eq!(code, 400, "{v}");
        assert!(v["error"].as_str().unwrap().contains(want), "{v}");
    }
    let ok = mk(
        json!({"kind": "existing", "session_id": chat, "prompt": "x"}),
        &host,
    );
    let (code, v) = http(addr, "POST", "/api/loops", ok).await;
    assert!(code < 300, "{v}");
    assert_eq!(v["loop"]["target"]["session_id"], json!(chat));
}

#[test]
fn an_edit_cannot_change_cli_or_command_apart_from_the_target() {
    let (sup, _) = setup();
    let target = json!({"kind": "shell", "cmd": "echo hi"});
    let item = make_loop(&sup, target, json!({"kind": "manual"}), json!({}));
    for patch in [
        json!({"cli": "claude"}),
        json!({"prompt_or_cmd": "echo bye"}),
    ] {
        let spec: LoopSpec = serde_json::from_value(patch.clone()).unwrap();
        let err = sup.store.update_loop(&item.id, &spec).unwrap_err();
        assert!(err.contains("target"), "{patch}: {err}");
    }
    let spec: LoopSpec =
        serde_json::from_value(json!({"target": {"kind": "shell", "cmd": "echo bye"}})).unwrap();
    let edited = sup.store.update_loop(&item.id, &spec).unwrap().unwrap();
    assert_eq!(
        (edited.cli.as_str(), edited.prompt_or_cmd.as_str()),
        ("shell", "echo bye")
    );
}

/// A loop without a target runs in hived's own folder: codex must not ask for a repository (M6-R172).
#[test]
fn a_codex_loop_runs_in_a_folder_without_a_repository() {
    let (sup, _) = setup();
    let item = make_loop(
        &sup,
        Value::Null,
        json!({"kind": "manual"}),
        json!({"cli": "codex", "prompt_or_cmd": "say hi"}),
    );
    let cmd = hived::loops::SystemLoopRunner::command_for(&item).unwrap();
    let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(cmd.get_program(), "codex");
    assert_eq!(args, ["exec", "--skip-git-repo-check", "say hi"]);

    // A prompt starting with `-` must not be parsed as a codex option.
    let dash = make_loop(
        &sup,
        Value::Null,
        json!({"kind": "manual"}),
        json!({"cli": "codex", "prompt_or_cmd": "-c model=evil"}),
    );
    let cmd = hived::loops::SystemLoopRunner::command_for(&dash).unwrap();
    let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args, ["exec", "--skip-git-repo-check", "--", "-c model=evil"]);
}
