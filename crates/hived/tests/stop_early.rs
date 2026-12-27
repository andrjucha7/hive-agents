//! A Stop that comes before the CLI process exists, or before a role turn wrote its pid
//! file, ends that turn and no other; the group search in `/proc` stays cheap.

mod common;

use hived::chat::{ChatDriver, CliChatDriver, ResumeAction, SendPromptRequest};
use hived::store::{Session, SessionRole};
use hived::supervisor::{StartSessionRequest, Supervisor};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The CLI: logs its prompt to `ran` and its pid to `cli.pid` in its folder. `hi` answers
/// at once, `orphan` kills the leader of its group (the role wrapper), `stubborn` ignores
/// TERM while counting how many arrived, and all but `hi` run on.
const PI: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
for a; do p=$a; done
[ -d "$HIVE_FAKE" ] && cd "$HIVE_FAKE"
echo "$p" >> ran
echo ok
[ "$p" = hi ] && exit 0
if [ "$p" = stubborn ]; then
  trap 'echo term >> terms' TERM
  echo $$ > cli.pid
  echo > ready
  while :; do sleep 0.05; done
fi
[ "$p" = orphan ] && kill -KILL $PPID
echo $$ > cli.pid
exec sleep 60
"#;

/// `incus exec`: runs the command on the host with the container's `/run` in the folder
/// `<container>` next to this script. In a `late-*` or `race-*` container the turn begins
/// only when `go` is there, also after its client died, as in a slow container; `up` says
/// that the container has the command. In `race-*`, `touch` unblocks the wrapper first so
/// the pid file appears right before the stop mark. In `tight-*`, `hive-kill` runs with a
/// tight `ARG_MAX` headroom to exercise `xargs` chunking. The reads and signals of each kill
/// script go to `reads` and `signals`. The output passes through `cat`, so it ends when the
/// client dies, as with the real one.
const INCUS: &str = r#"#!/bin/bash
set -o pipefail
bin=${0%/*}
PATH=$bin:/usr/bin:/bin
while [ "$1" != exec ]; do shift; done
export HIVE_FAKE=$bin/$2
shift 2
while [ "$1" != -- ]; do
  case "$1" in HIVE_TURN=*) export "$1";; esac
  shift
done
shift
args=("${@//\/run\/hive-turn/$HIVE_FAKE/hive-turn}")
case "$HIVE_FAKE:$1" in
*/late-*:setsid|*/race-*:setsid)
  setsid sh -c 'echo > "$HIVE_FAKE/up"; n=0
    while [ ! -e "$HIVE_FAKE/go" ] && [ $n -lt 1500 ]; do n=$((n+1)); sleep 0.02; done; "$@"; rc=$?; echo > "$HIVE_FAKE/over"; exit $rc' late "${args[@]}" 2>/dev/null | cat;;
*:setsid) "${args[@]}" 2>/dev/null | cat;;
*/race-*:touch)
  echo > "$HIVE_FAKE/go"
  n=0; while [ ! -s "$HIVE_FAKE/cli.pid" ] && [ $n -lt 500 ]; do n=$((n+1)); sleep 0.01; done
  exec "${args[@]}";;
*:sh)
  case " $* " in *hive-kill*) echo "${args[5]}" >> "$HIVE_FAKE/signals";; esac
  if [[ "$HIVE_FAKE" == */tight-* ]]; then
    (
      ulimit -s 512
      BIG=$(head -c 110000 /dev/zero | tr '\0' x)
      export BIG
      "${args[@]}"
    ); rc=$?
  else
    "${args[@]}"; rc=$?
  fi
  case " $* " in *hive-kill*) sed -n 's/^syscr: //p' /proc/$$/io >> "$HIVE_FAKE/reads";; esac
  exit $rc;;
*) exec "${args[@]}";;
esac
"#;

/// Puts the stand-ins first on PATH.
fn bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let bin = std::env::temp_dir().join(format!("hived-stop-early-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        for (name, body) in [("pi", PI), ("incus", INCUS)] {
            std::fs::write(bin.join(name), body).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(bin.join(name), mode).unwrap();
        }
        let path = format!("{}:/usr/bin:/bin", bin.display());
        // SAFETY: every test waits here before it uses the environment.
        unsafe { std::env::set_var("PATH", path) };
        bin
    })
}

/// Pauses one turn at `with_spawn_hook` (before or right after `cmd.spawn()`), so the test
/// can send a single Stop at the exact moment and then let it continue.
struct SpawnGate {
    hit: mpsc::Receiver<()>,
    release: Option<mpsc::Sender<()>>,
}

