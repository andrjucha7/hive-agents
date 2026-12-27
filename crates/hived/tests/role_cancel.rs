//! Stop for a Queen, worker or guard session signals the CLI's process group inside
//! its container through `incus exec … kill`, then kills the host `incus exec` client.

use hived::chat::{ChatDriver, CliChatDriver};
use hived::store::{Session, SessionRole, SessionStatus};
use std::fs::{DirBuilder, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The most any wait takes: only a broken Stop gets here, however busy the host is.
const LIMIT: Duration = Duration::from_secs(60);

/// How long the stand-in processes live: longer than `LIMIT`, so none ends by itself.
const LIFE: &str = "120";

/// Held by the test that crowds the host and by the one whose Stop looks through all of
/// `/proc`: with the crowd there, that search can pass Stop's own time limit. A file, so
/// it also holds between the test runs of other worktrees; closing it lets go.
fn proc_table() -> File {
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let dir = std::env::temp_dir().join(format!("hived-role-cancel-lock-{uid}"));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => panic!("cannot create lock dir {}: {e}", dir.display()),
    }
    let meta = std::fs::symlink_metadata(&dir).unwrap();
    assert!(
        meta.is_dir() && meta.uid() == uid && (meta.mode() & 0o077) == 0,
        "lock dir {} is not private to uid {uid}",
        dir.display()
    );
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))
        .unwrap();
    file.lock().unwrap();
    file
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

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

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ok() {
        assert!(started.elapsed() < LIMIT, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Processes this test started, killed and reaped by pid when it ends, also on a panic.
struct Reap(Vec<Child>);

impl Drop for Reap {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// `n` idle processes, like the other worktrees' builds and tests on a shared host. Each
/// start waits for its process to get a CPU, so several threads start them.
fn crowd(n: usize) -> Vec<Reap> {
    const THREADS: usize = 16;
    let start = || {
        let mut part = Reap(vec![]);
        for _ in 0..n.div_ceil(THREADS) {
            part.0
                .push(Command::new("sleep").arg(LIFE).spawn().unwrap());
        }
        part
    };
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..THREADS).map(|_| s.spawn(start)).collect();
        parts.into_iter().map(|p| p.join().unwrap()).collect()
    })
}

/// True while the process lives (a zombie counts as gone).
fn alive(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

/// Waits until the process ends, and fails unless TERM ended it (not the later KILL).
fn ended_by_term(child: &mut Child, what: &str) {
    wait_for(what, || !alive(child));
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(15), "{what}: {status}");
}

/// Starts the turn on its own thread and returns once its first output is there: the
/// driver knows the turn by then, so Stop finds it. The receiver gets its exit code.
fn start_turn(driver: &Arc<CliChatDriver>, s: &Session) -> mpsc::Receiver<i32> {
    let (tx, rx) = mpsc::channel();
    let (first_tx, first) = mpsc::channel();
    let (d, s) = (driver.clone(), s.clone());
    std::thread::spawn(move || {
        let out = d.run_turn(&s, "hi", "pi", &Default::default(), &mut |_| {
            let _ = first_tx.send(());
        });
        let _ = tx.send(out.exit_code);
    });
    first.recv_timeout(LIMIT).expect("the turn never started");
    rx
}

/// A process in its own group with `HIVE_TURN` set, standing in for the turn's CLI.
/// It comes as a `Reap`, so a failed test never leaves it running.
fn decoy(turn: &str) -> Reap {
    let mut cmd = Command::new("sleep");
    cmd.arg(LIFE).env("HIVE_TURN", turn).process_group(0);
    Reap(vec![cmd.spawn().unwrap()])
}

struct Stand {
    log: PathBuf,
    pid: PathBuf,
}

