//! Cancel kills the real CLI driver's process group: the CLI and its children.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::store::{Session, SessionRole, SessionStatus};
use hived::stream::TurnPiece;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// True while the process lives (a zombie counts as gone).
fn alive(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|r| !r.trim_start().starts_with('Z')),
        Err(_) => false,
    }
}

#[test]
fn cancel_kills_the_cli_and_its_children_and_keeps_the_streamed_text() {
    let dir = std::env::temp_dir().join(format!("hived-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let claude = dir.join("claude");
    let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"half way"}},"session_id":"n1"}"#;
    std::fs::write(
        &claude,
        format!(
            "#!/bin/sh\necho $$ > {d}/pid\nsleep 60 &\necho $! > {d}/child\necho '{delta}'\nwait\n",
            d = dir.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };

    let session = Session {
        id: "s".into(),
        project: "p".into(),
        slice: None,
        role: SessionRole::Chat,
        container: String::new(),
        worktree: String::new(),
        command: vec![],
        status: SessionStatus::Idle,
        stop_reason: None,
        restart_count: 0,
        created_at: 0,
        updated_at: 0,
        cli: None,
        model: None,
        effort: None,
        native_session_id: None,
        last_activity_at: 0,
        permission_mode: None,
    };
    let driver = Arc::new(CliChatDriver::default());
    let (tx, rx) = mpsc::channel();
    let (first_tx, first) = mpsc::channel();
    let (d, s) = (driver.clone(), session.clone());
    std::thread::spawn(move || {
        let mut text = String::new();
        let out = d.run_turn(&s, "hi", "claude", &Default::default(), &mut |p| {
            if let TurnPiece::Text(t) = p {
                text.push_str(&t);
                let _ = first_tx.send(());
            }
        });
        let _ = tx.send((out, text));
    });

    let child = dir.join("child");
    let started = Instant::now();
    while !child.exists() || std::fs::read_to_string(&child).unwrap().trim().is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the CLI never started"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    first
        .recv_timeout(Duration::from_secs(30))
        .expect("no text from the CLI");
    let pid = std::fs::read_to_string(dir.join("pid"))
        .unwrap()
        .trim()
        .to_string();
    let child = std::fs::read_to_string(child).unwrap().trim().to_string();
    assert!(alive(&pid) && alive(&child));

    // Wide for a busy host, but well under the 60 s the child would live by itself.
    let limit = Duration::from_secs(20);
    driver.cancel(&session);
    let (out, text) = rx
        .recv_timeout(limit)
        .expect("the turn did not end after cancel");
    assert_ne!(out.exit_code, 0);
    assert_eq!(text, "half way");
    let started = Instant::now();
    while alive(&pid) || alive(&child) {
        assert!(started.elapsed() < limit, "a CLI process is left running");
        std::thread::sleep(Duration::from_millis(10));
    }
}
