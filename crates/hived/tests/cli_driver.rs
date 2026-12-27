//! The real CLI driver against a stand-in `pi` on PATH.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::store::{Session, SessionRole, SessionStatus};
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn a_cli_that_writes_lots_to_stderr_still_finishes_and_reports_it() {
    let dir = std::env::temp_dir().join(format!("hived-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pi = dir.join("pi");
    std::fs::write(
        &pi,
        "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' e >&2\necho 'fatal: no login' >&2\nexit 3\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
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
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let out = CliChatDriver::default().run_turn(&session, "hi", "pi", &Default::default(), &mut |_| {});
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the turn hung on a full stderr pipe");
    assert_eq!(out.exit_code, 3);
    assert!(
        out.assistant_text.contains("fatal: no login"),
        "{}",
        &out.assistant_text[..80.min(out.assistant_text.len())]
    );
    assert!(out.assistant_text.len() < 20_000);
}