/// A stand-in `incus` on PATH, set up once for the whole test binary. It logs each
/// call to `calls-<container>`, answers the pid-file `cat` with the pid in
/// `pid-<container>`, runs only the kill script on the host and keeps the turn itself
/// running. A `hang-*` container blocks every call but the turn; a `flood-*` container
/// answers the `cat` with endless output.
fn stand_in(container: &str) -> Stand {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hived-role-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        script(
            &dir.join("incus"),
            &format!(
                "c=; p=; for a; do [ \"$p\" = exec ] && c=$a; p=$a; done\n\
                 printf '%s\\037' \"$@\" >> {d}/calls-$c\necho >> {d}/calls-$c\n\
                 while [ $# -gt 0 ] && [ \"$1\" != -- ]; do shift; done\n\
                 [ $# -gt 0 ] || exit 1\nshift\n\
                 case \"$c:$1\" in\n\
                 *:setsid) echo started; exec sleep {LIFE} ;;\n\
                 hang-*) exec sleep {LIFE} ;;\n\
                 flood-*:cat) exec yes 4242 ;;\n\
                 *:cat) cat {d}/pid-$c ;;\n\
                 *:rm) ;;\n\
                 *:sh) [ \"$4\" = hive-kill ] && exec \"$@\"; exit 1 ;;\n\
                 *) exit 1 ;;\n\
                 esac",
                d = dir.display()
            ),
        );
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
        // SAFETY: set once, while every other test waits on this OnceLock.
        unsafe { std::env::set_var("PATH", path) };
        dir
    });
    Stand {
        log: dir.join(format!("calls-{container}")),
        pid: dir.join(format!("pid-{container}")),
    }
}

fn calls(log: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| {
            l.split('\u{1f}')
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .collect()
        })
        .collect()
}

fn tail(call: &[String]) -> &[String] {
    let sep = call.iter().position(|a| a == "--").unwrap();
    &call[sep + 1..]
}

#[test]
fn cancel_signals_the_cli_group_in_the_container_then_kills_the_exec_client() {
    let stand = stand_in("acme-worker-s7");
    let driver = Arc::new(CliChatDriver::new("hive"));
    let s = session("acme-worker-s7");

    // First turn: the pid file names a process of another turn. Stop never signals it.
    let done = start_turn(&driver, &s);
    let mut stranger = decoy("some-other-turn");
    std::fs::write(&stand.pid, stranger.0[0].id().to_string()).unwrap();
    driver.cancel(&s);
    let code = done.recv_timeout(LIMIT).expect("the turn never ended");
    assert_ne!(code, 0);
    // Removing the pid file is Stop's last step, so every signal is sent by now.
    wait_for("the first stop never finished", || {
        calls(&stand.log).iter().any(|c| tail(c)[0] == "rm")
    });
    assert!(
        alive(&mut stranger.0[0]),
        "stop killed a process of another turn"
    );
    drop(stranger);
    let _ = std::fs::remove_file(&stand.log);

    // Second turn: the pid file names this turn's group, so TERM reaches it.
    let done = start_turn(&driver, &s);
    let run = calls(&stand.log).remove(0);
    let token = run
        .iter()
        .find_map(|a| a.strip_prefix("HIVE_TURN="))
        .expect("no HIVE_TURN on the turn")
        .to_string();
    assert_eq!(&run[..4], ["--project", "hive", "exec", "acme-worker-s7"]);
    let cli = tail(&run);
    assert_eq!(cli[0], "setsid");
    let pidfile = format!("/run/hive-turn-{token}.pid");
    assert!(cli.contains(&pidfile), "{cli:?}");
    assert_eq!(&cli[cli.len() - 3..], ["pi", "-p", "hi"]);

    let mut cli_group = decoy(&token);
    std::fs::write(&stand.pid, cli_group.0[0].id().to_string()).unwrap();
    driver.cancel(&s);
    driver.cancel(&s);
    ended_by_term(
        &mut cli_group.0[0],
        "TERM never reached the CLI group in the container",
    );
    let code = done.recv_timeout(LIMIT).expect("the turn never ended");
    assert_ne!(code, 0);
    wait_for("stop never removed the pid file", || {
        calls(&stand.log)
            .iter()
            .any(|c| tail(c) == ["rm", "-f", pidfile.as_str()])
    });

    let log = calls(&stand.log);
    let group = format!("{}", cli_group.0[0].id());
    for sig in ["TERM", "KILL"] {
        let kill: Vec<_> = log
            .iter()
            .filter(|c| c.contains(&group) && c.iter().any(|a| a == sig))
            .collect();
        assert_eq!(kill.len(), 1, "want one {sig} for group {group}: {log:?}");
        assert_eq!(
            &kill[0][..4],
            ["--project", "hive", "exec", "acme-worker-s7"]
        );
        assert!(kill[0].contains(&token), "{:?}", kill[0]);
    }
    let _ = std::fs::remove_file(&stand.log);
    let _ = std::fs::remove_file(&stand.pid);
}

