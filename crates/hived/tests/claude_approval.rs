//! M6 S3d: claude's `can_use_tool` asks reach the approval hub over the stdio
//! control protocol, against a fake `claude` that replays a captured run
//! (`fixtures/claude_can_use_tool.jsonl`) and records what it got on stdin.

use hived::chat::{ChatDriver, CliChatDriver, TurnOpts, TurnOutput};
use hived::events::EventHub;
use hived::permissions::approvals::{Answer, ApprovalHub};
use hived::store::{Session, SessionRole, Store};
use hived::stream::TurnPiece;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

fn base() -> PathBuf {
    std::env::temp_dir().join(format!("hived-claude-approval-{}", std::process::id()))
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Puts a fake `claude` and `incus` first on PATH, once for the whole binary.
/// `claude` plays `./stream.jsonl` and records to `./rec`; `incus` runs the
/// CLI after its wrapper in `<base>/<container>`, with stdin passed through.
fn fake_path() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let bin = base().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        script(
            &bin.join("claude"),
            &format!(
                "FAKE_STREAM=$PWD/stream.jsonl FAKE_REC=$PWD/rec exec sh {FIXTURES}/fake_claude.sh \"$@\""
            ),
        );
        script(
            &bin.join("incus"),
            r#"b=$(dirname "$0")/..
printf '%s\n' "$@" > "$b/incus-args"
c=; while [ $# -gt 0 ] && [ "$1" != claude ]; do [ "$1" = exec ] && c=$2; shift; done
cd "$b/$c" && exec "$@""#,
        );
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        // SAFETY: every test calls this before it starts a thread or a process.
        unsafe { std::env::set_var("PATH", path) };
    });
}

/// A directory for one test with `stream` as the fake's stdout.
fn workdir(name: &str, stream: &str) -> PathBuf {
    fake_path();
    let dir = base().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stream.jsonl"), format!("{stream}\n")).unwrap();
    dir
}

fn captured() -> String {
    std::fs::read_to_string(format!("{FIXTURES}/claude_can_use_tool.jsonl")).unwrap()
}

fn session(dir: &Path, role: SessionRole, container: &str) -> Session {
    serde_json::from_value(json!({
        "id": dir.file_name().unwrap().to_str().unwrap(), "project": "demo", "slice": null,
        "role": role.as_str(), "container": container, "worktree": dir.to_str().unwrap(),
        "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

fn hub() -> Arc<ApprovalHub> {
    let store = Arc::new(Store::memory().unwrap());
    Arc::new(ApprovalHub::new(store, Arc::new(EventHub::new())))
}

fn opts(mode: &str) -> TurnOpts {
    TurnOpts {
        permission_mode: Some(mode.into()),
        ..Default::default()
    }
}

/// Runs the turn on its own thread; text pieces arrive on the receiver.
fn start(
    hub: &Arc<ApprovalHub>,
    s: &Session,
    mode: &str,
) -> (Receiver<TurnOutput>, Receiver<String>) {
    let driver = CliChatDriver::new("hive").with_approvals(hub.clone());
    let (s, opts) = (s.clone(), opts(mode));
    let (out_tx, out) = mpsc::channel();
    let (text_tx, text) = mpsc::channel();
    std::thread::spawn(move || {
        let mut emit = |p: TurnPiece| {
            if let TurnPiece::Text(t) = p {
                let _ = text_tx.send(t);
            }
        };
        let _ = out_tx.send(driver.run_turn(&s, "list the files", "claude", &opts, &mut emit));
    });
    (out, text)
}

fn finish(out: Receiver<TurnOutput>) -> TurnOutput {
    out.recv_timeout(Duration::from_secs(60))
        .expect("the turn hung")
}

fn pending_id(hub: &ApprovalHub, sid: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(a) = hub.list(Some("pending"), Some(sid)).unwrap().first() {
            return a.id.clone();
        }
        assert!(Instant::now() < deadline, "no pending approval");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What the fake read on stdin, one JSON value per line, and whether stdin closed.
fn received(dir: &Path) -> (Vec<Value>, bool) {
    let rec = std::fs::read_to_string(dir.join("rec")).unwrap();
    let lines: Vec<&str> = rec.lines().collect();
    let closed = lines.last() == Some(&"EOF");
    let vals = lines
        .iter()
        .filter(|l| **l != "EOF")
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    (vals, closed)
}

fn args(dir: &Path) -> Vec<String> {
    let a = std::fs::read_to_string(dir.join("rec.args")).unwrap();
    a.lines().map(str::to_string).collect()
}

const REQ_ID: &str = "f092404c-54dc-46e8-92d7-33a02f82aa28";

fn input() -> Value {
    json!({"command": "mkdir newdir && ls", "description": "Create newdir and list current directory"})
}

fn response(v: &Value) -> &Value {
    assert_eq!(v["type"], "control_response", "{v}");
    &v["response"]
}

#[test]
fn full_mode_sends_the_prompt_on_stdin_and_auto_allows_the_ask() {
    let dir = workdir("full", &captured());
    let hub = hub();
    let s = session(&dir, SessionRole::Chat, "");
    let (out, _) = start(&hub, &s, "full");
    let out = finish(out);
    assert_eq!(out.exit_code, 0, "{}", out.assistant_text);
    assert!(
        out.assistant_text.contains("newdir"),
        "{}",
        out.assistant_text
    );

    let a = args(&dir);
    let want = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ];
    assert_eq!(&a[..want.len()], want);
    assert!(
        !a.iter().any(|x| x.contains("list the files")),
        "prompt in argv: {a:?}"
    );

    let (got, closed) = received(&dir);
    assert_eq!(
        got[0],
        json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "text", "text": "list the files"}]}})
    );
    let r = response(&got[1]);
    assert_eq!(r["subtype"], "success");
    assert_eq!(r["request_id"], REQ_ID);
    assert_eq!(
        r["response"],
        json!({"behavior": "allow", "updatedInput": input()})
    );
    assert!(closed, "stdin stayed open after the result");
    // M6-R22: no card, the hub records the allow as full mode's.
    let rows = hub.list(None, Some(&s.id)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "allowed");
    assert_eq!(rows[0].decided_by.as_deref(), Some("full_mode"));
}

