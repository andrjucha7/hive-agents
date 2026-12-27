//! M6 S9a: the inbox mirrors approvals and failures over HTTP; answering
//! stays on the approval and queue routes.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::events::{EventHub, LIVE_CAPACITY, REPLAY_CAPACITY, Start};
use hived::inbox::recorder::{self, Recorder};
use hived::inbox::{Inbox, NewItem};
use hived::permissions::approvals::{Answer, ApprovalHub};
use hived::store::{Session, SessionRole, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Every turn fails.
struct FailingDriver;

impl ChatDriver for FailingDriver {
    fn run_turn(
        &self,
        _session: &Session,
        _prompt: &str,
        _cli: &str,
        _opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        TurnOutput {
            assistant_text: "the CLI crashed".into(),
            native_session_id: None,
            exit_code: 1,
        }
    }
}

async fn http(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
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

fn chat_session(sup: &Supervisor) -> Session {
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
}

/// The items of `GET path` once `done` holds for them, waiting up to 3 s.
async fn wait_items(addr: SocketAddr, path: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (code, body) = http(addr, "GET", path, None).await;
        assert_eq!(code, 200, "{body}");
        let items = body["items"].as_array().cloned().unwrap_or_default();
        if done(&items) {
            return items;
        }
        assert!(Instant::now() < deadline, "{path}: {items:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The `inbox_changed` items a client replaying from seq 0 sees.
fn inbox_events(sup: &Supervisor) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|t| serde_json::from_str::<Value>(t).unwrap())
        .filter(|e| e["type"] == "inbox_changed")
        .map(|e| e["item"].clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_an_approval_resolves_its_inbox_item() {
    let sup = common::supervisor(None);
    recorder::spawn(sup.store.clone(), sup.events.clone());
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup);
    let (hub, s2) = (sup.approvals.clone(), s.clone());
    let t =
        std::thread::spawn(move || hub.decide(&s2, "Bash", json!({"command": "ls -la"}), "ask"));

    let open = wait_items(addr, "/api/inbox?status=open&kind=approval", |i| {
        i.len() == 1
    })
    .await;
    assert_eq!(open[0]["session_id"], json!(s.id));
    assert_eq!(open[0]["project"], "demo");
    assert_eq!(open[0]["body"], "ls -la");
    let approval_id = open[0]["source_id"].as_str().unwrap().to_string();

    let path = format!("/api/approvals/{approval_id}");
    let (code, _) = http(addr, "POST", &path, Some(json!({"decision": "allow"}))).await;
    assert_eq!(code, 200);
    tokio::task::spawn_blocking(move || t.join().unwrap())
        .await
        .unwrap();
    let done = wait_items(addr, "/api/inbox?status=resolved", |i| i.len() == 1).await;
    assert_eq!(done[0]["id"], open[0]["id"]);
    assert!(done[0]["resolved_at"].is_i64());

    let changes: Vec<Value> = inbox_events(&sup)
        .iter()
        .map(|i| i["status"].clone())
        .collect();
    assert_eq!(changes, vec![json!("open"), json!("resolved")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_turn_opens_a_failure_and_cancel_resolves_it() {
    let sup = common::supervisor(Some(Arc::new(FailingDriver)));
    recorder::spawn(sup.store.clone(), sup.events.clone());
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup);
    let (code, body) = http(
        addr,
        "POST",
        &format!("/api/sessions/{}/prompt", s.id),
        Some(json!({"prompt": "hi"})),
    )
    .await;
    assert_eq!(code, 202, "{body}");

    let open = wait_items(addr, "/api/inbox?status=open&kind=failure", |i| {
        i.len() == 1
    })
    .await;
    assert_eq!(open[0]["source"], "turn");
    assert_eq!(open[0]["title"], "Turn failed in demo");
    assert_eq!(open[0]["body"], "the CLI crashed");

    let path = format!("/api/sessions/{}/queue/resume", s.id);
    let (code, body) = http(addr, "POST", &path, Some(json!({"action": "cancel"}))).await;
    assert_eq!(code, 200, "{body}");
    wait_items(addr, "/api/inbox?status=open", |i| i.is_empty()).await;
    let done = wait_items(addr, "/api/inbox?status=resolved", |i| i.len() == 1).await;
    assert_eq!(done[0]["id"], open[0]["id"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn dismiss_ends_an_open_item_newest_first() {
    let sup = common::supervisor(None);
    recorder::spawn(sup.store.clone(), sup.events.clone());
    let addr = serve(sup.clone()).await;
    sup.events
        .publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": "r"}));
    wait_items(addr, "/api/inbox", |i| i.len() == 1).await;
    sup.events
        .publish(json!({"type": "usage_alert", "id": "u1", "message": "near the limit"}));
    let all = wait_items(addr, "/api/inbox?status=open&kind=", |i| i.len() == 2).await;
    assert_eq!(all[0]["source"], "usage");
    assert_eq!(all[1]["source"], "loop");

    let id = all[1]["id"].as_i64().unwrap();
    let (code, body) = http(addr, "POST", &format!("/api/inbox/{id}/dismiss"), None).await;
    assert_eq!(
        (code, body["item"]["status"].clone()),
        (200, json!("dismissed"))
    );
    let (code, _) = http(addr, "POST", &format!("/api/inbox/{id}/dismiss"), None).await;
    assert_eq!(code, 409);
    let (code, _) = http(addr, "POST", "/api/inbox/9999/dismiss", None).await;
    assert_eq!(code, 404);
    wait_items(addr, "/api/inbox?status=open", |i| i.len() == 1).await;
    let last = inbox_events(&sup).last().cloned().unwrap();
    assert_eq!(
        (last["id"].as_i64(), last["status"].clone()),
        (Some(id), json!("dismissed"))
    );
}

// The inbox table.

fn new_inbox() -> Inbox {
    Inbox::new(
        Arc::new(Store::memory().unwrap()),
        Arc::new(EventHub::new()),
    )
}

fn item(source: &str, id: &str, once: bool) -> NewItem {
    NewItem {
        kind: "failure".into(),
        source: source.into(),
        source_id: id.into(),
        session_id: Some("s1".into()),
        title: "t".into(),
        once,
        ..Default::default()
    }
}

#[test]
fn the_table_keeps_items_newest_first_and_a_source_once() {
    let inbox = new_inbox();
    let a = inbox.record(item("turn", "1", true)).unwrap().unwrap();
    assert_eq!((a.status.as_str(), a.resolved_at), ("open", None));
    let b = inbox.record(item("loop", "L", false)).unwrap().unwrap();
    assert!(inbox.record(item("turn", "1", true)).unwrap().is_none());
    assert!(inbox.record(item("loop", "L", false)).unwrap().is_none());
    let ids: Vec<i64> = inbox
        .list(None, None)
        .unwrap()
        .iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(ids, vec![b.id, a.id]);

    // Once resolved, a `once` source stays recorded; a loop may pause again.
    inbox.resolve_source("turn", "1").unwrap();
    inbox.resolve_source("loop", "L").unwrap();
    assert!(inbox.record(item("turn", "1", true)).unwrap().is_none());
    assert!(inbox.record(item("loop", "L", false)).unwrap().is_some());
    assert_eq!(
        inbox.list(Some("resolved"), Some("failure")).unwrap().len(),
        2
    );
}

#[test]
fn dismiss_ends_only_an_open_item() {
    let inbox = new_inbox();
    let a = inbox.record(item("turn", "1", true)).unwrap().unwrap();
    assert_eq!(inbox.dismiss(a.id).unwrap().unwrap().status, "dismissed");
    assert!(inbox.dismiss(a.id).unwrap().is_none());
    assert!(inbox.dismiss(999).unwrap().is_none());
    assert!(inbox.list(Some("open"), None).unwrap().is_empty());
}

// The recorder, driven with pump() in place of its thread.

fn setup() -> (Arc<Store>, Arc<EventHub>, Recorder) {
    let store = Arc::new(Store::memory().unwrap());
    let events = Arc::new(EventHub::new());
    // The approvals table, as the approval hub creates it.
    ApprovalHub::new(store.clone(), events.clone());
    let rec = Recorder::new(store.clone(), events.clone());
    (store, events, rec)
}

fn approval(id: &str, tool: &str) -> Value {
    json!({"id": id, "session_id": "s1", "turn": 1, "tool": tool, "category": "shell",
           "input": {"command": "make test"}, "status": "pending"})
}

/// (kind, source, source_id, status) of every item, newest first.
fn items(rec: &Recorder) -> Vec<(String, String, String, String)> {
    let list = rec.inbox().list(None, None).unwrap();
    list.into_iter()
        .map(|i| (i.kind, i.source, i.source_id, i.status))
        .collect()
}

fn it(kind: &str, source: &str, id: &str, status: &str) -> (String, String, String, String) {
    (kind.into(), source.into(), id.into(), status.into())
}

#[test]
fn an_approval_request_opens_an_item_and_its_answer_resolves_it() {
    let (_, ev, mut rec) = setup();
    ev.publish(json!({"type": "approval_requested", "approval": approval("a1", "Bash")}));
    rec.pump();
    assert_eq!(items(&rec), vec![it("approval", "approval", "a1", "open")]);
    let item = &rec.inbox().list(None, None).unwrap()[0];
    assert_eq!(item.session_id.as_deref(), Some("s1"));
    assert!(item.title.contains("Bash"), "{}", item.title);

    ev.publish(json!({"type": "approval_resolved", "approval": approval("a1", "Bash")}));
    rec.pump();
    assert_eq!(
        items(&rec),
        vec![it("approval", "approval", "a1", "resolved")]
    );
}

#[test]
fn ask_user_question_is_a_question() {
    let (_, ev, mut rec) = setup();
    let mut a = approval("q1", "AskUserQuestion");
    a["input"] = json!({"questions": [{"question": "Which port?"}]});
    ev.publish(json!({"type": "approval_requested", "approval": a}));
    rec.pump();
    assert_eq!(items(&rec), vec![it("question", "approval", "q1", "open")]);
    assert_eq!(
        rec.inbox().list(None, None).unwrap()[0].title,
        "Which port?"
    );
}

#[test]
fn a_failed_turn_is_a_failure_until_its_queue_resumes() {
    let (_, ev, mut rec) = setup();
    let msg = json!({"id": 7, "session_id": "s1", "turn": 2, "role": "assistant",
                     "kind": "error", "content": "boom", "meta": null, "ts": 0});
    ev.publish(json!({"type": "chat_message", "message": msg}));
    let ok = json!({"id": 8, "session_id": "s1", "role": "assistant", "kind": "assistant"});
    ev.publish(json!({"type": "chat_message", "message": ok}));
    let paused = json!({"reason": "failed", "prompt_id": 2});
    ev.publish(json!({"type": "queue_changed", "session_id": "s1", "items": [], "paused": paused}));
    rec.pump();
    assert_eq!(items(&rec), vec![it("failure", "turn", "7", "open")]);
    let item = &rec.inbox().list(None, None).unwrap()[0];
    assert_eq!(item.title, "Turn failed in s1");
    assert_eq!(item.body, "boom");

    // Another session's queue does not resolve it; its own does.
    ev.publish(json!({"type": "queue_changed", "session_id": "s2", "items": [], "paused": null}));
    rec.pump();
    assert_eq!(items(&rec)[0].3, "open");
    ev.publish(json!({"type": "queue_changed", "session_id": "s1", "items": [], "paused": null}));
    rec.pump();
    assert_eq!(items(&rec), vec![it("failure", "turn", "7", "resolved")]);
}

#[test]
fn a_loop_pause_is_a_failure() {
    let (_, ev, mut rec) = setup();
    ev.publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": "3 failures"}));
    rec.pump();
    assert_eq!(items(&rec), vec![it("failure", "loop", "L1", "open")]);
    assert_eq!(rec.inbox().list(None, None).unwrap()[0].body, "3 failures");
}

#[test]
fn a_usage_alert_is_a_failure_from_usage() {
    let (_, ev, mut rec) = setup();
    ev.publish(
        json!({"type": "usage_alert", "id": "claude-5h", "cli": "claude",
                      "message": "claude is at 90% of its 5-hour limit"}),
    );
    rec.pump();
    assert_eq!(
        items(&rec),
        vec![it("failure", "usage", "claude-5h", "open")]
    );
    let item = &rec.inbox().list(None, None).unwrap()[0];
    assert_eq!(item.title, "claude is at 90% of its 5-hour limit");
}

/// The body recorded for each kind of failure whose error text is `text`.
fn failure_bodies(text: &str) -> Vec<String> {
    let (_, ev, mut rec) = setup();
    let msg = json!({"id": 7, "session_id": "s1", "kind": "error", "content": text});
    ev.publish(json!({"type": "chat_message", "message": msg}));
    ev.publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": text}));
    ev.publish(json!({"type": "usage_alert", "id": "u1", "message": "low", "detail": text}));
    rec.pump();
    let list = rec.inbox().list(None, Some("failure")).unwrap();
    assert_eq!(list.len(), 3);
    list.into_iter().map(|i| i.body).collect()
}

#[test]
fn a_long_failure_keeps_the_end_of_its_error() {
    // Multi-byte text: the cut counts characters, not bytes.
    let end = "é".repeat(1995) + "cause";
    for body in failure_bodies(&format!("start{end}")) {
        assert_eq!(body, format!("…{end}"));
    }
}

#[test]
fn a_failure_of_2000_characters_stays_as_it_is() {
    let text = "é".repeat(2000);
    for body in failure_bodies(&text) {
        assert_eq!(body, text);
    }
}

#[test]
fn a_long_approval_keeps_the_start_of_its_command() {
    let (_, ev, mut rec) = setup();
    let mut a = approval("a1", "Bash");
    a["input"] = json!({"command": format!("{}end", "x".repeat(2000))});
    ev.publish(json!({"type": "approval_requested", "approval": a}));
    rec.pump();
    assert_eq!(
        rec.inbox().list(None, None).unwrap()[0].body,
        "x".repeat(2000)
    );
}

#[test]
fn the_same_source_is_never_recorded_twice() {
    let (_, ev, mut rec) = setup();
    let req = json!({"type": "approval_requested", "approval": approval("a1", "Bash")});
    ev.publish(req.clone());
    ev.publish(req.clone());
    ev.publish(json!({"type": "approval_resolved", "approval": approval("a1", "Bash")}));
    ev.publish(req);
    let msg = json!({"id": 7, "session_id": "s1", "kind": "error", "content": "x"});
    ev.publish(json!({"type": "chat_message", "message": msg.clone()}));
    ev.publish(json!({"type": "chat_message", "message": msg}));
    ev.publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": "r"}));
    ev.publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": "r"}));
    rec.pump();
    assert_eq!(rec.inbox().list(None, None).unwrap().len(), 3);
}

#[test]
fn a_recorder_past_the_live_buffer_catches_up_with_since() {
    let (_, ev, mut rec) = setup();
    ev.publish(json!({"type": "approval_requested", "approval": approval("a1", "Bash")}));
    for _ in 0..LIVE_CAPACITY + 10 {
        ev.publish(json!({"type": "noise"}));
    }
    ev.publish(json!({"type": "loop_paused", "loop_id": "L1", "reason": "r"}));
    rec.pump();
    assert_eq!(
        items(&rec),
        vec![
            it("failure", "loop", "L1", "open"),
            it("approval", "approval", "a1", "open")
        ]
    );
    assert_eq!(rec.last_seq(), ev.last_seq());
}

/// Asks for `cmd` on a thread, as a turn does, and returns the pending approval's id.
fn pending(hub: &Arc<ApprovalHub>, cmd: &str) -> String {
    let (hub2, cmd2) = (hub.clone(), cmd.to_string());
    let s: Session = serde_json::from_value(json!({
        "id": "s1", "project": "demo", "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap();
    std::thread::spawn(move || hub2.decide(&s, "Bash", json!({"command": cmd2}), "ask"));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let list = hub.list(Some("pending"), None).unwrap();
        if let Some(a) = list.iter().find(|a| a.input["command"] == cmd) {
            return a.id.clone();
        }
        assert!(Instant::now() < deadline, "no pending approval");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn resync_rebuilds_the_open_approvals_from_their_table() {
    let (store, ev, mut rec) = setup();
    let hub = Arc::new(ApprovalHub::new(store, ev.clone()));
    let gone = pending(&hub, "one");
    rec.pump();
    // Past the replay buffer: the answer of `gone` and the request of `a2` are lost.
    hub.answer(&gone, &Answer::new("allow", None)).unwrap();
    let a2 = pending(&hub, "two");
    for _ in 0..REPLAY_CAPACITY + 10 {
        ev.publish(json!({"type": "noise"}));
    }
    rec.pump();
    let mut got = items(&rec);
    got.sort();
    let mut want = vec![
        it("approval", "approval", &a2, "open"),
        it("approval", "approval", &gone, "resolved"),
    ];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(rec.last_seq(), ev.last_seq());
}

#[test]
fn a_new_recorder_records_the_approvals_already_pending() {
    let (store, ev, _) = setup();
    let hub = Arc::new(ApprovalHub::new(store.clone(), ev.clone()));
    let a1 = pending(&hub, "one");
    let rec = Recorder::new(store, ev);
    assert_eq!(items(&rec), vec![it("approval", "approval", &a1, "open")]);
}

/// Adds session `id` with its queue paused by a failed turn.
fn paused_session(store: &Store, id: &str) {
    let s: Session = serde_json::from_value(json!({
        "id": id, "project": "demo", "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap();
    store.insert_session(&s).unwrap();
    let req = serde_json::from_value(json!({"prompt": "hi"})).unwrap();
    store.enqueue_prompt(id, &req).unwrap();
    let p = store.pop_next_queued_prompt(id).unwrap().unwrap();
    store.finish_queued_prompt(p.id, "failed").unwrap();
}

#[test]
fn resync_resolves_the_turn_failures_whose_queue_is_no_longer_paused() {
    let (store, ev, mut rec) = setup();
    paused_session(&store, "s2");
    for sid in ["s1", "s2"] {
        let msg = json!({"id": sid, "session_id": sid, "kind": "error", "content": "boom"});
        ev.publish(json!({"type": "chat_message", "message": msg}));
    }
    rec.pump();
    // Past the replay buffer: s1's queue was resumed in the gap; s2's is still paused.
    for _ in 0..REPLAY_CAPACITY + 10 {
        ev.publish(json!({"type": "noise"}));
    }
    rec.pump();
    let mut got = items(&rec);
    got.sort();
    let want = vec![
        it("failure", "turn", "s1", "resolved"),
        it("failure", "turn", "s2", "open"),
    ];
    assert_eq!(got, want);
}

#[test]
fn a_message_names_the_session_as_the_sidebar_does() {
    let (store, ev, mut rec) = setup();
    let base = chat_session(&common::supervisor(None));
    let id = "0b9f6c1e-52d4-4a53-9d0e-6f1f5b1f7a10";
    let long = "word ".repeat(40);
    let cut = format!("{}…", &"word ".repeat(12)[..59]);
    let cases = [
        (SessionRole::Chat, None, "demo", "demo"),
        (SessionRole::Chat, Some("Fix login"), "demo", "Fix login"),
        (SessionRole::Chat, Some(""), "demo", "demo"),
        (SessionRole::Worker, Some("m1"), "demo", "Worker · m1"),
        (SessionRole::Queen, None, "demo", "Queen · demo"),
        // Text of the user: one line, limited length.
        (SessionRole::Chat, Some(" two\n\tlines\u{2028}\u{202e}x\u{0} "), "demo", "two lines x"),
        (SessionRole::Chat, Some(long.as_str()), "demo", cut.as_str()),
        // No name at all.
        (SessionRole::Chat, None, "", "0b9f6c1e"),
        (SessionRole::Chat, Some(" \n"), " ", "0b9f6c1e"),
    ];
    for (n, (role, slice, project, want)) in cases.into_iter().enumerate() {
        let sid = if want == "0b9f6c1e" { format!("{id}{n}") } else { format!("s{n}") };
        let mut s = base.clone();
        (s.id, s.role, s.slice, s.project) =
            (sid.clone(), role, slice.map(str::to_string), project.into());
        store.insert_session(&s).unwrap();
        let msg = json!({"id": n, "session_id": sid, "role": "assistant", "kind": "error", "content": "boom"});
        ev.publish(json!({"type": "chat_message", "message": msg}));
        let mut a = approval(&format!("a{n}"), "Bash");
        a["session_id"] = json!(sid);
        ev.publish(json!({"type": "approval_requested", "approval": a}));
        rec.pump();
        let titles: Vec<_> = (rec.inbox().list(None, None).unwrap().into_iter())
            .filter(|i| i.session_id.as_deref() == Some(&sid))
            .map(|i| i.title)
            .collect();
        assert_eq!(titles, [format!("Allow Bash in {want}?"), format!("Turn failed in {want}")]);
    }
}
