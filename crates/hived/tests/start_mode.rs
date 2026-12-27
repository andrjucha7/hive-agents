//! `POST /api/sessions` keeps the permission mode it gets (M6-R169): the terminal view of a new
//! session starts in it, before any chat turn.

mod common;

use hived::chat::FakeChatDriver;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn post(addr: SocketAddr, path: &str, body: Value) -> (u16, Value) {
    let url = format!("http://{addr}{path}");
    tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let mut res = agent
            .post(url)
            .header("content-type", "application/json")
            .send(body.to_string())
            .unwrap();
        let text = res.body_mut().read_to_string().unwrap();
        let v = serde_json::from_str(&text).unwrap_or(Value::Null);
        (res.status().as_u16(), v)
    })
    .await
    .unwrap()
}

/// One test: it changes PATH.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_keeps_its_mode_and_its_terminal_view_starts_in_it() {
    let dir = std::env::temp_dir().join(format!("hived-start-mode-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let claude = dir.join("claude");
    let fake = "#!/bin/bash\nfor a; do echo \"$a\"; done > args.tmp\nmv args.tmp args\nexec sleep 60\n";
    std::fs::write(&claude, fake).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: the only test of this process, before anything else reads the environment.
    unsafe {
        let path = std::env::var("PATH").unwrap();
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
        std::env::set_var("HIVE_HOME", dir.join("home"));
    }
    let sup = common::supervisor(Some(Arc::new(FakeChatDriver::default())));
    let addr = common::serve(sup.clone()).await;
    let req = |mode: Value| json!({"project": "p", "role": "chat", "worktree": dir, "cli": "claude", "permission_mode": mode});

    // Stored, what the terminal view runs with, and the argument of the CLI.
    for (mode, stored, runs, arg) in [
        (json!("plan"), json!("plan"), "plan", "plan"),
        (json!("ask"), json!("ask"), "ask", "manual"),
        (json!("full"), json!("full"), "auto_edit", "acceptEdits"),
        (Value::Null, Value::Null, "auto_edit", "acceptEdits"),
    ] {
        let (code, v) = post(addr, "/api/sessions", req(mode)).await;
        assert_eq!(code, 201, "{v}");
        let id = v["session"]["id"].as_str().unwrap().to_string();
        let kept = sup.store.get_session(&id).unwrap().unwrap().permission_mode;
        assert_eq!(json!(kept), stored);
        let _ = std::fs::remove_file(dir.join("args"));
        let (code, v) = post(addr, &format!("/api/sessions/{id}/tui"), json!({})).await;
        assert_eq!((code, v["permission_mode"].as_str()), (200, Some(runs)), "{v}");
        let end = Instant::now() + Duration::from_secs(15);
        while !dir.join("args").exists() {
            assert!(Instant::now() < end, "the CLI did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains(&format!("--permission-mode\n{arg}\n")), "{args}");
        sup.end_tui(&id);
    }

    let before = sup.store.list_sessions().unwrap().len();
    let (code, v) = post(addr, "/api/sessions", req(json!("yolo"))).await;
    assert_eq!(code, 400, "{v}");
    assert!(v.to_string().contains("invalid permission_mode"), "{v}");
    assert_eq!(sup.store.list_sessions().unwrap().len(), before);
    let _ = std::fs::remove_dir_all(&dir);
}