#[test]
fn ask_mode_waits_for_the_answer_and_sends_it_to_claude() {
    for (name, decision) in [("ask-allow", "allow"), ("ask-deny", "deny")] {
        let dir = workdir(name, &captured());
        let hub = hub();
        let s = session(&dir, SessionRole::Chat, "");
        let (out, _) = start(&hub, &s, "ask");
        let id = pending_id(&hub, &s.id);
        hub.answer(&id, &Answer::new(decision, Some("not now")))
            .unwrap();
        assert_eq!(finish(out).exit_code, 0);
        let (got, closed) = received(&dir);
        let r = response(&got[1]);
        assert_eq!(r["request_id"], REQ_ID);
        let want = if decision == "allow" {
            json!({"behavior": "allow", "updatedInput": input()})
        } else {
            json!({"behavior": "deny", "message": "not now"})
        };
        assert_eq!(r["response"], want);
        assert!(closed);
    }
}

fn line(v: Value) -> String {
    serde_json::to_string(&v).unwrap()
}

#[test]
fn stdout_keeps_streaming_while_an_approval_waits() {
    let stream = [
        line(json!({"type": "control_request", "request_id": "r1",
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "make"}}})),
        line(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "while you wait"}]}})),
        line(json!({"type": "user", "message": {"content": []}})),
        line(json!({"type": "result", "subtype": "success", "is_error": false, "result": "done"})),
    ]
    .join("\n");
    let dir = workdir("streaming", &stream);
    let hub = hub();
    let s = session(&dir, SessionRole::Chat, "");
    let (out, text) = start(&hub, &s, "ask");
    let id = pending_id(&hub, &s.id);
    let t = text
        .recv_timeout(Duration::from_secs(60))
        .expect("stdout stopped while the approval waited");
    assert!(t.contains("while you wait"), "{t}");
    hub.answer(&id, &Answer::new("allow", None)).unwrap();
    assert_eq!(finish(out).exit_code, 0);
}

#[test]
fn an_unknown_control_request_gets_an_error_not_a_hang() {
    let stream = [
        line(json!({"type": "control_request", "request_id": "r9",
            "request": {"subtype": "mystery", "foo": 1}})),
        line(json!({"type": "result", "subtype": "success", "is_error": false, "result": "done"})),
    ]
    .join("\n");
    let dir = workdir("unknown", &stream);
    let hub = hub();
    let s = session(&dir, SessionRole::Chat, "");
    let (out, _) = start(&hub, &s, "ask");
    assert_eq!(finish(out).exit_code, 0);
    let (got, closed) = received(&dir);
    let r = response(&got[1]);
    assert_eq!(r["subtype"], "error");
    assert_eq!(r["request_id"], "r9");
    assert!(r["error"].as_str().unwrap().contains("mystery"), "{r}");
    assert!(closed);
    assert!(hub.list(None, Some(&s.id)).unwrap().is_empty());
}

#[test]
fn role_sessions_answer_through_incus_exec() {
    let dir = workdir("acme-worker-c1", &captured());
    let hub = hub();
    let s = session(&dir, SessionRole::Worker, "acme-worker-c1");
    let (out, _) = start(&hub, &s, "ask");
    let id = pending_id(&hub, &s.id);
    hub.answer(&id, &Answer::new("allow", None)).unwrap();
    let out = finish(out);
    assert_eq!(out.exit_code, 0, "{}", out.assistant_text);
    let incus = std::fs::read_to_string(base().join("incus-args")).unwrap();
    assert!(incus.contains("exec\nacme-worker-c1\n"), "{incus}");
    let (got, closed) = received(&dir);
    assert_eq!(got[0]["type"], "user");
    assert_eq!(response(&got[1])["response"]["behavior"], "allow");
    assert!(closed);
}

#[test]
fn an_ask_left_when_claude_exits_is_cancelled_not_a_hang() {
    for i in 0..5 {
        let stream = [
            line(json!({"type": "control_request", "request_id": "r1",
                "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}}})),
            line(json!({"type": "exit"})),
        ]
        .join("\n");
        let dir = workdir(&format!("exit-early-{i}"), &stream);
        let hub = hub();
        let s = session(&dir, SessionRole::Chat, "");
        let (out, _) = start(&hub, &s, "ask");
        finish(out);
        let rows = hub.list(None, Some(&s.id)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "cancelled");
    }
}

#[test]
fn stdin_closes_after_the_result_even_while_an_ask_waits() {
    let stream = [
        line(json!({"type": "control_request", "request_id": "r1",
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}}})),
        line(json!({"type": "control_cancel_request", "request_id": "r1"})),
        line(json!({"type": "result", "subtype": "success", "is_error": false, "result": "done"})),
    ]
    .join("\n");
    let dir = workdir("cancelled-ask", &stream);
    let hub = hub();
    let s = session(&dir, SessionRole::Chat, "");
    let (out, _) = start(&hub, &s, "ask");
    assert_eq!(finish(out).exit_code, 0);
    let (_, closed) = received(&dir);
    assert!(closed, "stdin stayed open after the result");
    let rows = hub.list(None, Some(&s.id)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "cancelled");
}
