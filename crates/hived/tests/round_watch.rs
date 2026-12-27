//! hived runs the watcher of container rounds: this repository's `bin/hive`, a stand-in for `gh`
//! and for the containers.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::incus::{ContainerRuntime, ContainerSpec, FakeRuntime};
use hived::role_box::Settings;
use hived::round_watch;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

const TICK: Duration = Duration::from_millis(100);
const LIMIT: Duration = Duration::from_secs(60);

/// Tests that run `bin/hive rpc` git commands need root (docs/ci.md).
fn no_root() -> bool {
    let root = rustix::process::geteuid().is_root();
    if !root {
        eprintln!("skipped: needs root");
    }
    !root
}

/// HIVE_HOME of this test run, with a `gh` that answers with `gh/<repo>/<number>` and hangs without it.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-watch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let gh = format!(
        "#!/bin/sh\n[ \"$1\" = run ] && exec echo '[]'\n\
         if [ \"$1 $2\" = \"pr list\" ]; then\n\
           repo=\"\"\n\
           while [ $# -gt 0 ]; do [ \"$1\" = \"-R\" ] && repo=\"$2\"; shift; done\n\
           f={0}/gh/$repo/1\n\
           [ -e \"$f\" ] || exit 1\n\
           st=$(sed -n 's/.*\"state\":\"\\([^\"]*\\)\".*/\\1/p' \"$f\")\n\
           exec echo \"[{{\\\"number\\\":1,\\\"state\\\":\\\"$st\\\",\\\"isCrossRepository\\\":false}}]\"\n\
         fi\n\
         f={0}/gh/$5/$3\necho x >> \"$f.calls\"\n\
         if [ ! -e \"$f\" ]; then echo $$ >> \"$f.pids\"; exec sleep 100; fi\ncat \"$f\"\n",
        dir.display()
    );
    std::fs::write(dir.join("bin/gh"), gh).unwrap();
    std::fs::set_permissions(dir.join("bin/gh"), PermissionsExt::from_mode(0o755)).unwrap();
    let hive = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let path = format!("{}:{}:{}", dir.join("bin").display(), hive.display(), std::env::var("PATH").unwrap());
    // SAFETY: every test starts here, before it runs anything else.
    unsafe {
        std::env::set_var("HIVE_HOME", &dir);
        std::env::set_var("PATH", path);
    }
    dir
});

fn git(dir: &Path, args: &[&str]) {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let out = Command::new("git").current_dir(dir).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// Keeps each prompt it runs, with the id of its session.
#[derive(Default)]
struct Driver(Mutex<Vec<(String, String)>>);

impl ChatDriver for Driver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.0.lock().unwrap().push((session.id.clone(), prompt.into()));
        TurnOutput { assistant_text: "line one\nI give up".into(), native_session_id: None, exit_code: 0 }
    }
}

struct Demo {
    name: String,
    main: PathBuf,
    rt: Arc<FakeRuntime>,
    driver: Arc<Driver>,
    sup: Arc<Supervisor>,
}

fn supervisor(name: &str, rt: &Arc<FakeRuntime>, driver: &Arc<Driver>) -> Arc<Supervisor> {
    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "br-roles".to_string());
    let settings = Settings::from_vars(vars, &HOME, "127.0.0.1:7879".parse().unwrap()).unwrap();
    let store = Arc::new(Store::open(&HOME.join(format!("{name}.db"))).unwrap());
    let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());
    Arc::new(sup.with_chat_driver(driver.clone()).with_role_box(Arc::new(settings)))
}

