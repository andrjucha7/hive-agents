//! `hive` in a role container reaches the host's `hive` through hived's role socket, with the
//! token of its session. Runs this repository's `bin/hive`; the containers are not real.

mod common;

use common::serve;
use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::incus::{ContainerRuntime, ContainerSpec, FakeRuntime};
use hived::passkey::AuthConfig;
use hived::role_api::{self, Limits};
use hived::role_box::Settings;
use hived::store::{Session, SessionRole, SessionStatus, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};

/// HIVE_HOME of this test run, with this repository's `hive` first in PATH.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-role-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: every test starts here, before it runs anything else.
    unsafe {
        std::env::set_var("HIVE_HOME", &dir);
        std::env::set_var("PATH", path);
        // As in the session of a worker: hived must not pass them on.
        std::env::set_var("HIVE_MAIN", "/nonexistent");
        std::env::set_var("HIVE_SLICE", "wrong");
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
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

struct Demo {
    name: String,
    main: PathBuf,
    db: PathBuf,
    rt: Arc<FakeRuntime>,
    driver: Arc<Driver>,
    sup: Arc<Supervisor>,
}

/// A project with the slices s1 and s2.
fn demo_with(name: &str, auth: AuthConfig) -> Demo {
    let main = HOME.join("repos").join(name);
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join(".hive.toml"), format!("[project]\nname = \"{name}\"\n")).unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    for s in ["s1", "s2"] {
        let tree = HOME.join("worktrees").join(name).join(s);
        git(&main, &["worktree", "add", "-q", "-b", s, tree.to_str().unwrap()]);
    }
    let db = HOME.join(format!("{name}.db"));
    let rt = Arc::new(FakeRuntime::default());
    let driver = Arc::new(Driver::default());
    let sup = supervisor(&db, &rt, &driver, auth);
    let path = main.display().to_string();
    let ws = CreateWorkspaceRequest { name: name.into(), path, create_dir: false };
    sup.store.create_workspace(&ws).unwrap();
    Demo { name: name.into(), main, db, rt, driver, sup }
}

fn supervisor<R: ContainerRuntime + 'static>(db: &Path, rt: &Arc<R>, driver: &Arc<Driver>, auth: AuthConfig) -> Arc<Supervisor> {
    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "br-roles".to_string());
    let settings = Settings::from_vars(vars, &HOME, "127.0.0.1:7879".parse().unwrap()).unwrap();
    let store = Arc::new(Store::open(db).unwrap());
    let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());
    Arc::new(sup.with_chat_driver(driver.clone()).with_role_box(Arc::new(settings)).with_auth_config(auth))
}

fn demo(name: &str) -> Demo {
    demo_with(name, AuthConfig::disabled_for_tests())
}

/// Serves only the role route, as hived does.
fn socket(sup: &Arc<Supervisor>, limits: Limits) -> PathBuf {
    let path = HOME.join(format!("{}.sock", uuid::Uuid::new_v4().simple()));
    let listener = UnixListener::bind(&path).unwrap();
    let app = role_api::router(sup.clone(), limits);
    tokio::spawn(async move { axum::serve(listener, app).await });
    path
}

