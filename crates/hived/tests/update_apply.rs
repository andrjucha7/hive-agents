//! M6 S12c: installing a release, with a fake release server, restart command and
//! health server. The helper is the real `hived update-apply` in a temp home;
//! no test touches systemd or an installed hived.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::store::{Session, SessionRole, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use hived::updates::apply::{Config, asset_name, watch};
use hived::updates::{Source, check, routes_with};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
mod common;
use common::supervisor;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const NEW: &str = "99.1.0";
const POLL: Duration = Duration::from_millis(20);

type Page = Box<dyn Fn() -> Vec<u8> + Send>;
type Pages = Arc<Mutex<HashMap<String, Page>>>;
type Heads = Arc<Mutex<Vec<String>>>;

/// Answers each path with what its page returns now; an unknown path gets 404.
fn web() -> (SocketAddr, Pages, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let pages: Pages = Arc::default();
    let served = pages.clone();
    let heads = Heads::default();
    let seen = heads.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (mut head, mut byte) = (Vec::new(), [0]);
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).to_string();
            seen.lock().unwrap().push(head.to_lowercase());
            let path = head.split(' ').nth(1).unwrap_or_default();
            let body = served.lock().unwrap().get(path).map(|page| page());
            let code = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            if body.starts_with(b"HTTP/1.1 ") {
                let _ = stream.write_all(&body);
            } else {
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        }
    });
    (addr, pages, heads)
}

