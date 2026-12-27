//! F2: a turn's text and tool blocks reach the app while it runs, and the daemon stays responsive.

use hived::chat::{ChatDriver, TurnOutput};
use hived::store::{Session, SessionRole};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::{next_json, serve};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Plays back fixed pieces, optionally after the test lets it go.
struct ScriptedDriver {
    pieces: Vec<TurnPiece>,
    reply: String,
    gate: Mutex<Option<mpsc::Receiver<()>>>,
    native: Option<String>,
}

impl ChatDriver for ScriptedDriver {
    fn run_turn(
        &self,
        _session: &Session,
        _prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        if let Some(gate) = self.gate.lock().unwrap().take() {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        }
        for p in &self.pieces {
            emit(p.clone());
        }
        TurnOutput {
            assistant_text: self.reply.clone(),
            native_session_id: self.native.clone(),
            exit_code: 0,
        }
    }
}

fn supervisor(driver: ScriptedDriver) -> Arc<Supervisor> {
    common::supervisor(Some(Arc::new(driver)))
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

async fn http(addr: std::net::SocketAddr, method: &str, path: &str, body: Option<Value>) -> Value {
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
    assert!(head.contains(" 200 ") || head.contains(" 202 "), "{head}");
    serde_json::from_str(body).unwrap()
}

#[tokio::test]
async fn a_turn_streams_tool_blocks_and_text_live_and_stores_the_reply_once() {
    let sup = supervisor(ScriptedDriver {
        pieces: vec![
            TurnPiece::Message {
                kind: "tool_use".into(),
                content: "Bash".into(),
                meta: Some(json!({"command": "echo hi"})),
            },
            TurnPiece::Text("Hel".into()),
            TurnPiece::Text("lo".into()),
        ],
        reply: "Hello".into(),
        gate: Mutex::new(None),
        native: None,
    });
    let id = chat_session(&sup);
    let addr = serve(sup).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/events"))
        .await
        .unwrap();

    http(
        addr,
        "POST",
        &format!("/api/sessions/{id}/prompt"),
        Some(json!({"prompt": "say hello"})),
    )
    .await;

    let mut seen = Vec::new();
    loop {
        let ev = next_json(&mut ws).await;
        let done = ev["type"] == "chat_message" && ev["message"]["kind"] == "assistant";
        seen.push(ev);
        if done {
            break;
        }
    }

    let tool = seen
        .iter()
        .position(|e| e["type"] == "chat_message" && e["message"]["kind"] == "tool_use")
        .expect("tool block published");
    let deltas: Vec<&Value> = seen.iter().filter(|e| e["type"] == "chat_delta").collect();
    let first_delta = seen.iter().position(|e| e["type"] == "chat_delta").unwrap();
    assert!(
        tool < first_delta,
        "tool block arrives as it happens, before later text"
    );
    let text: String = deltas.iter().map(|d| d["text"].as_str().unwrap()).collect();
    assert_eq!(text, "Hello");
    let reply = seen.last().unwrap();
    for d in &deltas {
        assert_eq!(d["session_id"], json!(id));
        assert_eq!(d["turn"], reply["message"]["turn"]);
    }

    let stored = http(addr, "GET", &format!("/api/sessions/{id}/messages"), None).await;
    let assistant: Vec<&Value> = stored["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "assistant")
        .collect();
    assert_eq!(assistant.len(), 1);
    assert_eq!(assistant[0]["content"], json!("Hello"));
}

#[tokio::test]
async fn other_requests_answer_while_a_turn_runs() {
    let (release, gate) = mpsc::channel();
    let sup = supervisor(ScriptedDriver {
        pieces: vec![TurnPiece::Text("late".into())],
        reply: "late".into(),
        gate: Mutex::new(Some(gate)),
        native: None,
    });
    let busy = chat_session(&sup);
    let other = chat_session(&sup);
    let addr = serve(sup).await;

    http(
        addr,
        "POST",
        &format!("/api/sessions/{busy}/prompt"),
        Some(json!({"prompt": "take your time"})),
    )
    .await;

    for path in [
        "/api/dashboard".to_string(),
        format!("/api/sessions/{other}/messages"),
    ] {
        let started = Instant::now();
        tokio::time::timeout(Duration::from_secs(1), http(addr, "GET", &path, None))
            .await
            .unwrap_or_else(|_| panic!("{path} blocked behind the running turn"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    release.send(()).unwrap();
}

#[test]
fn only_a_claude_turn_sets_the_id_claude_resumes_with() {
    let sup = supervisor(ScriptedDriver {
        pieces: Vec::new(),
        reply: "ok".into(),
        gate: Mutex::new(None),
        native: Some("0198-codex-thread".into()),
    });
    let id = chat_session(&sup);
    let prompt = |cli: &str| hived::chat::SendPromptRequest {
        prompt: "hi".into(),
        cli: Some(cli.into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.submit_prompt(&id, &prompt("codex")).unwrap();
    sup.drain_session_queue(&id).unwrap();
    assert_eq!(
        sup.store
            .get_session(&id)
            .unwrap()
            .unwrap()
            .native_session_id,
        None
    );

    sup.submit_prompt(&id, &prompt("claude")).unwrap();
    sup.drain_session_queue(&id).unwrap();
    assert_eq!(
        sup.store
            .get_session(&id)
            .unwrap()
            .unwrap()
            .native_session_id
            .as_deref(),
        Some("0198-codex-thread")
    );
}

/// Streams `before`, waits for the test, then streams `after`.
struct PausingDriver {
    before: Vec<TurnPiece>,
    gate: Mutex<Option<mpsc::Receiver<()>>>,
    after: Vec<TurnPiece>,
    reply: String,
}

impl ChatDriver for PausingDriver {
    fn run_turn(
        &self,
        _session: &Session,
        _prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.before.iter().cloned().for_each(&mut *emit);
        if let Some(gate) = self.gate.lock().unwrap().take() {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        }
        self.after.iter().cloned().for_each(&mut *emit);
        TurnOutput {
            assistant_text: self.reply.clone(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

#[tokio::test]
async fn a_client_that_loads_mid_turn_resumes_it_without_gaps_or_repeats() {
    let (release, gate) = mpsc::channel();
    let sup = common::supervisor(Some(Arc::new(PausingDriver {
        before: vec![TurnPiece::Text("Hel".into()), TurnPiece::Flush],
        gate: Mutex::new(Some(gate)),
        after: vec![TurnPiece::Text("lo".into())],
        reply: "Hello".into(),
    })));
    let id = chat_session(&sup);
    let addr = serve(sup).await;
    let (mut first, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/events"))
        .await
        .unwrap();
    http(
        addr,
        "POST",
        &format!("/api/sessions/{id}/prompt"),
        Some(json!({"prompt": "say hello"})),
    )
    .await;
    while next_json(&mut first).await["type"] != "chat_delta" {}

    // A reload: fetch the session, then subscribe from the snapshot's seq.
    let page = http(addr, "GET", &format!("/api/sessions/{id}/messages"), None).await;
    let streaming = &page["streaming"];
    assert_eq!(streaming["text"], json!("Hel"));
    let turn = streaming["turn"].clone();
    let (mut resumed, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/api/ws/events?since={}&boot={}",
        streaming["seq"],
        page["boot"].as_str().unwrap()
    ))
    .await
    .unwrap();
    assert_eq!(next_json(&mut resumed).await["type"], "hello");
    release.send(()).unwrap();

    let mut text = streaming["text"].as_str().unwrap().to_string();
    let reply = loop {
        let ev = next_json(&mut resumed).await;
        assert_ne!(ev["type"], "resync");
        if ev["type"] == "chat_delta" {
            assert_eq!(ev["turn"], turn);
            text.push_str(ev["text"].as_str().unwrap());
        }
        if ev["type"] == "chat_message" && ev["message"]["kind"] == "assistant" {
            break ev;
        }
    };
    assert_eq!(text, "Hello");
    assert_eq!(reply["message"]["content"], json!("Hello"));

    let after = http(addr, "GET", &format!("/api/sessions/{id}/messages"), None).await;
    assert_eq!(after["streaming"], Value::Null);
}

/// Streams some text, then panics, like a parser bug mid-turn.
struct PanickingDriver;

impl ChatDriver for PanickingDriver {
    fn run_turn(
        &self,
        _session: &Session,
        _prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        emit(TurnPiece::Text("Hel".into()));
        emit(TurnPiece::Flush);
        panic!("driver bug");
    }
}

#[test]
fn a_turn_that_panics_fails_the_session_and_leaves_no_turn_behind() {
    let sup = common::supervisor(Some(Arc::new(PanickingDriver)));
    let id = chat_session(&sup);
    let prompt = hived::chat::SendPromptRequest {
        prompt: "hi".into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    let (_, started) = sup.submit_prompt(&id, &prompt).unwrap();
    assert!(started);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sup.drain_session_queue(&id)
    }));
    assert!(unwound.is_err());

    assert!(
        sup.events.in_flight(&id).is_none(),
        "no resumable turn left"
    );
    let status = sup.store.get_session(&id).unwrap().unwrap().status;
    assert_eq!(status, hived::store::SessionStatus::Failed);
    let (_, started) = sup.submit_prompt(&id, &prompt).unwrap();
    assert!(started, "the session can run turns again");
}