async fn http(mut to: impl AsyncRead + AsyncWrite + Unpin, head: &str, body: &str) -> (u16, Value) {
    let len = body.len();
    let req = format!("{head}\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n{body}");
    // The server may answer before it has read a body that is too large.
    let _ = to.write_all(req.as_bytes()).await;
    let mut out = Vec::new();
    let _ = to.read_to_end(&mut out).await;
    let out = String::from_utf8_lossy(&out);
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn post(sock: &Path, token: &str, body: &str) -> (u16, Value) {
    let head = format!("POST /api/role/hive HTTP/1.1\r\nAuthorization: Bearer {token}");
    http(UnixStream::connect(sock).await.unwrap(), &head, body).await
}

async fn hive(sock: &Path, token: &str, cmd: &str, args: &[&str]) -> (u16, Value) {
    post(sock, token, &json!({"v": 1, "cmd": cmd, "args": args, "texts": {}}).to_string()).await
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

    /// The token that the container of `s` got at its last start.
    fn token(&self, s: &Session) -> String {
        let b = self.rt.last_spec(&s.container).unwrap().role_box.unwrap();
        b.token.unwrap().expose().to_string()
    }

    fn state(&self) -> PathBuf {
        HOME.join("state").join(&self.name)
    }

    async fn turn(&self, s: &Session, part: &str) -> String {
        for _ in 0..500 {
            let ran = self.driver.0.lock().unwrap().clone();
            if let Some((_, p)) = ran.iter().find(|(id, p)| *id == s.id && p.contains(part)) {
                return p.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no turn with {part:?}: {:?}", self.driver.0.lock().unwrap());
    }
}

const OK: u16 = 200;
const REFUSED: u16 = 401;

#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_a_turn_of_the_queen_and_the_answer_reaches_the_worker() {
    let d = demo("askanswer");
    let queen = d.start(SessionRole::Queen, None).await;
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let other = d.start(SessionRole::Worker, Some("s2")).await;
    let sock = socket(&d.sup, Limits::default());

    let (code, a) = hive(&sock, &d.token(&worker), "ask", &["red or blue?"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    assert!(a["out"].as_str().unwrap().contains("the queen has it"), "{a}");
    d.turn(&queen, "question from s1").await;

    let (code, a) = hive(&sock, &d.token(&queen), "answer", &["s1", "blue"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    d.turn(&worker, "blue").await;
    assert!(!d.driver.0.lock().unwrap().iter().any(|(id, _)| *id == other.id));

    // She sleeps: the next question wakes her.
    d.sup.sleep_session(&queen.id, "idle").unwrap();
    hive(&sock, &d.token(&other), "ask", &["and s2?"]).await;
    d.turn(&queen, "question from s2").await;

    // Without her it waits in her inbox. A turn that ends after a stop makes the session idle.
    while d.sup.turn_active(&queen.id) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    d.sup.stop_session(&queen.id, "done").unwrap();
    let (_, a) = hive(&sock, &d.token(&other), "ask", &["still there?"]).await;
    assert!(a["out"].as_str().unwrap().contains("inbox"), "{a}");
    let inbox = std::fs::read_to_string(d.state().join("queen-inbox.md")).unwrap();
    assert!(inbox.contains("question from s2"), "{inbox}");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_token_names_the_project_the_role_and_the_slice() {
    let (d, foreign) = (demo("mine"), demo("foreign"));
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let sock = socket(&d.sup, Limits::default());
    let body = json!({"v": 1, "cmd": "ask", "args": ["whose?"], "texts": {}, "slice": "s2",
        "project": "foreign", "role": "queen", "main": foreign.main, "worktree": foreign.main});
    let (code, a) = post(&sock, &d.token(&worker), &body.to_string()).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    assert!(d.state().join("slices/s1/question.md").exists());
    assert!(!d.state().join("slices/s2/question.md").exists());
    assert!(!foreign.state().exists());
    // A worker has no command of the Queen.
    let (_, a) = hive(&sock, &d.token(&worker), "answer", &["s2", "yes"]).await;
    assert_eq!(a["code"], 1, "{a}");
    assert!(!d.state().join("slices/s2/answers.md").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_token_opens_nothing_else() {
    let d = demo("elsewhere");
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let token = d.token(&worker);
    // This hived asks nobody for a sign-in, and still refuses the token.
    let api = serve(d.sup.clone()).await;
    let session = format!("/api/sessions/{}/stop", worker.id);
    for (method, path) in [("GET", "/api/sessions"), ("POST", &*session), ("GET", "/api/auth/me"),
        ("GET", "/api/config/global"), ("POST", "/api/role/hive")] {
        for auth in [format!("Authorization: Bearer {token}"), format!("Cookie: hive_session={token}")] {
            let to = TcpStream::connect(api).await.unwrap();
            let (code, _) = http(to, &format!("{method} {path} HTTP/1.1\r\n{auth}"), "").await;
            assert_eq!(code, REFUSED, "{method} {path} {auth}");
        }
    }
    let sock = socket(&d.sup, Limits::default());
    for path in ["/api/sessions", "/healthz", "/"] {
        let to = UnixStream::connect(&sock).await.unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nAuthorization: Bearer {token}");
        assert_eq!(http(to, &head, "").await.0, 404, "{path}");
    }
    for bad in ["", "hive_role_x", &token[..token.len() - 1]] {
        assert_eq!(hive(&sock, bad, "ask", &["x"]).await.0, REFUSED, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_sleep_and_archive_end_the_token_also_after_a_new_start_of_hived() {
    type End = fn(&Supervisor, &str);
    let ends: [(&str, End); 3] = [
        ("stop", |s, id| drop(s.stop_session(id, "x").unwrap())),
        ("sleep", |s, id| drop(s.sleep_session(id, "x").unwrap())),
        ("archive", |s, id| drop(s.archive_session(id).unwrap())),
    ];
    for (name, end) in ends {
        let d = demo(&format!("end{name}"));
        let worker = d.start(SessionRole::Worker, Some("s1")).await;
        let first = d.token(&worker);
        let sup = supervisor(&d.db, &d.rt, &d.driver, AuthConfig::disabled_for_tests());
        sup.recover().unwrap();
        let sock = socket(&sup, Limits::default());
        assert_eq!(hive(&sock, &first, "ask", &["x"]).await.0, OK, "{name}");
        // Each start has a token of its own.
        sup.manual_restart(&worker.id).unwrap();
        let second = d.token(&worker);
        assert_eq!(hive(&sock, &first, "ask", &["x"]).await.0, REFUSED, "{name}");
        assert_eq!(hive(&sock, &second, "ask", &["x"]).await.0, OK, "{name}");
        end(&sup, &worker.id);
        assert_eq!(hive(&sock, &second, "ask", &["x"]).await.0, REFUSED, "{name}");
    }
}

/// Stops each session while its container starts, as a user does; keeps the tokens.
#[derive(Default)]
struct StoppedMeanwhile {
    fake: FakeRuntime,
    sup: std::sync::OnceLock<std::sync::Weak<Supervisor>>,
    tokens: Mutex<Vec<String>>,
}

impl ContainerRuntime for StoppedMeanwhile {
    fn runtime_name(&self) -> &'static str {
        "stopped"
    }
    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        let token = spec.role_box.as_ref().unwrap().token.as_ref().unwrap();
        self.tokens.lock().unwrap().push(token.expose().to_string());
        let sup = self.sup.get().unwrap().upgrade().unwrap();
        let s = sup.store.list_sessions().unwrap().into_iter().find(|s| s.container == spec.name).unwrap();
        let (other, id) = (sup.clone(), s.id.clone());
        std::thread::spawn(move || other.stop_session(&id, "user").unwrap());
        while sup.store.get_session(&s.id).unwrap().unwrap().status != SessionStatus::Stopped {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.fake.start_container(spec)
    }
    fn is_alive(&self, name: &str) -> Result<bool, String> {
        self.fake.is_alive(name)
    }
    fn stop_and_delete(&self, name: &str) -> Result<(), String> {
        self.fake.stop_and_delete(name)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_a_start_or_wake_leaves_no_token_and_no_container() {
    let d = demo("stopstart");
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    d.sup.sleep_session(&worker.id, "x").unwrap();
    let rt = Arc::new(StoppedMeanwhile::default());
    let sup = supervisor(&d.db, &rt, &d.driver, AuthConfig::disabled_for_tests());
    rt.sup.set(Arc::downgrade(&sup)).unwrap();
    let sock = socket(&sup, Limits::default());
    // First start (`start_session`), then `wake_session` and `manual_restart`.
    {
        let s = sup.clone();
        let wt = d.main.display().to_string();
        let req = StartSessionRequest {
            project: d.name.clone(), slice: None, role: SessionRole::Queen,
            worktree: wt, command: vec![], env: Default::default(),
            cli: None, model: None, effort: None, permission_mode: None,
        };
        assert!(tokio::task::spawn_blocking(move || s.start_session(req)).await.unwrap().is_err());
        let token = rt.tokens.lock().unwrap().pop().unwrap();
        assert_eq!(hive(&sock, &token, "ask", &["x"]).await.0, REFUSED);
        let started = sup.store.list_sessions().unwrap().into_iter().find(|x| x.role == SessionRole::Queen).unwrap();
        assert!(!rt.is_alive(&started.container).unwrap());
        assert_eq!(started.status, SessionStatus::Stopped);
    }
    for act in [Supervisor::wake_session as fn(&Supervisor, &str) -> _, Supervisor::manual_restart] {
        let (s, id) = (sup.clone(), worker.id.clone());
        assert!(tokio::task::spawn_blocking(move || act(&s, &id)).await.unwrap().is_err());
        let token = rt.tokens.lock().unwrap().pop().unwrap();
        assert_eq!(hive(&sock, &token, "ask", &["x"]).await.0, REFUSED);
        assert!(!rt.is_alive(&worker.container).unwrap());
        assert_eq!(sup.store.get_session(&worker.id).unwrap().unwrap().status, SessionStatus::Stopped);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_works_behind_cloudflare_access_and_passkeys() {
    let auth = AuthConfig {
        require_auth: true,
        cf_access_aud: Some("aud".into()),
        cf_access_team: Some("team".into()),
        ..AuthConfig::disabled_for_tests()
    };
    let d = demo_with("cloudflare", auth);
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let sock = socket(&d.sup, Limits::default());
    let (code, a) = hive(&sock, &d.token(&worker), "ask", &["x"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_has_limits() {
    let d = demo("limits");
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let token = d.token(&worker);
    let said = |a: &Value| a["error"].as_str().unwrap_or_default().to_string();

    let sock = socket(&d.sup, Limits::default());
    for v in [json!(2), json!("1"), Value::Null] {
        let (code, a) = post(&sock, &token, &json!({"v": v}).to_string()).await;
        assert!(code == 400 && said(&a).contains("rebuild the role image"), "{code} {a}");
    }
    let (code, a) = hive(&sock, &token, "ask", &[&"x".repeat(100_000)]).await;
    assert!(code == 413 && said(&a).contains("64 KiB"), "{code} {a}");
    assert_eq!(post(&sock, &token, "{").await.0, 400);

    let sock = socket(&d.sup, Limits { per_minute: 2, ..Limits::default() });
    let mut codes = vec![];
    for _ in 0..3 {
        codes.push(post(&sock, &token, "{}").await.0);
    }
    assert_eq!(codes, [400, 400, 429]);

    let sock = socket(&d.sup, Limits { call: Duration::from_millis(1), ..Limits::default() });
    let (code, a) = hive(&sock, &token, "ask", &["x"]).await;
    assert_eq!(code, 504, "{a}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_writes_the_settings_for_the_container() {
    let d = demo("settings");
    std::fs::write(d.main.join(".hive.toml"), "[project]\nname = \"settings\"\n[[never]]\npattern = \"rule\"\n").unwrap();
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let b = d.rt.last_spec(&worker.container).unwrap().role_box.unwrap();
    let file = PathBuf::from(&b.vars["HIVE_CONFIG"]);
    assert_eq!(file, d.state().join("config.json"));
    assert!(std::fs::read_to_string(&file).unwrap().contains("rule"));

    // It cannot be written: the session says so, and the hook in the container refuses.
    std::fs::write(d.main.join(".hive.toml"), "[").unwrap();
    let worker = d.start(SessionRole::Worker, Some("s2")).await;
    let (_, events) = d.sup.get_session(&worker.id).unwrap();
    assert!(events.iter().any(|e| e.message.contains("settings for the container")), "{events:?}");
}

/// Only one hived serves a socket, and one that a stopped hived left behind is no obstacle.
#[tokio::test]
async fn the_socket_is_private_and_belongs_to_one_hived() {
    use std::os::unix::fs::PermissionsExt;
    let path = HOME.join("own/role.sock");
    let first = role_api::bind(&path).unwrap();
    let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(role_api::bind(&path).is_err());
    drop(first);
    // A process that another test starts holds a copy of the socket until its exec.
    for _ in 0..500 {
        if role_api::bind(&path).is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the socket of a stopped hived is in the way");
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_sessions_lose_their_token() {
    let d = demo("failedtok");
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let token = d.token(&worker);
    let sock = socket(&d.sup, Limits::default());
    assert_eq!(hive(&sock, &token, "ask", &["x"]).await.0, OK);
    d.sup.store.update_status(&worker.id, SessionStatus::Failed, Some("boom")).unwrap();
    assert_eq!(hive(&sock, &token, "ask", &["x"]).await.0, REFUSED);
}

#[tokio::test(flavor = "multi_thread")]
async fn unauthenticated_requests_are_rate_limited() {
    let d = demo("unauthrate");
    let sock = socket(&d.sup, Limits { per_minute: 2, ..Limits::default() });
    let mut codes = vec![];
    for _ in 0..3 {
        codes.push(hive(&sock, "hive_role_invalid", "ask", &["x"]).await.0);
    }
    assert_eq!(codes, [401, 401, 429]);
}

#[tokio::test]
async fn bind_tightens_existing_dir_sets_socket_mode_and_refuses_symlink_dir() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let loose = HOME.join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    std::fs::set_permissions(&loose, PermissionsExt::from_mode(0o755)).unwrap();
    let sock = loose.join("role.sock");
    let _l = role_api::bind(&sock).unwrap();
    assert_eq!(std::fs::metadata(&loose).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);

    let real = HOME.join("realdir");
    std::fs::create_dir_all(&real).unwrap();
    let link = HOME.join("linkdir");
    symlink(&real, &link).unwrap();
    assert!(role_api::bind(&link.join("role.sock")).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_asks_wake_a_sleeping_queen_once() {
    let d = demo("wakeonce");
    let queen = d.start(SessionRole::Queen, None).await;
    let w1 = d.start(SessionRole::Worker, Some("s1")).await;
    let w2 = d.start(SessionRole::Worker, Some("s2")).await;
    let (t1, t2) = (d.token(&w1), d.token(&w2));
    d.sup.sleep_session(&queen.id, "idle").unwrap();
    let before = d.rt.start_count(&queen.container);
    let sock = socket(&d.sup, Limits::default());
    let (r1, r2) = tokio::join!(hive(&sock, &t1, "ask", &["q1"]), hive(&sock, &t2, "ask", &["q2"]));
    assert_eq!((r1.0, &r1.1["code"]), (OK, &json!(0)), "{:?}", r1);
    assert_eq!((r2.0, &r2.1["code"]), (OK, &json!(0)), "{:?}", r2);
    d.turn(&queen, "question from s1").await;
    d.turn(&queen, "question from s2").await;
    assert_eq!(d.rt.start_count(&queen.container), before + 1);
}

/// Makes the project one that `hive spawn` can branch from.
fn with_origin(d: &Demo) {
    let toml = format!("[project]\nname = \"{}\"\n[commands]\nsetup = \"make ready\"\n", d.name);
    std::fs::write(d.main.join(".hive.toml"), toml).unwrap();
    git(&d.main, &["add", ".hive.toml"]);
    git(&d.main, &["commit", "-q", "-m", "toml"]);
    git(&d.main, &["remote", "add", "origin", d.main.to_str().unwrap()]);
}

/// Tests that run `bin/hive rpc` git commands need root (docs/ci.md).
fn no_root() -> bool {
    let root = rustix::process::geteuid().is_root();
    if !root {
        eprintln!("skipped: needs root");
    }
    !root
}

fn workers(d: &Demo) -> Vec<Session> {
    let mut all = d.sup.list_sessions().unwrap();
    all.retain(|s| s.role == SessionRole::Worker);
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queen_starts_a_worker_and_hears_built() {
    if no_root() { return; }
    let d = demo("spawnbuilt");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let (code, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "Change it"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");

    let worker = workers(&d).pop().unwrap();
    let tree = HOME.join("worktrees").join(&d.name).join("new");
    assert_eq!((worker.slice.as_deref(), worker.worktree.as_str()), (Some("new"), tree.to_str().unwrap()));
    assert_eq!(worker.permission_mode.as_deref(), Some("full"));
    assert!(tree.join(".hive.toml").exists());
    let first = d.turn(&worker, "hive worker for slice new").await;
    for part in ["prompts/worker.md", "slices/new/brief.md", "`make ready`"] {
        assert!(first.contains(part), "{part}: {first}");
    }
    let (_, a) = hive(&sock, &d.token(&queen), "status", &[]).await;
    assert!(a["out"].as_str().unwrap().contains("worker:"), "{a}");

    git(&tree, &["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
    let head = Command::new("git").current_dir(&tree).args(["rev-parse", "HEAD"]).output().unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let body = json!({"v": 1, "cmd": "done", "args": ["--tested", head.trim()],
        "texts": {"summary": "It works", "test_log": "ok"}});
    let (code, a) = post(&sock, &d.token(&worker), &body.to_string()).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    d.turn(&queen, "new: built").await;

    // Only the Queen starts one.
    let (_, a) = hive(&sock, &d.token(&worker), "spawn", &["more", "--task", "x"]).await;
    assert_eq!((&a["code"], workers(&d).len()), (&json!(1), 1), "{a}");
}

fn assert_no_note_in_state(project: &str, needle: &str) {
    let root = HOME.join("state").join(project);
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let text = std::fs::read_to_string(&p).unwrap_or_default();
                assert!(!text.contains(needle), "founder note leaked into {}: {text}", p.display());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn done_brings_the_founders_messages_to_the_queen_once() {
    if no_root() { return; }
    let d = demo("notes");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "Change it"]).await;
    let worker = workers(&d).pop().unwrap();
    d.turn(&worker, "hive worker for slice new").await;
    // Queen's hive answer is not recorded as a founder note.
    let (code, a) = hive(&sock, &d.token(&queen), "answer", &["new", "queen-says-go"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    d.turn(&worker, "queen-says-go").await;

    let api = serve(d.sup.clone()).await;
    let say = async |text: &str| {
        let body = json!({ "prompt": text }).to_string();
        let head = format!("POST /api/sessions/{}/prompt HTTP/1.1\r\nContent-Type: application/json", worker.id);
        assert_eq!(http(TcpStream::connect(api).await.unwrap(), &head, &body).await.0, 202);
        d.turn(&worker, text).await;
    };
    let tree = HOME.join("worktrees").join(&d.name).join("new");
    let done = async || {
        git(&tree, &["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
        let head = Command::new("git").current_dir(&tree).args(["rev-parse", "HEAD"]).output().unwrap();
        let body = json!({"v": 1, "cmd": "done", "args": ["--tested", String::from_utf8(head.stdout).unwrap().trim()],
            "texts": {"summary": "It works", "test_log": "ok"}});
        let (code, a) = post(&sock, &d.token(&worker), &body.to_string()).await;
        assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    };
    say("use the other name").await;
    done().await;
    let first = d.turn(&queen, "new: built").await;
    assert!(first.contains("## Founder messages") && first.contains("> use the other name"), "{first}");
    assert!(!first.contains("hive worker for slice") && !first.contains("queen-says-go"), "{first}");
    assert_no_note_in_state(&d.name, "other name");

    // Second done with live Queen carries only newer notes.
    say("and be quick").await;
    done().await;
    let second = d.turn(&queen, "> and be quick").await;
    assert!(!second.contains("other name"), "{second}");
    assert_no_note_in_state(&d.name, "and be quick");

    // Without a live Queen: inbox gets only a pointer line, notes stay unreported until `hive notes new`.
    d.sup.stop_session(&queen.id, "offline").unwrap();
    say("private-while-offline").await;
    done().await;
    let inbox = std::fs::read_to_string(HOME.join("state").join(&d.name).join("queen-inbox.md")).unwrap();
    assert!(inbox.contains("The founder wrote 1 message to the worker of new: hive notes new"), "{inbox}");
    assert_no_note_in_state(&d.name, "private-while-offline");

    // Worker cannot run `hive notes`, nor use its issued role token against the HTTP API.
    let (code, a) = hive(&sock, &d.token(&worker), "notes", &["new"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(1)), "{a}");
    let role_head = format!(
        "GET /api/hive/{}/slices/new/founder-notes HTTP/1.1\r\nAuthorization: Bearer {}",
        d.name,
        d.token(&worker)
    );
    assert_eq!(http(TcpStream::connect(api).await.unwrap(), &role_head, "").await.0, 401);
    let write_head = format!(
        "POST /api/sessions/{}/prompt HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json",
        worker.id,
        d.token(&worker)
    );
    assert_eq!(http(TcpStream::connect(api).await.unwrap(), &write_head, r#"{"prompt":"as founder"}"#).await.0, 401);

    // Another project's Queen cannot see `notes`'s slice.
    let other = demo("otherproj");
    let other_queen = other.start(SessionRole::Queen, None).await;
    let other_sock = socket(&other.sup, Limits::default());
    let (code, a) = hive(&other_sock, &other.token(&other_queen), "notes", &["new"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    assert!(!a["out"].as_str().unwrap_or("").contains("private-while-offline"), "{a}");

    // The project's own Queen reads them with `hive notes new` and marks them reported.
    let queen2 = d.start(SessionRole::Queen, None).await;
    let (code, a) = hive(&sock, &d.token(&queen2), "notes", &["new"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    assert!(a["out"].as_str().unwrap().contains("> private-while-offline"), "{a}");
    let (code, a) = hive(&sock, &d.token(&queen2), "notes", &["new"]).await;
    assert_eq!((code, &a["code"]), (OK, &json!(0)), "{a}");
    assert!(a["out"].as_str().unwrap().contains("no new founder messages"), "{a}");
    assert_no_note_in_state(&d.name, "private-while-offline");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_fails_leaves_no_session_and_no_worktree() {
    if no_root() { return; }
    let d = demo("spawnfails");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    d.rt.set_fail_starts(true);
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "x"]).await;
    assert_eq!(a["code"], 1, "{a}");
    assert!(a["err"].as_str().unwrap().contains("simulated start failure"), "{a}");
    assert!(workers(&d).iter().all(|s| s.status == SessionStatus::Archived));
    assert!(!HOME.join("worktrees").join(&d.name).join("new").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_does_not_archive_an_earlier_stopped_worker() {
    if no_root() { return; }
    let d = demo("spawnkeep");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "x"]).await;
    assert_eq!(a["code"], 0, "{a}");
    let prev = workers(&d).pop().unwrap();
    d.turn(&prev, "hive worker for slice new").await;
    d.sup.stop_session(&prev.id, "test").unwrap();

    d.rt.set_fail_starts(true);
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "x"]).await;
    assert_eq!(a["code"], 1, "{a}");
    let all = workers(&d);
    let kept = all.iter().find(|s| s.id == prev.id).unwrap();
    assert_eq!(kept.status, SessionStatus::Stopped);
    assert!(all.iter().filter(|s| s.id != prev.id).all(|s| s.status == SessionStatus::Archived));
}

#[tokio::test(flavor = "multi_thread")]
async fn done_finishes_also_when_the_worker_container_is_gone() {
    if no_root() { return; }
    let d = demo("donegone");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "x"]).await;
    assert_eq!(a["code"], 0, "{a}");
    let worker = workers(&d).pop().unwrap();
    let tree = HOME.join("worktrees").join(&d.name).join("new");
    git(&tree, &["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
    let head = Command::new("git").current_dir(&tree).args(["rev-parse", "HEAD"]).output().unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let body = json!({"v": 1, "cmd": "done", "args": ["--tested", head.trim()],
        "texts": {"summary": "It works", "test_log": "ok"}}).to_string();
    let req = format!("POST /api/role/hive HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nContent-Length: {}",
        d.token(&worker), body.len());
    let mut to = UnixStream::connect(&sock).await.unwrap();
    to.write_all(format!("{req}\r\n\r\n{body}").as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(to);
    d.turn(&queen, "new: built").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_ends_also_when_its_container_is_gone() {
    if no_root() { return; }
    let d = demo("spawngone");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let body = json!({"v": 1, "cmd": "spawn", "args": ["new", "--task", "x"], "texts": {}}).to_string();
    let head = format!("POST /api/role/hive HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nContent-Length: {}", d.token(&queen), body.len());
    let mut to = UnixStream::connect(&sock).await.unwrap();
    to.write_all(format!("{head}\r\n\r\n{body}").as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(to);
    for _ in 0..1000 {
        if let Some(w) = workers(&d).pop() {
            d.turn(&w, "hive worker for slice new").await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the start ended with the connection");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guard_starts_after_the_worker_and_its_token_have_ended() {
    if no_root() { return; }
    let d = demo("guardstart");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let guard = ["new", "--role", "guard"];
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "Change it"]).await;
    assert_eq!(a["code"], 0, "{a}");
    let worker = workers(&d).pop().unwrap();
    d.turn(&worker, "hive worker for slice new").await;
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &guard).await;
    assert!(a["err"].as_str().unwrap().contains("a guard starts when"), "{a}");
    assert!(d.rt.last_spec(&worker.container).is_some());

    let tree = HOME.join("worktrees").join(&d.name).join("new");
    git(&tree, &["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
    let head = Command::new("git").current_dir(&tree).args(["rev-parse", "HEAD"]).output().unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let body = json!({"v": 1, "cmd": "done", "args": ["--tested", head.trim()],
        "texts": {"summary": "It works", "test_log": "ok"}}).to_string();
    let old = d.token(&worker);
    let (_, a) = post(&sock, &old, &body).await;
    assert_eq!(a["code"], 0, "{a}");

    // A failed start: the slice stays built, and the next try works.
    d.rt.set_fail_starts(true);
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &guard).await;
    assert_eq!(a["code"], 1, "{a}");
    d.rt.set_fail_starts(false);
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &guard).await;
    assert_eq!(a["code"], 0, "{a}");

    assert_eq!(d.sup.get_session(&worker.id).unwrap().0.status, SessionStatus::Stopped);
    assert!(!d.sup.runtime.is_alive(&worker.container).unwrap());
    assert_eq!(post(&sock, &old, &body).await.0, REFUSED);
    let mut all = d.sup.list_sessions().unwrap();
    all.retain(|s| s.role == SessionRole::Guard && s.status != SessionStatus::Archived);
    assert_eq!((all.len(), all[0].worktree.as_str()), (1, tree.to_str().unwrap()));
    let first = d.turn(&all[0], "hive guard for slice new").await;
    assert!(first.contains("prompts/guard.md") && first.contains("summary.md"), "{first}");
    let (_, a) = hive(&sock, &d.token(&all[0]), "finding", &["F1", "L", "deferred", "A name"]).await;
    assert_eq!(a["code"], 0, "{a}");

    // A bug of the founder: the guard ends, and a new worker starts on it.
    let (_, a) = hive(&sock, &d.token(&all[0]), "bug", &["new", "The list is empty"]).await;
    assert_eq!(a["code"], 1, "{a}");
    let (_, a) = hive(&sock, &d.token(&queen), "bug", &["new", "The list is empty"]).await;
    assert_eq!(a["code"], 0, "{a}");
    assert!(!d.sup.runtime.is_alive(&all[0].container).unwrap());
    let second = workers(&d).into_iter().find(|s| s.id != worker.id).unwrap();
    let first = d.turn(&second, "bugs.md").await;
    assert!(!first.contains("The list is empty"), "{first}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_worker_is_not_restarted_while_its_guard_runs() {
    if no_root() { return; }
    let d = demo("guardrace");
    with_origin(&d);
    let queen = d.start(SessionRole::Queen, None).await;
    let sock = socket(&d.sup, Limits::default());
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--task", "Work"]).await;
    assert_eq!(a["code"], 0, "{a}");
    let worker = workers(&d).pop().unwrap();
    let tree = HOME.join("worktrees").join(&d.name).join("new");
    git(&tree, &["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
    let head = Command::new("git").current_dir(&tree).args(["rev-parse", "HEAD"]).output().unwrap();
    let body = json!({"v": 1, "cmd": "done", "args": ["--tested", String::from_utf8(head.stdout).unwrap().trim()],
        "texts": {"summary": "Done", "test_log": "ok"}}).to_string();
    assert_eq!(post(&sock, &d.token(&worker), &body).await.1["code"], 0);
    let (_, a) = hive(&sock, &d.token(&queen), "spawn", &["new", "--role", "guard"]).await;
    assert_eq!(a["code"], 0, "{a}");

    // Manual restart of the worker must be refused while the guard runs.
    assert!(d.sup.manual_restart(&worker.id).is_err());
    assert!(!d.sup.runtime.is_alive(&worker.container).unwrap());
    // Even if a stale Running status were present on the worker row, tick() must not restart it beside a live guard.
    d.sup.store.update_status(&worker.id, SessionStatus::Running, None).unwrap();
    assert_eq!(d.sup.tick().unwrap(), 0);
    assert!(!d.sup.runtime.is_alive(&worker.container).unwrap());

    // F4: symlinked or >64 KiB main/.hive.toml (where hived falls back to folder name) is refused by bin/hive.
    let toml = d.main.join(".hive.toml");
    let orig = std::fs::read_to_string(&toml).unwrap();
    let evil = d.main.join("evil.toml");
    std::fs::write(&evil, orig.replace(&d.name, "otherproj")).unwrap();
    std::fs::remove_file(&toml).unwrap();
    std::os::unix::fs::symlink(&evil, &toml).unwrap();
    let (_, a) = hive(&sock, &d.token(&queen), "status", &[]).await;
    assert_eq!(a["code"], 1, "{a}");
    std::fs::remove_file(&toml).unwrap();
    std::fs::write(&toml, orig).unwrap();
}

/// An update waits for `hive rpc`, also when its caller has gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_sees_a_running_hive_command() {
    let d = demo("updatewait");
    let worker = d.start(SessionRole::Worker, Some("s1")).await;
    let sock = socket(&d.sup, Limits { call: Duration::ZERO, ..Limits::default() });
    let api = serve(d.sup.clone()).await;
    let running = || async {
        let to = TcpStream::connect(api).await.unwrap();
        let (code, v) = http(to, "GET /api/system/update HTTP/1.1", "").await;
        assert_eq!(code, OK, "{v}");
        v["waiting"]["hive"].clone()
    };
    assert_eq!(running().await, 0);
    let (code, a) = hive(&sock, &d.token(&worker), "ask", &["x"]).await;
    assert_eq!(code, 504, "{a}");
    assert_eq!(running().await, 1);
    for _ in 0..500 {
        if running().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the command never ended");
}
