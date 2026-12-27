//! M6 S7b: running a snippet in a session for real: prompts and sequence steps
//! go through the prompt queue, a command runs in the session's place.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::incus::{ContainerRuntime, ContainerSpec};
use hived::store::{Session, SessionRole, SessionStatus};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Replies "re: <prompt>"; a prompt that contains "FAIL" fails.
#[derive(Default)]
struct EchoDriver {
    ran: Arc<Mutex<Vec<String>>>,
}

impl ChatDriver for EchoDriver {
    fn run_turn(
        &self,
        _session: &Session,
        prompt: &str,
        _cli: &str,
        _opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.ran.lock().unwrap().push(prompt.to_string());
        TurnOutput {
            assistant_text: format!("re: {prompt}"),
            native_session_id: None,
            exit_code: if prompt.contains("FAIL") { 1 } else { 0 },
        }
    }
}

fn chat_session(sup: &Supervisor, worktree: &str) -> String {
    sup.start_session(StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: worktree.into(),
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

async fn snippet(addr: std::net::SocketAddr, body: Value) -> String {
    let (code, out) = http(addr, "POST", "/api/snippets", Some(body)).await;
    assert_eq!(code, 201, "{out}");
    out["snippet"]["id"].as_str().unwrap().to_string()
}

async fn run(addr: std::net::SocketAddr, id: &str, body: Value) -> (u16, Value) {
    http(addr, "POST", &format!("/api/snippets/{id}/run"), Some(body)).await
}

/// Polls the session's messages until `done` holds; only a broken run takes 60 s.
async fn wait_messages(
    addr: std::net::SocketAddr,
    sid: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let started = Instant::now();
    loop {
        let (_, page) = http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None).await;
        if done(&page) {
            return page;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{page}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn texts(page: &Value, kind: &str) -> Vec<String> {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == kind)
        .map(|m| m["content"].as_str().unwrap().to_string())
        .collect()
}

fn published(sup: &Supervisor, kind: &str) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == kind)
        .collect()
}

#[tokio::test]
async fn missing_variables_are_a_400_that_lists_them() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "greet", "content": "hi {{who}} from {{place}} at {{time}}",
               "variables": [{"name": "who"}, {"name": "place"}, {"name": "time", "default": "noon"}]}),
    )
    .await;

    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 400, "{body}");
    assert_eq!(body["missing"], json!(["place", "who"]));

    let (code, _) = run(addr, &id, json!({"session_id": "nope", "values": {}})).await;
    assert_eq!(code, 404);
    let (code, _) = run(addr, "nope", json!({"session_id": sid})).await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn a_prompt_snippet_runs_in_an_idle_session_and_its_reply_is_stored() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "greet", "content": "hi {{who}}", "variables": [{"name": "who"}]}),
    )
    .await;

    let (code, body) = run(
        addr,
        &id,
        json!({"session_id": sid, "values": {"who": "Ada"}}),
    )
    .await;
    assert_eq!(code, 202, "{body}");
    assert_eq!(body["queued"].as_array().unwrap().len(), 1);

    let page = wait_messages(addr, &sid, |p| !texts(p, "assistant").is_empty()).await;
    assert_eq!(texts(&page, "user"), vec!["hi Ada"]);
    assert_eq!(texts(&page, "assistant"), vec!["re: hi Ada"]);

    let runs = published(&sup, "snippet_run");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["snippet_id"], json!(id));
    assert_eq!(runs[0]["session_id"], json!(sid));
}

#[tokio::test]
async fn a_prompt_snippet_keeps_the_sessions_permission_mode() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    sup.store
        .update_session_runtime_opts(&sid, None, None, None, Some("plan"), None)
        .unwrap();
    let addr = serve(sup.clone()).await;
    let id = snippet(addr, json!({"name": "look", "content": "look around"})).await;

    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    wait_messages(addr, &sid, |p| !texts(p, "assistant").is_empty()).await;

    let user = sup
        .store
        .list_chat_messages(&sid)
        .unwrap()
        .into_iter()
        .find(|m| m.kind == "user")
        .unwrap();
    assert_eq!(user.meta.unwrap()["permission_mode"], "plan");
}

