//! M6 S11b: Start Hive launches the project's Queen, and the tree shows her agents.

mod common;

use common::serve;
use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::incus::{ContainerRuntime, ContainerSpec, FakeRuntime};
use hived::store::{Session, SessionRole, Store, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DOC: &str = "# Where we are";

/// Answers a handoff turn with the document, or fails it while `fail` is set.
#[derive(Default)]
struct Driver {
    ran: Mutex<Vec<(String, String)>>,
    fail: Mutex<bool>,
    handoff_docs: Mutex<VecDeque<String>>,
    hold_handoff: (Mutex<bool>, Condvar),
    in_handoff: (Mutex<bool>, Condvar),
}

impl Driver {
    fn wait_in_handoff(&self) {
        let g = self.in_handoff.0.lock().unwrap();
        let (g, _) = self
            .in_handoff
            .1
            .wait_timeout_while(g, Duration::from_secs(5), |inside| !*inside)
            .unwrap();
        assert!(*g, "driver never entered handoff turn");
    }

    fn release_handoff(&self) {
        *self.hold_handoff.0.lock().unwrap() = false;
        self.hold_handoff.1.notify_all();
    }
}

impl ChatDriver for Driver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        _: &str,
        _: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let turn = (session.id.clone(), prompt.to_string());
        self.ran.lock().unwrap().push(turn);
        let handoff = prompt.contains("Write a handoff document");
        if handoff && *self.hold_handoff.0.lock().unwrap() {
            *self.in_handoff.0.lock().unwrap() = true;
            self.in_handoff.1.notify_all();
            let g = self.hold_handoff.0.lock().unwrap();
            let _ = self
                .hold_handoff
                .1
                .wait_timeout_while(g, Duration::from_secs(5), |hold| *hold)
                .unwrap();
        }
        let doc = if handoff {
            self.handoff_docs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| DOC.into())
        } else {
            "ok".into()
        };
        TurnOutput {
            assistant_text: doc,
            native_session_id: None,
            exit_code: (handoff && *self.fail.lock().unwrap()) as i32,
        }
    }
}

/// Wraps `FakeRuntime` so tests can fail a container wake or block one project's launch.
#[derive(Default)]
struct TestRuntime {
    inner: FakeRuntime,
    fail_container: Mutex<Option<String>>,
    block_project: Mutex<Option<String>>,
    entered: (Mutex<bool>, Condvar),
    release: (Mutex<bool>, Condvar),
}

impl TestRuntime {
    fn last_spec(&self, name: &str) -> Option<ContainerSpec> {
        self.inner.last_spec(name)
    }

    fn wait_entered(&self) {
        let g = self.entered.0.lock().unwrap();
        let (g, _) = self
            .entered
            .1
            .wait_timeout_while(g, Duration::from_secs(5), |inside| !*inside)
            .unwrap();
        assert!(*g, "runtime never entered blocked start_container");
    }

    fn release_blocked(&self) {
        *self.release.0.lock().unwrap() = true;
        self.release.1.notify_all();
    }
}

impl ContainerRuntime for TestRuntime {
    fn runtime_name(&self) -> &'static str {
        self.inner.runtime_name()
    }

    fn start_container(&self, spec: &ContainerSpec) -> Result<(), String> {
        if self.fail_container.lock().unwrap().as_deref() == Some(spec.name.as_str()) {
            return Err("simulated wake failure".into());
        }
        if self.block_project.lock().unwrap().as_deref() == Some(spec.project.as_str()) {
            *self.entered.0.lock().unwrap() = true;
            self.entered.1.notify_all();
            let g = self.release.0.lock().unwrap();
            let _ = self
                .release
                .1
                .wait_timeout_while(g, Duration::from_secs(5), |go| !*go)
                .unwrap();
        }
        self.inner.start_container(spec)
    }

    fn is_alive(&self, container: &str) -> Result<bool, String> {
        self.inner.is_alive(container)
    }

    fn stop_and_delete(&self, container: &str) -> Result<(), String> {
        self.inner.stop_and_delete(container)
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    rt: Arc<TestRuntime>,
    driver: Arc<Driver>,
    addr: std::net::SocketAddr,
}

async fn fixture() -> Fixture {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hived-start-{}", std::process::id()));
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("HIVE_HOME", dir) };
    });
    let rt = Arc::new(TestRuntime::default());
    let driver = Arc::new(Driver::default());
    let store = Arc::new(Store::memory().unwrap());
    let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());
    let sup = Arc::new(sup.with_chat_driver(driver.clone()));
    hived::hive_round::spawn(sup.clone(), Duration::from_millis(10));
    let addr = serve(sup.clone()).await;
    Fixture {
        sup,
        rt,
        driver,
        addr,
    }
}