/// A tar.gz with these entries: name, type, content.
fn archive(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, kind, content) in entries {
        let mut h = tar::Header::new_gnu();
        // Written by hand: the crate refuses to write names such as "../hived".
        h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        h.set_entry_type(*kind);
        h.set_mode(0o644);
        h.set_size(content.len() as u64);
        if *kind == tar::EntryType::Symlink {
            h.set_link_name("/bin/sh").unwrap();
        }
        h.set_cksum();
        tar.append(&h, *content).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn binary_archive() -> Vec<u8> {
    archive(&[("hived", tar::EntryType::Regular, b"new hived")])
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A machine with hived installed as `bin/hived -> ../old/hived`.
struct Machine {
    home: PathBuf,
    cfg: Config,
    sup: Arc<Supervisor>,
    pages: Pages,
    heads: Heads,
    web: SocketAddr,
    /// Where the update API reads releases.
    source: Source,
    api: String,
}

impl Machine {
    /// `healthy`: whether the new version answers its health check.
    async fn new(driver: Option<Arc<dyn ChatDriver>>, healthy: bool) -> Self {
        let home = std::env::temp_dir().join(format!("hived-update-{}", uuid::Uuid::new_v4()));
        for dir in ["bin", "old"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        for file in ["old/hived", "exe"] {
            fs::write(home.join(file), b"old hived").unwrap();
        }
        let link = home.join("bin/hived");
        symlink("../old/hived", &link).unwrap();
        let (web, pages, heads) = web();
        // The service runs what the link pointed at when it was last restarted.
        let running = home.join("running");
        let seen = running.clone();
        let health = move || {
            let new = fs::read_to_string(&seen).is_ok_and(|t| t.contains(NEW));
            let version = if new { NEW } else { CURRENT };
            let ok = healthy || !new;
            let version = if ok { version } else { "broken" };
            json!({ "ok": ok, "version": version })
                .to_string()
                .into_bytes()
        };
        pages
            .lock()
            .unwrap()
            .insert("/healthz".into(), Box::new(health));
        let helper_home = home.clone();
        let restart_cmd = format!("readlink {} > {}", link.display(), running.display());
        let (helper_link, helper_restart) = (link.clone(), restart_cmd.clone());
        let cfg = Config {
            versions: home.join("versions"),
            running: home.join("exe"),
            restart_cmd,
            link,
            health_url: format!("http://{web}/healthz"),
            health_secs: 1,
            max_unpacked: 1 << 20,
            poll: POLL,
            short_work: Duration::from_secs(60),
            launch: Arc::new(move |helper, version| {
                assert!(helper.ends_with("versions/rollback/hived"));
                std::process::Command::new(env!("CARGO_BIN_EXE_hived"))
                    .args(["update-apply", "--to", version])
                    .env("HIVE_HOME", &helper_home)
                    .env("HIVED_BIN_LINK", &helper_link)
                    .env("HIVED_RESTART_CMD", &helper_restart)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
        };
        let sup = supervisor(driver);
        let mut m = Machine {
            home,
            cfg,
            sup,
            pages,
            heads,
            web,
            source: format!("http://{web}/latest").into(),
            api: String::new(),
        };
        m.release(binary_archive(), None);
        m.serve().await;
        m
    }

    fn page(&self, path: String, body: impl Into<Vec<u8>>) {
        let body = body.into();
        let page = Box::new(move || body.clone());
        self.pages.lock().unwrap().insert(path, page);
    }

    /// Publishes `NEW` and lets the release check find it.
    fn release(&self, archive: Vec<u8>, checksum: Option<&str>) {
        let name = asset_name(NEW);
        let sum = checksum.map_or_else(|| sha(&archive), String::from);
        self.page(format!("/{name}.sha256"), format!("{sum}  {name}\n"));
        self.page(format!("/{name}"), archive);
        let asset = |n: &str| json!({"name": n, "browser_download_url": format!("http://{}/{n}", self.web)});
        let assets = [asset(&name), asset(&format!("{name}.sha256"))];
        self.page(
            "/latest".into(),
            json!({ "tag_name": format!("v{NEW}"), "assets": assets }).to_string(),
        );
        let found = check(&self.sup, format!("http://{}/latest", self.web)).unwrap();
        assert_eq!(found.error, None);
    }

    /// Starts the update API with the current config.
    async fn serve(&mut self) {
        let app = routes_with(self.source.clone(), self.cfg.clone())
            .with_state(self.sup.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        self.api = format!(
            "http://{}/api/system/update",
            listener.local_addr().unwrap()
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    }

    async fn call(&self, apply: Option<&str>) -> (u16, Value) {
        let url = self.api.clone();
        let body = apply.map(|v| json!({ "version": v }).to_string());
        tokio::task::spawn_blocking(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into();
            let mut resp = match body {
                Some(b) => agent
                    .post(format!("{url}/apply"))
                    .header("Content-Type", "application/json")
                    .send(b),
                None => agent.get(url).call(),
            }
            .unwrap();
            let text = resp.body_mut().read_to_string().unwrap();
            let json = serde_json::from_str(&text).unwrap_or(Value::Null);
            (resp.status().as_u16(), json)
        })
        .await
        .unwrap()
    }

    async fn apply(&self) -> Value {
        let (code, body) = self.call(Some(NEW)).await;
        assert_eq!(code, 202, "{body}");
        body
    }

    /// The status once it is one of `states`.
    async fn until(&self, states: &[&str]) -> Value {
        for _ in 0..500 {
            let (_, status) = self.call(None).await;
            if states.contains(&status["state"].as_str().unwrap()) {
                return status;
            }
            tokio::time::sleep(POLL).await;
        }
        panic!("never reached {states:?}: {}", self.call(None).await.1);
    }

    /// Waits until a result was announced and then saved as reported, and returns all of
    /// them. A test that changes the record before that save would lose its change. A
    /// refused download has no record.
    async fn results(&self) -> Vec<Value> {
        for _ in 0..500 {
            let found = results(&self.sup);
            let saved = !self.cfg.versions.join("update.json").exists()
                || self.record()["reported"] == true;
            if !found.is_empty() && saved {
                return found;
            }
            tokio::time::sleep(POLL).await;
        }
        panic!("no update_result event");
    }

    fn link(&self) -> PathBuf {
        fs::read_link(&self.cfg.link).unwrap()
    }

    fn new_binary(&self) -> PathBuf {
        self.cfg.versions.join(NEW).join("hived")
    }

    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.cfg.versions.join("update.json")).unwrap()).unwrap()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn results(sup: &Supervisor) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == "update_result")
        .collect()
}

fn failures(sup: &Supervisor) -> Vec<String> {
    let inbox = hived::inbox::Inbox::new(sup.store.clone(), sup.events.clone());
    let items = inbox.list(Some("open"), Some("failure")).unwrap();
    items.into_iter().map(|i| i.title).collect()
}

/// A turn that runs until the test lets it go.
struct Gated(Mutex<mpsc::Receiver<()>>);

impl ChatDriver for Gated {
    fn run_turn(
        &self,
        _: &Session,
        _: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let _ = self.0.lock().unwrap().recv_timeout(Duration::from_secs(20));
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

fn session(sup: &Supervisor) -> String {
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: String::new(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.start_session(req).unwrap().id
}

fn queue_prompt(sup: &Supervisor, sid: &str) {
    let req = serde_json::from_value(json!({ "prompt": "hi" })).unwrap();
    sup.store.enqueue_prompt(sid, &req).unwrap();
}

#[tokio::test]
async fn apply_deferred_while_turn_runs() {
    let (go, gate) = mpsc::channel();
    let m = Machine::new(Some(Arc::new(Gated(Mutex::new(gate)))), true).await;
    let sid = session(&m.sup);
    queue_prompt(&m.sup, &sid);
    assert!(m.sup.kick_queue(&sid));

    let body = m.apply().await;
    assert_eq!(body["state"], "deferred");
    assert_eq!(body["waiting"]["turns"], 1);
    tokio::time::sleep(POLL * 10).await;
    let status = m.call(None).await.1;
    assert_eq!(status["state"], "deferred");
    assert_eq!(status["apply_version"], NEW);
    assert!(!m.cfg.versions.exists(), "nothing is downloaded yet");
    // One apply at a time.
    assert_eq!(m.call(Some(NEW)).await.0, 409);

    go.send(()).unwrap();
    m.until(&["done"]).await;
    assert_eq!(m.link(), m.new_binary());
}

#[tokio::test]
async fn apply_deferred_while_queue_or_loop_waits() {
    let m = Machine::new(None, true).await;
    let sid = session(&m.sup);
    queue_prompt(&m.sup, &sid);
    let body = m.apply().await;
    assert_eq!(body["state"], "deferred");
    assert_eq!(
        body["waiting"],
        json!({"turns": 0, "loops": 0, "queues": 1, "commands": 0, "hive": 0, "installs": 0, "terminals": 0})
    );

    // A loop run starts, then the queue is paused: only the loop holds it now.
    let spec = json!({"name": "l", "cli": "shell", "prompt_or_cmd": "true", "interval_secs": 3600});
    let item = m
        .sup
        .store
        .create_loop(&serde_json::from_value(spec).unwrap())
        .unwrap();
    let run = m
        .sup
        .store
        .begin_loop_run(&item, "manual", unix_now())
        .unwrap();
    queue_prompt(&m.sup, &sid);
    let first = m.sup.store.pop_next_queued_prompt(&sid).unwrap().unwrap();
    m.sup
        .store
        .finish_queued_prompt(first.id, "failed")
        .unwrap();
    tokio::time::sleep(POLL * 10).await;
    let status = m.call(None).await.1;
    assert_eq!(status["state"], "deferred");
    assert_eq!(
        status["waiting"],
        json!({"turns": 0, "loops": 1, "queues": 0, "commands": 0, "hive": 0, "installs": 0, "terminals": 0})
    );

    m.sup
        .store
        .finish_loop_run(&item, run, "ok", 0, "")
        .unwrap();
    m.until(&["done"]).await;
}

/// A shell line that ends once the test makes the file, or after about 30 s.
fn until_file(go: &Path) -> String {
    format!("i=0; while [ ! -e {} ] && [ $i -lt 1500 ]; do i=$((i+1)); sleep 0.02; done", go.display())
}

async fn post(url: String, body: Value) -> Value {
    let send = move || {
        let req = ureq::post(url).header("Content-Type", "application/json");
        req.send(body.to_string()).unwrap().body_mut().read_to_string().unwrap()
    };
    serde_json::from_str(&tokio::task::spawn_blocking(send).await.unwrap()).unwrap()
}

/// Runs a command snippet that ends once `go` exists.
async fn run_command(m: &Machine, go: &Path) {
    let sid = session(&m.sup);
    let api = common::serve(m.sup.clone()).await;
    let new = json!({ "name": "wait", "kind": "command", "content": until_file(go) });
    let made = post(format!("http://{api}/api/snippets"), new).await;
    let id = made["snippet"]["id"].as_str().unwrap();
    post(format!("http://{api}/api/snippets/{id}/run"), json!({ "session_id": sid })).await;
}

#[tokio::test]
async fn apply_deferred_while_a_command_snippet_runs() {
    let m = Machine::new(None, true).await;
    let go = m.home.join("go");
    run_command(&m, &go).await;
    let body = m.apply().await;
    assert_eq!((&body["state"], &body["waiting"]["commands"]), (&json!("deferred"), &json!(1)));
    tokio::time::sleep(POLL * 10).await;
    assert_eq!(m.call(None).await.1["state"], "deferred");
    fs::write(&go, "").unwrap();
    m.until(&["done"]).await;
}

#[tokio::test]
async fn apply_deferred_while_a_cli_installs() {
    use hived::providers::install::{Installer, Recipe, routes};
    let m = Machine::new(None, true).await;
    let go = m.home.join("go");
    let argv = vec!["sh".into(), "-c".into(), until_file(&go)];
    let recipe = Recipe { cli: "codex".into(), install: argv.clone(), update: argv };
    let app = routes(Arc::new(Installer::new(vec![recipe], m.home.display().to_string())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/providers/codex/install", listener.local_addr().unwrap());
    let app = app.with_state(m.sup.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let plan = post(url.clone(), json!({})).await;
    post(url, json!({ "confirm": plan["confirm"] })).await;

    let body = m.apply().await;
    assert_eq!((&body["state"], &body["waiting"]["installs"]), (&json!("deferred"), &json!(1)));
    fs::write(&go, "").unwrap();
    m.until(&["done"]).await;
}

#[tokio::test]
async fn an_update_does_not_wait_for_ever_for_short_work() {
    let mut m = Machine::new(None, true).await;
    m.cfg.short_work = POLL * 5;
    m.serve().await;
    let go = m.home.join("go");
    run_command(&m, &go).await;
    m.apply().await;
    let why = m.until(&["idle"]).await["apply_error"].to_string();
    assert!(why.contains("command snippets 1") && why.contains("try again"), "{why}");
    assert_eq!(m.link(), Path::new("../old/hived"));
    // The founder tries again.
    fs::write(&go, "").unwrap();
    while !m.sup.store.running_commands(None).unwrap().is_empty() {
        tokio::time::sleep(POLL).await;
    }
    m.apply().await;
    m.until(&["done"]).await;
}

#[tokio::test]
async fn apply_runs_when_idle() {
    let m = Machine::new(None, true).await;
    assert_eq!(m.call(None).await.1["state"], "idle");
    assert_eq!(m.apply().await["state"], "downloading");
    m.until(&["done"]).await;
    assert_eq!(m.link(), m.new_binary());
    assert_eq!(fs::read(&m.cfg.link).unwrap(), b"new hived");
    let mode = fs::metadata(m.new_binary()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

/// Applies a bad release and returns why it was refused; nothing may change.
async fn refused(m: &Machine) -> String {
    m.apply().await;
    let status = m.until(&["idle"]).await;
    assert!(!m.new_binary().exists());
    assert_eq!(m.link(), Path::new("../old/hived"));
    assert!(!m.home.join("running").exists(), "no restart");
    assert!(!m.cfg.versions.join("update.json").exists());
    status["apply_error"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn checksum_mismatch_refuses() {
    let m = Machine::new(None, true).await;
    m.release(binary_archive(), Some(&sha(b"something else")));
    let why = refused(&m).await;
    assert!(why.contains("does not match its checksum"), "{why}");
    assert_eq!(m.results().await[0]["state"], "idle");
    m.release(binary_archive(), Some("no checksum"));
    let why = refused(&m).await;
    assert!(why.contains("no sha256"), "{why}");
    // A good release still installs after a refused one.
    m.release(binary_archive(), None);
    m.apply().await;
    m.until(&["done"]).await;
}

#[tokio::test]
async fn archive_with_anything_else_refuses() {
    use tar::EntryType::{Regular, Symlink};
    let m = Machine::new(None, true).await;
    let big = vec![0u8; (1 << 20) + 1];
    let second_big = [("hived", Regular, &b"x"[..]), ("pad", Regular, &big[..])];
    let bad: [(&str, Vec<u8>, &str); 6] = [
        (
            "too large",
            archive(&[("hived", Regular, &big)]),
            "too much data",
        ),
        (
            "symlink",
            archive(&[("hived", Symlink, b"")]),
            "one regular file",
        ),
        (
            "second entry",
            archive(&[("hived", Regular, b"a"), ("x", Regular, b"b")]),
            "one regular file",
        ),
        (
            "large second entry",
            archive(&second_big),
            "one regular file",
        ),
        (
            "path",
            archive(&[("../hived", Regular, b"a")]),
            "one regular file",
        ),
        ("empty", archive(&[]), "empty"),
    ];
    for (what, bytes, expected) in bad {
        m.release(bytes, None);
        let why = refused(&m).await;
        assert!(why.contains(expected), "{what}: {why}");
        let left: Vec<_> = fs::read_dir(m.cfg.versions.join(NEW)).unwrap().collect();
        assert!(left.is_empty(), "{what}: {left:?}");
    }
}

#[tokio::test]
async fn archive_with_pax_or_boundary_truncation_refuses() {
    use tar::EntryType::{GNULongName, Regular, XHeader};
    let m = Machine::new(None, true).await;
    // PAX and GNU extension headers must be rejected directly without buffering into RAM.
    for (what, kind, data) in [
        ("pax", XHeader, vec![b'x'; 2 << 20]),
        ("gnu longname", GNULongName, vec![b'a'; 2 << 20]),
    ] {
        let bytes = archive(&[("PaxHeader/hived", kind, &data), ("hived", Regular, b"new")]);
        m.release(bytes, None);
        let why = refused(&m).await;
        assert!(why.contains("one regular file"), "{what}: {why}");
    }
}

#[tokio::test]
async fn only_the_found_newer_release_applies() {
    let m = Machine::new(None, true).await;
    for (version, code) in [
        ("99.2.0", 409),
        (CURRENT, 409),
        ("0.0.1", 409),
        ("../99.1.0", 400),
        ("http://127.0.0.1/x", 400),
    ] {
        assert_eq!(m.call(Some(version)).await.0, code, "{version}");
    }
    // The found release is older than this daemon.
    m.page(
        "/latest".into(),
        json!({ "tag_name": "v0.0.1" }).to_string(),
    );
    check(&m.sup, format!("http://{}/latest", m.web)).unwrap();
    assert_eq!(m.call(Some("0.0.1")).await.0, 409);
    // The release has no checksum file.
    let url = format!("http://{}/a", m.web);
    let assets = json!([{ "name": asset_name(NEW), "browser_download_url": url }]);
    let latest = json!({ "tag_name": format!("v{NEW}"), "assets": assets });
    m.page("/latest".into(), latest.to_string());
    check(&m.sup, format!("http://{}/latest", m.web)).unwrap();
    let (code, body) = m.call(Some(NEW)).await;
    assert_eq!(code, 409);
    assert!(
        body["error"].as_str().unwrap().contains("checksum"),
        "{body}"
    );
}

#[tokio::test]
async fn asset_on_another_server_refuses() {
    let m = Machine::new(None, true).await;
    let (other, pages, _) = web();
    let name = asset_name(NEW);
    let hits = Arc::new(Mutex::new(0));
    let seen = hits.clone();
    let page = move || {
        *seen.lock().unwrap() += 1;
        binary_archive()
    };
    pages
        .lock()
        .unwrap()
        .insert(format!("/{name}"), Box::new(page));
    let asset = |host: SocketAddr, n: &str| json!({"name": n, "browser_download_url": format!("http://{host}/{n}")});
    let assets = [asset(other, &name), asset(m.web, &format!("{name}.sha256"))];
    let latest = json!({ "tag_name": format!("v{NEW}"), "assets": assets });
    m.page("/latest".into(), latest.to_string());
    check(&m.sup, format!("http://{}/latest", m.web)).unwrap();
    let why = refused(&m).await;
    assert!(why.contains("not allowed"), "{why}");
    assert_eq!(*hits.lock().unwrap(), 0);
}

#[tokio::test]
async fn redirect_to_another_server_refuses() {
    let m = Machine::new(None, true).await;
    let (other, pages, _) = web();
    let name = asset_name(NEW);
    let hits = Arc::new(Mutex::new(0));
    let seen = hits.clone();
    let page = move || {
        *seen.lock().unwrap() += 1;
        binary_archive()
    };
    pages
        .lock()
        .unwrap()
        .insert(format!("/{name}"), Box::new(page));
    // Allowed host redirects to an untrusted host: must be refused without fetching.
    m.page(
        format!("/{name}"),
        format!("HTTP/1.1 302 Found\r\nLocation: http://{other}/{name}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
    );
    let why = refused(&m).await;
    assert!(why.contains("not allowed"), "{why}");
    assert_eq!(*hits.lock().unwrap(), 0);

    // A redirect within the allowed origin still works.
    m.page(format!("/cdn/{name}"), binary_archive());
    m.page(
        format!("/{name}"),
        format!("HTTP/1.1 302 Found\r\nLocation: http://{}/cdn/{name}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", m.web),
    );
    m.apply().await;
    m.until(&["done"]).await;
}

#[tokio::test]
async fn plain_binary_instead_of_link_refuses() {
    let m = Machine::new(None, true).await;
    fs::remove_file(&m.cfg.link).unwrap();
    fs::write(&m.cfg.link, b"a real file").unwrap();
    let (code, body) = m.call(Some(NEW)).await;
    assert_eq!(code, 409);
    assert!(
        body["error"].as_str().unwrap().contains("not a symlink"),
        "{body}"
    );
    assert_eq!(fs::read(&m.cfg.link).unwrap(), b"a real file");
}

#[tokio::test]
async fn failed_launch_changes_nothing() {
    let mut m = Machine::new(None, true).await;
    m.cfg.launch = Arc::new(|_, _| Err("no systemd".into()));
    m.serve().await;
    m.apply().await;
    let status = m.until(&["idle"]).await;
    assert_eq!(status["apply_error"], "no systemd");
    assert_eq!(m.link(), Path::new("../old/hived"));
    // The next try is not blocked by a leftover job.
    assert_eq!(m.call(Some(NEW)).await.0, 202);
}

#[tokio::test]
async fn failed_health_rolls_back_symlink() {
    let m = Machine::new(None, false).await;
    m.apply().await;
    let status = m.until(&["rolled_back"]).await;
    assert_eq!(m.link(), Path::new("../old/hived"));
    let restarted = fs::read_to_string(m.home.join("running")).unwrap();
    assert_eq!(
        restarted.trim(),
        "../old/hived",
        "the old version was restarted"
    );
    let why = status["apply_error"].as_str().unwrap();
    assert!(
        why.contains(&format!("hived {CURRENT} runs again")),
        "{why}"
    );

    let got = m.results().await;
    assert_eq!(got.len(), 1);
    assert_eq!(
        (&got[0]["state"], &got[0]["version"]),
        (&json!("rolled_back"), &json!(NEW))
    );
    assert_eq!(
        failures(&m.sup),
        [format!("Update to hived {NEW} rolled back")]
    );
}

#[tokio::test]
async fn rollback_uses_the_copy_when_the_old_binary_changed() {
    let mut m = Machine::new(None, false).await;
    // A build replaces the old binary while the update runs.
    let (launch, old) = (m.cfg.launch.clone(), m.home.join("old/hived"));
    m.cfg.launch = Arc::new(move |helper, version| {
        fs::write(&old, b"rebuilt").unwrap();
        launch(helper, version)
    });
    m.serve().await;
    m.apply().await;
    m.until(&["rolled_back"]).await;
    let copy = m.cfg.versions.join("rollback/hived");
    assert_eq!(m.link(), copy);
    assert_eq!(fs::read(copy).unwrap(), b"old hived");
}

#[tokio::test]
async fn helper_refuses_corrupt_binary_or_replaced_link_without_restarting() {
    // 1) Symlink replaced with a regular file before swap: must not overwrite or restart.
    let mut m = Machine::new(None, true).await;
    let (launch, link) = (m.cfg.launch.clone(), m.cfg.link.clone());
    m.cfg.launch = Arc::new(move |helper, version| {
        fs::remove_file(&link).unwrap();
        fs::write(&link, b"manual binary").unwrap();
        launch(helper, version)
    });
    m.serve().await;
    m.apply().await;
    let status = m.until(&["rolled_back"]).await;
    assert_eq!(fs::read(&m.cfg.link).unwrap(), b"manual binary");
    assert!(
        !m.home.join("running").exists(),
        "must not restart when swap did not happen"
    );
    assert!(
        status["apply_error"]
            .as_str()
            .unwrap()
            .contains("not a symlink"),
        "{status}"
    );

    // 2) Unpacked binary tampered with before swap: must refuse without swapping or restarting.
    let mut m = Machine::new(None, true).await;
    let (launch, new_bin) = (m.cfg.launch.clone(), m.new_binary());
    m.cfg.launch = Arc::new(move |helper, version| {
        fs::write(&new_bin, b"tampered binary").unwrap();
        launch(helper, version)
    });
    m.serve().await;
    m.apply().await;
    let status = m.until(&["rolled_back"]).await;
    assert_eq!(m.link(), Path::new("../old/hived"));
    assert!(
        !m.home.join("running").exists(),
        "must not restart on tampered binary"
    );
    assert!(
        status["apply_error"].as_str().unwrap().contains("sha256"),
        "{status}"
    );

    // 3) Path traversal version argument is refused by helper.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_hived"))
        .args(["update-apply", "--to", "../evil"])
        .env("HIVE_HOME", &m.home)
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[tokio::test]
async fn healthz_ok_false_rolls_back() {
    let m = Machine::new(None, true).await;
    let running = m.home.join("running");
    m.pages.lock().unwrap().insert(
        "/healthz".into(),
        Box::new(move || {
            let new = fs::read_to_string(&running).is_ok_and(|t| t.contains(NEW));
            let body = if new {
                json!({ "ok": false, "version": NEW })
            } else {
                json!({ "ok": true, "version": CURRENT })
            };
            body.to_string().into_bytes()
        }),
    );
    m.apply().await;
    m.until(&["rolled_back"]).await;
    assert_eq!(m.link(), Path::new("../old/hived"));
}

#[tokio::test]
async fn success_records_result_and_event() {
    let m = Machine::new(None, true).await;
    m.apply().await;
    m.results().await;
    // The next daemon reads the result at boot, as if this one had been killed.
    let mut rec = m.record();
    assert_eq!(
        (&rec["state"], &rec["version"]),
        (&json!("done"), &json!(NEW))
    );
    rec["reported"] = json!(false);
    fs::write(m.cfg.versions.join("update.json"), rec.to_string()).unwrap();
    let next = supervisor(None);
    watch(next.clone(), m.cfg.clone()).await;
    let got = results(&next);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (&got[0]["state"], &got[0]["version"], &got[0]["error"]),
        (&json!("done"), &json!(NEW), &Value::Null)
    );
    assert!(failures(&next).is_empty());
    // Only one daemon announces it; the status stays readable.
    let later = supervisor(None);
    watch(later.clone(), m.cfg.clone()).await;
    assert!(results(&later).is_empty());
    assert_eq!(m.call(None).await.1["state"], "done");
}

#[tokio::test]
async fn dead_helper_is_rolled_back_at_boot() {
    let m = Machine::new(None, true).await;
    m.apply().await;
    m.results().await;
    // The helper died after the swap, long ago; this daemon is the old version.
    let mut rec = m.record();
    rec["state"] = json!("applying");
    rec["reported"] = json!(false);
    rec["started_at"] = json!(unix_now() - 3600);
    fs::write(m.cfg.versions.join("update.json"), rec.to_string()).unwrap();
    let next = supervisor(None);
    watch(next.clone(), m.cfg.clone()).await;
    assert_eq!(results(&next)[0]["state"], "rolled_back");
    assert_eq!(failures(&next).len(), 1);
    assert_eq!(m.link(), Path::new("../old/hived"));
}

#[tokio::test]
async fn open_terminals_are_reported() {
    let addr = common::serve(supervisor(None)).await;
    tokio::task::spawn_blocking(move || {
        let terminals = || {
            let mut resp = ureq::get(format!("http://{addr}/api/system/update"))
                .call()
                .unwrap();
            let body = resp.body_mut().read_to_string().unwrap();
            serde_json::from_str::<Value>(&body).unwrap()["waiting"]["terminals"].clone()
        };
        assert_eq!(terminals(), 0);
        ureq::post(format!("http://{addr}/api/terminals"))
            .header("Content-Type", "application/json")
            .send("{}")
            .unwrap();
        assert_eq!(terminals(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn apply_proceeds_with_open_terminal_and_reports_count() {
    let mut m = Machine::new(None, true).await;
    let terminals = Arc::new(hived::terminal::Registry::default());
    let app = axum::Router::new()
        .merge(hived::terminal::routes(terminals.clone()))
        .merge(
            routes_with(format!("http://{}/latest", m.web), m.cfg.clone())
                .layer(axum::Extension(terminals)),
        )
        .with_state(m.sup.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = listener.local_addr().unwrap();
    m.api = format!("http://{base}/api/system/update");
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    tokio::task::spawn_blocking(move || {
        ureq::post(format!("http://{base}/api/terminals"))
            .header("Content-Type", "application/json")
            .send("{}")
            .unwrap();
    })
    .await
    .unwrap();

    let body = m.apply().await;
    assert_eq!(body["state"], "downloading");
    assert_eq!(body["waiting"]["terminals"], 1);
    m.until(&["done"]).await;
}

#[tokio::test]
async fn failed_restart_cmd_rolls_back() {
    let mut m = Machine::new(None, true).await;
    let (helper_home, helper_link) = (m.home.clone(), m.cfg.link.clone());
    m.cfg.restart_cmd = "false".into();
    m.cfg.launch = Arc::new(move |_, version| {
        std::process::Command::new(env!("CARGO_BIN_EXE_hived"))
            .args(["update-apply", "--to", version])
            .env("HIVE_HOME", &helper_home)
            .env("HIVED_BIN_LINK", &helper_link)
            .env("HIVED_RESTART_CMD", "false")
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    m.serve().await;
    m.apply().await;
    let status = m.until(&["rolled_back"]).await;
    assert_eq!(m.link(), Path::new("../old/hived"));
    assert!(
        status["apply_error"]
            .as_str()
            .unwrap()
            .contains("restart command failed"),
        "{status}"
    );
    m.results().await;
    assert_eq!(failures(&m.sup).len(), 1);
}

#[tokio::test]
async fn work_starting_mid_download_defers_launch() {
    let m = Machine::new(None, true).await;
    let sid = session(&m.sup);
    let sup = m.sup.clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let entered = Arc::new(Mutex::new(Some(entered_tx)));
    let go = Arc::new(Mutex::new(go_rx));
    let name = asset_name(NEW);
    let bytes = binary_archive();
    m.pages.lock().unwrap().insert(
        format!("/{name}"),
        Box::new(move || {
            if let Some(tx) = entered.lock().unwrap().take() {
                let _ = tx.send(());
                let _ = go.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
            bytes.clone()
        }),
    );

    assert_eq!(m.apply().await["state"], "downloading");
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // Enqueue work while download is in progress, then let download finish.
    queue_prompt(&sup, &sid);
    go_tx.send(()).unwrap();
    let status = m.until(&["deferred"]).await;
    assert_eq!(status["waiting"]["queues"], 1);
    assert!(!m.home.join("running").exists(), "must wait before launch");

    let p = sup.store.pop_next_queued_prompt(&sid).unwrap().unwrap();
    sup.store.finish_queued_prompt(p.id, "done").unwrap();
    m.until(&["done"]).await;
}

#[tokio::test]
async fn oversized_checksum_response_refuses() {
    let m = Machine::new(None, true).await;
    let name = asset_name(NEW);
    m.page(format!("/{name}.sha256"), vec![b'a'; 8192]);
    let why = refused(&m).await;
    assert!(why.contains("cannot download"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_watch_reports_once_without_collision() {
    let m = Machine::new(None, true).await;
    m.apply().await;
    m.results().await;
    let mut rec = m.record();
    rec["state"] = json!("applying");
    rec["reported"] = json!(false);
    let path = m.cfg.versions.join("update.json");
    fs::write(&path, rec.to_string()).unwrap();

    let next = supervisor(None);
    let a = tokio::spawn(watch(next.clone(), m.cfg.clone()));
    let b = tokio::spawn(watch(next.clone(), m.cfg.clone()));
    tokio::time::sleep(POLL * 2).await;
    rec["state"] = json!("done");
    // In one step, as hived saves it: a watcher that reads now never finds an empty file.
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, rec.to_string()).unwrap();
    fs::rename(&tmp, &path).unwrap();
    a.await.unwrap();
    b.await.unwrap();
    assert_eq!(results(&next).len(), 1);
}

/// A made-up value, not a real token.
const TOKEN: &str = "made-up-value";

#[tokio::test]
async fn private_release_loads_through_the_api_after_the_next_check() {
    let mut m = Machine::new(None, true).await;
    let base = format!("http://{}", m.web);
    m.source = Source::new(format!("{base}/latest"), Some(TOKEN), &base);
    m.serve().await;
    // The stored release has no API address, and the browser addresses give 404 now.
    let name = asset_name(NEW);
    let bytes = binary_archive();
    let sums = format!("{}  {name}\n", sha(&bytes));
    let mut assets = Vec::new();
    for (id, (file, body)) in [(name.clone(), bytes), (format!("{name}.sha256"), sums.into())]
        .into_iter()
        .enumerate()
    {
        m.pages.lock().unwrap().remove(&format!("/{file}"));
        m.page(format!("/storage/{id}"), body);
        m.page(
            format!("/assets/{id}"),
            format!("HTTP/1.1 302 Found\r\nLocation: {base}/storage/{id}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        );
        assets.push(json!({
            "name": file, "url": format!("{base}/assets/{id}"),
            "browser_download_url": format!("{base}/{file}"),
        }));
    }
    let why = refused(&m).await;
    assert!(why.contains("404"), "{why}");

    let latest = json!({ "tag_name": format!("v{NEW}"), "assets": assets });
    m.page("/latest".into(), latest.to_string());
    assert_eq!(check(&m.sup, m.source.clone()).unwrap().error, None);

    // A refused token is named in the update's error too.
    let redirect = m.pages.lock().unwrap().remove("/assets/1").unwrap();
    let denied = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    m.page("/assets/1".into(), denied);
    let why = refused(&m).await;
    assert!(why.ends_with("GitHub refused HIVED_RELEASE_TOKEN."), "{why}");
    m.pages.lock().unwrap().insert("/assets/1".into(), redirect);

    m.heads.lock().unwrap().clear();
    m.apply().await;
    let status = m.until(&["done"]).await;
    assert_eq!(fs::read(m.new_binary()).unwrap(), b"new hived");
    let auth = format!("authorization: bearer {TOKEN}\r\n");
    let (mut api, mut storage) = (0, 0);
    for head in m.heads.lock().unwrap().iter() {
        if head.starts_with("get /assets/") {
            assert!(head.contains(&auth) && head.contains("accept: application/octet-stream\r\n"));
            api += 1;
        } else {
            assert!(!head.contains("authorization"), "{head}");
            storage += usize::from(head.starts_with("get /storage/"));
        }
    }
    assert_eq!((api, storage), (2, 2));

    // The value is in no answer, event or job file.
    let (_, Start::Replay(events), _) = m.sup.events.subscribe(Some(0), Some(m.sup.events.boot_id()))
    else {
        panic!("expected replay")
    };
    for text in [status.to_string(), format!("{events:?}"), m.record().to_string()] {
        assert!(!text.contains(TOKEN));
    }
}

#[tokio::test]
async fn apply_accepts_release_with_only_api_asset_urls() {
    let mut m = Machine::new(None, true).await;
    let base = format!("http://{}", m.web);
    m.source = Source::new(format!("{base}/latest"), Some(TOKEN), &base);
    m.serve().await;
    let name = asset_name(NEW);
    let bytes = binary_archive();
    let sums = format!("{}  {name}\n", sha(&bytes));
    let mut assets = Vec::new();
    for (id, (file, body)) in [(name, bytes), (format!("{}.sha256", asset_name(NEW)), sums.into())]
        .into_iter()
        .enumerate()
    {
        m.page(format!("/storage/{id}"), body);
        m.page(
            format!("/assets/{id}"),
            format!("HTTP/1.1 302 Found\r\nLocation: {base}/storage/{id}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
        );
        assets.push(json!({ "name": file, "url": format!("{base}/assets/{id}") }));
    }
    let latest = json!({ "tag_name": format!("v{NEW}"), "assets": assets });
    m.page("/latest".into(), latest.to_string());
    assert_eq!(check(&m.sup, m.source.clone()).unwrap().error, None);

    m.apply().await;
    m.until(&["done"]).await;
    assert_eq!(fs::read(m.new_binary()).unwrap(), b"new hived");
}

/// Runs only as a child of the next test, with its own environment.
#[test]
#[ignore = "started by update_helper_does_not_get_the_token"]
fn launches_the_helper() {
    (Config::from_env().launch)(Path::new("/fake/hived"), NEW).unwrap();
}

#[test]
fn update_helper_does_not_get_the_token() {
    let dir = std::env::temp_dir().join(format!("hived-launch-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let (fake, report) = (dir.join("systemd-run"), dir.join("report"));
    // Reports its arguments, and whether the variable is set.
    let script = format!(
        "#!/bin/sh\necho \"$@ set=${{HIVED_RELEASE_TOKEN+yes}}.\" > {}\n",
        report.display()
    );
    fs::write(&fake, script).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "launches_the_helper", "--ignored"])
        .env("PATH", path)
        .env("HIVE_HOME", &dir)
        .env("HIVED_RELEASE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = fs::read_to_string(&report).unwrap();
    assert!(text.contains("update-apply --to"), "{text}");
    assert!(text.contains("set=."), "{text}");
    assert!(!text.contains("HIVED_RELEASE_TOKEN") && !text.contains(TOKEN));
    let _ = fs::remove_dir_all(&dir);
}
