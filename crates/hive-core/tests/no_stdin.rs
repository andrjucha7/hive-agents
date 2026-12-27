//! A program that hive runs never waits on hive's own stdin: in a worker's or guard's
//! terminal that is the open terminal, and a read on it never ends.

use hive_core::{run_command_with_timeout, run_with_timeout};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const INNER: &str = "HIVE_TEST_OPEN_STDIN";
const LIMIT: Duration = Duration::from_secs(20);

/// Runs `body` in a new process of this test binary (only the test `name`), whose stdin is
/// a pipe that stays open and empty. Fails, and kills the whole group, after [`LIMIT`].
fn with_open_stdin(name: &str, body: fn()) {
    if std::env::var_os(INNER).is_some() {
        return body();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(INNER, "1")
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let open = child.stdin.take(); // held until the end: a read on stdin blocks
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() >= LIMIT {
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(open);
    let status = status.expect("the program waits on hive's stdin");
    assert!(status.success(), "{status}");
}

#[test]
fn a_program_that_reads_stdin_gets_an_empty_one() {
    with_open_stdin("a_program_that_reads_stdin_gets_an_empty_one", || {
        let out = run_command_with_timeout(Command::new("cat"), None).unwrap();
        assert_eq!((out.status_code, out.stdout.as_str()), (0, ""));
    });
}

#[test]
fn commit_tree_with_an_empty_message_returns() {
    with_open_stdin("commit_tree_with_an_empty_message_returns", || {
        let dir = std::env::temp_dir().join(format!("hive-core-stdin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let env = [
            ("GIT_DIR", ".git"),
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@example.com"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@example.com"),
        ];
        let git = |args: &[&str]| {
            let out = run_with_timeout("git", args, Some(&dir), Some(&env), None).unwrap();
            assert_eq!(out.status_code, 0, "git {args:?}: {}", out.stderr);
            out.stdout.trim().to_string()
        };
        git(&["init", "-q"]);
        let tree = git(&["write-tree"]);
        let commit = git(&["commit-tree", &tree, "-F", "/dev/null"]);
        assert_eq!(git(&["log", "-1", "--format=%B", &commit]), "");
        std::fs::remove_dir_all(&dir).unwrap();
    });
}