#[tokio::test]
async fn a_run_carries_the_composers_options_to_every_step_and_the_session_keeps_them() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "seq", "kind": "sequence", "steps": ["one", "two"]}),
    )
    .await;

    let (code, body) = run(
        addr,
        &id,
        json!({"session_id": sid, "cli": "codex", "model": "m1", "effort": "high", "permission_mode": "plan"}),
    )
    .await;
    assert_eq!(code, 202, "{body}");
    wait_messages(addr, &sid, |p| texts(p, "assistant").len() == 2).await;

    let users: Vec<_> = (sup.store.list_chat_messages(&sid).unwrap().into_iter())
        .filter(|m| m.kind == "user")
        .map(|m| m.meta.unwrap())
        .collect();
    assert_eq!(users.len(), 2);
    for meta in users {
        assert_eq!(meta["permission_mode"], "plan");
        assert_eq!(meta["cli"], "codex");
    }
    let (session, _) = sup.get_session(&sid).unwrap();
    assert_eq!(session.cli.as_deref(), Some("codex"));
    assert_eq!(session.model.as_deref(), Some("m1"));
    assert_eq!(session.effort.as_deref(), Some("high"));
    assert_eq!(session.permission_mode.as_deref(), Some("plan"));

    let (code, _) = run(
        addr,
        &id,
        json!({"session_id": sid, "permission_mode": "root"}),
    )
    .await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn a_prompt_snippet_wakes_a_sleeping_session() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    sup.store
        .update_status(&sid, SessionStatus::Sleeping, Some("idle"))
        .unwrap();
    let addr = serve(sup.clone()).await;
    let id = snippet(addr, json!({"name": "p", "content": "wake up"})).await;

    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    let page = wait_messages(addr, &sid, |p| !texts(p, "assistant").is_empty()).await;
    assert_eq!(texts(&page, "assistant"), vec!["re: wake up"]);
}

#[tokio::test]
async fn a_sequence_queues_each_step_in_order_and_pauses_when_one_fails() {
    let driver = Arc::new(EchoDriver::default());
    let ran = driver.ran.clone();
    let sup = common::supervisor(Some(driver));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "seq", "kind": "sequence", "steps": ["one {{x}}", "two FAIL", "three"],
               "variables": [{"name": "x"}]}),
    )
    .await;

    let (code, body) = run(addr, &id, json!({"session_id": sid, "values": {"x": "1"}})).await;
    assert_eq!(code, 202, "{body}");
    assert_eq!(body["queued"].as_array().unwrap().len(), 3);

    // The page reads the queue before the pause, so a turn that fails in between still
    // shows as queued: wait for both.
    wait_messages(addr, &sid, |p| {
        let queued: Vec<&str> = p["queue"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|q| q["status"] == "queued")
            .map(|q| q["prompt"].as_str().unwrap())
            .collect();
        !p["paused"].is_null() && queued == ["three"]
    })
    .await;
    assert_eq!(*ran.lock().unwrap(), vec!["one 1", "two FAIL"]);
}

