//! The review area of a slice in the app: a bug, a sign-off and a preview go through the real `hive` in
//! the project's main checkout, and what it says comes back. Runs this repository's `bin/hive`.

mod common;

use common::serve;
use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::incus::{ContainerRuntime, FakeRuntime, IncusCliRuntime};
use hived::role_api::{self, Limits};
use hived::role_box::Settings;
use hived::store::{Session, SessionRole, Store, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};

/// HIVE_HOME of this test run, with this repository's `hive` and stand-ins for `hc` and `incus` first in PATH.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-review-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let program = |name: &str, text: String| {
        let path = dir.join("bin").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // Only the terminal `tq` lives: a Queen's.
    let log = dir.join("hc.log").display().to_string();
    program("hc", format!(
        "echo \"$@\" >> '{log}'\ncase \"$1 $2\" in\n  'get tq') echo '{{\"state\":\"live\"}}' ;;\n  get*) exit 1 ;;\n  \
         ls*) echo '{{\"terminals\":[]}}' ;;\n  run*) echo '{{\"address\":\"t99\"}}' ;;\nesac"
    ));
    program("quota-axi", "exit 1".into());
    program("gh", "exit 1".into());
    let incus_log = dir.join("incus.log").display().to_string();
    program("incus", format!(
        "echo \"$@\" >> '{incus_log}'\ncase \"$1\" in\n  list) cat '{}/incus.json' ;;\n  exec) echo 0 ;;\nesac",
        dir.display()
    ));
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin").canonicalize().unwrap();
    let path = format!("{}:{}:{}", dir.join("bin").display(), bin.display(), std::env::var("PATH").unwrap());
    // SAFETY: every test starts here, before it runs anything else.
    unsafe {
        std::env::set_var("HIVE_HOME", &dir);
        std::env::set_var("PATH", path);
        // As in the session of a worker: hived must not pass them on.
        std::env::set_var("HIVE_MAIN", "/nonexistent");
        std::env::set_var("HIVE_ROLE", "worker");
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
    fn run_turn(&self, s: &Session, prompt: &str, _: &str, _: &TurnOpts, _: &mut dyn FnMut(TurnPiece)) -> TurnOutput {
        self.0.lock().unwrap().push((s.id.clone(), prompt.into()));
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code: 0 }
    }
}

struct Demo {
    name: String,
    main: PathBuf,
    rt: Arc<FakeRuntime>,
    driver: Arc<Driver>,
    sup: Arc<Supervisor>,
}

fn settings() -> Arc<Settings> {
    let vars = |k: &str| (k == "HIVED_INCUS_NETWORK").then(|| "br-roles".to_string());
    Arc::new(Settings::from_vars(vars, &HOME, "127.0.0.1:7879".parse().unwrap()).unwrap())
}

fn supervisor<R: ContainerRuntime + 'static>(rt: Arc<R>, driver: Arc<Driver>) -> Arc<Supervisor> {
    let sup = Supervisor::new(Arc::new(Store::memory().unwrap()), rt, RestartPolicy::default());
    Arc::new(sup.with_chat_driver(driver).with_role_box(settings()))
}

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A project whose slice s1 has a PR.
fn demo(name: &str, more: Value) -> Demo {
    let main = HOME.join("repos").join(name);
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join(".hive.toml"), format!("[project]\nname = \"{name}\"\n")).unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    git(&main, &["remote", "add", "origin", main.to_str().unwrap()]);
    let tree = HOME.join("worktrees").join(name).join("s1");
    git(&main, &["worktree", "add", "-q", "-b", "hive/s1", tree.to_str().unwrap()]);
    let (rt, driver) = (Arc::new(FakeRuntime::default()), Arc::new(Driver::default()));
    let sup = supervisor(rt.clone(), driver.clone());
    let ws = CreateWorkspaceRequest { name: name.into(), path: main.display().to_string(), create_dir: false };
    sup.store.create_workspace(&ws).unwrap();
    let d = Demo { name: name.into(), main, rt, driver, sup };
    std::fs::create_dir_all(d.dir()).unwrap();
    let mut st = json!({"slice": "s1", "status": "pr-open", "role": "guard", "pr": 7, "pushed_sha": SHA, "base": "main",
        "branch": "hive/s1", "worktree": tree, "started_at": "2026-12-22T10:00:00Z"});
    st.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    std::fs::write(d.dir().join("state.json"), st.to_string()).unwrap();
    std::fs::write(d.dir().join("brief.md"), "brief").unwrap();
    d
}