/// A project with a live Queen and the slice s1, whose PR is number 1.
async fn demo(name: &str) -> (Demo, Session) {
    let main = HOME.join("repos").join(name);
    std::fs::create_dir_all(&main).unwrap();
    std::fs::create_dir_all(HOME.join("gh/me").join(name)).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join(".hive.toml"), format!("[project]\nname = \"{name}\"\n")).unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    git(&main, &["remote", "add", "origin", &format!("https://github.com/me/{name}.git")]);
    let tree = HOME.join("worktrees").join(name).join("s1");
    git(&main, &["worktree", "add", "-q", "-b", "hive/s1", tree.to_str().unwrap()]);
    let (rt, driver) = (Arc::new(FakeRuntime::default()), Arc::new(Driver::default()));
    let sup = supervisor(name, &rt, &driver);
    let path = main.display().to_string();
    let ws = CreateWorkspaceRequest { name: name.into(), path, create_dir: false };
    sup.store.create_workspace(&ws).unwrap();
    let d = Demo { name: name.into(), main, rt, driver, sup };
    d.put(json!({"status": "pr-open", "role": "guard", "pr": 1, "box": true}));
    let queen = d.start(SessionRole::Queen, None).await;
    (d, queen)
}

impl Demo {
    async fn start(&self, role: SessionRole, slice: Option<&str>) -> Session {
        let tree = slice.map(|s| HOME.join("worktrees").join(&self.name).join(s));
        let req = StartSessionRequest {
            project: self.name.clone(),
            slice: slice.map(Into::into),
            role,
            worktree: tree.as_ref().unwrap_or(&self.main).display().to_string(),
            command: vec![],
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        let sup = self.sup.clone();
        tokio::task::spawn_blocking(move || sup.start_session(req).unwrap()).await.unwrap()
    }

    fn state_file(&self) -> PathBuf {
        HOME.join("state").join(&self.name).join("slices/s1/state.json")
    }

    fn state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.state_file()).unwrap()).unwrap()
    }

    fn put(&self, state: Value) {
        std::fs::create_dir_all(self.state_file().parent().unwrap()).unwrap();
        std::fs::write(self.state_file(), state.to_string()).unwrap();
    }

    fn pr(&self, state: &str) {
        std::fs::write(HOME.join("gh/me").join(&self.name).join("1"), json!({"state": state}).to_string()).unwrap();
    }

    fn calls(&self) -> usize {
        let calls = std::fs::read_to_string(HOME.join("gh/me").join(&self.name).join("1.calls"));
        calls.unwrap_or_default().lines().count()
    }

    fn turns(&self, s: &Session, part: &str) -> Vec<String> {
        let ran = self.driver.0.lock().unwrap();
        ran.iter().filter(|(id, p)| *id == s.id && p.contains(part)).map(|(_, p)| p.clone()).collect()
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_is_one_message_also_over_a_restart() {
    if no_root() { return; }
    let (d, queen) = demo("merged").await;
    d.pr("MERGED");
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    until("the message", || d.turns(&queen, "merged: s1 (#1)").len() == 1).await;
    until("the state", || d.state()["tell_queen"].is_null() && d.state()["after_merge"].is_null()).await;

    // hived ended after it took the message and before hive heard so.
    let text = d.turns(&queen, "merged: s1")[0].clone();
    let mut state = d.state();
    state["tell_queen"] = json!(text);
    d.put(state);
    let next = supervisor("merged", &d.rt, &d.driver);
    round_watch::spawn(next, TICK, LIMIT);
    until("the second hived", || d.state()["tell_queen"].is_null()).await;
    tokio::time::sleep(TICK * 10).await;
    assert_eq!(d.turns(&queen, "merged: s1").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hanging_gh_blocks_no_other_project() {
    if no_root() { return; }
    let (stuck, _) = demo("stuck").await;
    round_watch::spawn(stuck.sup.clone(), TICK, Duration::from_secs(3));
    until("the hanging call", || stuck.calls() == 1).await;
    let (d, queen) = demo("fine").await;
    d.pr("MERGED");
    // Both projects in one hived.
    let ws = CreateWorkspaceRequest { name: "fine".into(), path: d.main.display().to_string(), create_dir: false };
    stuck.sup.store.create_workspace(&ws).unwrap();
    let both = Demo { sup: stuck.sup.clone(), rt: stuck.rt.clone(), driver: stuck.driver.clone(), ..d };
    drop(queen);
    let queen = both.start(SessionRole::Queen, None).await;
    until("the other project's message", || both.turns(&queen, "merged: s1").len() == 1).await;
    assert_eq!(stuck.calls(), 1, "a second pass beside the first");
    // The time limit ends the pass, kills the hanging gh grandchild, and a new pass starts.
    let pids_file = HOME.join("gh/me/stuck/1.pids");
    until("first gh pid", || std::fs::read_to_string(&pids_file).is_ok_and(|s| !s.trim().is_empty())).await;
    let first_pid = std::fs::read_to_string(&pids_file).unwrap().lines().next().unwrap().trim().to_string();
    until("the next pass", || stuck.calls() > 1).await;
    until("hanging gh killed", || !Path::new(&format!("/proc/{first_pid}")).exists()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_pass_without_a_live_queen_or_beside_a_watcher_of_the_host() {
    if no_root() { return; }
    let (d, queen) = demo("quiet").await;
    d.pr("OPEN");
    d.sup.stop_session(&queen.id, "done").unwrap();
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    tokio::time::sleep(TICK * 10).await;
    assert_eq!(d.calls(), 0);

    let mut host = Command::new("hive").arg("watch").env("HIVE_MAIN", &d.main).current_dir(&d.main)
        .stdout(std::process::Stdio::null()).spawn().unwrap();
    until("the host's pass", || d.calls() == 1).await;
    d.start(SessionRole::Queen, None).await;
    tokio::time::sleep(TICK * 20).await;
    let calls = d.calls();
    host.kill().unwrap();
    host.wait().unwrap();
    assert_eq!(calls, 1);
    until("hived's pass", || d.calls() > 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_worker_is_one_message_until_it_works_again() {
    if no_root() { return; }
    let (d, queen) = demo("silent").await;
    d.pr("OPEN");
    d.put(json!({"status": "building", "role": "worker", "box": true}));
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let work = || async {
        let prompt = serde_json::from_value(json!({"prompt": "go on"})).unwrap();
        d.sup.submit_prompt(&worker.id, &prompt).unwrap();
        let (sup, id) = (d.sup.clone(), worker.id.clone());
        tokio::task::spawn_blocking(move || sup.drain_session_queue(&id).unwrap()).await.unwrap();
    };
    let quiet_for = |secs| d.sup.store.touch_session_activity(&worker.id, hived::store::unix_now() - secs).unwrap();
    work().await;
    quiet_for(200);
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    tokio::time::sleep(TICK * 10).await;
    assert_eq!(d.turns(&queen, "stopped without").len(), 0);
    quiet_for(301);
    until("the message", || d.turns(&queen, "stopped without").len() == 1).await;
    assert!(d.turns(&queen, "> line one\n> I give up").len() == 1);
    round_watch::spawn(supervisor("silent", &d.rt, &d.driver), TICK, LIMIT);
    tokio::time::sleep(TICK * 10).await;
    assert_eq!(d.turns(&queen, "stopped without").len(), 1);
    work().await;
    quiet_for(400);
    until("the second message", || d.turns(&queen, "stopped without").len() == 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_ends_the_sessions_of_the_slice_only() {
    if no_root() { return; }
    let (d, queen) = demo("clean").await;
    // The branch is pushed, as in a real round: cleanup refuses commits that are not in the PR.
    let github = HOME.join("clean-origin.git").display().to_string();
    git(&d.main, &["init", "-q", "--bare", &github]);
    git(&d.main, &["config", &format!("url.{github}.insteadOf"), "https://github.com/me/clean.git"]);
    git(&d.main, &["push", "-q", "origin", "main", "hive/s1"]);
    d.put(json!({"status": "merged", "role": "guard", "pr": 1, "box": true}));
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    // Record a founder note for s1's worker; Queen cleanup must remove it from SQLite.
    let req = serde_json::from_value(json!({"prompt": "FOUNDER_SECRET_CLEANUP"})).unwrap();
    let (qp, _) = d.sup.submit_gui_prompt(&worker.id, &req).unwrap();
    let conn = rusqlite::Connection::open(HOME.join("clean.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS founder_prompts (
           prompt_id INTEGER PRIMARY KEY,
           session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
           after INTEGER NOT NULL, reported INTEGER NOT NULL DEFAULT 0,
           created_at INTEGER NOT NULL DEFAULT (unixepoch()));",
    ).unwrap();
    conn.execute("INSERT INTO founder_prompts (prompt_id, session_id, after) VALUES (?1, ?2, 0)", (qp.id, &worker.id)).unwrap();
    drop(conn);
    let (sup, wid) = (d.sup.clone(), worker.id.clone());
    tokio::task::spawn_blocking(move || sup.drain_session_queue(&wid).unwrap()).await.unwrap();
    assert_eq!(hived::founder_notes::notes(&d.sup, "clean", "s1").unwrap().len(), 1);

    let sock = HOME.join("clean.sock");
    let app = hived::role_api::router(d.sup.clone(), Default::default());
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let hive = |s: &Session| {
        let token = d.rt.last_spec(&s.container).unwrap().role_box.unwrap().token.unwrap().expose().to_string();
        let (sock, body) = (sock.clone(), json!({"v": 1, "cmd": "cleanup", "args": ["s1"], "texts": {}}).to_string());
        tokio::task::spawn_blocking(move || {
            let auth = format!("Authorization: Bearer {token}");
            let out = Command::new("curl").args(["-sS", "--unix-socket", sock.to_str().unwrap(), "-H", &auth])
                .args(["-d", &body, "http://localhost/api/role/hive"]).output().unwrap();
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        })
    };
    let worker_token = d.rt.last_spec(&worker.container).unwrap().role_box.unwrap().token.unwrap().expose().to_string();
    // Forged state.json (merged while GitHub still says OPEN) is refused.
    d.pr("OPEN");
    assert_eq!(hive(&queen).await.unwrap()["code"], 1);
    assert!(HOME.join("worktrees/clean/s1").exists());
    // Worker cannot run cleanup even once merged on GitHub.
    d.pr("MERGED");
    assert_eq!(hive(&worker).await.unwrap()["code"], 1);
    let answer = hive(&queen).await.unwrap();
    assert_eq!(answer["code"], 0, "{answer}");
    let status = |s: &Session| d.sup.store.get_session(&s.id).unwrap().unwrap().status;
    assert_eq!(status(&worker), SessionStatus::Archived);
    assert_ne!(status(&queen), SessionStatus::Archived);
    assert!(!HOME.join("worktrees/clean/s1").exists());
    // Remove state.json so only direct SQLite removal counts.
    let _ = std::fs::remove_file(d.state_file());
    assert!(hived::founder_notes::notes(&d.sup, "clean", "s1").unwrap().is_empty());
    // The worker's token was revoked by cleanup.
    let code = tokio::task::spawn_blocking(move || {
        let auth = format!("Authorization: Bearer {worker_token}");
        let body = json!({"v": 1, "cmd": "size", "args": [], "texts": {}}).to_string();
        let out = Command::new("curl").args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--unix-socket"])
            .args([sock.to_str().unwrap(), "-H", &auth, "-d", &body, "http://localhost/api/role/hive"])
            .output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }).await.unwrap();
    assert_eq!(code, "401");
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_message_and_inbox_hold_no_founder_text() {
    if no_root() { return; }
    let (d, queen) = demo("nofounder").await;
    d.pr("OPEN");
    d.put(json!({"status": "building", "role": "worker", "box": true}));
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    // Founder sends a secret message (stored as role/kind = user, never assistant/error).
    d.sup.store.append_chat_message(&worker.id, 1, "user", "user", "FOUNDER_TOP_SECRET", None).unwrap();
    d.sup.store.touch_session_activity(&worker.id, hived::store::unix_now() - 400).unwrap();
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    until("silent sent", || d.turns(&queen, "stopped without").len() == 1).await;
    let msg = &d.turns(&queen, "stopped without")[0];
    assert!(!msg.contains("FOUNDER_TOP_SECRET"), "{msg}");
    let inbox = std::fs::read_to_string(HOME.join("state/nofounder/queen-inbox.md")).unwrap_or_default();
    assert!(!inbox.contains("FOUNDER_TOP_SECRET"), "{inbox}");
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_tail_strips_control_chars_and_caps_cr_lines() {
    if no_root() { return; }
    let (d, queen) = demo("tailclean").await;
    d.pr("OPEN");
    d.put(json!({"status": "building", "role": "worker", "box": true}));
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let cr_lines = (0..20).map(|i| format!("line-{i}")).collect::<Vec<_>>().join("\r");
    let nasty = format!("{cr_lines}\x1b[31mred\x1b[0m\x07\u{202e}");
    d.sup.store.append_chat_message(&worker.id, 1, "assistant", "assistant", &nasty, None).unwrap();
    d.sup.store.append_chat_message(&worker.id, 2, "user", "user", "newer user turn", None).unwrap();
    d.sup.store.touch_session_activity(&worker.id, hived::store::unix_now() - 400).unwrap();
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    until("the silent message", || d.turns(&queen, "stopped without").len() == 1).await;
    let msg = &d.turns(&queen, "stopped without")[0];
    let quoted_lines: Vec<_> = msg.lines().filter(|l| l.starts_with("> ")).collect();
    assert!(quoted_lines.len() <= 15, "expected <=15 lines, got {}: {msg}", quoted_lines.len());
    assert!(!msg.contains("line-0"), "{msg}");
    assert!(msg.contains("line-19red"), "{msg}");
    for ch in ['\x1b', '\x07', '\u{202e}'] {
        assert!(!msg.contains(ch), "control char leaked: {msg:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_skips_queued_and_reports_failed_and_respawned_sessions() {
    if no_root() { return; }
    let (d, queen) = demo("silentedge").await;
    d.pr("OPEN");
    d.put(json!({"status": "building", "role": "worker", "box": true}));
    let w1 = d.start(SessionRole::Worker, Some("s1")).await;
    let req = serde_json::from_value(json!({"prompt": "work"})).unwrap();
    let qp = d.sup.store.enqueue_prompt(&w1.id, &req).unwrap();
    d.sup.store.touch_session_activity(&w1.id, hived::store::unix_now() - 400).unwrap();
    round_watch::spawn(d.sup.clone(), TICK, LIMIT);
    // Queued prompt: not silent.
    tokio::time::sleep(TICK * 6).await;
    assert_eq!(d.turns(&queen, "stopped without").len(), 0);
    // Usage-paused prompt: still not silent.
    d.sup.store.finish_queued_prompt(qp.id, "usage").unwrap();
    tokio::time::sleep(TICK * 6).await;
    assert_eq!(d.turns(&queen, "stopped without").len(), 0);
    // Once done, idle worker is reported once.
    d.sup.store.finish_queued_prompt(qp.id, "done").unwrap();
    until("first silent", || d.turns(&queen, "stopped without").len() == 1).await;
    // Auto-sleeping does not send a second silent alert.
    d.sup.store.update_status(&w1.id, SessionStatus::Sleeping, None).unwrap();
    tokio::time::sleep(TICK * 6).await;
    assert_eq!(d.turns(&queen, "stopped without").len(), 1);
    // Transitioning to Failed without new chat messages IS reported.
    d.sup.store.update_status(&w1.id, SessionStatus::Failed, None).unwrap();
    until("failed alert", || d.turns(&queen, "stopped without").len() == 2).await;
    assert!(d.turns(&queen, "stopped without")[1].contains("hive spawn s1"));
    // A respawned worker that also fails with 0 messages IS reported.
    d.sup.archive_session(&w1.id).unwrap();
    let w2 = d.start(SessionRole::Worker, Some("s1")).await;
    d.sup.store.update_status(&w2.id, SessionStatus::Failed, None).unwrap();
    d.sup.store.touch_session_activity(&w2.id, hived::store::unix_now() - 400).unwrap();
    until("respawned 0-msg failed alert", || d.turns(&queen, "stopped without").len() == 3).await;
}

struct BlockingWake {
    inner: FakeRuntime,
    block_container: Mutex<Option<String>>,
    gate: (Mutex<(bool, bool)>, Condvar), // (entered, released)
}

impl ContainerRuntime for BlockingWake {
    fn runtime_name(&self) -> &'static str { self.inner.runtime_name() }
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        let should_block = self.block_container.lock().unwrap().as_deref() == Some(spec.name.as_str());
        if should_block {
            let (lock, cv) = &self.gate;
            let mut st = lock.lock().unwrap();
            st.0 = true;
            cv.notify_all();
            while !st.1 {
                st = cv.wait(st).unwrap();
            }
        }
        self.inner.start_container(spec)
    }
    fn is_alive(&self, container: &str) -> Result<bool, String> { self.inner.is_alive(container) }
    fn stop_and_delete(&self, container: &str) -> Result<(), String> { self.inner.stop_and_delete(container) }
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_wake_in_one_project_does_not_block_another() {
    if no_root() { return; }
    let rt = Arc::new(BlockingWake {
        inner: FakeRuntime::default(),
        block_container: Mutex::new(None),
        gate: (Mutex::new((false, false)), Condvar::new()),
    });
    let driver = Arc::new(Driver::default());
    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "br-roles".to_string());
    let settings = Settings::from_vars(vars, &HOME, "127.0.0.1:7879".parse().unwrap()).unwrap();
    let store = Arc::new(Store::open(&HOME.join("slowwake.db")).unwrap());
    let sup = Arc::new(
        Supervisor::new(store, rt.clone(), RestartPolicy::default())
            .with_chat_driver(driver.clone())
            .with_role_box(Arc::new(settings)),
    );
    let make = |name: &str| {
        let main = HOME.join("repos").join(name);
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(HOME.join("gh/me").join(name)).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        std::fs::write(main.join(".hive.toml"), format!("[project]\nname = \"{name}\"\n")).unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "one"]);
        git(&main, &["remote", "add", "origin", &format!("https://github.com/me/{name}.git")]);
        let tree = HOME.join("worktrees").join(name).join("s1");
        git(&main, &["worktree", "add", "-q", "-b", "hive/s1", tree.to_str().unwrap()]);
        let ws = CreateWorkspaceRequest { name: name.into(), path: main.display().to_string(), create_dir: false };
        sup.store.create_workspace(&ws).unwrap();
        let d = Demo { name: name.into(), main, rt: Arc::new(FakeRuntime::default()), driver: driver.clone(), sup: sup.clone() };
        d.put(json!({"status": "pr-open", "role": "guard", "pr": 1, "box": true}));
        d
    };
    let slow = make("slowp");
    let fast = make("fastp");
    let q_slow = slow.start(SessionRole::Queen, None).await;
    let q_fast = fast.start(SessionRole::Queen, None).await;
    sup.sleep_session(&q_slow.id, "idle").unwrap();
    *rt.block_container.lock().unwrap() = Some(q_slow.container.clone());
    slow.pr("MERGED");
    fast.pr("OPEN");
    round_watch::spawn(sup.clone(), TICK, LIMIT);
    // Wait until slowp's delivery is blocked inside wake_session -> start_container.
    until("slowp blocked in wake", || rt.gate.0.lock().unwrap().0).await;
    // Now fastp merges: it must deliver without waiting for slowp's wake!
    fast.pr("MERGED");
    let delivered = tokio::time::timeout(
        Duration::from_secs(5),
        until("fastp delivered", || fast.turns(&q_fast, "merged: s1").len() == 1),
    ).await;
    {
        let (lock, cv) = &rt.gate;
        lock.lock().unwrap().1 = true;
        cv.notify_all();
    }
    assert!(delivered.is_ok(), "fastp was blocked by slowp's delivery lock");
    until("slowp delivered", || slow.turns(&q_slow, "merged: s1").len() == 1).await;
    // After wake (#239) and extra ticks, the sleeping Queen still got the message exactly once.
    tokio::time::sleep(TICK * 6).await;
    assert_eq!(slow.turns(&q_slow, "merged: s1").len(), 1);
}
