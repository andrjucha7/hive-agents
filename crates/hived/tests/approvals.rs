//! M6 S3c: the approval hub, tested with a fake caller in place of the CLI.

use hived::events::{EventHub, Start};
use hived::permissions::CreateGrant;
use hived::permissions::approvals::{Answer, ApprovalError, ApprovalHub, Decision};
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn session(id: &str, project: &str) -> Session {
    serde_json::from_value(json!({
        "id": id, "project": project, "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

fn hub() -> (Arc<Store>, Arc<EventHub>, Arc<ApprovalHub>) {
    let store = Arc::new(Store::memory().unwrap());
    let events = Arc::new(EventHub::new());
    let hub = Arc::new(ApprovalHub::new(store.clone(), events.clone()));
    (store, events, hub)
}

fn bash(cmd: &str) -> Value {
    json!({ "command": cmd })
}

fn allow(input: Value) -> Decision {
    Decision::Allow {
        updated_input: input,
    }
}

fn deny(msg: &str) -> Decision {
    Decision::Deny {
        message: msg.into(),
    }
}

/// Every row the hub stored for `sid`, as (status, decided_by).
fn rows(hub: &ApprovalHub, sid: &str) -> Vec<(String, String)> {
    hub.list(None, Some(sid))
        .unwrap()
        .into_iter()
        .map(|a| (a.status, a.decided_by.unwrap_or_default()))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

/// Runs `decide` on a thread, as the turn thread does.
fn ask(hub: &Arc<ApprovalHub>, s: &Session, tool: &str, input: Value) -> JoinHandle<Decision> {
    let (hub, s, tool) = (hub.clone(), s.clone(), tool.to_string());
    std::thread::spawn(move || hub.decide(&s, &tool, input, "ask"))
}

/// The id of the one pending approval of `sid`, waiting up to 2 s for it.
fn pending_id(hub: &ApprovalHub, sid: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let open = hub.list(Some("pending"), Some(sid)).unwrap();
        if let Some(a) = open.first() {
            return a.id.clone();
        }
        assert!(Instant::now() < deadline, "no pending approval");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn event_types(events: &EventHub) -> Vec<Value> {
    let (_, start, _) = events.subscribe(Some(0), Some(events.boot_id()));
    let Start::Replay(list) = start else {
        panic!("expected replay")
    };
    list.iter()
        .map(|e| serde_json::from_str(e).unwrap())
        .collect()
}

#[test]
fn full_mode_allows_without_a_card_and_records_why() {
    let (_, _, hub) = hub();
    let s = session("s1", "demo");
    assert_eq!(
        hub.decide(&s, "Bash", bash("rm -r x"), "full"),
        allow(bash("rm -r x"))
    );
    assert_eq!(rows(&hub, "s1"), vec![pair("allowed", "full_mode")]);
}

#[test]
fn a_deny_rule_wins_even_in_full_mode() {
    let (store, _, hub) = hub();
    store
        .set_permission("project", "demo", "shell", Some("deny"))
        .unwrap();
    let s = session("s1", "demo");
    let d = hub.decide(&s, "Bash", bash("ls"), "full");
    assert!(matches!(d, Decision::Deny { .. }), "{d:?}");
    assert_eq!(rows(&hub, "s1"), vec![pair("denied", "rule")]);
}

#[test]
fn an_allow_rule_allows_without_a_card() {
    let (store, _, hub) = hub();
    store
        .set_permission("project", "demo", "read", Some("allow"))
        .unwrap();
    let s = session("s1", "demo");
    let input = json!({ "file_path": "/w/a.rs" });
    assert_eq!(hub.decide(&s, "Read", input.clone(), "ask"), allow(input));
    assert_eq!(rows(&hub, "s1"), vec![pair("allowed", "rule")]);
}

/// M6-R21: Ask mode ignores allow values that come only from the defaults.
#[test]
fn ask_mode_asks_over_a_default_allow_but_other_modes_keep_it() {
    let (_, _, hub) = hub();
    let s = session("s1", "demo");
    let input = json!({ "file_path": "/w/a.rs" });
    assert_eq!(
        hub.decide(&s, "Edit", input.clone(), "auto_edit"),
        allow(input.clone())
    );
    let waiting = ask(&hub, &s, "Edit", input.clone());
    let id = pending_id(&hub, "s1");
    hub.answer(&id, &Answer::new("allow", None)).unwrap();
    assert_eq!(waiting.join().unwrap(), allow(input));
}

#[test]
fn an_active_grant_turns_an_ask_into_allow_but_never_beats_deny() {
    let (store, _, hub) = hub();
    let s = session("s1", "demo");
    store
        .create_grant(&CreateGrant {
            scope: "session".into(),
            scope_id: "s1".into(),
            tool: "Bash".into(),
            pattern: "git status*".into(),
        })
        .unwrap();
    assert_eq!(
        hub.decide(&s, "Bash", bash("git status --short"), "ask"),
        allow(bash("git status --short"))
    );
    assert_eq!(rows(&hub, "s1")[0].0, "allowed");
    assert!(rows(&hub, "s1")[0].1.starts_with("grant:"));

    store
        .set_permission("session", "s1", "shell", Some("deny"))
        .unwrap();
    let d = hub.decide(&s, "Bash", bash("git status"), "ask");
    assert!(matches!(d, Decision::Deny { .. }), "{d:?}");
}

#[test]
fn an_ask_waits_for_the_answer_and_publishes_both_events() {
    let (_, events, hub) = hub();
    let s = session("s1", "demo");
    let t = ask(&hub, &s, "Bash", bash("make"));
    let id = pending_id(&hub, "s1");
    let a = hub
        .answer(&id, &Answer::new("deny", Some("not now")))
        .unwrap();
    assert_eq!(a.status, "denied");
    assert_eq!(t.join().unwrap(), deny("not now"));

    let types: Vec<Value> = event_types(&events)
        .into_iter()
        .map(|e| e["type"].clone())
        .collect();
    assert_eq!(
        types,
        vec![json!("approval_requested"), json!("approval_resolved")]
    );
}

#[test]
fn a_second_answer_is_a_conflict() {
    let (_, _, hub) = hub();
    let s = session("s1", "demo");
    let t = ask(&hub, &s, "Bash", bash("make"));
    let id = pending_id(&hub, "s1");
    hub.answer(&id, &Answer::new("allow", None)).unwrap();
    assert_eq!(t.join().unwrap(), allow(bash("make")));
    assert!(matches!(
        hub.answer(&id, &Answer::new("deny", None)),
        Err(ApprovalError::Conflict(_))
    ));
    assert!(matches!(
        hub.answer("nope", &Answer::new("deny", None)),
        Err(ApprovalError::NotFound(_))
    ));
}

#[test]
fn stop_cancels_pending_approvals_of_the_session() {
    let (_, events, hub) = hub();
    let s = session("s1", "demo");
    let t = ask(&hub, &s, "WebFetch", json!({ "url": "https://x.test" }));
    pending_id(&hub, "s1");
    assert_eq!(hub.cancel_session("s1"), 1);
    assert_eq!(t.join().unwrap(), deny("stopped by user"));
    assert_eq!(rows(&hub, "s1"), vec![pair("cancelled", "stop")]);
    let last = event_types(&events).pop().unwrap();
    assert_eq!(last["type"], "approval_resolved");
    assert_eq!(last["approval"]["status"], "cancelled");
}

#[test]
fn a_pending_approval_expires_and_denies() {
    let store = Arc::new(Store::memory().unwrap());
    let events = Arc::new(EventHub::new());
    let hub =
        Arc::new(ApprovalHub::new(store, events.clone()).with_timeout(Duration::from_millis(200)));
    let s = session("s1", "demo");
    let started = Instant::now();
    let d = hub.decide(&s, "Bash", bash("make"), "ask");
    assert!(matches!(d, Decision::Deny { .. }), "{d:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(rows(&hub, "s1"), vec![pair("expired", "timeout")]);
    let last = event_types(&events).pop().unwrap();
    assert_eq!(last["type"], "approval_resolved");
    assert_eq!(last["approval"]["status"], "expired");
}

#[test]
fn rows_left_pending_by_a_restart_expire_at_boot() {
    let (store, events, hub) = hub();
    let s = session("s1", "demo");
    let _blocked = ask(&hub, &s, "Bash", bash("make"));
    pending_id(&hub, "s1");
    // A new daemon on the same database.
    let after = ApprovalHub::new(store, events);
    assert_eq!(after.expire_left_pending().unwrap(), 1);
    assert_eq!(rows(&after, "s1"), vec![pair("expired", "restart")]);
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

fn chat_session(sup: &Supervisor, project: &str) -> Session {
    sup.start_session(StartSessionRequest {
        project: project.into(),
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

#[tokio::test(flavor = "multi_thread")]
async fn the_api_lists_and_answers_a_blocked_decide_within_a_second() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup, "demo");
    let t = ask(&sup.approvals, &s, "Bash", bash("make test"));
    let id = pending_id(&sup.approvals, &s.id);

    let (code, body) = http(
        addr,
        "GET",
        &format!("/api/approvals?status=pending&session_id={}", s.id),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(body["approvals"][0]["id"], json!(id));
    assert_eq!(body["approvals"][0]["input"], bash("make test"));
    assert_eq!(body["approvals"][0]["category"], "shell");

    let posted = Instant::now();
    let path = format!("/api/approvals/{id}");
    let (code, body) = http(addr, "POST", &path, Some(json!({"decision": "allow"}))).await;
    assert_eq!(code, 200, "{body}");
    let d = tokio::task::spawn_blocking(move || t.join().unwrap())
        .await
        .unwrap();
    assert!(posted.elapsed() < Duration::from_secs(1));
    assert_eq!(d, allow(bash("make test")));

    let (code, _) = http(addr, "POST", &path, Some(json!({"decision": "deny"}))).await;
    assert_eq!(code, 409);
    let (code, _) = http(
        addr,
        "POST",
        "/api/approvals/x",
        Some(json!({"decision": "maybe"})),
    )
    .await;
    assert_eq!(code, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn always_creates_a_narrow_grant_the_next_call_matches() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup, "demo");
    let hub = sup.approvals.clone();

    let t = ask(&hub, &s, "Bash", bash("cargo test -p hived"));
    let id = pending_id(&hub, &s.id);
    let body = json!({"decision": "always"});
    let (code, _) = http(addr, "POST", &format!("/api/approvals/{id}"), Some(body)).await;
    assert_eq!(code, 200);
    t.join().unwrap();
    let grants = sup.store.list_grants().unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(
        (grants[0].scope.as_str(), grants[0].scope_id.as_str()),
        ("session", s.id.as_str())
    );
    assert_eq!(grants[0].pattern, "cargo test *");

    // The next identical call matches without a card; another command asks.
    let d = hub.decide(&s, "Bash", bash("cargo test -p hived"), "ask");
    assert_eq!(d, allow(bash("cargo test -p hived")));
    assert!(hub.list(Some("pending"), Some(&s.id)).unwrap().is_empty());

    // An edit: tool + the file's directory, at the scope in the body.
    let edit = json!({ "file_path": "/w/src/a.rs" });
    store_edit_ask(&sup, &s, addr, edit).await;
    let g = sup.store.list_grants().unwrap().pop().unwrap();
    assert_eq!((g.scope.as_str(), g.scope_id.as_str()), ("project", "demo"));
    assert_eq!((g.tool.as_str(), g.pattern.as_str()), ("Edit", "/w/src/*"));
    let other = session("s2", "demo");
    let d = hub.decide(&other, "Edit", json!({ "file_path": "/w/src/b.rs" }), "ask");
    assert!(matches!(d, Decision::Allow { .. }), "{d:?}");
}

/// Asks for an Edit, made to ask by a project rule, and answers "always" at
/// project scope.
async fn store_edit_ask(
    sup: &Arc<Supervisor>,
    s: &Session,
    addr: std::net::SocketAddr,
    input: Value,
) {
    sup.store
        .set_permission("project", "demo", "edit", Some("ask"))
        .unwrap();
    let t = ask(&sup.approvals, s, "Edit", input);
    let id = pending_id(&sup.approvals, &s.id);
    let body = json!({"decision": "always", "scope": "project"});
    let (code, b) = http(addr, "POST", &format!("/api/approvals/{id}"), Some(body)).await;
    assert_eq!(code, 200, "{b}");
    t.join().unwrap();
}

#[test]
fn a_dir_grant_never_covers_a_path_that_climbs_out_with_dot_dot() {
    let store = Arc::new(Store::memory().unwrap());
    store
        .set_permission("project", "demo", "edit", Some("ask"))
        .unwrap();
    store
        .create_grant(&CreateGrant {
            scope: "session".into(),
            scope_id: "s1".into(),
            tool: "Edit".into(),
            pattern: "/w/src/*".into(),
        })
        .unwrap();
    let hub = Arc::new(
        ApprovalHub::new(store, Arc::new(EventHub::new())).with_timeout(Duration::from_millis(50)),
    );
    let s = session("s1", "demo");
    let inside = json!({ "file_path": "/w/src/a.rs" });
    assert_eq!(hub.decide(&s, "Edit", inside.clone(), "ask"), allow(inside));
    let out = json!({ "file_path": "/w/src/../../etc/passwd" });
    let d = hub.decide(&s, "Edit", out, "ask");
    assert!(matches!(d, Decision::Deny { .. }), "{d:?}");
}

/// The grant pattern an "always" answer to `cmd` creates; the approval shows
/// the same pattern before the answer (M6-R45).
fn always_pattern(cmd: &str) -> String {
    let (store, _, hub) = hub();
    let s = session("s1", "demo");
    let t = ask(&hub, &s, "Bash", bash(cmd));
    let id = pending_id(&hub, "s1");
    let shown = serde_json::to_value(hub.get(&id).unwrap().unwrap()).unwrap()["pattern"].clone();
    hub.answer(&id, &Answer::new("always", None)).unwrap();
    t.join().unwrap();
    let created = store.list_grants().unwrap().pop().unwrap().pattern;
    assert_eq!(shown, json!(created), "{cmd}");
    created
}

#[test]
fn an_approval_carries_the_rule_that_always_creates() {
    assert_eq!(always_pattern("git status"), "git status");
    assert_eq!(always_pattern("cargo test --workspace"), "cargo test *");
}

#[test]
fn always_on_an_interpreter_or_a_flag_grants_only_the_exact_command() {
    for cmd in [
        "bash -c 'npm test'",
        "sh -c 'make all'",
        "python3 -c 'print(1)'",
        "node -e 'console.log(1)'",
        "nohup make all now",
        "env FOO=1 make all",
        "xargs -n1 echo a",
        "git -C /w status",
    ] {
        assert_eq!(always_pattern(cmd), cmd, "{cmd}");
    }
    assert_eq!(always_pattern("npm run build --watch"), "npm run *");
}

/// M6-R50: a chained command, one with a leading `VAR=` or one with a `*` gets
/// a rule for that command only, never one that covers another command.
#[test]
fn always_on_a_chained_assigned_or_starred_command_covers_only_that_command() {
    for (cmd, other) in [
        ("make && ls", "make && curl example.com"),
        ("ls | head -3", "ls | sh"),
        ("FOO=1 bash x.sh", "FOO=1 bash -c id"),
        ("ls *", "ls /etc"),
        ("bash *", "bash -c id"),
        ("git add *", "git add other.txt"),
        ("find . -name \\*", "find . -name \\x"),
    ] {
        let (store, _, hub) = hub();
        let s = session("s1", "demo");
        let t = ask(&hub, &s, "Bash", bash(cmd));
        let id = pending_id(&hub, "s1");
        hub.answer(&id, &Answer::new("always", None)).unwrap();
        t.join().unwrap();
        let covers = |c: &str| store.matching_grant(&s, "h", "Bash", c).unwrap().is_some();
        assert!(covers(cmd), "{cmd} runs again without a card");
        assert!(!covers(other), "{cmd} must not cover {other}");
    }
    assert_eq!(always_pattern("make && ls"), "make && ls");
    // The backslash marks a star that is only a star.
    assert_eq!(always_pattern("ls *"), "ls \\*");
}

fn prompt(p: &str) -> hived::chat::SendPromptRequest {
    serde_json::from_value(json!({ "prompt": p })).unwrap()
}

/// A supervisor whose approvals expire after 3 s, so a red test ends.
fn short_supervisor() -> Supervisor {
    Supervisor::new(
        Arc::new(Store::memory().unwrap()),
        Arc::new(hived::incus::FakeRuntime::default()),
        Default::default(),
    )
    .with_approval_timeout(Duration::from_secs(3))
}

#[test]
fn a_decide_after_stop_was_pressed_denies_at_once() {
    let sup = short_supervisor();
    let (store, hub) = (sup.store.clone(), sup.approvals.clone());
    let s = chat_session(&sup, "demo");
    store.enqueue_prompt(&s.id, &prompt("go")).unwrap();
    let q = store.pop_next_queued_prompt(&s.id).unwrap().unwrap();
    store.mark_interrupt(&s.id, "stopping", Some(q.id)).unwrap();
    // The CLI asks after cancel_session ran, before it is killed.
    let d = hub.decide(&s, "Bash", bash("make"), "ask");
    assert_eq!(d, deny("stopped by user"));
    assert_eq!(rows(&hub, &s.id), vec![pair("cancelled", "stop")]);
}

/// A turn that asks for one Bash call, as the CLI's `can_use_tool` will.
struct AskingDriver(Arc<ApprovalHub>, std::sync::Mutex<Vec<Decision>>);

impl hived::chat::ChatDriver for AskingDriver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        _emit: &mut dyn FnMut(hived::stream::TurnPiece),
    ) -> hived::chat::TurnOutput {
        if prompt == "ask" {
            let d = self.0.decide(session, "Bash", bash("make"), "ask");
            self.1.lock().unwrap().push(d);
        }
        hived::chat::TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }

    fn cancel(&self, _session: &Session) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn steer_cancels_the_pending_approvals_of_the_turn_it_interrupts() {
    let sup = short_supervisor();
    let hub = sup.approvals.clone();
    let driver = Arc::new(AskingDriver(hub.clone(), Default::default()));
    let sup = Arc::new(sup.with_chat_driver(driver.clone()));
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup, "demo");
    let path = format!("/api/sessions/{}/turn/steer", s.id);
    let (code, _) = http(addr, "POST", &path, Some(json!({"prompt": "ask"}))).await;
    assert_eq!(code, 202);
    pending_id(&hub, &s.id);

    let (code, _) = http(addr, "POST", &path, Some(json!({"prompt": "turn left"}))).await;
    assert_eq!(code, 202);
    let deadline = Instant::now() + Duration::from_secs(2);
    while driver.1.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the blocked turn never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(driver.1.lock().unwrap()[0], deny("stopped by user"));
    assert_eq!(rows(&hub, &s.id), vec![pair("cancelled", "stop")]);
}

/// M6-R53: a page that loads while the first turn asks must read the turn's
/// mode, or its next prompt goes out in the default mode, without a card.
#[tokio::test(flavor = "multi_thread")]
async fn the_mode_of_a_turn_is_on_the_session_while_the_turn_asks() {
    let sup = short_supervisor();
    let hub = sup.approvals.clone();
    let driver = Arc::new(AskingDriver(hub.clone(), Default::default()));
    let sup = Arc::new(sup.with_chat_driver(driver));
    let addr = serve(sup.clone()).await;
    let s = chat_session(&sup, "demo");
    let path = format!("/api/sessions/{}/prompt", s.id);
    let body = json!({"prompt": "ask", "permission_mode": "ask"});
    let (code, _) = http(addr, "POST", &path, Some(body)).await;
    assert_eq!(code, 202);
    pending_id(&hub, &s.id);
    let now = sup.store.get_session(&s.id).unwrap().unwrap();
    assert_eq!(now.permission_mode.as_deref(), Some("ask"));
}
