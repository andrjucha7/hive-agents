//! Looks at `incus` containers with a stand-in `incus` on `PATH`: own binary so
//! `PATH` is set once before any test spawns a process.

use hived::incus::{ContainerRuntime, IncusCliRuntime};
use std::os::unix::fs::PermissionsExt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The name of the container says how `incus` behaves.
const INCUS: &str = r#"#!/bin/bash
[ "$1" = --project ] && shift 2
case "$1:$2" in
  list:list-fails) echo 'cannot connect' >&2; exit 1;;
  list:list-hangs) exec sleep 60;;
  list:list-child-hangs) sleep 60 & sleep 60;;
  list:gone) ;;
  list:stopped) echo stopped,STOPPED;;
  list:*) echo "$2,RUNNING";;
  exec:exec-fails) echo 'fork: Resource temporarily unavailable' >&2; exit 254;;
  exec:exec-hangs) sleep 60 & sleep 60;;
  exec:exec-floods) exec yes;;
  exec:ended) while [ "$1" != -- ]; do shift; done; shift
    echo 999999999 > "$0.pid"; exec "$1" "$2" "${3//\/tmp\/hive-session.pid/$0.pid}";;
esac
"#;

fn runtime() -> IncusCliRuntime {
    static PATH: OnceLock<()> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hived-incus-look-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("incus"), INCUS).unwrap();
        std::fs::set_permissions(dir.join("incus"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        // SAFETY: every test in this binary waits here before reading the environment.
        unsafe { std::env::set_var("PATH", format!("{}:/usr/bin:/bin", dir.display())) };
    });
    IncusCliRuntime::new("image", "test")
}

#[test]
fn a_look_that_fails_is_not_a_dead_container() {
    let rt = runtime();
    for name in ["list-fails", "exec-fails"] {
        assert!(rt.is_alive(name).is_err(), "{name}");
    }
}

#[test]
fn a_clear_answer_is_dead_or_alive() {
    let rt = runtime();
    for (name, alive) in [("gone", false), ("stopped", false), ("ended", false), ("fine", true)] {
        assert_eq!(rt.is_alive(name), Ok(alive), "{name}");
    }
}

#[test]
fn is_up_does_not_exec_inside_the_container() {
    let rt = runtime();
    // `exec-fails` and `exec-hangs` fail/hang on `incus exec`, but `is_up` uses `incus list` only.
    for name in ["exec-fails", "exec-hangs", "ended"] {
        assert_eq!(rt.is_up(name), Ok(true), "{name}");
    }
    assert_eq!(rt.is_up("gone"), Ok(false));
    assert_eq!(rt.is_up("stopped"), Ok(false));
    assert!(rt.is_up("list-fails").is_err());
}

#[test]
fn a_look_at_a_container_that_hangs_ends_soon() {
    let rt = runtime();
    std::thread::scope(|s| {
        for name in ["list-hangs", "list-child-hangs", "exec-hangs", "exec-floods"] {
            let rt = &rt;
            s.spawn(move || {
                let began = Instant::now();
                assert!(rt.is_alive(name).is_err(), "{name}");
                assert!(
                    began.elapsed() < Duration::from_secs(15),
                    "{name}: {:?}",
                    began.elapsed()
                );
            });
        }
    });
}

#[test]
fn a_non_exec_command_timeout_in_hive_core_kills_children() {
    let _ = runtime();
    let began = Instant::now();
    let mut cmd = std::process::Command::new("bash");
    cmd.args(["-c", "sleep 60 & sleep 60"]);
    let out = hive_core::run_command_with_timeout(cmd, Some(Duration::from_millis(200))).unwrap();
    assert!(out.timed_out);
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
}
