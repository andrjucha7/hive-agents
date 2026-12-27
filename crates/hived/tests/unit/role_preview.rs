//! Unit tests of `src/role_preview.rs`, which includes this file as its module `tests`.

use super::*;
use serde_json::json;

fn want() -> Want {
    Want {
        slice: "s1".into(),
        slot: "p1".into(),
        port: 21000,
        commit: "a".repeat(40),
        command: "run-the-app".into(),
        env: [("KEY".to_string(), "it's a key".to_string())].into(),
        timeout: 900,
        idle: 100,
    }
}

#[test]
fn a_preview_has_limits_and_nothing_of_the_host() {
    let var = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "net".to_string());
    let settings = Settings::from_vars(var, "/none".as_ref(), ([127, 0, 0, 1], 7878).into()).unwrap();
    let rt = IncusCliRuntime::new("image", "default");
    let steps = Previews::new(&rt, &settings).steps("Demo", &want(), "net", "box");
    let text = format!("{steps:?}");
    for part in ["limits.cpu=2", "limits.memory=4GiB", "limits.processes=2000", "size=20GiB",
        "security.nesting=false", "user.hive.project=demo", "listen=tcp:127.0.0.1:21000"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    for part in ["disk", "source=", "unix:", "environment.", "a key", "run-the-app"] {
        assert!(!text.contains(part), "{part}: {text}");
    }
}

#[test]
fn only_the_queen_and_the_own_guard_reach_a_preview() {
    let store = std::sync::Arc::new(crate::store::Store::memory().unwrap());
    let rt = std::sync::Arc::new(crate::incus::FakeRuntime::default());
    let sup = Supervisor::new(store, rt, crate::supervisor::RestartPolicy::default());
    let ask = |role, msg: Value| {
        let who = Caller {
            session: "s".into(), project: "p".into(), role, slice: Some("s1".into()), worktree: "/w".into(),
        };
        reply(&sup, &who, &msg).map(|a| a["error"].as_str().unwrap_or_default().starts_with("only the Queen"))
    };
    use SessionRole::{Guard, Queen, Worker};
    for msg in [json!({"previews": true}), json!({"preview_stop": "s1"}), json!({"preview_start": {"slice": "s1"}})] {
        assert_eq!((ask(Worker, msg.clone()), ask(Guard, msg.clone()), ask(Queen, msg)), (Some(true), Some(false), Some(false)));
    }
    for msg in [json!({"preview_stop": "s2"}), json!({"preview_start": {"slice": "s2"}}), json!({"preview_start": {}})] {
        assert_eq!(ask(Guard, msg.clone()), Some(!msg["preview_start"].is_object() || msg["preview_start"]["slice"] == "s2"), "{msg}");
    }
    assert_eq!(ask(Worker, json!({"sessions": true})), None);
}

#[test]
fn settings_reach_the_command_as_they_are() {
    let mut want = want();
    want.command = "pwd; printf %s \"$KEY\"".into();
    let text = script(&want).replace(APP, "/");
    let out = Command::new("sh").args(["-c", &text]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "/\nit's a key");
}

#[test]
fn what_is_half_made_stopped_or_idle_is_over() {
    let c = |status: &str, ready: &str| {
        json!({"status": status, "config": {"user.hive.ready": ready, "user.hive.since": "1000", "user.hive.idle": "100"}})
    };
    assert!(!is_over(&c("Running", "1"), 1100));
    assert!(is_over(&c("Running", "1"), 1101));
    assert!(is_over(&c("Stopped", "1"), 1000));
    assert!(is_over(&c("Running", ""), 1000));
}

#[test]
fn a_finished_slice_keeps_no_preview() {
    let home = std::env::temp_dir().join(format!("hived-pv-unit-{}", uuid::Uuid::new_v4()));
    let dir = home.join("state/demo/slices/s1");
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings::from_vars(|_| None, &home, ([127, 0, 0, 1], 7878).into()).unwrap();
    let rt = IncusCliRuntime::new("image", "default");
    let all = Previews::new(&rt, &settings);
    let c = json!({"config": {"user.hive.project": "demo", "user.hive.slice": "s1"}});
    assert!(!all.finished(&c));
    for (status, over) in [("pr-open", false), ("merged", true), ("closed", true), ("cleaned", true)] {
        std::fs::write(dir.join("state.json"), json!({"status": status}).to_string()).unwrap();
        assert_eq!(all.finished(&c), over, "{status}");
    }
    // Host `hive cleanup --force` on a non-merged slice writes cleaned_at without changing status.
    std::fs::write(dir.join("state.json"), json!({"status": "pr-open", "cleaned_at": "2026-12-26T20:00:00Z"}).to_string()).unwrap();
    assert!(all.finished(&c), "force-cleaned slice must count as finished");
    // A symlink in an intermediate directory inside state/<project> must never be followed.
    let outside = home.join("state/other/slices/s1");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("state.json"), json!({"status": "merged"}).to_string()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&outside, &dir).unwrap();
    assert!(!all.finished(&c), "finished() followed a symlink in slices/<slice>");
    std::fs::remove_dir_all(&home).unwrap();
}

#[test]
fn a_hung_or_noisy_read_is_capped_and_stopped() {
    let mut hang = Command::new("sh");
    hang.args(["-c", "sleep 30"]);
    let t = std::time::Instant::now();
    assert!(read_bounded(hang, std::time::Duration::from_millis(120), 64).is_err());
    assert!(t.elapsed() < std::time::Duration::from_secs(2), "hung read took {:?}", t.elapsed());

    let mut noisy = Command::new("sh");
    noisy.args(["-c", "head -c 200000 /dev/zero | tr '\\0' x"]);
    let res = read_bounded(noisy, std::time::Duration::from_secs(2), 64);
    assert!(res.as_ref().map_or(true, |s| s.len() <= 64), "unbounded output: {:?}", res.map(|s| s.len()));

    let mut ok = Command::new("sh");
    ok.args(["-c", "printf '0\\nhello'"]);
    assert_eq!(read_bounded(ok, std::time::Duration::from_secs(2), 64).unwrap(), "0\nhello");
}

#[test]
fn invalid_start_requests_are_refused() {
    let mut zero_timeout = want();
    zero_timeout.timeout = 0;
    assert!(valid_want(&zero_timeout).is_err());

    let mut bad_idle = want();
    bad_idle.idle = 0;
    assert!(valid_want(&bad_idle).is_err());

    let mut bad_slot = want();
    bad_slot.slot = "../p1".into();
    assert!(valid_want(&bad_slot).is_err());

    let mut bad_slice = want();
    bad_slice.slice = "../s1".into();
    assert!(valid_want(&bad_slice).is_err());

    assert!(valid_want(&want()).is_ok());
}

#[test]
fn a_busy_port_is_named_with_its_slot_before_what_incus_says() {
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut want = want();
    want.port = busy.local_addr().unwrap().port();
    let ours = format!("the port {} of the slot p1 is in use by another program on this machine", want.port);
    assert_eq!(port_free(&want), Err(ours.clone()));
    // The port was taken between the check and the start: Incus says it in its own words.
    assert_eq!(why_not_started(&want, "incus start: boom".into()), format!("{ours}: incus start: boom"));
    drop(busy);
    // A process that another test starts right now can hold a copy of the socket until its exec.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while port_free(&want).is_err() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(port_free(&want), Ok(()));
    assert_eq!(why_not_started(&want, "incus start: boom".into()), "incus start: boom");
}