#[tokio::test]
async fn a_command_snippet_runs_in_the_worktree_and_posts_its_output() {
    let dir = std::env::temp_dir().join(format!("hived-snippet-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("marker.txt"), "x").unwrap();
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, dir.to_str().unwrap());
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "c", "kind": "command",
               "content": "echo hello {{who}}; ls; echo oops >&2; exit 3",
               "variables": [{"name": "who"}]}),
    )
    .await;

    let (code, body) = run(
        addr,
        &id,
        json!({"session_id": sid, "values": {"who": "Ada"}}),
    )
    .await;
    assert_eq!(code, 202, "{body}");
    let page = wait_messages(addr, &sid, |p| !texts(p, "command").is_empty()).await;
    let msg = commands(&page)[0].clone();
    assert_eq!(msg["meta"]["run_id"], body["run"]["id"]);
    let out = msg["content"].as_str().unwrap();
    assert!(out.contains("hello Ada"), "{out}");
    assert!(out.contains("marker.txt"), "{out}");
    assert!(out.contains("oops"), "{out}");
    assert_eq!(msg["meta"]["snippet_id"], json!(id));
    assert_eq!(msg["meta"]["exit_code"], 3);

    assert_eq!(texts(&page, "command").len(), 1);
    wait_events(&sup, "command_ended", 1).await;
    let posted = published(&sup, "chat_message");
    assert!(posted.iter().any(|e| e["message"]["kind"] == "command"));
    assert_eq!(published(&sup, "snippet_run").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn command_output_is_bounded() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(
        addr,
        json!({"name": "big", "kind": "command", "content": "head -c 200000 /dev/zero | tr '\\0' a"}),
    )
    .await;
    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    let page = wait_messages(addr, &sid, |p| !texts(p, "command").is_empty()).await;
    let msg = commands(&page)[0].clone();
    let out = msg["content"].as_str().unwrap();
    assert!(out.len() <= 64 * 1024 + 100, "{}", out.len());
    assert!(out.starts_with("aaaa"));
    assert_eq!(msg["meta"]["exit_code"], 0);
}