async fn http(mut to: impl AsyncRead + AsyncWrite + Unpin, head: &str, body: &str) -> (u16, Value) {
    let len = body.len();
    let kind = "Content-Type: application/json\r\nConnection: close";
    let req = format!("{head}\r\nHost: localhost\r\n{kind}\r\nContent-Length: {len}\r\n\r\n{body}");
    to.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    to.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
}

impl Demo {
    fn dir(&self) -> PathBuf {
        HOME.join("state").join(&self.name).join("slices/s1")
    }

    fn state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir().join("state.json")).unwrap()).unwrap()
    }

    /// A click in the app.
    async fn click(&self, what: &str, body: Value) -> (u16, String) {
        let to = TcpStream::connect(serve(self.sup.clone()).await).await.unwrap();
        let head = format!("POST /api/projects/{}/slices/s1/{what} HTTP/1.1", self.name);
        let (code, a) = http(to, &head, &body.to_string()).await;
        (code, a["output"].as_str().or(a["error"].as_str()).unwrap_or_default().to_string())
    }

    async fn bug(&self, text: &str) -> (u16, String) {
        self.click("bug", json!({"description": text})).await
    }

    async fn start(&self, role: SessionRole, slice: Option<&str>) -> Session {
        let tree = slice.map_or(self.main.clone(), |s| HOME.join("worktrees").join(&self.name).join(s));
        let req = StartSessionRequest {
            project: self.name.clone(),
            slice: slice.map(Into::into),
            role,
            worktree: tree.display().to_string(),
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

    async fn heard(&self, s: &Session, part: &str) -> String {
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

/// Tests that run git of a container round need root (docs/ci.md).
fn no_root() -> bool {
    let root = rustix::process::geteuid().is_root();
    if !root {
        eprintln!("skipped: needs root");
    }
    !root
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bug_and_a_sign_off_reach_the_queens_terminal() {
    let d = demo("plain", json!({}));
    let (code, said) = d.click("signoff", json!({})).await;
    assert_eq!(code, 400, "{said}");
    assert!(said.starts_with("The sign-off is saved, but no live Queen got the message"), "{said}");

    std::fs::write(HOME.join("state/plain/queen.json"), r#"{"terminal": "tq"}"#).unwrap();
    let (code, said) = d.click("signoff", json!({})).await;
    assert_eq!((code, &d.state()["founder_approved_sha"]), (200, &json!(SHA)), "{said}");

    let text = "--role guard; touch hacked $(touch hacked)\nsecond line";
    let (code, said) = d.bug(text).await;
    assert_eq!(code, 200, "{said}");
    let st = d.state();
    assert_eq!((&st["bugs_open"], &st["role"], &st["status"]), (&json!(true), &json!("worker"), &json!("building")));
    assert_eq!(st["founder_approved_at"], Value::Null);
    let bugs = std::fs::read_to_string(d.dir().join("bugs.md")).unwrap();
    assert!(bugs.contains("> --role guard; touch hacked $(touch hacked)\n> second line"), "{bugs}");
    assert!(!d.main.join("hacked").exists());
    let log = std::fs::read_to_string(HOME.join("hc.log")).unwrap();
    assert!(log.lines().any(|l| l.starts_with("send tq") && l.contains("the founder's words from the app")), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bug_has_a_limit_and_needs_a_slice() {
    let d = demo("limits", json!({}));
    for text in ["", "  \n", "a\0b", &"ü".repeat(8001)] {
        let (code, said) = d.bug(text).await;
        assert!(code == 400 && said.starts_with("The bug is not saved"), "{code} {said}");
    }
    assert!(!d.dir().join("bugs.md").exists());
    let to = TcpStream::connect(serve(d.sup.clone()).await).await.unwrap();
    let (code, a) = http(to, "POST /api/projects/limits/slices/--help/signoff HTTP/1.1", "{}").await;
    assert_eq!((code, &a["error"]), (400, &json!("slice limits/help not found")));
}

#[tokio::test(flavor = "multi_thread")]
async fn in_a_container_round_the_live_queen_gets_the_bug_and_a_worker_starts() {
    if no_root() { return; }
    let d = demo("boxed", json!({"box": true}));
    let (code, said) = d.bug("The list is empty").await;
    assert!(code == 400 && said.starts_with("The bug is saved, but no live Queen got the message"), "{code} {said}");
    assert_eq!(d.state()["bugs"], 1);

    let queen = d.start(SessionRole::Queen, None).await;
    let (code, said) = d.bug("The list is empty").await;
    assert_eq!((code, &d.state()["bugs"]), (200, &json!(1)), "{said}");
    let heard = d.heard(&queen, "the founder's words from the app").await;
    assert!(heard.contains("The list is empty"), "{heard}");
    let workers = d.sup.list_sessions().unwrap().into_iter().filter(|s| s.role == SessionRole::Worker);
    assert_eq!(workers.count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_token_of_a_role_speaks_for_the_founder() {
    if no_root() { return; }
    let d = demo("tokens", json!({"box": true}));
    let sock = HOME.join("tokens.sock");
    let app = role_api::router(d.sup.clone(), Limits::default());
    let listener = UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    for (role, slice) in [(SessionRole::Queen, None), (SessionRole::Worker, Some("s1")), (SessionRole::Guard, Some("s1"))] {
        let s = d.start(role, slice).await;
        let token = d.rt.last_spec(&s.container).unwrap().role_box.unwrap().token.unwrap().expose().to_string();
        let head = format!("POST /api/role/hive HTTP/1.1\r\nAuthorization: Bearer {token}");
        for (cmd, args) in [("signoff", vec!["s1"]), ("signoff", vec!["--founder", "s1"]), ("--founder", vec!["signoff", "s1"])] {
            let body = json!({"v": 1, "cmd": cmd, "args": args, "texts": {}, "role": "founder", "founder": true,
                "HIVE_ROLE": "founder", "env": {"HIVE_ROLE": "founder"}});
            let (code, a) = http(UnixStream::connect(&sock).await.unwrap(), &head, &body.to_string()).await;
            assert_eq!((code, &a["code"]), (200, &json!(1)), "{role:?} {cmd}: {a}");
            assert!(a["err"].as_str().unwrap().contains("does not work for a"), "{role:?} {cmd}: {a}");
        }
        assert_eq!(d.state()["founder_approved_at"], Value::Null, "{role:?}");
    }
    // The same command works for the founder.
    let (_, said) = d.click("signoff", json!({})).await;
    assert_eq!(d.state()["founder_approved_sha"], SHA, "{said}");
}

static INCUS_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

#[tokio::test(flavor = "multi_thread")]
async fn the_link_of_a_preview_in_a_container_shows() {
    let _g = INCUS_LOCK.lock().await;
    let d = demo("linked", json!({"box": true}));
    let settings = settings();
    let rt = IncusCliRuntime::new("image", "default");
    let home = hived::role_preview::Previews::new(&rt, &settings).home();
    let preview = |project: &str, slice: &str, ready: &str| json!({"name": format!("pv-{project}-{slice}"), "status": "Running", "config": {
        "user.hive.home": home, "user.hive.project": project, "user.hive.slice": slice, "user.hive.slot": "p1",
        "user.hive.url": "https://p1.example.com", "user.hive.ready": ready, "user.hive.idle": "1000",
        "user.hive.since": unix_now().to_string(), "user.hive.port": "21000", "user.hive.commit": SHA}});
    for (ready, shown) in [("1", json!({"url": "https://p1.example.com", "slot": "p1"})), ("0", Value::Null)] {
        std::fs::write(HOME.join("incus.log"), "").unwrap();
        std::fs::write(HOME.join("incus.json"), json!([preview("linked", "s1", ready), preview("other", "s9", "1")]).to_string()).unwrap();
        let sup = supervisor(Arc::new(IncusCliRuntime::new("image", "default")), d.driver.clone());
        let addr = serve(sup).await;
        let get = |path: &'static str| async move {
            let to = TcpStream::connect(addr).await.unwrap();
            http(to, &format!("GET {path} HTTP/1.1"), "").await.1
        };
        assert_eq!(get("/api/hive/linked/round").await["slices"][0]["preview"], shown);
        let log = std::fs::read_to_string(HOME.join("incus.log")).unwrap();
        assert!(!log.contains("pv-other-s9"), "must not exec into another project's preview: {log}");
        assert!(!log.contains("tail -c"), "links() must not read container logs: {log}");
        let dash = get("/api/dashboard").await;
        let project = dash["projects"].as_array().unwrap().iter().find(|p| p["name"] == "linked").unwrap();
        assert_eq!(project["slices"][0]["preview_url"], shown["url"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn role_hooks_project_stays_in_container_round_and_shows_preview() {
    if no_root() { return; }
    let _g = INCUS_LOCK.lock().await;
    // Slice in a role-hooks project WITHOUT `"box": true` and WITH a tampered `"terminal"`:
    // must still show its container preview and must NEVER downgrade to host `cmd_bug`.
    let d = demo("hooked", json!({"terminal": "tx"}));
    std::fs::create_dir_all(HOME.join("role-hooks/hooked")).unwrap();
    let settings = settings();
    let rt = IncusCliRuntime::new("image", "default");
    let home = hived::role_preview::Previews::new(&rt, &settings).home();
    let pv = json!({"name": "pv-hooked-s1", "status": "Running", "config": {
        "user.hive.home": home, "user.hive.project": "hooked", "user.hive.slice": "s1", "user.hive.slot": "p1",
        "user.hive.url": "https://p1.example.com", "user.hive.ready": "1", "user.hive.idle": "1000",
        "user.hive.since": unix_now().to_string(), "user.hive.port": "21000", "user.hive.commit": SHA}});
    std::fs::write(HOME.join("incus.json"), json!([pv]).to_string()).unwrap();
    let sup = supervisor(Arc::new(IncusCliRuntime::new("image", "default")), d.driver.clone());
    let ws = CreateWorkspaceRequest { name: "hooked".into(), path: d.main.display().to_string(), create_dir: false };
    sup.store.create_workspace(&ws).unwrap();
    let addr = serve(sup).await;
    let to = TcpStream::connect(addr).await.unwrap();
    let round = http(to, "GET /api/hive/hooked/round HTTP/1.1", "").await.1;
    assert_eq!(round["slices"][0]["preview"], json!({"url": "https://p1.example.com", "slot": "p1"}));

    // Clicking Bug must go through container RPC (refusing `terminal`), never run host `cmd_bug`.
    let to = TcpStream::connect(addr).await.unwrap();
    let (code, body) = http(to, "POST /api/projects/hooked/slices/s1/bug HTTP/1.1", r#"{"description":"x"}"#).await;
    assert_eq!(code, 400, "{body}");
    assert!(body["error"].as_str().unwrap_or_default().contains("terminal on the host"), "{body}");
    assert!(!d.dir().join("bugs.md").exists());

    // Clicking Stop Preview in a container round answers 200 and deletes the preview container.
    std::fs::write(
        d.main.join(".hive.toml"),
        "[project]\nname = \"hooked\"\n[preview]\nstart = \"true\"\n[[preview.slots]]\nname = \"p1\"\nurl = \"https://p1.example.com\"\nport = 21000\n",
    ).unwrap();
    std::fs::write(HOME.join("incus.log"), "").unwrap();
    let to = TcpStream::connect(addr).await.unwrap();
    let (code, body) = http(to, "POST /api/projects/hooked/slices/s1/preview/stop HTTP/1.1", "{}").await;
    assert_eq!(code, 200, "{body}");
    let log = std::fs::read_to_string(HOME.join("incus.log")).unwrap();
    assert!(log.contains("delete --force pv-hooked-s1"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn container_founder_command_uses_recorded_main_when_not_in_workspaces() {
    if no_root() { return; }
    let main = HOME.join("repos/unlisted");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    std::fs::write(main.join(".hive.toml"), "[project]\nname = \"unlisted\"\n").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "one"]);
    let tree = HOME.join("worktrees/unlisted/s1");
    git(&main, &["worktree", "add", "-q", "-b", "hive/s1", tree.to_str().unwrap()]);
    let dir = HOME.join("state/unlisted/slices/s1");
    std::fs::create_dir_all(&dir).unwrap();
    let st = json!({"slice": "s1", "status": "pr-open", "role": "guard", "pr": 7, "pushed_sha": SHA,
        "base": "main", "branch": "hive/s1", "worktree": tree, "main": main, "box": true});
    std::fs::write(dir.join("state.json"), st.to_string()).unwrap();

    // No workspace registered in Store: main_of resolves via recorded `main`, and founder_on_host must keep it.
    let sup = supervisor(Arc::new(FakeRuntime::default()), Arc::new(Driver::default()));
    let addr = serve(sup).await;
    let to = TcpStream::connect(addr).await.unwrap();
    let (code, body) = http(to, "POST /api/projects/unlisted/slices/s1/signoff HTTP/1.1", "{}").await;
    assert_eq!(code, 400, "{body}");
    assert!(body["error"].as_str().unwrap_or_default().starts_with("The sign-off is saved"), "{body}");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(saved["founder_approved_sha"], SHA);
}

#[tokio::test(flavor = "multi_thread")]
async fn state_symlinks_are_not_followed() {
    let d = demo("symproj", json!({}));
    let outside = HOME.join("outside-state.json");
    std::fs::rename(d.dir().join("state.json"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, d.dir().join("state.json")).unwrap();
    let addr = serve(d.sup.clone()).await;
    let to = TcpStream::connect(addr).await.unwrap();
    let round = http(to, "GET /api/hive/symproj/round HTTP/1.1", "").await.1;
    assert_eq!(round["slices"], json!([]), "{round}");
    let to = TcpStream::connect(addr).await.unwrap();
    let (code, body) = http(to, "POST /api/projects/symproj/slices/s1/signoff HTTP/1.1", "{}").await;
    assert_eq!(code, 400, "{body}");
    assert!(body["error"].as_str().unwrap_or_default().contains("not found"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_session_and_no_token_can_have_the_role_founder() {
    let d = demo("roles", json!({}));
    let addr = serve(d.sup.clone()).await;
    for (role, wanted) in [("founder", 422), ("Founder", 422), ("chat", 201)] {
        let body = json!({"project": "roles", "role": role, "worktree": d.main, "cli": "claude"}).to_string();
        let to = TcpStream::connect(addr).await.unwrap();
        let (code, a) = http(to, "POST /api/sessions HTTP/1.1", &body).await;
        assert_eq!(code, wanted, "{role}: {a}");
    }
    assert_eq!(d.sup.list_sessions().unwrap().len(), 1);
    // A token's role is read from the database with this: another name is no caller.
    assert_eq!(SessionRole::parse("founder"), None);
}
