//! Hive-role prompts run inside the session's container, against a stand-in `incus` on PATH.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::store::{Session, SessionRole, SessionStatus, Store};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn session(role: SessionRole, container: &str) -> Session {
    Session {
        id: "s".into(),
        project: "acme".into(),
        slice: Some("s7".into()),
        role,
        container: container.into(),
        worktree: String::new(),
        command: vec![],
        status: SessionStatus::Running,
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
    }
}

#[test]
fn role_prompts_run_in_their_container_and_never_on_the_host() {
    let dir = std::env::temp_dir().join(format!("hived-role-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let args = dir.join("incus-args");
    let host_ran = dir.join("host-ran");
    script(
        &dir.join("incus"),
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\necho 'from the container'",
            args.display()
        ),
    );
    script(
        &dir.join("pi"),
        &format!("touch {}\necho 'from the host'", host_ran.display()),
    );
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("PATH", path) };

    let store = Arc::new(Store::open(&dir.join("hived.db")).unwrap());
    let driver = CliChatDriver::new("hive").with_policy(store);
    let out = driver.run_turn(
        &session(SessionRole::Worker, "acme-worker-s7"),
        "run hostname",
        "pi",
        &Default::default(),
        &mut |_| {},
    );
    assert_eq!(out.exit_code, 0, "{}", out.assistant_text);
    assert_eq!(out.assistant_text.trim(), "from the container");
    let argv: Vec<String> = std::fs::read_to_string(&args)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let sep = argv
        .iter()
        .position(|a| a == "--")
        .expect("no -- before the CLI argv");
    assert_eq!(
        &argv[..6],
        [
            "--project",
            "hive",
            "exec",
            "acme-worker-s7",
            "--cwd",
            "/work"
        ]
    );
    // The CLI runs behind the wrapper that gives the turn its own process group.
    assert_eq!(argv[sep + 1], "setsid");
    assert_eq!(&argv[argv.len() - 3..], ["pi", "-p", "run hostname"]);
    let env: Vec<&str> = argv[6..sep]
        .chunks(2)
        .map(|kv| {
            assert_eq!(kv[0], "--env");
            kv[1].as_str()
        })
        .collect();
    for want in [
        "HIVE_PROJECT=acme",
        "HIVE_ROLE=worker",
        "HIVE_SLICE=s7",
        "GH_TOKEN=",
        "GITHUB_TOKEN=",
    ] {
        assert!(env.contains(&want), "missing {want} in {env:?}");
    }
    // The role's policy reaches the turn just as it reaches the container at start.
    for key in [
        "HIVE_CLI=",
        "HIVE_ALLOW_WRITE=",
        "HIVE_ALLOW_SEND=",
        "HIVE_ALLOW_SPEND=",
        "HIVE_ENABLED_MCPS=",
    ] {
        assert!(
            env.iter().any(|e| e.starts_with(key)),
            "missing {key} in {env:?}"
        );
    }
    assert!(!host_ran.exists(), "the CLI ran on the host");

    let out = driver.run_turn(
        &session(SessionRole::Queen, ""),
        "hi",
        "pi",
        &Default::default(),
        &mut |_| {},
    );
    assert_ne!(out.exit_code, 0);
    assert!(
        out.assistant_text.contains("no container"),
        "{}",
        out.assistant_text
    );
    assert!(
        !host_ran.exists(),
        "a role session without a container fell back to the host"
    );
}
