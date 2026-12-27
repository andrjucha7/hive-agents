//! M6 S9b: claude's `AskUserQuestion` waits on the approval hub for an answer.
//! `fixtures/claude_ask_user_question.jsonl` is a real run of claude 2.1.355:
//! each `control_response` line is the reply claude accepted for the ask above
//! it (one pick, two picks, a deny). Stream deltas and usage are left out.

use hived::chat::{ChatDriver, CliChatDriver, TurnOpts};
use hived::events::EventHub;
use hived::permissions::CreateGrant;
use hived::permissions::approvals::{Answer, ApprovalError, ApprovalHub, Decision, category_of};
use hived::store::{Session, Store};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const TOOL: &str = "AskUserQuestion";
const LANG: &str = "Which language should I use?";
const PLATFORMS: &str = "Which platforms should be supported?";

fn captured() -> String {
    std::fs::read_to_string(format!("{FIXTURES}/claude_ask_user_question.jsonl")).unwrap()
}

/// The captured lines of one type.
fn lines_of(kind: &str) -> Vec<Value> {
    captured()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["type"] == kind)
        .collect()
}

/// The captured tool input: 0 = one pick, 1 = multi-select.
fn input(n: usize) -> Value {
    lines_of("control_request")[n]["request"]["input"].clone()
}

/// The reply claude accepted for ask `n`.
fn accepted(n: usize) -> Value {
    lines_of("control_response")[n]["response"]["response"].clone()
}

