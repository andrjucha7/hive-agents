//! agent-clean-start: no process hived starts inherits hived's own variables (`HIVED_*`,
//! `CF_ACCESS_*`). Made-up values only; the fake programs report presence, never a value.

mod common;

use hived::chat::{ChatDriver, CliChatDriver};
use hived::loops::{LoopRunner, LoopSpec, RunControl, SystemLoopRunner, Trigger};
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::StartSessionRequest;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Removed names, among them one hived does not read yet and one a session may re-add on purpose.
const OWN: [&str; 7] = [
    "HIVED_COORDINATOR_TOKEN",
    "HIVED_SOME_FUTURE_SETTING",
    "HIVED_URL",
    "CF_ACCESS_CLIENT_ID",
    "CF_ACCESS_CLIENT_SECRET",
    "CF_ACCESS_TEAM",
    "CF_ACCESS_AUD",
];
/// Names that stay.
const KEPT: [&str; 5] = [
    "PATH",
    "HOME",
    "DBUS_SESSION_BUS_ADDRESS",
    "HIVE_RUNNER",
    "AGENT_CLEAN_KEEP",
];

/// Writes `name=present|absent` for each listed name to `report`, then exits.
fn fake(report: &Path) -> String {
    let names: Vec<_> = OWN.iter().chain(KEPT.iter()).copied().collect();
    let report = report.display();
    let test =
        r#"if eval "[ -n \"\${$n+x}\" ]"; then echo "$n=present"; else echo "$n=absent"; fi"#;
    format!(
        "#!/bin/sh\nfor n in {}; do\n  {test}\ndone > {report}.tmp\nmv {report}.tmp {report}\n",
        names.join(" ")
    )
}

fn setup() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("hived-clean-start-{}", std::process::id()));
    let bin = dir.join("bin");
    let home = dir.join("user-home");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let report = dir.join("report");
    for prog in ["claude", "bash"] {
        std::fs::write(bin.join(prog), fake(&report)).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(bin.join(prog), mode).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: this test binary runs a single test, and this runs before the Tokio runtime starts.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("HOME", &home);
        std::env::set_var("HIVE_HOME", dir.join("home"));
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/fake-clean-bus");
        std::env::set_var("HIVE_RUNNER", "fake-runner");
        std::env::set_var("AGENT_CLEAN_KEEP", "kept");
        for (i, name) in OWN.iter().enumerate() {
            std::env::set_var(name, format!("made-up-{i}"));
        }
    }
    (dir, report)
}

/// Waits for the fake's report, checks it and removes it. Prints names only.
async fn check_with_overrides(what: &str, report: &Path, allowed_own: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !report.exists() {
        assert!(
            Instant::now() < deadline,
            "{what}: the fake program never ran"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let text = std::fs::read_to_string(report).unwrap();
    std::fs::remove_file(report).unwrap();
    for name in OWN {
        if allowed_own.contains(&name) {
            assert!(
                text.contains(&format!("{name}=present")),
                "{what}: explicit override {name} is missing"
            );
        } else {
            assert!(
                text.contains(&format!("{name}=absent")),
                "{what}: {name} is present"
            );
        }
    }
    for name in KEPT {
        assert!(
            text.contains(&format!("{name}=present")),
            "{what}: {name} is missing"
        );
    }
}

async fn check(what: &str, report: &Path) {
    check_with_overrides(what, report, &[]).await;
}

fn chat(sup: &hived::supervisor::Supervisor, dir: &Path) -> String {
    sup.start_session(StartSessionRequest {
        project: "p".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: dir.display().to_string(),
        command: Vec::new(),
        env: Default::default(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    })
    .unwrap()
    .id
}

async fn post(addr: std::net::SocketAddr, path: &str, body: Value) -> (u16, Value) {
    let url = format!("http://{addr}{path}");
    tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let mut res = agent
            .post(&url)
            .header("content-type", "application/json")
            .send(body.to_string())
            .unwrap();
        let text = res.body_mut().read_to_string().unwrap();
        (
            res.status().as_u16(),
            serde_json::from_str(&text).unwrap_or(Value::Null),
        )
    })
    .await
    .unwrap()
}

#[test]
fn no_child_sees_hiveds_own_values() {
    let (dir, report) = setup();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let sup = common::supervisor(None);
        let sid = chat(&sup, &work);
        let session: Session = sup.store.get_session(&sid).unwrap().unwrap();

        // A headless turn.
        let s = session.clone();
        tokio::task::spawn_blocking(move || {
            CliChatDriver::default().run_turn(&s, "hi", "claude", &Default::default(), &mut |_| {})
        })
        .await
        .unwrap();
        check("headless turn", &report).await;

        // A loop.
        let spec = LoopSpec {
            name: Some("l".into()),
            cli: Some("claude".into()),
            prompt_or_cmd: Some("hi".into()),
            trigger: Some(Trigger::Manual),
            ..Default::default()
        };
        let item = Store::memory().unwrap().create_loop_spec(&spec).unwrap();
        tokio::task::spawn_blocking(move || {
            SystemLoopRunner.execute(&item, &RunControl::new(Duration::from_secs(10)))
        })
        .await
        .unwrap();
        check("loop", &report).await;

        // A TUI.
        let s = sup.clone();
        let id = sid.clone();
        let tui = tokio::task::spawn_blocking(move || s.start_tui(&id, Some(80), Some(24)))
            .await
            .unwrap();
        assert!(tui.is_ok(), "the TUI did not start");
        check("TUI", &report).await;
        sup.end_tui(&sid);

        let addr = common::serve(sup.clone()).await;

        // A terminal (its shell is the fake `bash`).
        let body =
            json!({"target": "host", "cwd": work.display().to_string(), "cols": 80, "rows": 24});
        let (code, _) = post(addr, "/api/terminals", body).await;
        assert_eq!(code, 200);
        check("terminal", &report).await;

        // A command snippet (runs through the fake `bash`).
        let (code, v) = post(
            addr,
            "/api/snippets",
            json!({"name": "c", "kind": "command", "content": "true"}),
        )
        .await;
        assert_eq!(code, 201);
        let snip = v["snippet"]["id"].as_str().unwrap().to_string();
        let (code, _) = post(
            addr,
            &format!("/api/snippets/{snip}/run"),
            json!({"session_id": sid}),
        )
        .await;
        assert_eq!(code, 202);
        check("snippet", &report).await;

        // Explicit post-clean overrides stay (e.g. Queen HIVED_URL or explicit MCP server env).
        let status = hived::child_start::command("claude")
            .env("HIVED_URL", "http://127.0.0.1:9")
            .status()
            .unwrap();
        assert!(status.success());
        check_with_overrides("command override", &report, &["HIVED_URL"]).await;

        let out = hived::child_start::run_with_timeout(
            "claude",
            &[],
            None,
            Some(&[("HIVED_URL", "http://127.0.0.1:9")]),
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        assert_eq!(out.status_code, 0);
        check_with_overrides("run_with_timeout override", &report, &["HIVED_URL"]).await;

        let (_pty, pts) = pty_process::open().unwrap();
        let mut child = hived::child_start::pty_command("claude")
            .env("HIVED_URL", "http://127.0.0.1:9")
            .spawn(pts)
            .unwrap();
        let _ = child.wait().await;
        check_with_overrides("pty_command override", &report, &["HIVED_URL"]).await;

        let _ = std::fs::remove_dir_all(&dir);
    });
}