/// A container whose kill path hangs or floods cannot keep Stop from ending the turn:
/// the host `incus exec` client still dies within a bounded time.
#[test]
fn stop_ends_the_turn_even_when_the_container_blocks_the_kill_path() {
    for container in ["hang-worker-s7", "flood-worker-s7"] {
        let stand = stand_in(container);
        let driver = Arc::new(CliChatDriver::new("hive"));
        let s = session(container);
        let done = start_turn(&driver, &s);
        driver.cancel(&s);
        let code = done
            .recv_timeout(LIMIT)
            .unwrap_or_else(|_| panic!("{container}: stop never ended the turn"));
        assert_ne!(code, 0);
        let _ = std::fs::remove_file(&stand.log);
    }
}

/// Stop's kill check in the container must not depend on how many processes run
/// there: on a busy host the stand-in's container is the whole host.
#[test]
fn stop_reaches_the_cli_group_on_a_crowded_host() {
    let stand = stand_in("crowd-worker-s7");
    let driver = Arc::new(CliChatDriver::new("hive"));
    let s = session("crowd-worker-s7");
    let _alone = proc_table();
    let _crowd = crowd(1500);

    let done = start_turn(&driver, &s);
    let token = calls(&stand.log)[0]
        .iter()
        .find_map(|a| a.strip_prefix("HIVE_TURN="))
        .expect("no HIVE_TURN on the turn")
        .to_string();
    let mut cli_group = decoy(&token);
    std::fs::write(&stand.pid, cli_group.0[0].id().to_string()).unwrap();
    driver.cancel(&s);
    ended_by_term(
        &mut cli_group.0[0],
        "TERM never reached the CLI group on a crowded host",
    );
    let code = done.recv_timeout(LIMIT).expect("the turn never ended");
    assert_ne!(code, 0);
    let _ = std::fs::remove_file(&stand.log);
    let _ = std::fs::remove_file(&stand.pid);
}

/// A group whose leader is gone, or is a zombie nobody reaped yet, is still signalled
/// while one of its processes carries the turn's token: Stop's kill check then looks for
/// the group in all of `/proc`.
#[test]
fn stop_reaches_a_cli_group_whose_leader_is_gone() {
    let cases = [
        ("orphan-worker-s7", true, stand_in("orphan-worker-s7")),
        ("zombie-worker-s7", false, stand_in("zombie-worker-s7")),
    ];
    let _alone = proc_table();
    for (container, reap_leader, stand) in cases {
        let driver = Arc::new(CliChatDriver::new("hive"));
        let s = session(container);

        let done = start_turn(&driver, &s);
        let token = calls(&stand.log)[0]
            .iter()
            .find_map(|a| a.strip_prefix("HIVE_TURN="))
            .expect("no HIVE_TURN on the turn")
            .to_string();
        let mut cli_group = decoy(&token);
        let group = cli_group.0[0].id();
        let mut member = Command::new("sleep");
        member
            .arg(LIFE)
            .env("HIVE_TURN", &token)
            .process_group(group as i32);
        cli_group.0.push(member.spawn().unwrap());
        let _ = cli_group.0[0].kill();
        if reap_leader {
            let _ = cli_group.0[0].wait();
        }
        std::fs::write(&stand.pid, group.to_string()).unwrap();
        driver.cancel(&s);
        ended_by_term(
            &mut cli_group.0[1],
            &format!("{container}: TERM never reached a CLI group whose leader is gone"),
        );
        let code = done
            .recv_timeout(LIMIT)
            .unwrap_or_else(|_| panic!("{container}: the turn never ended"));
        assert_ne!(code, 0);
        let _ = std::fs::remove_file(&stand.log);
        let _ = std::fs::remove_file(&stand.pid);
    }
}

#[test]
fn proc_table_lock_uses_a_private_dir_and_does_not_truncate() {
    let _ = stand_in("lock-check");
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let first = proc_table();
    let path = std::fs::read_link(format!("/proc/self/fd/{}", first.as_raw_fd())).unwrap();
    let dir = path.parent().unwrap();
    let dir_meta = std::fs::symlink_metadata(dir).unwrap();
    assert!(dir_meta.is_dir(), "lock parent {} is not a dir", dir.display());
    assert_eq!(dir_meta.uid(), uid, "lock parent not owned by current user");
    assert_eq!(
        dir_meta.mode() & 0o077,
        0,
        "lock parent {} must not be group/world accessible",
        dir.display()
    );
    std::fs::write(&path, "keep").unwrap();
    drop(first);

    let second = proc_table();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "keep",
        "acquiring the lock must not truncate the lock file"
    );
    std::fs::write(&path, "").unwrap();
    drop(second);
}