fn session(id: &str, worktree: &str) -> Session {
    serde_json::from_value(json!({
        "id": id, "project": "demo", "slice": null, "role": "chat", "container": "",
        "worktree": worktree, "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

/// A hub whose asks expire after 60 s, so a red test ends.
fn hub() -> (Arc<Store>, Arc<ApprovalHub>) {
    let store = Arc::new(Store::memory().unwrap());
    let hub = ApprovalHub::new(store.clone(), Arc::new(EventHub::new()));
    (store, Arc::new(hub.with_timeout(Duration::from_secs(60))))
}

fn ask(hub: &Arc<ApprovalHub>, s: &Session, input: Value, mode: &str) -> JoinHandle<Decision> {
    let (hub, s, mode) = (hub.clone(), s.clone(), mode.to_string());
    std::thread::spawn(move || hub.decide(&s, TOOL, input, &mode))
}

fn pending_id(hub: &ApprovalHub, sid: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(a) = hub.list(Some("pending"), Some(sid)).unwrap().first() {
            return a.id.clone();
        }
        assert!(Instant::now() < deadline, "no pending question");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn reply(v: Value) -> Answer {
    serde_json::from_value(v).unwrap()
}

fn answers(a: Value) -> Answer {
    reply(json!({ "decision": "answer", "answers": a }))
}

/// Asks `input` and gives `ans`: the wire reply, or the message of the 400.
fn answer_to(input: Value, ans: &Answer) -> Result<Value, String> {
    let (_, hub) = hub();
    let s = session("s1", "");
    let t = ask(&hub, &s, input, "ask");
    let id = pending_id(&hub, "s1");
    match hub.answer(&id, ans) {
        Ok(_) => Ok(serde_json::to_value(t.join().unwrap()).unwrap()),
        Err(ApprovalError::BadRequest(m)) => {
            let status = hub.get(&id).unwrap().unwrap().status;
            assert_eq!(status, "pending", "a refused answer leaves it open");
            Err(m)
        }
        Err(e) => panic!("{e:?}"),
    }
}

fn outcome(hub: &ApprovalHub) -> (String, String) {
    let a = hub.list(None, Some("s1")).unwrap().remove(0);
    (a.status, a.decided_by.unwrap_or_default())
}

#[test]
fn a_question_waits_in_every_mode_whatever_the_rules_and_grants_say() {
    assert_eq!(category_of(TOOL), "question");
    let (store, hub) = hub();
    for category in ["read", "edit", "shell", "web", "mcp"] {
        store
            .set_permission("project", "demo", category, Some("deny"))
            .unwrap();
    }
    store
        .create_grant(&CreateGrant {
            scope: "project".into(),
            scope_id: "demo".into(),
            tool: TOOL.into(),
            pattern: "{\"questions\"*".into(),
        })
        .unwrap();
    for mode in ["full", "ask", "auto_edit", "plan"] {
        let s = session(mode, "");
        let t = ask(&hub, &s, input(0), mode);
        let id = pending_id(&hub, mode);
        let a = hub.answer(&id, &answers(json!({ LANG: "Rust" }))).unwrap();
        assert_eq!(
            (a.category.as_str(), a.status.as_str()),
            ("question", "allowed")
        );
        let got = serde_json::to_value(t.join().unwrap()).unwrap();
        assert_eq!(got, accepted(0), "{mode}");
    }
}

#[test]
fn a_multi_select_takes_several_options_and_a_single_one_does_not() {
    let two = answers(json!({ PLATFORMS: ["Linux", "macOS"] }));
    assert_eq!(answer_to(input(1), &two).unwrap(), accepted(1));
    let one = answers(json!({ PLATFORMS: "Linux" }));
    let got = answer_to(input(1), &one).unwrap();
    assert_eq!(got["updatedInput"]["answers"][PLATFORMS], "Linux");
    let m = answer_to(input(0), &answers(json!({ LANG: ["Rust", "Go"] }))).unwrap_err();
    assert!(m.contains(LANG), "{m}");
}

#[test]
fn an_answer_that_does_not_fit_the_questions_is_refused() {
    for (n, bad) in [
        (0, json!({ LANG: "Zig" })),
        (0, json!({ LANG: 1 })),
        (0, json!({})),
        (0, json!({ LANG: "Rust", "Who?": "me" })),
        (1, json!({ PLATFORMS: ["Linux", "BeOS"] })),
        (1, json!({ PLATFORMS: [] })),
    ] {
        let got = answer_to(input(n), &answers(bad.clone()));
        assert!(got.is_err(), "{bad} gave {got:?}");
    }
    assert!(answer_to(input(0), &reply(json!({"decision": "answer"}))).is_err());
}

/// One ask can hold several questions: each one needs its own answer.
#[test]
fn every_question_in_one_ask_gets_its_own_answer() {
    let mut two = input(0);
    let second = input(1)["questions"][0].clone();
    two["questions"].as_array_mut().unwrap().push(second);
    let both = json!({ LANG: "Rust", PLATFORMS: ["Linux", "macOS"] });
    let got = answer_to(two.clone(), &answers(both)).unwrap();
    let mut want = two.clone();
    want["answers"] = json!({ LANG: "Rust", PLATFORMS: "Linux, macOS" });
    assert_eq!(got["updatedInput"], want);
    for (part, missing) in [
        (json!({ LANG: "Rust" }), PLATFORMS),
        (json!({ PLATFORMS: "Linux" }), LANG),
    ] {
        let m = answer_to(two.clone(), &answers(part)).unwrap_err();
        assert!(m.contains(missing), "{m}");
    }
}

/// M6-R61: typed text needs `other`; claude gets it as a plain string.
#[test]
fn other_sends_typed_text_on_purpose() {
    let typed = answers(json!({ LANG: {"other": "Zig, please"} }));
    let got = answer_to(input(0), &typed).unwrap();
    assert_eq!(
        got["updatedInput"]["answers"],
        json!({ LANG: "Zig, please" })
    );
    let mixed = answers(json!({ PLATFORMS: ["Linux", {"other": "BeOS"}] }));
    let got = answer_to(input(1), &mixed).unwrap();
    assert_eq!(got["updatedInput"]["answers"][PLATFORMS], "Linux, BeOS");
    for bad in [
        json!({"other": " "}),
        json!({"other": 1}),
        json!({"othr": "Zig"}),
        json!({"other": "Zig", "more": 1}),
    ] {
        assert!(answer_to(input(0), &answers(json!({ LANG: bad }))).is_err());
    }
}

#[test]
fn a_question_without_options_takes_any_text_but_not_an_empty_one() {
    let open = json!({"questions": [{"question": "Which name?", "header": "Name"}]});
    let got = answer_to(
        open.clone(),
        &answers(json!({"Which name?": "Bee, or Hive"})),
    )
    .unwrap();
    assert_eq!(
        got["updatedInput"]["answers"],
        json!({"Which name?": "Bee, or Hive"})
    );
    assert!(answer_to(open, &answers(json!({"Which name?": " "}))).is_err());
}

#[test]
fn deny_reaches_claude_but_allow_and_always_are_refused() {
    let deny = answer_to(input(2), &Answer::new("deny", None)).unwrap();
    assert_eq!(deny, accepted(2));
    for decision in ["allow", "always"] {
        assert!(answer_to(input(0), &Answer::new(decision, None)).is_err());
    }
}

#[test]
fn stop_expiry_and_restart_end_a_question_as_they_end_an_approval() {
    let s = session("s1", "");
    let (_, stopped) = hub();
    let t = ask(&stopped, &s, input(0), "full");
    pending_id(&stopped, "s1");
    assert_eq!(stopped.cancel_session("s1"), 1);
    let want = json!({"behavior": "deny", "message": "stopped by user"});
    assert_eq!(serde_json::to_value(t.join().unwrap()).unwrap(), want);
    assert_eq!(outcome(&stopped), ("cancelled".into(), "stop".into()));

    let store = Arc::new(Store::memory().unwrap());
    let short =
        ApprovalHub::new(store, Arc::new(EventHub::new())).with_timeout(Duration::from_millis(100));
    let d = short.decide(&s, TOOL, input(0), "full");
    assert!(matches!(d, Decision::Deny { .. }), "{d:?}");
    assert_eq!(outcome(&short), ("expired".into(), "timeout".into()));

    let (store, before) = hub();
    let _blocked = ask(&before, &s, input(0), "full");
    pending_id(&before, "s1");
    let after = ApprovalHub::new(store, Arc::new(EventHub::new()));
    assert_eq!(after.expire_left_pending().unwrap(), 1);
    assert_eq!(outcome(&after), ("expired".into(), "restart".into()));
}

/// The whole turn in Full mode, against a fake `claude` that plays the capture
/// and records its stdin: it gets the replies the real one accepted.
#[test]
fn claude_gets_each_reply_in_the_captured_shape() {
    let dir = std::env::temp_dir().join(format!("hived-questions-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stream.jsonl"), captured()).unwrap();
    let bin = dir.join("claude");
    let body = format!(
        "#!/bin/sh\nFAKE_STREAM=$PWD/stream.jsonl FAKE_REC=$PWD/rec exec sh {FIXTURES}/fake_claude.sh \"$@\"\n"
    );
    std::fs::write(&bin, body).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // SAFETY: only this test of the binary reads or sets PATH.
    unsafe { std::env::set_var("PATH", path) };

    let (_, hub) = hub();
    let s = session("s1", dir.to_str().unwrap());
    let driver = CliChatDriver::new("hive").with_approvals(hub.clone());
    let turn = std::thread::spawn(move || {
        let opts = TurnOpts {
            permission_mode: Some("full".into()),
            ..Default::default()
        };
        driver.run_turn(&s, "ask me", "claude", &opts, &mut |_| {})
    });
    for ans in [
        answers(json!({ LANG: "Rust" })),
        answers(json!({ PLATFORMS: ["Linux", "macOS"] })),
        Answer::new("deny", None),
    ] {
        hub.answer(&pending_id(&hub, "s1"), &ans).unwrap();
    }
    let out = turn.join().unwrap();
    assert!(
        out.assistant_text.contains("You picked Rust"),
        "{}",
        out.assistant_text
    );
    let rec = std::fs::read_to_string(dir.join("rec")).unwrap();
    let got: Vec<Value> = rec
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|v: &Value| v["type"] == "control_response")
        .collect();
    assert_eq!(got, lines_of("control_response"));
}

async fn post(addr: std::net::SocketAddr, id: &str, body: Value) -> u16 {
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST /api/approvals/{id} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    out.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_api_answers_a_question_and_refuses_what_does_not_fit() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let hub = sup.approvals.clone();
    let t = ask(&hub, &session("s1", ""), input(0), "full");
    let id = pending_id(&hub, "s1");
    for bad in [
        json!({"decision": "allow"}),
        json!({"decision": "always"}),
        json!({"decision": "answer", "answers": {LANG: "Zig"}}),
    ] {
        assert_eq!(post(addr, &id, bad.clone()).await, 400, "{bad}");
    }
    let good = json!({"decision": "answer", "answers": {LANG: "Rust"}});
    assert_eq!(post(addr, &id, good.clone()).await, 200);
    assert_eq!(
        serde_json::to_value(t.join().unwrap()).unwrap(),
        accepted(0)
    );
    assert_eq!(post(addr, &id, good.clone()).await, 409);

    // Only a question takes an answer.
    let (h, s) = (hub.clone(), session("s2", ""));
    let t = std::thread::spawn(move || h.decide(&s, "Bash", json!({"command": "make"}), "ask"));
    let id = pending_id(&hub, "s2");
    assert_eq!(post(addr, &id, good).await, 400);
    assert_eq!(post(addr, &id, json!({"decision": "deny"})).await, 200);
    t.join().unwrap();
}
