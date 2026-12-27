//! Stop for a Queen, worker or guard session leaves no process of the turn in a real
//! container. Its own test binary: `role_cancel.rs` puts a stand-in `incus` on PATH.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::store::{Session, SessionRole, SessionStatus};
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

fn session(container: &str) -> Session {
    Session {
        id: "s".into(),
        project: "acme".into(),
        slice: Some("s7".into()),
        role: SessionRole::Worker,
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

fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ok() {
        assert!(started.elapsed() < Duration::from_secs(secs), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts the turn on its own thread; the receiver gets its exit code.
fn start_turn(driver: &Arc<CliChatDriver>, s: &Session) -> mpsc::Receiver<i32> {
    start_prompt(driver, s, "hi")
}

fn start_prompt(driver: &Arc<CliChatDriver>, s: &Session, prompt: &str) -> mpsc::Receiver<i32> {
    let (tx, rx) = mpsc::channel();
    let (d, s, prompt) = (driver.clone(), s.clone(), prompt.to_string());
    std::thread::spawn(move || {
        let out = d.run_turn(&s, &prompt, "pi", &Default::default(), &mut |_| {});
        let _ = tx.send(out.exit_code);
    });
    rx
}

/// Runs `incus` and returns its stdout.
fn incus(args: &[&str]) -> String {
    let out = Command::new("incus").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "incus {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Throwaway(String);

impl Drop for Throwaway {
    fn drop(&mut self) {
        let _ = Command::new("incus")
            .args(["delete", "-f", &self.0])
            .status();
    }
}

/// Needs incus on the host: set `HIVE_INCUS_TEST=1` (and run with `--ignored`).
#[test]
#[ignore = "needs incus; run with HIVE_INCUS_TEST=1 cargo test -- --ignored"]
fn stop_leaves_no_process_of_the_turn_in_a_real_container() {
    if std::env::var("HIVE_INCUS_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: HIVE_INCUS_TEST is not 1");
        return;
    }
    // Every command below must reach the real incus: a stand-in from a temp dir would
    // run the container's commands on the host.
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("incus"))
        .find(|p| p.is_file())
        .expect("incus is not on PATH");
    assert!(
        !real.starts_with(std::env::temp_dir()),
        "incus on PATH is a stand-in: {}",
        real.display()
    );
    let name = format!("hived-role-cancel-{}", std::process::id());
    incus(&["launch", "images:alpine/edge", &name]);
    let _gone = Throwaway(name.clone());
    wait_for("the container never ran a command", 30, || {
        Command::new("incus")
            .args(["exec", &name, "--", "true"])
            .status()
            .is_ok_and(|s| s.success())
    });
    incus(&[
        "exec",
        &name,
        "--",
        "sh",
        "-c",
        "mkdir -p /work && printf '#!/bin/sh\\necho started\\n[ \"$2\" = quick ] && exit 0\\nsleep 300 &\\nsleep 301\\n' \
         > /usr/local/bin/pi && chmod +x /usr/local/bin/pi",
    ]);

    let driver = Arc::new(CliChatDriver::new("default"));
    let s = session(&name);
    let no_pid_file = || {
        incus(&[
            "exec",
            &name,
            "--",
            "sh",
            "-c",
            "ls /run/hive-turn-* 2>/dev/null; true",
        ])
        .trim()
        .is_empty()
    };

    // A turn that ends on its own leaves no pid file behind.
    let quick = start_prompt(&driver, &s, "quick");
    let code = quick
        .recv_timeout(Duration::from_secs(10))
        .expect("the quick turn never ended");
    assert_eq!(code, 0, "the quick turn failed");
    assert!(
        no_pid_file(),
        "a turn that ended on its own left its pid file"
    );

    let done = start_turn(&driver, &s);
    let ps = || incus(&["exec", &name, "--", "ps", "-o", "pid,pgid,args"]);
    wait_for("the turn never started in the container", 10, || {
        ps().contains("sleep 301")
    });
    println!("before stop:\n{}", ps());
    let stopped = Instant::now();
    driver.cancel(&s);
    wait_for(
        "a process of the turn is still running after 3 s",
        3,
        || !ps().contains("sleep 30"),
    );
    println!("after stop, {:?}:\n{}", stopped.elapsed(), ps());
    done.recv_timeout(Duration::from_secs(5))
        .expect("the turn never ended");
    wait_for("the pid file is still there", 5, no_pid_file);
}