impl Fixture {
    async fn http(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn start(&self, extra: Value) -> (u16, Value) {
        let mut body = json!({"project": "demo", "worktree": std::env::temp_dir()});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.http("POST", "/api/hive/start", body).await
    }

    async fn tree(&self) -> Value {
        let (code, tree) = self.http("GET", "/api/hive/demo/tree", json!({})).await;
        assert_eq!(code, 200, "{tree}");
        tree
    }

    fn agent(&self, role: SessionRole, slice: Option<&str>, project: &str) -> String {
        let req = StartSessionRequest {
            project: project.into(),
            slice: slice.map(Into::into),
            role,
            worktree: String::new(),
            command: Vec::new(),
            env: Default::default(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        };
        self.sup.start_session(req).unwrap().id
    }

    /// The prompts `id` has run, once there are `n`.
    async fn prompts(&self, id: &str, n: usize) -> Vec<String> {
        let started = Instant::now();
        loop {
            let ran = self.driver.ran.lock().unwrap().clone();
            let own = ran.into_iter().filter(|(sid, _)| sid == id);
            let own: Vec<_> = own.map(|(_, p)| p).collect();
            if own.len() >= n && !self.sup.turn_active(id) {
                return own;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "{own:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn start_launches_queen_with_saved_defaults() {
    let f = fixture().await;
    let saved = json!({"cli": "codex", "model": "gpt-6-sol", "effort": "high"});
    let path = "/api/projects/demo/roles/queen";
    assert_eq!(f.http("PUT", path, saved).await.0, 200);

    let (code, v) = f.start(json!({})).await;
    assert_eq!(code, 201, "{v}");
    let s = &v["session"];
    assert_eq!(
        (&s["role"], &s["status"]),
        (&json!("queen"), &json!("running"))
    );
    assert_eq!(s["cli"], "codex");
    assert_eq!(s["model"], "gpt-6-sol");
    assert_eq!(s["effort"], "high");
    // M6-R14.
    assert_eq!(s["permission_mode"], "full");
    let spec = f.rt.last_spec(s["container"].as_str().unwrap()).unwrap();
    assert_eq!(spec.worktree, std::env::temp_dir().to_str().unwrap());
    assert_eq!(spec.env["HIVE_CLI"], "codex");
}

#[tokio::test]
async fn bad_starts_are_refused_and_start_nothing() {
    let f = fixture().await;
    let worker = f.agent(SessionRole::Worker, Some("s1"), "demo");
    let archived = f.agent(SessionRole::Chat, None, "demo");
    f.sup.archive_session(&archived).unwrap();
    let paused = f.agent(SessionRole::Chat, None, "demo");
    *f.driver.fail.lock().unwrap() = true;
    let path = format!("/api/sessions/{paused}/handoff");
    assert_eq!(f.http("POST", &path, json!({"reason": "x"})).await.0, 202);
    f.prompts(&paused, 1).await;
    *f.driver.fail.lock().unwrap() = false;

    for (extra, want) in [
        (json!({"project": " "}), 400),
        (json!({"project": "..."}), 400),
        (json!({"project": "__director"}), 400),
        (json!({"worktree": "/no/such/dir"}), 400),
        (json!({"worktree": "."}), 400),
        (json!({"from_session": "nope"}), 404),
        (json!({"from_session": worker}), 400),
        (json!({"from_session": archived}), 400),
        (json!({"from_session": paused}), 409),
    ] {
        let (code, v) = f.start(extra.clone()).await;
        assert_eq!(code, want, "{extra}: {v}");
    }
    assert_eq!(f.sup.list_sessions().unwrap().len(), 3);
}

#[tokio::test]
async fn second_start_returns_existing_queen_409() {
    let f = fixture().await;
    // Both starts at once: one wins.
    let ((a, va), (b, vb)) = tokio::join!(f.start(json!({})), f.start(json!({"project": "Demo"})));
    let (won, lost) = if a == 201 { (va, vb) } else { (vb, va) };
    assert_eq!((a.min(b), a.max(b)), (201, 409));
    let id = won["session"]["id"].as_str().unwrap();
    assert_eq!(lost["session_id"], id);

    f.sup.sleep_session(id, "test").unwrap();
    assert_eq!(f.start(json!({})).await.0, 409);
    assert_eq!(f.start(json!({"project": "other"})).await.0, 201);
    // A Queen that ended is not live.
    f.sup.stop_session(id, "test").unwrap();
    assert_eq!(f.start(json!({})).await.0, 201);
}

#[tokio::test]
async fn start_from_chat_seeds_handoff_doc() {
    let f = fixture().await;
    let chat = f.agent(SessionRole::Chat, None, "demo");
    let (code, v) = f.start(json!({"from_session": chat})).await;
    assert_eq!(code, 201, "{v}");
    let queen = v["session"]["id"].as_str().unwrap();
    assert_eq!(f.prompts(queen, 1).await, [DOC]);
    // Only the document of this start goes to the Queen.
    let path = format!("/api/sessions/{chat}/handoff");
    f.http("POST", &path, json!({"reason": "x"})).await;
    f.prompts(&chat, 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.prompts(queen, 1).await.len(), 1);
}

#[tokio::test]
async fn failed_handoff_seeds_the_queen_after_a_retry() {
    let f = fixture().await;
    *f.driver.fail.lock().unwrap() = true;
    let chat = f.agent(SessionRole::Chat, None, "demo");
    let (_, v) = f.start(json!({"from_session": chat})).await;
    let queen = v["session"]["id"].as_str().unwrap();
    f.prompts(&chat, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.prompts(queen, 0).await.is_empty());

    *f.driver.fail.lock().unwrap() = false;
    let path = format!("/api/sessions/{chat}/queue/resume");
    assert_eq!(
        f.http("POST", &path, json!({"action": "retry"})).await.0,
        200
    );
    assert_eq!(f.prompts(queen, 1).await, [DOC]);
}

#[tokio::test]
async fn cancelled_handoff_never_seeds_the_queen() {
    let f = fixture().await;
    *f.driver.fail.lock().unwrap() = true;
    let chat = f.agent(SessionRole::Chat, None, "demo");
    let (_, v) = f.start(json!({"from_session": chat})).await;
    let queen = v["session"]["id"].as_str().unwrap();
    f.prompts(&chat, 1).await;
    let path = format!("/api/sessions/{chat}/queue/resume");
    assert_eq!(
        f.http("POST", &path, json!({"action": "cancel"})).await.0,
        200
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    *f.driver.fail.lock().unwrap() = false;
    let path = format!("/api/sessions/{chat}/handoff");
    f.http("POST", &path, json!({"reason": "x"})).await;
    f.prompts(&chat, 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.prompts(queen, 0).await.is_empty());
}

#[tokio::test]
async fn tree_nests_workers_and_guards_under_queen() {
    let f = fixture().await;
    let empty = f.tree().await;
    assert_eq!(
        (&empty["queen"], &empty["slices"]),
        (&Value::Null, &json!([]))
    );

    let w1 = f.agent(SessionRole::Worker, Some("s1"), "demo");
    let w2 = f.agent(SessionRole::Worker, Some("s2"), "demo");
    let g1 = f.agent(SessionRole::Guard, Some("s1"), "demo");
    f.agent(SessionRole::Worker, Some("s1"), "other");
    f.agent(SessionRole::Chat, None, "demo");
    let queen = f.start(json!({})).await.1["session"]["id"].clone();

    let tree = f.tree().await;
    assert_eq!(tree["queen"]["id"], queen);
    assert_eq!(tree["queen"]["read_only"], false);
    let slices = tree["slices"].as_array().unwrap();
    let ids = |v: &Value| -> Vec<String> {
        let s = v["sessions"].as_array().unwrap().iter();
        s.map(|s| s["id"].as_str().unwrap().into()).collect()
    };
    assert_eq!(slices.len(), 2);
    assert_eq!(
        (&slices[0]["slice"], ids(&slices[0])),
        (&json!("s1"), vec![w1, g1])
    );
    assert_eq!(
        (&slices[1]["slice"], ids(&slices[1])),
        (&json!("s2"), vec![w2])
    );
}

#[tokio::test]
async fn archived_agents_read_only() {
    let f = fixture().await;
    let old = f.start(json!({})).await.1["session"]["id"].clone();
    let old = old.as_str().unwrap();
    let worker = f.agent(SessionRole::Worker, Some("s1"), "demo");
    let guard = f.agent(SessionRole::Guard, Some("s1"), "demo");
    f.sup.archive_session(&worker).unwrap();
    f.sup.archive_session(old).unwrap();

    let tree = f.tree().await;
    assert_eq!(tree["queen"]["id"], old);
    assert_eq!(tree["queen"]["read_only"], true);
    let sessions = &tree["slices"][0]["sessions"];
    assert_eq!(
        (&sessions[0]["id"], &sessions[0]["read_only"]),
        (&json!(worker), &json!(true))
    );
    assert_eq!(
        (&sessions[1]["id"], &sessions[1]["read_only"]),
        (&json!(guard), &json!(false))
    );

    // The live Queen takes the place of the archived one.
    let new = f.start(json!({})).await.1["session"]["id"].clone();
    assert_eq!(f.tree().await["queen"]["id"], new);
}

#[tokio::test]
async fn in_flight_handoff_does_not_steal_queen_seed() {
    let f = fixture().await;
    let chat = f.agent(SessionRole::Chat, None, "demo");
    f.driver
        .handoff_docs
        .lock()
        .unwrap()
        .extend(["# Unrelated handoff".into(), "# Start Hive doc".into()]);
    *f.driver.hold_handoff.0.lock().unwrap() = true;
    let path = format!("/api/sessions/{chat}/handoff");
    assert_eq!(
        f.http("POST", &path, json!({"reason": "manual"})).await.0,
        202
    );
    f.driver.wait_in_handoff();

    let (code, v) = f.start(json!({"from_session": chat})).await;
    assert_eq!(code, 201, "{v}");
    let queen = v["session"]["id"].as_str().unwrap();

    f.driver.release_handoff();
    f.prompts(&chat, 2).await;
    assert_eq!(f.prompts(queen, 1).await, ["# Start Hive doc"]);
}

#[tokio::test]
async fn failing_seed_does_not_block_other_queens() {
    let f = fixture().await;
    *f.driver.fail.lock().unwrap() = true;
    let chat_a = f.agent(SessionRole::Chat, None, "proj-a");
    let chat_b = f.agent(SessionRole::Chat, None, "proj-b");

    let (ca, va) = f
        .start(json!({"project": "proj-a", "from_session": chat_a}))
        .await;
    assert_eq!(ca, 201, "{va}");
    let queen_a = va["session"]["id"].as_str().unwrap();
    let container_a = va["session"]["container"].as_str().unwrap().to_string();

    let (cb, vb) = f
        .start(json!({"project": "proj-b", "from_session": chat_b}))
        .await;
    assert_eq!(cb, 201, "{vb}");
    let queen_b = vb["session"]["id"].as_str().unwrap();

    f.prompts(&chat_a, 1).await;
    f.prompts(&chat_b, 1).await;

    // Put Queen A to sleep and make its wake fail so its seed errors out.
    f.sup.sleep_session(queen_a, "test").unwrap();
    *f.rt.fail_container.lock().unwrap() = Some(container_a);
    *f.driver.fail.lock().unwrap() = false;

    for chat in [&chat_a, &chat_b] {
        let path = format!("/api/sessions/{chat}/queue/resume");
        assert_eq!(
            f.http("POST", &path, json!({"action": "retry"})).await.0,
            200
        );
    }
    assert_eq!(f.prompts(queen_b, 1).await, [DOC]);
}

#[tokio::test]
async fn tree_picks_most_recently_active_archived_queen() {
    let f = fixture().await;
    let q1 = f.start(json!({})).await.1["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.sup.archive_session(&q1).unwrap();
    let q2 = f.start(json!({})).await.1["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.sup.archive_session(&q2).unwrap();
    // Both Queens share the same created_at second; q2 was active more recently.
    f.sup
        .store
        .touch_session_activity(&q2, unix_now() + 10)
        .unwrap();

    let tree = f.tree().await;
    assert_eq!(tree["queen"]["id"], q2);
    assert_eq!(tree["queen"]["read_only"], true);
}

#[tokio::test]
async fn slow_start_in_one_project_does_not_block_another() {
    let f = Arc::new(fixture().await);
    *f.rt.block_project.lock().unwrap() = Some("slow".into());
    let f_slow = f.clone();
    let slow_task = tokio::spawn(async move { f_slow.start(json!({"project": "slow"})).await });
    let rt = f.rt.clone();
    tokio::task::spawn_blocking(move || rt.wait_entered())
        .await
        .unwrap();

    let fast = tokio::time::timeout(
        Duration::from_millis(500),
        f.start(json!({"project": "fast"})),
    )
    .await;
    f.rt.release_blocked();
    let (slow_code, _) = slow_task.await.unwrap();
    assert_eq!(slow_code, 201);
    let (fast_code, fast_body) = fast.expect("fast project blocked behind slow project");
    assert_eq!(fast_code, 201, "{fast_body}");
}
