//! M6-R73, M6-R82: host agy turns, agy loops, the login check and the usage read (quota-axi calls
//! agy) get a session bus address when hived has none, as under systemd.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::loops::{LoopRunner, LoopSpec, RunControl, SystemLoopRunner, Trigger};
use hived::providers::detect::{CHECK_TIMEOUT, detect_with};
use hived::providers::usage::read_usage_with;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[test]
fn host_agy_gets_a_session_bus_address_when_hived_has_none() {
    let dir = std::env::temp_dir().join(format!("hived-agy-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Reports the address on stderr and fails, so the turn's text carries it.
    let body = "#!/bin/sh\necho \"bus=[$DBUS_SESSION_BUS_ADDRESS]\" >&2\nexit 3\n";
    for cli in ["agy", "pi"] {
        std::fs::write(dir.join(cli), body).unwrap();
        std::fs::set_permissions(dir.join(cli), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Reports the address as agy's error, which becomes the usage entry's reason.
    let quota = r#"#!/bin/sh
echo "{\"providers\":[{\"provider\":\"agy\",\"state\":{\"error\":\"bus=[$DBUS_SESSION_BUS_ADDRESS]\"}}]}"
"#;
    std::fs::write(dir.join("quota-axi"), quota).unwrap();
    let mode = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dir.join("quota-axi"), mode).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let set_bus = |v: Option<&str>| {
        // SAFETY: this test binary runs a single test, so no other thread uses the environment.
        unsafe {
            std::env::set_var("PATH", &path);
            match v {
                Some(v) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", v),
                None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
            }
        }
    };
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
    let turn = |cli: &str| {
        CliChatDriver::default()
            .run_turn(&session, "hi", cli, &Default::default(), &mut |_| {})
            .assistant_text
    };
    // The script's line is no login answer, so the check reports it as the reason.
    let check = || {
        let found = detect_with(dir.to_str().unwrap(), CHECK_TIMEOUT);
        let agy = found.into_iter().find(|e| e.cli == "agy").unwrap();
        agy.login.reason.unwrap_or_default()
    };
    let usage = || {
        let read = read_usage_with(dir.to_str().unwrap(), Duration::from_secs(10));
        let agy = read.into_iter().find(|e| e.cli == "agy").unwrap();
        agy.reason.unwrap_or_default()
    };

    let run_loop = |cli: &str| {
        let spec = LoopSpec {
            name: Some("l".into()),
            cli: Some(cli.into()),
            prompt_or_cmd: Some("hi".into()),
            trigger: Some(Trigger::Manual),
            ..Default::default()
        };
        let item = Store::memory().unwrap().create_loop_spec(&spec).unwrap();
        SystemLoopRunner
            .execute(&item, &RunControl::new(Duration::from_secs(10)))
            .1
    };

    set_bus(None);
    let text = turn("agy");
    assert!(text.contains("bus=[unix:path=/run/user/"), "{text}");
    let text = check();
    assert!(text.contains("bus=[unix:path=/run/user/"), "{text}");
    let text = run_loop("agy");
    assert!(text.contains("bus=[unix:path=/run/user/"), "{text}");
    let text = usage();
    assert!(text.contains("bus=[unix:path=/run/user/"), "{text}");
    for text in [turn("pi"), run_loop("pi")] {
        assert!(text.contains("bus=[]"), "only agy gets it: {text}");
    }
    set_bus(Some("unix:path=/own"));
    let text = turn("agy");
    assert!(text.contains("bus=[unix:path=/own]"), "{text}");
    let text = check();
    assert!(text.contains("bus=[unix:path=/own]"), "{text}");
    let text = usage();
    assert!(text.contains("bus=[unix:path=/own]"), "{text}");
}
