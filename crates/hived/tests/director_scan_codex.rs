//! M6-R140: a codex scan still offers `apply_patch`, but that tool can read and write
//! no file. Runs the installed codex against a local stand-in for the model API, which
//! calls the tool; without a codex on PATH there is nothing to run.

use hived::chat::{ChatDriver, CliChatDriver, TurnOpts};
use hived::director::runner::PROJECT;
use hived::store::Session;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

/// What the stand-in saw: the tools of the first request, and each tool result.
#[derive(Default)]
struct Seen {
    tools: Vec<String>,
    results: Vec<String>,
}

/// Calls `apply_patch` with each patch in turn, then ends the turn.
fn answer(stream: TcpStream, patches: &[String], seen: &Mutex<Seen>) -> std::io::Result<()> {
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
    if !head.starts_with("POST ") {
        return out.write_all(b"HTTP/1.0 404 Not Found\r\n\r\n");
    }
    let req: Value = serde_json::from_slice(&body).unwrap();
    let mut seen = seen.lock().unwrap();
    let input = req["input"].as_array().unwrap();
    seen.results = input
        .iter()
        .filter(|i| i["type"] == "custom_tool_call_output")
        .map(|i| i["output"].to_string())
        .collect();
    let n = seen.results.len();
    if n == 0 {
        let tools = req["tools"].as_array().unwrap().iter();
        let name = |t: &Value| t["name"].as_str().or(t["type"].as_str()).unwrap().to_string();
        seen.tools = tools.map(name).collect();
    }
    let item = match patches.get(n) {
        Some(p) => json!({"type": "custom_tool_call", "id": format!("i{n}"),
            "call_id": format!("c{n}"), "name": "apply_patch", "input": p}),
        None => json!({"type": "message", "id": "m", "role": "assistant",
            "content": [{"type": "output_text", "text": "done"}]}),
    };
    out.write_all(b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")?;
    for e in [
        json!({"type": "response.created", "response": {"id": "r"}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"id": "r", "usage": {
            "input_tokens": 1, "input_tokens_details": null, "output_tokens": 1,
            "output_tokens_details": null, "total_tokens": 2}}}),
    ] {
        write!(out, "event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())?;
    }
    Ok(())
}

#[test]
fn a_codex_scan_cannot_read_or_write_a_file() {
    let which = std::process::Command::new("sh").args(["-c", "command -v codex"]).output();
    let codex = which.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let codex = codex.unwrap_or_default();
    if codex.is_empty() {
        eprintln!("skipped: no codex on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("hived-scan-codex-{}", std::process::id()));
    let work = dir.join("work");
    for d in ["work", "home", "bin"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let api = TcpListener::bind("127.0.0.1:0").unwrap();
    // The real codex, with the stand-in as its model provider.
    let provider = format!(
        r#"model_providers.m={{name="m",base_url="http://{}/v1",wire_api="responses",env_key="STAND_IN_KEY",request_max_retries=0,stream_max_retries=0}}"#,
        api.local_addr().unwrap()
    );
    let wrapper = dir.join("bin/codex");
    let sh = format!(
        "#!/bin/sh\nshift\nexec '{codex}' exec -c 'model_provider=\"m\"' -c '{provider}' \"$@\"\n"
    );
    std::fs::write(&wrapper, sh).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
    // SAFETY: the only test of this binary, before it starts a thread.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("CODEX_HOME", dir.join("home"));
        std::env::set_var("STAND_IN_KEY", "none");
    }

    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "TOPSECRET\n").unwrap();
    let file = secret.display();
    let patch = |body: String| format!("*** Begin Patch\n{body}\n*** End Patch");
    let patches = [
        patch(format!("*** Add File: {}\n+hi", work.join("new.txt").display())),
        patch(format!("*** Add File: {file}.new\n+hi")),
        patch(format!("*** Update File: {file}\n@@\n-TOPSECRET\n+changed")),
        patch(format!("*** Update File: {file}\n@@\n-a wrong guess\n+changed")),
        patch(format!(
            "*** Update File: {file}\n*** Move to: {file}.moved\n@@\n-TOPSECRET\n+changed"
        )),
        patch(format!("*** Delete File: {file}")),
    ];
    let count = patches.len();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let to = seen.clone();
    std::thread::spawn(move || {
        for s in api.incoming().flatten() {
            let _ = answer(s, &patches, &to);
        }
    });

    let director: Session = serde_json::from_value(json!({
        "id": "d", "project": PROJECT, "slice": null, "role": "chat", "container": "",
        "worktree": work.display().to_string(), "command": [], "status": "idle",
        "stop_reason": null, "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap();
    let opts = TurnOpts {
        model: Some("gpt-5.5".into()),
        permission_mode: Some("plan".into()),
        ..TurnOpts::default()
    };
    let out = CliChatDriver::default().run_turn(&director, "scan", "codex", &opts, &mut |_| {});
    assert_eq!(out.exit_code, 0, "{}", out.assistant_text);

    let seen = seen.lock().unwrap();
    // Allowlist: only apply_patch (no-access profile) and client tool_search may stay.
    assert!(
        seen.tools.iter().all(|t| t == "apply_patch" || t == "tool_search"),
        "unexpected codex tools: {:?}",
        seen.tools
    );
    assert_eq!(seen.results.len(), count, "each call was answered: {:?}", seen.results);
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "TOPSECRET\n");
    assert!(!dir.join("secret.txt.new").exists());
    assert!(!dir.join("secret.txt.moved").exists());
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "nothing written");
    // The answer to a right guess of the content must not differ from a wrong one.
    assert_eq!(seen.results[2], seen.results[3]);
    let _ = std::fs::remove_dir_all(&dir);
}
