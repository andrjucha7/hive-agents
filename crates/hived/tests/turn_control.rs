//! M6 S2b: stop and steer a running turn; a failed or stopped turn pauses
//! the queue until the user picks an action.

use hived::chat::{ChatDriver, TurnOutput};
use hived::events::Start;
use hived::incus::FakeRuntime;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Prompts that start with "block" stream "partial " and wait until cancelled;
/// prompts that start with "fail" exit 1; the rest answer "ok".
#[derive(Default)]
struct ScriptedDriver {
    /// Each prompt run, with the native session id it resumed.
    ran: Mutex<Vec<(String, Option<String>)>>,
    cancelled: Mutex<bool>,
    wake: Condvar,
}

impl ScriptedDriver {
    fn prompts(&self) -> Vec<String> {
        self.ran
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect()
    }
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
        self.ran
            .lock()
            .unwrap()
            .push((prompt.to_string(), session.native_session_id.clone()));
        let native = Some(format!("native-{}", self.ran.lock().unwrap().len()));
        if prompt.starts_with("block") {
            emit(TurnPiece::Text("partial ".into()));
            emit(TurnPiece::Flush);
            let mut c = self.cancelled.lock().unwrap();
            while !*c {
                let (g, t) = self.wake.wait_timeout(c, Duration::from_secs(20)).unwrap();
                c = g;
                if t.timed_out() {
                    break;
                }
            }
            *c = false;
            return TurnOutput {
                assistant_text: String::new(),
                native_session_id: native,
                exit_code: -1,
            };
        }
        let code = if prompt.starts_with("fail") { 1 } else { 0 };
        TurnOutput {
            assistant_text: if code == 0 {
                "ok".into()
            } else {
                "boom".into()
            },
            native_session_id: native,
            exit_code: code,
        }
    }

    fn cancel(&self, _session: &Session) {
        *self.cancelled.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

fn chat_session(sup: &Supervisor) -> String {
    sup.start_session(StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: String::new(),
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

async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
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

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<ScriptedDriver>,
    addr: std::net::SocketAddr,
    sid: String,
}

async fn fixture() -> Fixture {
    let driver = Arc::new(ScriptedDriver::default());
    let sup = common::supervisor(Some(driver.clone()));
    let sid = chat_session(&sup);
    let addr = serve(sup.clone()).await;
    Fixture {
        sup,
        driver,
        addr,
        sid,
    }
}

impl Fixture {
    async fn post(&self, what: &str, body: Value) -> (u16, Value) {
        http(
            self.addr,
            "POST",
            &format!("/api/sessions/{}/{what}", self.sid),
            Some(body),
        )
        .await
    }

    async fn prompt(&self, p: &str) -> i64 {
        let (code, body) = self.post("prompt", json!({"prompt": p})).await;
        assert_eq!(code, 202, "{body}");
        body["item"]["id"].as_i64().unwrap()
    }

    async fn page(&self) -> Value {
        http(
            self.addr,
            "GET",
            &format!("/api/sessions/{}/messages", self.sid),
            None,
        )
        .await
        .1
    }

    /// The last `queue_changed` event a client replaying from seq 0 sees.
    fn last_queue_event(&self) -> Value {
        let (_, start, _) = self
            .sup
            .events
            .subscribe(Some(0), Some(self.sup.events.boot_id()));
        let Start::Replay(events) = start else {
            panic!("expected replay")
        };
        events
            .iter()
            .rev()
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .find(|e| e["type"] == "queue_changed" && e["session_id"] == json!(self.sid))
            .expect("no queue_changed event")
    }

    async fn wait_for(&self, what: &str, ok: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        while !ok(self) {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the drain has stopped and the session is idle.
    async fn wait_idle(&self) {
        let started = Instant::now();
        loop {
            let page = self.page().await;
            let running = page["queue"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["status"] != "queued");
            if page["session"]["status"] == "idle" && !running {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "never idle: {page}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn last_reply(page: &Value) -> Value {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn stop_keeps_the_partial_text_marks_it_stopped_and_pauses_the_queue() {
    let f = fixture().await;
    let qid = f.prompt("block a").await;
    f.wait_for("turn runs", |f| f.driver.ran.lock().unwrap().len() == 1)
        .await;
    f.prompt("next").await;

    let t = Instant::now();
    let (code, body) = f.post("turn/stop", json!({})).await;
    assert_eq!(code, 200, "{body}");
    assert!(t.elapsed() < Duration::from_secs(2));
    f.wait_idle().await;

    let page = f.page().await;
    let reply = last_reply(&page);
    assert_eq!(reply["kind"], "assistant", "{reply}");
    assert_eq!(reply["content"], "partial ");
    assert_eq!(reply["meta"]["status"], "stopped");
    assert_eq!(page["session"]["status"], "idle");
    let ev = f.last_queue_event();
    assert_eq!(ev["paused"], json!({"reason": "stopped", "prompt_id": qid}));
    // The queue holds: "next" does not run.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.driver.prompts(), vec!["block a"]);

    // Stop with nothing running is refused.
    assert_eq!(f.post("turn/stop", json!({})).await.0, 409);

    // Continue sends "continue" to the same CLI session, then the rest runs.
    let (code, body) = f.post("queue/resume", json!({"action": "continue"})).await;
    assert_eq!(code, 200, "{body}");
    f.wait_for("rest runs", |f| f.driver.ran.lock().unwrap().len() == 3)
        .await;
    let ran = f.driver.ran.lock().unwrap().clone();
    assert_eq!(ran[1], ("continue".into(), Some("native-1".into())));
    assert_eq!(ran[2].0, "next");
    f.wait_idle().await;
    assert!(f.last_queue_event()["paused"].is_null());
}

#[tokio::test]
async fn cancel_after_stop_drops_the_stopped_prompt_and_runs_the_rest() {
    let f = fixture().await;
    f.prompt("block a").await;
    f.wait_for("turn runs", |f| f.driver.ran.lock().unwrap().len() == 1)
        .await;
    f.prompt("next").await;
    assert_eq!(f.post("turn/stop", json!({})).await.0, 200);
    f.wait_idle().await;
    let (code, _) = f.post("queue/resume", json!({"action": "cancel"})).await;
    assert_eq!(code, 200);
    f.wait_for("rest runs", |f| f.driver.prompts() == ["block a", "next"])
        .await;
    f.wait_idle().await;
    assert!(f.last_queue_event()["paused"].is_null());
}

#[tokio::test]
async fn steer_interrupts_the_running_turn_and_runs_first_in_the_same_cli_session() {
    let f = fixture().await;
    f.prompt("block a").await;
    f.wait_for("turn runs", |f| f.driver.ran.lock().unwrap().len() == 1)
        .await;
    f.prompt("queued b").await;

    let (code, body) = f.post("turn/steer", json!({"prompt": "turn left"})).await;
    assert_eq!(code, 202, "{body}");
    f.wait_for("all run", |f| f.driver.ran.lock().unwrap().len() == 3)
        .await;
    let ran = f.driver.ran.lock().unwrap().clone();
    assert_eq!(ran[1], ("turn left".into(), Some("native-1".into())));
    assert_eq!(ran[2].0, "queued b");
    f.wait_idle().await;
    let page = f.page().await;
    let stopped: Vec<&Value> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["meta"]["status"] == "stopped")
        .collect();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["content"], "partial ");
    assert!(f.last_queue_event()["paused"].is_null());
}

#[tokio::test]
async fn steer_with_no_running_turn_runs_at_once() {
    let f = fixture().await;
    let (code, _) = f.post("turn/steer", json!({"prompt": "go"})).await;
    assert_eq!(code, 202);
    f.wait_for("steer runs", |f| f.driver.prompts() == ["go"])
        .await;
    let (code, _) = f.post("turn/steer", json!({"prompt": "  "})).await;
    assert_eq!(code, 400);
}

/// Runs "fail" then queues "next"; returns the failed prompt's id once paused.
async fn failed(f: &Fixture) -> i64 {
    let qid = f.prompt("fail x").await;
    f.wait_for("fail runs", |f| f.driver.prompts().len() == 1)
        .await;
    f.wait_idle().await;
    f.prompt("next").await;
    let ev = f.last_queue_event();
    assert_eq!(ev["paused"], json!({"reason": "failed", "prompt_id": qid}));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.driver.prompts(), vec!["fail x"]);
    qid
}

#[tokio::test]
async fn a_failed_turn_pauses_and_retry_reruns_it() {
    let f = fixture().await;
    failed(&f).await;
    let page = f.page().await;
    assert_eq!(last_reply(&page)["kind"], "error");
    // The paused prompt stays in the queue a reload shows.
    let (code, _) = f.post("queue/resume", json!({"action": "retry"})).await;
    assert_eq!(code, 200);
    // It fails again and pauses again: the rest still waits.
    f.wait_for("retried", |f| f.driver.prompts().len() == 2)
        .await;
    f.wait_idle().await;
    assert_eq!(f.driver.prompts(), vec!["fail x", "fail x"]);
    assert_eq!(f.last_queue_event()["paused"]["reason"], "failed");
}

#[tokio::test]
async fn resume_refuses_an_archived_session() {
    let f = fixture().await;
    failed(&f).await;
    f.sup.archive_session(&f.sid).unwrap();
    let (code, body) = f.post("queue/resume", json!({"action": "retry"})).await;
    assert_eq!(code, 409, "{body}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.driver.prompts(), vec!["fail x"]);
    let page = f.page().await;
    assert_eq!(page["session"]["status"], "archived");
}

#[tokio::test]
async fn a_paused_queue_does_not_show_as_working_in_the_sidebar() {
    let f = fixture().await;
    failed(&f).await;
    let activity = f.sup.store.turn_activity().unwrap();
    assert_eq!(activity[&f.sid].state, "error");

    f.post("queue/resume", json!({"action": "cancel"})).await;
    f.wait_idle().await;
    f.prompt("block a").await;
    f.wait_for("turn runs", |f| f.driver.prompts().len() == 3)
        .await;
    f.prompt("next").await;
    assert_eq!(f.post("turn/stop", json!({})).await.0, 200);
    f.wait_idle().await;
    let activity = f.sup.store.turn_activity().unwrap();
    assert_eq!(activity[&f.sid].state, "finished");
}

#[tokio::test]
async fn edit_replaces_the_failed_prompt_and_reruns_it() {
    let f = fixture().await;
    failed(&f).await;
    let (code, _) = f
        .post("queue/resume", json!({"action": "edit", "prompt": "fixed"}))
        .await;
    assert_eq!(code, 200);
    f.wait_for("rerun", |f| {
        f.driver.prompts() == ["fail x", "fixed", "next"]
    })
    .await;
    f.wait_idle().await;
    assert!(f.last_queue_event()["paused"].is_null());
}

#[tokio::test]
async fn cancel_after_failure_drops_it_and_continue_resumes_the_cli_session() {
    let f = fixture().await;
    failed(&f).await;
    assert_eq!(
        f.post("queue/resume", json!({"action": "cancel"})).await.0,
        200
    );
    f.wait_for("rest", |f| f.driver.prompts() == ["fail x", "next"])
        .await;
    f.wait_idle().await;

    f.prompt("fail y").await;
    f.wait_for("fail y runs", |f| f.driver.prompts().len() == 3)
        .await;
    f.wait_idle().await;
    assert_eq!(
        f.post("queue/resume", json!({"action": "continue"}))
            .await
            .0,
        200
    );
    f.wait_for("continue", |f| f.driver.ran.lock().unwrap().len() == 4)
        .await;
    let ran = f.driver.ran.lock().unwrap().clone();
    assert_eq!(ran[3], ("continue".into(), Some("native-3".into())));
}

#[tokio::test]
async fn bad_actions_are_refused() {
    let f = fixture().await;
    // Nothing is paused yet.
    assert_eq!(
        f.post("queue/resume", json!({"action": "retry"})).await.0,
        409
    );
    let qid = failed(&f).await;
    assert_eq!(f.last_queue_event()["paused"]["prompt_id"], qid);
    assert_eq!(
        f.post("queue/resume", json!({"action": "nope"})).await.0,
        400
    );
    assert_eq!(
        f.post("queue/resume", json!({"action": "edit", "prompt": ""}))
            .await
            .0,
        400
    );
    // Steer waits for a decision while the queue is paused.
    assert_eq!(f.post("turn/steer", json!({"prompt": "x"})).await.0, 409);
    assert_eq!(f.driver.prompts(), vec!["fail x"]);
}

/// Tells the test each time a turn returns.
struct NotifyDriver(Mutex<std::sync::mpsc::Sender<()>>);

impl ChatDriver for NotifyDriver {
    fn run_turn(
        &self,
        _session: &Session,
        _prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let _ = self.0.lock().unwrap().send(());
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

/// A prompt sent while the drain ends sees the turn slot still held and does
/// not start a drain itself: the ending drain must run it.
#[test]
fn a_prompt_sent_while_the_drain_ends_still_runs() {
    let (tx, rx) = std::sync::mpsc::channel();
    let sup = common::supervisor(Some(Arc::new(NotifyDriver(Mutex::new(tx)))));
    let sid = chat_session(&sup);
    let send = |i: u64| {
        let req = hived::chat::SendPromptRequest {
            prompt: format!("p{i}"),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        };
        let (_, started) = sup.submit_prompt(&sid, &req).unwrap();
        if started {
            let (sup, sid) = (sup.clone(), sid.clone());
            std::thread::spawn(move || sup.drain_session_queue(&sid).unwrap());
        }
    };
    send(0);
    for i in 1..300 {
        rx.recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("prompt p{} never ran", i - 1));
        // Sweep the gap across the end of the drain: the turn's bookkeeping,
        // the last empty pop and the freeing of the turn slot.
        let spin = Instant::now();
        while spin.elapsed() < Duration::from_micros((i * 7) % 400) {}
        send(i);
    }
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the last prompt never ran");
}

/// Steer interrupts only the turn that ran when it was sent: if that turn ends
/// first and the next prompt starts, the next prompt runs on.
#[test]
fn steer_does_not_interrupt_a_prompt_that_started_after_it() {
    let sup = common::supervisor(Some(Arc::new(ScriptedDriver::default())));
    let sid = chat_session(&sup);
    let req = |p: &str| hived::chat::SendPromptRequest {
        prompt: p.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    let store = &sup.store;
    let a = store.enqueue_prompt(&sid, &req("a")).unwrap();
    let b = store.enqueue_prompt(&sid, &req("b")).unwrap();
    assert_eq!(
        store.pop_next_queued_prompt(&sid).unwrap().unwrap().id,
        a.id
    );
    // The steer sees "a" running; then "a" ends and "b" starts.
    store.complete_queued_prompt(a.id).unwrap();
    assert_eq!(
        store.pop_next_queued_prompt(&sid).unwrap().unwrap().id,
        b.id
    );
    assert_eq!(
        store.mark_interrupt(&sid, "steering", Some(a.id)).unwrap(),
        None
    );
    assert_eq!(
        store.queued_status(b.id).unwrap().as_deref(),
        Some("running")
    );
}

fn ask(p: &str) -> hived::chat::SendPromptRequest {
    hived::chat::SendPromptRequest {
        prompt: p.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    }
}

/// The drain reads the stop mark and writes the end status in one step, so a
/// stop that arrives as the turn ends either stops it or finds nothing running.
#[test]
fn ending_a_turn_reads_the_stop_mark_and_writes_the_end_status_at_once() {
    let sup = common::supervisor(Some(Arc::new(ScriptedDriver::default())));
    let sid = chat_session(&sup);
    let store = &sup.store;
    for (mark, end, want) in [
        ("stopping", "done", "stopped"),
        ("steering", "failed", "done"),
        ("running", "failed", "failed"),
    ] {
        let q = store.enqueue_prompt(&sid, &ask("a")).unwrap();
        store.pop_next_queued_prompt(&sid).unwrap();
        if mark != "running" {
            store.mark_interrupt(&sid, mark, None).unwrap();
        }
        let got = store.finish_queued_prompt(q.id, end).unwrap();
        assert_eq!(got.as_deref(), Some(mark));
        assert_eq!(store.queued_status(q.id).unwrap().as_deref(), Some(want));
        store
            .resume_queue(&sid, &hived::chat::ResumeAction::Cancel)
            .ok();
    }
}

/// A client that loads the chat page after a restart sees the pause in it.
#[tokio::test]
async fn the_chat_page_shows_the_pause() {
    let f = fixture().await;
    let qid = failed(&f).await;
    let page = f.page().await;
    assert_eq!(
        page["paused"],
        json!({"reason": "failed", "prompt_id": qid})
    );
    f.post("queue/resume", json!({"action": "cancel"})).await;
    f.wait_idle().await;
    assert!(f.page().await["paused"].is_null());
}

/// A turn cut off by a daemon restart pauses the queue: it shows as failed,
/// or stopped if a stop was under way.
#[test]
fn a_restart_ends_turns_that_were_running() {
    let sup = common::supervisor(Some(Arc::new(ScriptedDriver::default())));
    let (a, b) = (chat_session(&sup), chat_session(&sup));
    let store = &sup.store;
    let qa = store.enqueue_prompt(&a, &ask("a")).unwrap();
    store.pop_next_queued_prompt(&a).unwrap();
    let qb = store.enqueue_prompt(&b, &ask("b")).unwrap();
    store.pop_next_queued_prompt(&b).unwrap();
    store.mark_interrupt(&b, "stopping", None).unwrap();

    sup.recover().unwrap();
    assert_eq!(
        store.queued_status(qa.id).unwrap().as_deref(),
        Some("failed")
    );
    assert_eq!(
        store.queued_status(qb.id).unwrap().as_deref(),
        Some("stopped")
    );
    assert_eq!(store.paused_prompt(&a).unwrap().unwrap().id, qa.id);
}

/// Reports each prompt it starts, then answers "ok" when the test says go; a cancel ends it.
struct HeldDriver {
    cancelled: std::sync::atomic::AtomicBool,
    started: Mutex<std::sync::mpsc::Sender<String>>,
    go: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl ChatDriver for HeldDriver {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        _: &str,
        _: &hived::chat::TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.started.lock().unwrap().send(prompt.into()).unwrap();
        let (rx, began) = (self.go.lock().unwrap(), Instant::now());
        let go = loop {
            match rx.recv_timeout(Duration::from_millis(10)) {
                Err(_) if !self.cancelled.load(SeqCst) && began.elapsed() < Duration::from_secs(10) => {}
                go => break go,
            }
        };
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: if go.is_ok() { 0 } else { 1 },
        }
    }

    fn cancel(&self, _: &Session) {
        self.cancelled.store(true, SeqCst);
    }
}

/// What the end of a turn leaves after `act` ran during it.
struct Ended {
    status: SessionStatus,
    /// The states clients were told after `act`.
    told: Vec<String>,
    /// How each prompt stands in the queue.
    prompts: Vec<String>,
    container_starts: usize,
}

/// Runs `prompts` in a new session and calls `act` during the turn of the first one.
fn act_in_turn(role: SessionRole, prompts: &[&str], act: impl Fn(&Supervisor, &str)) -> Ended {
    let wait = Duration::from_secs(10);
    let (started, on_start) = std::sync::mpsc::channel();
    let (go, on_go) = std::sync::mpsc::channel();
    let driver = HeldDriver { cancelled: false.into(), started: Mutex::new(started), go: Mutex::new(on_go) };
    let runtime = Arc::new(FakeRuntime::default());
    let store = Arc::new(Store::memory().unwrap());
    let sup = Supervisor::new(store, runtime.clone(), RestartPolicy::default());
    let sup = Arc::new(sup.with_chat_driver(Arc::new(driver)));
    let s = sup
        .start_session(StartSessionRequest {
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
        .unwrap();
    let ids: Vec<i64> =
        prompts.iter().map(|p| sup.store.enqueue_prompt(&s.id, &ask(p)).unwrap().id).collect();
    let drain = {
        let (sup, id) = (sup.clone(), s.id.clone());
        std::thread::spawn(move || sup.drain_session_queue(&id).unwrap())
    };
    assert_eq!(on_start.recv_timeout(wait).unwrap(), prompts[0]);
    act(&sup, &s.id);
    let (seen, _, _) = sup.events.subscribe(None, None);
    go.send(()).unwrap();
    // A prompt that runs after the first one: hived's supervision goes on meanwhile.
    while !drain.is_finished() {
        if on_start.recv_timeout(Duration::from_millis(10)).is_ok() {
            sup.tick().unwrap();
            go.send(()).unwrap();
        }
    }
    drain.join().unwrap();
    sup.tick().unwrap();
    let (_, start, _) = sup.events.subscribe(Some(seen), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else { panic!("expected replay") };
    Ended {
        status: sup.store.get_session(&s.id).unwrap().unwrap().status,
        told: (events.iter())
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .filter(|e| e["type"] == "session_status")
            .map(|e| e["status"].as_str().unwrap().to_string())
            .collect(),
        prompts: ids.iter().map(|i| sup.store.queued_status(*i).unwrap().unwrap()).collect(),
        container_starts: runtime.start_count(&s.container),
    }
}

type Act = fn(&Supervisor, &str);

const HALTS: [(SessionStatus, Act); 3] = [
    (SessionStatus::Stopped, |sup, id| drop(sup.stop_session(id, "user").unwrap())),
    (SessionStatus::Sleeping, |sup, id| drop(sup.sleep_session(id, "user").unwrap())),
    (SessionStatus::Archived, |sup, id| drop(sup.archive_session(id).unwrap())),
];

#[test]
fn a_session_halted_during_a_turn_keeps_its_state_after_the_turn() {
    for role in [SessionRole::Chat, SessionRole::Worker] {
        for (want, act) in HALTS {
            let end = act_in_turn(role, &["one"], act);
            assert_eq!((end.status, end.told), (want, vec![]), "{role:?}");
            // Stop and Archive of a chat end its turn; a role's turn ends with its container.
            let ends = role == SessionRole::Chat && want != SessionStatus::Sleeping;
            assert_eq!(end.prompts, [if ends { "stopped" } else { "done" }], "{role:?} {want:?}");
        }
    }
}

/// The next prompt would mark the session as running, and hived starts the container of
/// a running role again: the queue pauses, as after Stop.
#[test]
fn a_session_halted_during_a_turn_runs_no_queued_prompt_and_starts_no_container() {
    for (want, act) in HALTS {
        let end = act_in_turn(SessionRole::Worker, &["one", "two"], act);
        assert_eq!(end.prompts, ["stopped", "queued"], "{want:?}");
        assert_eq!((end.status, end.container_starts), (want, 1));
    }
}

#[test]
fn a_normal_turn_ends_idle_and_tells_clients() {
    for role in [SessionRole::Chat, SessionRole::Worker] {
        let end = act_in_turn(role, &["one", "two"], |_, _| {});
        assert_eq!(end.status, SessionStatus::Idle);
        assert_eq!(end.told, ["idle", "running", "idle"]);
        assert_eq!(end.prompts, ["done", "done"]);
    }
}

/// A sleep or archive that lands after a prompt is queued and before drain starts
/// must not be overwritten to running/idle, run the turn, or restart a role container.
#[test]
fn a_session_slept_or_archived_before_drain_runs_no_turn() {
    for role in [SessionRole::Chat, SessionRole::Worker] {
        for (want, act) in &HALTS[1..] {
            let (started, on_start) = std::sync::mpsc::channel();
            let (_go, on_go) = std::sync::mpsc::channel();
            let driver = HeldDriver { cancelled: false.into(), started: Mutex::new(started), go: Mutex::new(on_go) };
            let runtime = Arc::new(FakeRuntime::default());
            let store = Arc::new(Store::memory().unwrap());
            let sup = Supervisor::new(store, runtime.clone(), RestartPolicy::default());
            let sup = Arc::new(sup.with_chat_driver(Arc::new(driver)));
            let s = sup
                .start_session(StartSessionRequest {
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
                .unwrap();
            let qid = sup.store.enqueue_prompt(&s.id, &ask("one")).unwrap().id;
            act(&sup, &s.id);
            let (seen, _, _) = sup.events.subscribe(None, None);
            assert_eq!(sup.drain_session_queue(&s.id).unwrap(), 0);
            sup.tick().unwrap();
            assert!(on_start.try_recv().is_err(), "driver must not run for {role:?}/{want:?}");
            assert_eq!(sup.store.get_session(&s.id).unwrap().unwrap().status, *want);
            assert_eq!(sup.store.queued_status(qid).unwrap().as_deref(), Some("stopped"));
            assert!(sup.store.list_chat_messages(&s.id).unwrap().is_empty());
            assert_eq!(runtime.start_count(&s.container), if role == SessionRole::Chat { 0 } else { 1 });
            let (_, start, _) = sup.events.subscribe(Some(seen), Some(sup.events.boot_id()));
            let Start::Replay(events) = start else { panic!("expected replay") };
            let status_events: Vec<_> = events
                .iter()
                .map(|e| serde_json::from_str::<Value>(e).unwrap())
                .filter(|e| e["type"] == "session_status")
                .collect();
            assert!(status_events.is_empty(), "unexpected status events: {status_events:?}");
        }
    }
}