#[tokio::test]
async fn a_sequence_with_a_step_that_renders_empty_queues_nothing_and_keeps_the_session_usable() {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let seq = snippet(
        addr,
        json!({"name": "seq", "kind": "sequence", "steps": ["one", "{{x}}"],
               "variables": [{"name": "x"}]}),
    )
    .await;
    let (code, body) = run(addr, &seq, json!({"session_id": sid, "values": {"x": " "}})).await;
    assert_eq!(code, 400, "{body}");
    assert!(sup.store.list_queued_prompts(&sid).unwrap().is_empty());

    let after = snippet(addr, json!({"name": "after", "content": "after"})).await;
    let (code, body) = run(addr, &after, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    let page = wait_messages(addr, &sid, |p| !texts(p, "assistant").is_empty()).await;
    assert_eq!(texts(&page, "assistant"), vec!["re: after"]);
}

#[tokio::test]
async fn a_command_returns_when_a_job_it_started_outside_its_group_holds_the_output() {
    let pid = scratch("detached");
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    // Job control puts the background job in its own process group.
    let id = snippet(
        addr,
        json!({"name": "bg", "kind": "command", "content": format!("set -m; sleep 60 & echo $! > {}; echo started", pid.display())}),
    )
    .await;
    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    let ended = wait_messages(addr, &sid, |p| !texts(p, "command").is_empty());
    let page = tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("the run ends once the command's shell exits");
    assert!(texts(&page, "command")[0].contains("started"));
    let done = Instant::now();
    wait_for("the detached job ends too", || !written(&pid) || !alive(&pid)).await;
    assert!(done.elapsed() < Duration::from_secs(5), "detached job leaked: {:?}", done.elapsed());
    let _ = std::fs::remove_file(&pid);
}

fn commands(page: &Value) -> Vec<&Value> {
    let all = page["messages"].as_array().unwrap().iter();
    all.filter(|m| m["kind"] == "command").collect()
}

async fn wait_events(sup: &Supervisor, kind: &str, n: usize) -> Vec<Value> {
    let started = Instant::now();
    loop {
        let events = published(sup, kind);
        if events.len() >= n {
            return events;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no {kind}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A served chat session and a snippet that runs `script`.
async fn command(script: &str) -> (Arc<Supervisor>, std::net::SocketAddr, String, String) {
    let sup = common::supervisor(Some(Arc::new(EchoDriver::default())));
    let sid = chat_session(&sup, "");
    let addr = serve(sup.clone()).await;
    let id = snippet(addr, json!({"name": "c", "kind": "command", "content": script})).await;
    (sup, addr, sid, id)
}

async fn page(addr: std::net::SocketAddr, sid: &str) -> Value {
    http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None).await.1
}

/// A file only this test uses.
fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("hived-{name}-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_file(&path);
    path
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn alive(pid_file: &std::path::Path) -> bool {
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
    stat.is_ok_and(|s| !s.contains(") Z "))
}

fn written(file: &std::path::Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|s| s.ends_with('\n'))
}

#[tokio::test]
async fn a_long_command_answers_at_once_shows_as_running_and_posts_once() {
    let (sup, addr, sid, id) = command("sleep 3; echo done").await;
    let asked = Instant::now();
    let (code, body) = run(addr, &id, json!({"session_id": sid})).await;
    assert_eq!(code, 202, "{body}");
    assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());

    // Any client that reads the session now gets the run with it.
    let now = page(addr, &sid).await;
    assert_eq!(now["running"], json!([body["run"]]));
    assert_eq!(now["running"][0]["command"], "sleep 3; echo done");
    assert!(now["running"][0]["started_at"].as_i64().unwrap() > 0);
    let started = published(&sup, "command_started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["session_id"], json!(sid));
    assert_eq!(started[0]["run"], body["run"]);

    let ended = wait_events(&sup, "command_ended", 1).await;
    assert_eq!(ended[0]["run_id"], body["run"]["id"]);
    let after = page(addr, &sid).await;
    assert_eq!(after["running"], json!([]));
    assert_eq!(texts(&after, "command"), vec!["done\n"]);
}

#[tokio::test]
async fn stop_ends_a_command_with_all_it_started() {
    let pid = scratch("stop");
    let script = format!("echo before; set -m; sleep 60 & echo $! > {}; wait", pid.display());
    let (_sup, addr, sid, id) = command(&script).await;
    let (_, body) = run(addr, &id, json!({"session_id": sid})).await;
    let rid = body["run"]["id"].as_str().unwrap().to_string();
    wait_for("the command starts", || written(&pid)).await;

    let stop = |sid: &str, rid: &str| format!("/api/sessions/{sid}/commands/{rid}/stop");
    let other = http(addr, "POST", &stop("other", &rid), None).await;
    assert_eq!(other.0, 404);
    let (code, _) = http(addr, "POST", &stop(&sid, &rid), None).await;
    assert_eq!(code, 204);
    let page = wait_messages(addr, &sid, |p| !texts(p, "command").is_empty()).await;
    assert_eq!(texts(&page, "command"), vec!["before\n[stopped by the user]"]);
    assert_eq!(commands(&page)[0]["meta"]["ended"], "stopped");
    wait_for("the job ends too", || !alive(&pid)).await;
    let (code, _) = http(addr, "POST", &stop(&sid, &rid), None).await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn stop_sleep_and_archive_of_the_session_end_its_commands() {
    for (action, word) in [("stop", "stopped"), ("sleep", "put to sleep"), ("archive", "archived")] {
        let pid = scratch(action);
        let (_sup, addr, sid, id) = command(&format!("echo $$ > {}; sleep 60", pid.display())).await;
        run(addr, &id, json!({"session_id": sid})).await;
        wait_for("the command starts", || written(&pid)).await;
        let (code, out) = http(addr, "POST", &format!("/api/sessions/{sid}/{action}"), Some(json!({}))).await;
        assert_eq!(code, 200, "{out}");
        let page = wait_messages(addr, &sid, |p| !texts(p, "command").is_empty()).await;
        assert_eq!(texts(&page, "command"), vec![format!("[stopped: the session was {word}]")]);
        assert!(!alive(&pid));
    }
}

#[tokio::test]
async fn a_session_runs_four_commands_at_once_and_refuses_a_fifth() {
    let go = scratch("four");
    let (_sup, addr, sid, id) =
        command(&format!("while [ ! -e {} ]; do sleep 0.05; done", go.display())).await;
    let body = json!({"session_id": sid});
    for _ in 0..4 {
        assert_eq!(run(addr, &id, body.clone()).await.0, 202);
    }
    assert_eq!(page(addr, &sid).await["running"].as_array().unwrap().len(), 4);
    let (code, out) = run(addr, &id, body.clone()).await;
    assert_eq!(code, 409);
    assert!(out["error"].as_str().unwrap().contains("4 commands"), "{out}");
    // The limit is per session.
    let other = chat_session(&_sup, "");
    assert_eq!(run(addr, &id, json!({"session_id": other})).await.0, 202);

    std::fs::write(&go, "").unwrap();
    wait_messages(addr, &sid, |p| texts(p, "command").len() == 4 && p["running"] == json!([])).await;
    assert_eq!(run(addr, &id, body).await.0, 202);
}

#[tokio::test]
async fn a_command_that_cannot_run_is_refused_at_once() {
    let (sup, addr, sid, _) = command("true").await;
    let id = snippet(
        addr,
        json!({"name": "e", "kind": "command", "content": "{{x}}", "variables": [{"name": "x"}]}),
    )
    .await;
    let (code, out) = run(addr, &id, json!({"session_id": sid, "values": {"x": " "}})).await;
    assert_eq!(code, 400, "{out}");
    let role: Session = serde_json::from_value(json!({
        "id": "w1", "project": "demo", "slice": null, "role": "worker", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0,
    }))
    .unwrap();
    sup.store.insert_session(&role).unwrap();
    let (code, out) = run(addr, &id, json!({"session_id": "w1", "values": {"x": "ls"}})).await;
    assert_eq!(code, 400, "{out}");
    assert!(out["error"].as_str().unwrap().contains("no container"), "{out}");
    sup.archive_session(&sid).unwrap();
    let (code, _) = run(addr, &id, json!({"session_id": sid, "values": {"x": "ls"}})).await;
    assert_eq!(code, 400);
    assert_eq!(page(addr, &sid).await["running"], json!([]));
    assert!(published(&sup, "command_started").is_empty());
}

#[tokio::test]
async fn a_restart_of_hived_marks_the_running_command_as_interrupted() {
    let pid = scratch("restart");
    let (sup, addr, sid, id) = command(&format!("echo $$ > {}; sleep 60", pid.display())).await;
    let (_, body) = run(addr, &id, json!({"session_id": sid})).await;
    wait_for("the command starts", || written(&pid)).await;

    // The next hived on the same database. The first one lives on here only as the test's process.
    let next = Arc::new(Supervisor::new(
        sup.store.clone(),
        sup.runtime.clone(),
        hived::supervisor::RestartPolicy::default(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hived::server::serve(listener, next));

    let page = wait_messages(addr, &sid, |p| p["running"] == json!([])).await;
    assert_eq!(texts(&page, "command"), vec!["[interrupted: Hive restarted]"]);
    assert_eq!(commands(&page)[0]["meta"]["ended"], "interrupted");
    assert_eq!(commands(&page)[0]["meta"]["run_id"], body["run"]["id"]);
    wait_for("what was left of it ends", || !alive(&pid)).await;
    // The first hived sees its command die and adds no second message.
    wait_events(&sup, "command_ended", 1).await;
    assert_eq!(sup.store.list_chat_messages(&sid).unwrap().len(), 1);
}

/// `incus exec`: runs the command on the host in a session of its own after a moment, so it
/// outlives the client as in a real container.
const INCUS: &str = r#"#!/bin/bash
while [ "$1" != exec ]; do shift; done
shift 2
while [ "$1" != -- ]; do
  case "$1" in *=*) mark=$1;; esac
  shift
done
shift
[ "$1" = timeout ] && sleep 0.5
exec 2>/dev/null
setsid env $mark "$@" 2>&1 | cat
"#;

fn fake_incus() {
    use std::os::unix::fs::PermissionsExt;
    static READY: OnceLock<()> = OnceLock::new();
    READY.get_or_init(|| {
        let bin = std::env::temp_dir().join(format!("hived-incus-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("incus"), INCUS).unwrap();
        std::fs::set_permissions(bin.join("incus"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        // SAFETY: set once for this test binary; dir stays for the process lifetime.
        unsafe { std::env::set_var("PATH", path) };
    });
}

fn role_session(id: &str, status: &str) -> Session {
    serde_json::from_value(json!({
        "id": id, "project": "demo", "slice": null, "role": "worker", "container": "box",
        "worktree": "", "command": [], "status": status, "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0,
    }))
    .unwrap()
}

struct HookRuntime {
    on_start: Option<Box<dyn Fn() + Send + Sync>>,
    on_stop: Option<Box<dyn Fn() + Send + Sync>>,
}

impl ContainerRuntime for HookRuntime {
    fn runtime_name(&self) -> &'static str { "hook" }
    fn start_container(&self, _: &ContainerSpec) -> Result<(), String> {
        if let Some(f) = &self.on_start { f(); }
        Ok(())
    }
    fn is_alive(&self, _: &str) -> Result<bool, String> { Ok(true) }
    fn stop_and_delete(&self, _: &str) -> Result<(), String> {
        if let Some(f) = &self.on_stop { f(); }
        Ok(())
    }
}

#[tokio::test]
async fn stop_ends_a_role_sessions_command_inside_its_container() {
    fake_incus();
    let pid = scratch("role");
    let script = format!("echo $$ > {}; sleep 60", pid.display());
    let (sup, addr, _, id) = command(&script).await;
    sup.store.insert_session(&role_session("w1", "running")).unwrap();
    // Once while it runs, once before it has started in the container.
    for (n, wait) in [(1, true), (2, false)] {
        let _ = std::fs::remove_file(&pid);
        let (code, body) = run(addr, &id, json!({"session_id": "w1"})).await;
        assert_eq!(code, 202, "{body}");
        if wait {
            wait_for("the command starts", || written(&pid)).await;
        }
        let rid = body["run"]["id"].as_str().unwrap();
        let (code, _) = http(addr, "POST", &format!("/api/sessions/w1/commands/{rid}/stop"), None).await;
        assert_eq!(code, 204);
        let page = wait_messages(addr, "w1", |p| texts(p, "command").len() == n).await;
        assert_eq!(texts(&page, "command")[n - 1], "[stopped by the user]");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(!written(&pid) || !alive(&pid));
    }
    let _ = std::fs::remove_file(&pid);
}

#[tokio::test]
async fn stop_sleep_and_archive_of_a_role_session_mark_commands_stopped() {
    fake_incus();
    for (action, word) in [("stop", "stopped"), ("sleep", "put to sleep"), ("archive", "archived")] {
        let pid = scratch(&format!("role-{action}"));
        let killer_pid = pid.clone();
        let runtime = Arc::new(HookRuntime {
            on_start: None,
            on_stop: Some(Box::new(move || {
                // Simulate container stop killing `incus exec` before supervisor appends the event.
                if let Ok(p) = std::fs::read_to_string(&killer_pid) {
                    let p = p.trim();
                    let _ = std::process::Command::new("kill").args(["-KILL", "--", &format!("-{p}")]).stderr(std::process::Stdio::null()).status();
                    let _ = std::process::Command::new("kill").args(["-KILL", "--", p]).stderr(std::process::Stdio::null()).status();
                }
                std::thread::sleep(Duration::from_millis(120));
            })),
        });
        let sup = Arc::new(Supervisor::new(
            Arc::new(hived::store::Store::memory().unwrap()),
            runtime,
            hived::supervisor::RestartPolicy::default(),
        ));
        sup.store.insert_session(&role_session("w1", "running")).unwrap();
        let addr = serve(sup.clone()).await;
        let id = snippet(addr, json!({"name": "c", "kind": "command", "content": format!("echo $$ > {}; sleep 60", pid.display())})).await;
        let (code, body) = run(addr, &id, json!({"session_id": "w1"})).await;
        assert_eq!(code, 202, "{body}");
        wait_for("the role command starts", || written(&pid)).await;
        let (code, out) = http(addr, "POST", &format!("/api/sessions/w1/{action}"), Some(json!({}))).await;
        assert_eq!(code, 200, "{out}");
        let page = wait_messages(addr, "w1", |p| !texts(p, "command").is_empty()).await;
        assert_eq!(texts(&page, "command"), vec![format!("[stopped: the session was {word}]")]);
        assert_eq!(commands(&page)[0]["meta"]["ended"], "stopped");
        let _ = std::fs::remove_file(&pid);
    }
}

#[tokio::test]
async fn stop_during_wake_does_not_start_the_command() {
    fake_incus();
    let ran = scratch("woke-ran");
    let store = Arc::new(hived::store::Store::memory().unwrap());
    let stop_store = store.clone();
    let runtime = Arc::new(HookRuntime {
        on_start: Some(Box::new(move || {
            let _ = stop_store.append_event("w1", "archived", "archived");
        })),
        on_stop: None,
    });
    let sup = Arc::new(Supervisor::new(
        store,
        runtime,
        hived::supervisor::RestartPolicy::default(),
    ));
    sup.store.insert_session(&role_session("w1", "sleeping")).unwrap();
    let addr = serve(sup.clone()).await;
    let id = snippet(addr, json!({"name": "c", "kind": "command", "content": format!("touch {}", ran.display())})).await;
    let (code, body) = run(addr, &id, json!({"session_id": "w1"})).await;
    assert_eq!(code, 202, "{body}");
    let page = wait_messages(addr, "w1", |p| !texts(p, "command").is_empty()).await;
    assert_eq!(texts(&page, "command"), vec!["[stopped: the session was archived]"]);
    assert!(!ran.exists(), "command must not start after stop during wake");
}

#[tokio::test]
async fn command_snippet_refuses_stopped_role_and_failed_sequence_frees_turn_slot() {
    // 1. Command snippet refuses a stopped role session with 409 Conflict.
    let sup = Arc::new(Supervisor::new(
        Arc::new(hived::store::Store::memory().unwrap()),
        Arc::new(hived::incus::FakeRuntime::default()),
        hived::supervisor::RestartPolicy::default(),
    ));
    sup.store.insert_session(&role_session("w1", "stopped")).unwrap();
    let addr = serve(sup.clone()).await;
    let cmd_id = snippet(addr, json!({"name": "c", "kind": "command", "content": "echo hi"})).await;
    let (code, body) = run(addr, &cmd_id, json!({"session_id": "w1"})).await;
    assert_eq!(code, 409, "{body}");

    // 2. A Sequence snippet whose second step fails must not leak Driver::Turn.
    struct FailSecond {
        calls: std::sync::atomic::AtomicUsize,
    }
    impl hived::incus::ContainerRuntime for FailSecond {
        fn runtime_name(&self) -> &'static str { "fail-second" }
        fn start_container(&self, _: &hived::incus::ContainerSpec) -> Result<(), String> {
            Err("boom".into())
        }
        fn is_alive(&self, _: &str) -> Result<bool, String> {
            // Step 1 sees container alive and takes Driver::Turn; step 2 sees container gone and fails start_container.
            Ok(self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0)
        }
        fn stop_and_delete(&self, _: &str) -> Result<(), String> { Ok(()) }
    }
    let sup = Arc::new(Supervisor::new(
        Arc::new(hived::store::Store::memory().unwrap()),
        Arc::new(FailSecond { calls: std::sync::atomic::AtomicUsize::new(0) }),
        hived::supervisor::RestartPolicy::default(),
    ));
    sup.store.insert_session(&role_session("w2", "idle")).unwrap();
    let addr = serve(sup.clone()).await;
    let seq_id = snippet(addr, json!({"name": "seq", "kind": "sequence", "steps": ["one", "two"]})).await;
    let (code, body) = run(addr, &seq_id, json!({"session_id": "w2"})).await;
    assert_eq!(code, 500, "{body}");
    wait_for("turn slot freed after failed sequence step", || !sup.turn_active("w2")).await;
}
