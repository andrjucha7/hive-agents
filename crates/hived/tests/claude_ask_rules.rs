//! M6-R58: a category on ask reaches the approval hub although claude's own
//! settings allow its tools. Runs the installed claude with a temp HOME against a
//! local stand-in for the model API; without a claude on PATH there is nothing to run.

use hived::chat::{CliChatDriver, SendPromptRequest};
use hived::events::EventHub;
use hived::incus::FakeRuntime;
use hived::permissions::approvals::{Answer, ApprovalHub};
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The model's side: asks for `touch ran` once, then ends the turn.
fn answer(stream: TcpStream) -> std::io::Result<()> {
    let mut r = BufReader::new(stream);
    let (mut head, mut len) = (String::new(), 0);
    r.read_line(&mut head)?;
    loop {
        let mut line = String::new();
        r.read_line(&mut line)?;
        let line = line.trim().to_ascii_lowercase();
        if let Some(n) = line.strip_prefix("content-length:") {
            len = n.trim().parse().unwrap();
        }
        if line.is_empty() {
            break;
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let mut out = r.into_inner();
    let req: Value = serde_json::from_slice(&body).unwrap_or_default();
    if !head.starts_with("POST /v1/messages") || head.contains("count_tokens") {
        return out.write_all(b"HTTP/1.0 404 Not Found\r\n\r\n");
    }
    let done = req["messages"].to_string().contains("tool_result");
    let bash = req["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t["name"] == "Bash"));
    let (block, delta, stop) = if done || !bash {
        (
            json!({"type": "text", "text": ""}),
            json!({"type": "text_delta", "text": "done"}),
            "end_turn",
        )
    } else {
        let input = json!({"command": "touch ran"}).to_string();
        (
            json!({"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}),
            json!({"type": "input_json_delta", "partial_json": input}),
            "tool_use",
        )
    };
    let events = [
        json!({"type": "message_start", "message": {"id": "m", "type": "message",
            "role": "assistant", "model": req["model"], "content": [], "stop_reason": null,
            "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
        json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null},
            "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    out.write_all(b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")?;
    for e in events {
        write!(out, "event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())?;
    }
    Ok(())
}

#[test]
fn a_tool_the_users_claude_settings_allow_still_waits_for_the_card() {
    let installed = std::process::Command::new("claude")
        .arg("--version")
        .output();
    if !installed.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no claude on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("hived-ask-rules-{}", std::process::id()));
    let work = dir.join("work");
    std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        dir.join("home/.claude/settings.json"),
        // With bubblewrap and socat installed, claude's sandbox allows Bash as well.
        r#"{"permissions":{"allow":["Bash"]},
            "sandbox":{"enabled":true,"autoAllowBashIfSandboxed":true}}"#,
    )
    .unwrap();
    let api = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", api.local_addr().unwrap());
    // SAFETY: the only test of this binary, before it starts a thread.
    unsafe {
        for (k, _) in std::env::vars() {
            if k.starts_with("CLAUDE") || k.starts_with("ANTHROPIC") {
                std::env::remove_var(k);
            }
        }
        std::env::set_var("HOME", dir.join("home"));
        std::env::set_var("ANTHROPIC_BASE_URL", url);
        std::env::set_var("ANTHROPIC_API_KEY", "none");
        std::env::set_var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    }
    std::thread::spawn(move || {
        for s in api.incoming().flatten() {
            std::thread::spawn(move || answer(s));
        }
    });

    let store = Arc::new(Store::open(&dir.join("hived.db")).unwrap());
    // Its tool ask is an ask rule too: the two must not replace each other.
    let server = json!({"name": "github", "transport": "stdio", "command": "true"});
    let server = serde_json::from_value(server).unwrap();
    let id = store.create_mcp_server(&server).unwrap().id;
    store.set_mcp_tool_rule(&id, "merge", Some("ask")).unwrap();
    let hub = Arc::new(ApprovalHub::new(store.clone(), Arc::new(EventHub::new())));
    let driver = CliChatDriver::new("hive").with_approvals(hub.clone());
    let sup = Supervisor::new(
        store,
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_chat_driver(Arc::new(driver));
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: work.to_str().unwrap().into(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let sid = sup.start_session(req).unwrap().id;
    let prompt = SendPromptRequest {
        prompt: "touch ran".into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: Some("ask".into()),
    };
    sup.submit_prompt(&sid, &prompt).unwrap();
    std::thread::scope(|s| {
        let turn = s.spawn(|| sup.drain_session_queue(&sid).unwrap());
        let end = Instant::now() + Duration::from_secs(60);
        let card = loop {
            if let Some(a) = hub.list(Some("pending"), Some(&sid)).unwrap().pop() {
                break a;
            }
            let ended = turn.is_finished() || Instant::now() > end;
            assert!(
                !ended,
                "no card; the command ran: {}",
                work.join("ran").exists()
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            (card.tool.as_str(), card.category.as_str()),
            ("Bash", "shell")
        );
        assert!(!work.join("ran").exists(), "ran before the answer");
        hub.answer(&card.id, &Answer::new("allow", None)).unwrap();
        turn.join().unwrap();
    });
    assert!(work.join("ran").exists(), "the allowed command did not run");
    let _ = std::fs::remove_dir_all(&dir);
}