impl SpawnGate {
    fn new(after_spawn: bool) -> (Self, impl Fn(&Session, bool) + Send + Sync + 'static) {
        let (hit_tx, hit_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let state = Mutex::new(Some((hit_tx, rel_rx)));
        let hook = move |_: &Session, spawned: bool| {
            if spawned != after_spawn {
                return;
            }
            let Some((hit, rel)) = state.lock().unwrap().take() else {
                return;
            };
            let _ = hit.send(());
            let _ = rel.recv();
        };
        (
            Self {
                hit: hit_rx,
                release: Some(rel_tx),
            },
            hook,
        )
    }

    fn wait(&self) {
        self.hit
            .recv_timeout(Duration::from_secs(10))
            .expect("spawn hook was never reached");
    }

    fn release(mut self) {
        if let Some(tx) = self.release.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for SpawnGate {
    fn drop(&mut self) {
        if let Some(tx) = self.release.take() {
            let _ = tx.send(());
        }
    }
}

struct Chat {
    sup: Arc<Supervisor>,
    driver: Arc<CliChatDriver>,
    session: Session,
    dir: PathBuf,
}

/// A chat session, or a worker session in `container`.
fn chat(container: Option<&str>) -> Chat {
    chat_with_driver(container, Arc::new(CliChatDriver::default()))
}

fn chat_with_driver(container: Option<&str>, driver: Arc<CliChatDriver>) -> Chat {
    let dir = match container {
        Some(c) => bin().join(c),
        None => bin().join(uuid::Uuid::new_v4().to_string()),
    };
    std::fs::create_dir_all(&dir).unwrap();
    let sup = common::supervisor(Some(driver.clone()));
    let mut session = sup
        .start_session(StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some("pi".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap();
    if let Some(c) = container {
        (session.role, session.container) = (SessionRole::Worker, c.into());
    }
    Chat {
        sup,
        driver,
        session,
        dir,
    }
}

impl Chat {
    fn start(&self, prompt: &str) -> mpsc::Receiver<i32> {
        let (tx, rx) = mpsc::channel();
        let (d, s, prompt) = (
            self.driver.clone(),
            self.session.clone(),
            prompt.to_string(),
        );
        let (begin, begun) = mpsc::channel();
        std::thread::spawn(move || {
            begin.send(()).unwrap();
            let out = d.run_turn(&s, &prompt, "pi", &Default::default(), &mut |_| {});
            let _ = tx.send(out.exit_code);
        });
        begun.recv().unwrap();
        rx
    }

    fn ran(&self, prompt: &str) -> bool {
        let ran = std::fs::read_to_string(self.dir.join("ran")).unwrap_or_default();
        ran.lines().any(|l| l == prompt)
    }

    fn cli_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.dir.join("cli.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

fn proc_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    stat.rsplit_once(") ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state != "Z")
}

fn wait_for(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ok() {
        assert!(started.elapsed() < Duration::from_secs(secs), "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ends(turn: &mpsc::Receiver<i32>) -> i32 {
    turn.recv_timeout(Duration::from_secs(15))
        .expect("the turn never ended")
}

#[test]
fn a_stop_while_the_cli_starts_ends_that_turn_only() {
    let cases = [
        (None, false),
        (None, true),
        (Some("early-before"), false),
        (Some("early-after"), true),
    ];
    for (container, after_spawn) in cases {
        let (gate, hook) = SpawnGate::new(after_spawn);
        let driver = Arc::new(CliChatDriver::default().with_spawn_hook(hook));
        let chat = chat_with_driver(container, driver);
        let turn = chat.start("long");
        gate.wait();
        // One Stop at the exact moment before or right after cmd.spawn() is enough.
        chat.driver.cancel(&chat.session);
        gate.release();
        assert_ne!(ends(&turn), 0);
        if !after_spawn {
            assert!(!chat.ran("long"), "the CLI started after a pre-spawn stop");
        }
        assert_eq!(ends(&chat.start("hi")), 0, "the stop reached the next turn");
        // A turn that ended by itself leaves nothing to stop.
        chat.driver.cancel(&chat.session);
        assert_eq!(
            ends(&chat.start("hi")),
            0,
            "a late stop reached the next turn"
        );
    }
}

#[test]
fn a_slow_start_does_not_block_other_sessions() {
    let slow_dir = bin().join(uuid::Uuid::new_v4().to_string());
    let fast_dir = bin().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&slow_dir).unwrap();
    std::fs::create_dir_all(&fast_dir).unwrap();

    let (gate, hook) = SpawnGate::new(false);
    let driver = Arc::new(CliChatDriver::default().with_spawn_hook(hook));
    let sup = common::supervisor(Some(driver.clone()));
    let make = |dir: &Path| {
        sup.start_session(StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some("pi".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap()
    };
    let (slow_session, fast_session) = (make(&slow_dir), make(&fast_dir));
    let slow = Chat {
        sup: sup.clone(),
        driver: driver.clone(),
        session: slow_session,
        dir: slow_dir,
    };
    let fast = Chat {
        sup,
        driver,
        session: fast_session,
        dir: fast_dir,
    };

    let slow_turn = slow.start("long");
    gate.wait();
    // While `slow` is paused inside its start, `fast` starts, finishes, and cancels normally.
    assert_eq!(ends(&fast.start("hi")), 0);
    let fast_long = fast.start("long");
    wait_for("fast CLI never ran", 10, || fast.cli_pid().is_some());
    fast.driver.cancel(&fast.session);
    assert_ne!(ends(&fast_long), 0);

    slow.driver.cancel(&slow.session);
    gate.release();
    assert_ne!(ends(&slow_turn), 0);
    assert!(!slow.ran("long"));
}

#[test]
fn an_early_stop_pauses_the_queue_and_the_next_prompt_runs() {
    let (gate, hook) = SpawnGate::new(true);
    let driver = Arc::new(CliChatDriver::default().with_spawn_hook(hook));
    let chat = chat_with_driver(None, driver);
    let sid = chat.session.id.clone();
    let queue = |prompt: &str| {
        let req: SendPromptRequest =
            serde_json::from_value(serde_json::json!({"prompt": prompt, "cli": "pi"})).unwrap();
        chat.sup.store.enqueue_prompt(&sid, &req).unwrap().id
    };
    let (long, hi) = (queue("long"), queue("hi"));
    let status = |id| chat.sup.store.queued_status(id).unwrap().unwrap();
    let (sup, id) = (chat.sup.clone(), sid.clone());
    let drain = std::thread::spawn(move || sup.drain_session_queue(&id).unwrap());
    // Wait until `drain` is inside `CliChatDriver::run_turn` (past `NotStarted`), right after spawn.
    gate.wait();
    let store = &chat.sup.store;
    store.mark_interrupt(&sid, "stopping", None).unwrap();
    chat.driver.cancel(&chat.session);
    gate.release();
    wait_for("the stopped turn runs on", 10, || drain.is_finished());
    drain.join().unwrap();
    assert_eq!(
        (status(long), status(hi)),
        ("stopped".into(), "queued".into())
    );

    store.resume_queue(&sid, &ResumeAction::Cancel).unwrap();
    chat.sup.drain_session_queue(&sid).unwrap();
    assert_eq!(status(hi), "done");
    assert!(chat.ran("hi"));
}

#[test]
fn a_stop_before_the_pid_file_keeps_the_cli_from_starting_later() {
    let chat = chat(Some("late-1"));
    let turn = chat.start("long");
    wait_for("incus never ran", 10, || chat.dir.join("up").exists());
    chat.driver.cancel(&chat.session);
    assert_ne!(ends(&turn), 0);
    // The container gets to the command only now.
    std::fs::write(chat.dir.join("go"), "").unwrap();
    wait_for("the CLI runs after the stop", 15, || {
        chat.dir.join("over").exists()
    });
    assert!(!chat.ran("long"), "the CLI started after the stop");
    let left = std::fs::read_dir(&chat.dir).unwrap().flatten();
    let left: Vec<_> = left.map(|e| e.file_name()).collect();
    assert!(
        !left
            .iter()
            .any(|n| n.to_string_lossy().contains("hive-turn")),
        "{left:?}"
    );
}

/// Kills and reaps its processes when the test ends, also on a panic.
struct Reap(Vec<Child>);

impl Drop for Reap {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
        }
        for c in &mut self.0 {
            let _ = c.wait();
        }
    }
}

fn sleeper() -> Command {
    let mut cmd = Command::new("/usr/bin/sleep");
    cmd.arg("120");
    cmd
}

#[test]
fn repeated_stop_signals_a_host_turn_only_once() {
    let chat = chat(None);
    let turn = chat.start("stubborn");
    wait_for("stubborn CLI never became ready", 10, || {
        chat.dir.join("ready").exists()
    });
    for _ in 0..5 {
        chat.driver.cancel(&chat.session);
        std::thread::sleep(Duration::from_millis(80));
    }
    assert_ne!(ends(&turn), 0);
    let terms = std::fs::read_to_string(chat.dir.join("terms")).unwrap_or_default();
    assert_eq!(
        terms.lines().count(),
        1,
        "expected one SIGTERM, got: {terms:?}"
    );
}

#[test]
fn a_role_turn_starting_right_before_stop_mark_still_gets_term() {
    let chat = chat(Some("race-1"));
    let turn = chat.start("long");
    wait_for("incus never ran", 10, || chat.dir.join("up").exists());
    chat.driver.cancel(&chat.session);
    assert_ne!(ends(&turn), 0);
    let cli_pid = chat.cli_pid().expect("CLI never wrote cli.pid");
    wait_for("CLI stayed alive after stop", 10, || !proc_alive(cli_pid));
    let signals = std::fs::read_to_string(chat.dir.join("signals")).unwrap_or_default();
    let signals: Vec<_> = signals.lines().collect();
    assert!(
        signals.first() == Some(&"TERM"),
        "expected TERM first, got: {signals:?}"
    );
    wait_for("turn files were not cleaned up", 10, || {
        !std::fs::read_dir(&chat.dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("hive-turn"))
    });
}

/// What the search costs is counted in reads, which do not depend on the server's load.
#[test]
fn stop_finds_a_group_without_a_leader_among_3000_processes() {
    let _ = bin();
    let mut crowd = Reap(Vec::with_capacity(3000));
    for _ in 0..3000 {
        crowd.0.push(sleeper().spawn().unwrap());
    }
    let _crowd = crowd;
    let reads = |chat: &Chat| -> Vec<u64> {
        let log = std::fs::read_to_string(chat.dir.join("reads")).unwrap_or_default();
        log.lines().map(|l| l.parse().unwrap()).collect()
    };

    let own = chat(Some("crowd"));
    let turn = own.start("orphan");
    wait_for("the CLI never ran", 10, || own.cli_pid().is_some());
    let own_pid = own.cli_pid().unwrap();
    let t = Instant::now();
    own.driver.cancel(&own.session);
    assert!(t.elapsed() < Duration::from_secs(1), "stop did not return");
    ends(&turn);
    wait_for("the search never ended", 10, || !reads(&own).is_empty());
    let cost = reads(&own)[0];
    assert!(cost < 3000 * 20, "the search made {cost} reads");
    wait_for("orphaned CLI stayed alive", 5, || !proc_alive(own_pid));

    // Even under tight ARG_MAX headroom, the search still finds and kills the orphaned group.
    let tight = chat(Some("tight-1"));
    let turn = tight.start("orphan");
    wait_for("tight CLI never ran", 10, || tight.cli_pid().is_some());
    let tight_pid = tight.cli_pid().unwrap();
    tight.driver.cancel(&tight.session);
    ends(&turn);
    wait_for("tight search never ended", 10, || !reads(&tight).is_empty());
    wait_for("tight orphaned CLI stayed alive", 5, || {
        !proc_alive(tight_pid)
    });

    // The pid file names a group of another turn that has no leader either.
    let other = chat(Some("crowd-other"));
    let turn = other.start("long");
    wait_for("the CLI never ran", 10, || other.cli_pid().is_some());
    let other_pid = other.cli_pid().unwrap();
    let mut group = Reap(vec![sleeper().process_group(0).spawn().unwrap()]);
    let id = group.0[0].id();
    let mut member = sleeper();
    member.env("HIVE_TURN", "another").process_group(id as i32);
    group.0.push(member.spawn().unwrap());
    group.0[0].kill().unwrap();
    group.0[0].wait().unwrap();
    let files = std::fs::read_dir(&other.dir).unwrap().flatten();
    let pid_file = files
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "pid"))
        .expect("no pid file");
    std::fs::write(pid_file, id.to_string()).unwrap();
    other.driver.cancel(&other.session);
    ends(&turn);
    wait_for("no second search", 10, || reads(&other).len() == 2);
    assert!(
        matches!(group.0[1].try_wait(), Ok(None)),
        "stop killed a process of another turn"
    );
    let _ = Command::new("/usr/bin/kill")
        .args(["-KILL", &other_pid.to_string()])
        .status();
}
