//! M6 S11a: which CLI, model and effort a Queen, worker or guard starts with.

mod common;

use common::serve;
use hived::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::incus::FakeRuntime;
use hived::store::{Session, SessionRole, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Records the CLI and model of each turn. A prompt "block" runs until `release`.
#[derive(Default)]
struct Driver {
    ran: Mutex<Vec<(String, Option<String>)>>,
    released: Mutex<bool>,
    wake: Condvar,
}

impl Driver {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

impl ChatDriver for Driver {
    fn run_turn(
        &self,
        _: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        _: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let turn = (cli.to_string(), opts.model.clone());
        self.ran.lock().unwrap().push(turn);
        if prompt == "block" {
            let on = self.released.lock().unwrap();
            let wait = Duration::from_secs(20);
            let _on = self.wake.wait_timeout_while(on, wait, |r| !*r).unwrap();
        }
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    rt: Arc<FakeRuntime>,
    driver: Arc<Driver>,
    addr: std::net::SocketAddr,
}

async fn fixture() -> Fixture {
    let rt = Arc::new(FakeRuntime::default());
    let driver = Arc::new(Driver::default());
    let store = Arc::new(Store::memory().unwrap());
    let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());
    let sup = Arc::new(sup.with_chat_driver(driver.clone()));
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

    async fn put(&self, path: &str, body: Value) -> Value {
        let (code, v) = self.http("PUT", path, body).await;
        assert_eq!(code, 200, "{path}: {v}");
        v
    }

    /// Sets the global values of a role.
    async fn global(&self, role: &str, cli: &str, model: Option<&str>, effort: &str) {
        let gates = json!({"allow_write": true, "allow_send": false, "allow_spend": false});
        let body = json!({"cli": cli, "model": model, "effort": effort, "gates": gates});
        self.put(&format!("/api/policy/roles/{role}"), body).await;
    }

    fn start(&self, role: SessionRole, cli: Option<&str>, model: Option<&str>) -> Session {
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role,
            worktree: "/tmp/wt/demo".into(),
            command: vec!["sleep".into(), "60".into()],
            env: HashMap::new(),
            cli: cli.map(Into::into),
            model: model.map(Into::into),
            effort: None,
            permission_mode: None,
        };
        self.sup.start_session(req).unwrap()
    }

    /// The session's values, after a check that its container got the same ones.
    fn values(&self, id: &str) -> [Option<String>; 3] {
        let s = self.sup.store.get_session(id).unwrap().unwrap();
        let env = self.rt.last_spec(&s.container).unwrap().role_env();
        let values = [s.cli, s.model, s.effort];
        let vars = ["HIVE_CLI", "HIVE_MODEL", "HIVE_EFFORT"].map(|k| env.get(k).cloned());
        assert_eq!(values, vars, "session row and container env differ");
        values
    }

    /// Sends a prompt; the returned thread ends with the turn.
    fn prompt(&self, id: &str, text: &str) -> std::thread::JoinHandle<usize> {
        let req: SendPromptRequest = serde_json::from_value(json!({"prompt": text})).unwrap();
        let (_, started) = self.sup.submit_prompt(id, &req).unwrap();
        assert!(started);
        let (sup, id) = (self.sup.clone(), id.to_string());
        std::thread::spawn(move || sup.drain_session_queue(&id).unwrap())
    }

    fn turns(&self) -> Vec<(String, Option<String>)> {
        self.driver.ran.lock().unwrap().clone()
    }

    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let t = Instant::now();
        while !done(self) {
            assert!(t.elapsed() < Duration::from_secs(5), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn v3(cli: &str, model: Option<&str>, effort: Option<&str>) -> [Option<String>; 3] {
    [Some(cli), model, effort].map(|v| v.map(String::from))
}

#[tokio::test]
async fn project_role_overrides_global() {
    let f = fixture().await;
    f.global("worker", "claude", Some("opus"), "medium").await;
    let body = json!({"cli": "codex", "model": "gpt-5", "effort": "high"});
    f.put("/api/projects/demo/roles/worker", body.clone()).await;

    let s = f.start(SessionRole::Worker, None, None);
    assert_eq!(f.values(&s.id), v3("codex", Some("gpt-5"), Some("high")));
    let (code, v) = f
        .http("GET", "/api/projects/demo/roles/worker", json!({}))
        .await;
    assert_eq!((code, &v["role"]["overrides"]), (200, &body));

    // Another project keeps the global values.
    let (_, v) = f.http("GET", "/api/projects/other/roles", json!({})).await;
    let worker = &v["roles"][1];
    assert_eq!(worker["role"], "worker");
    let global = json!({"value": "claude", "source": "global"});
    assert_eq!(worker["effective"]["cli"], global);
}

#[tokio::test]
async fn unset_project_field_inherits_global() {
    let f = fixture().await;
    f.global("worker", "claude", Some("opus"), "medium").await;
    let url = "/api/projects/demo/roles/worker";
    f.put(url, json!({"effort": "high", "model": " "})).await;

    let s = f.start(SessionRole::Worker, None, None);
    assert_eq!(f.values(&s.id), v3("claude", Some("opus"), Some("high")));
    let (_, v) = f.http("GET", "/api/projects/demo/roles", json!({})).await;
    let effective = json!({
        "cli": {"value": "claude", "source": "global"},
        "model": {"value": "opus", "source": "global"},
        "effort": {"value": "high", "source": "project"},
    });
    assert_eq!(v["roles"][1]["effective"], effective);

    // A later global change reaches the agent at its next start; so does a cleared override.
    f.global("worker", "claude", Some("sonnet"), "low").await;
    f.put(url, json!({})).await;
    f.sup.manual_restart(&s.id).unwrap();
    assert_eq!(f.values(&s.id), v3("claude", Some("sonnet"), Some("low")));
}

#[tokio::test]
async fn a_changed_cli_drops_the_inherited_model() {
    let f = fixture().await;
    let url = "/api/projects/demo/roles/guard";
    let v = f.put(url, json!({"cli": "claude"})).await;
    let model = json!({"value": null, "source": "project"});
    assert_eq!(v["role"]["effective"]["model"], model);
    let s = f.start(SessionRole::Guard, None, None);
    assert_eq!(f.values(&s.id), v3("claude", None, Some("high")));

    // The old model does not stay in the session when a next-start changes the CLI.
    let s = f.start(SessionRole::Worker, None, Some("opus"));
    let url = format!("/api/sessions/{}/next-start", s.id);
    f.put(&url, json!({"cli": "codex"})).await;
    f.sup.manual_restart(&s.id).unwrap();
    assert_eq!(f.values(&s.id), v3("codex", None, Some("medium")));
}

/// M6-R122: at each level, a lower level can change the CLI after the model was set.
#[tokio::test]
async fn a_model_runs_only_with_the_cli_it_was_set_for() {
    let f = fixture().await;
    let url = "/api/projects/demo/roles/worker";
    f.put(url, json!({"model": "haiku"})).await;
    let project = f.start(SessionRole::Worker, None, None);
    let request = f.start(SessionRole::Worker, None, Some("opus"));
    let next = f.start(SessionRole::Worker, None, None);
    let next_url = format!("/api/sessions/{}/next-start", next.id);
    f.put(&next_url, json!({"model": "sonnet"})).await;
    let agents = [(project, "haiku"), (request, "opus"), (next, "sonnet")];

    for (cli, fits) in [("codex", false), ("claude", true)] {
        f.global("worker", cli, Some("gpt-5"), "low").await;
        for (s, model) in &agents {
            f.sup.manual_restart(&s.id).unwrap();
            let model = fits.then_some(*model);
            assert_eq!(f.values(&s.id), v3(cli, model, Some("low")));
        }
        let (_, v) = f.http("GET", url, json!({})).await;
        let model = json!({"value": fits.then_some("haiku"), "source": "project"});
        assert_eq!(v["role"]["effective"]["model"], model);
        let set = json!({"cli": null, "model": "haiku", "effort": null});
        assert_eq!(v["role"]["overrides"], set);
    }
}

#[tokio::test]
async fn a_prompt_with_another_cli_drops_the_agents_model() {
    let f = fixture().await;
    let s = f.start(SessionRole::Guard, None, None);
    assert_eq!(f.values(&s.id)[0].as_deref(), Some("pi"));
    // The next prompt stays on that CLI, still without the old model.
    for body in [
        json!({"prompt": "a", "cli": "claude"}),
        json!({"prompt": "b"}),
    ] {
        let req = serde_json::from_value(body).unwrap();
        assert!(f.sup.submit_prompt(&s.id, &req).unwrap().1);
        f.sup.drain_session_queue(&s.id).unwrap();
    }
    assert_eq!(
        f.turns(),
        [("claude".into(), None), ("claude".into(), None)]
    );
}

#[tokio::test]
async fn next_start_applies_at_restart_not_running_turn() {
    let f = fixture().await;
    let s = f.start(SessionRole::Worker, None, Some("opus"));
    let url = format!("/api/sessions/{}/next-start", s.id);
    let turn = f.prompt(&s.id, "block");
    f.wait("the turn's start", |f| f.turns().len() == 1);

    let body = json!({"cli": null, "model": "sonnet", "effort": null});
    let v = f.put(&url, body.clone()).await;
    assert_eq!(v["next_start"], body);
    assert_eq!(f.values(&s.id)[1].as_deref(), Some("opus"));

    // The turn that the restart ends reports its old model late: the new one stays, also
    // for a prompt that waited behind that turn.
    let queued = serde_json::from_value(json!({"prompt": "queued"})).unwrap();
    assert!(!f.sup.submit_prompt(&s.id, &queued).unwrap().1);
    f.sup.manual_restart(&s.id).unwrap();
    f.driver.release();
    turn.join().unwrap();
    assert_eq!(f.values(&s.id)[1].as_deref(), Some("sonnet"));
    f.prompt(&s.id, "next").join().unwrap();
    let turns = [
        ("claude", "opus"),
        ("claude", "sonnet"),
        ("claude", "sonnet"),
    ];
    let turns = turns.map(|(c, m)| (c.to_string(), Some(m.to_string())));
    assert_eq!(f.turns(), turns);
}

#[tokio::test]
async fn next_start_applies_at_wake_and_stays() {
    let f = fixture().await;
    let s = f.start(SessionRole::Queen, None, None);
    let url = format!("/api/sessions/{}/next-start", s.id);
    f.put(&url, json!({"model": "opus"})).await;
    f.sup.sleep_session(&s.id, "test").unwrap();

    // A start that fails keeps the override for the next one.
    f.rt.set_fail_starts(true);
    assert!(f.sup.wake_session(&s.id).is_err());
    f.rt.set_fail_starts(false);
    f.sup.wake_session(&s.id).unwrap();
    assert_eq!(f.values(&s.id), v3("claude", Some("opus"), Some("high")));

    f.put("/api/projects/demo/roles/queen", json!({"model": "sonnet"}))
        .await;
    f.sup.manual_restart(&s.id).unwrap();
    assert_eq!(f.values(&s.id)[1].as_deref(), Some("opus"));
}

#[tokio::test]
async fn a_crash_restart_uses_the_project_values() {
    let f = fixture().await;
    f.put("/api/projects/demo/roles/worker", json!({"model": "opus"}))
        .await;
    let s = f.start(SessionRole::Worker, None, None);
    f.rt.kill_container(&s.container);
    assert_eq!(f.sup.tick().unwrap(), 1);
    assert_eq!(f.values(&s.id)[1].as_deref(), Some("opus"));
}

#[tokio::test]
async fn request_values_win() {
    let f = fixture().await;
    let body = json!({"cli": "codex", "model": "gpt-5", "effort": "low"});
    f.put("/api/projects/demo/roles/worker", body).await;
    let s = f.start(SessionRole::Worker, Some("claude"), Some("opus"));
    assert_eq!(f.values(&s.id), v3("claude", Some("opus"), Some("low")));
    f.sup.manual_restart(&s.id).unwrap();
    assert_eq!(f.values(&s.id), v3("claude", Some("opus"), Some("low")));
}

#[tokio::test]
async fn chat_sessions_unaffected() {
    let f = fixture().await;
    let s = f.start(SessionRole::Chat, None, None);
    assert_eq!((s.cli, s.model, s.effort), (None, None, None));
    let url = format!("/api/sessions/{}/next-start", s.id);
    let (code, _) = f.http("PUT", &url, json!({"model": "opus"})).await;
    assert_eq!(code, 400);
    let s = f.sup.manual_restart(&s.id).unwrap();
    assert_eq!((s.cli, s.model, s.effort), (None, None, None));
}

#[tokio::test]
async fn unknown_role_400() {
    let f = fixture().await;
    for role in ["chat", "crosscheck", "boss"] {
        let url = format!("/api/projects/demo/roles/{role}");
        for method in ["GET", "PUT"] {
            let (code, v) = f.http(method, &url, json!({"model": "opus"})).await;
            assert_eq!(code, 400, "{method} {role}: {v}");
        }
    }
    let url = "/api/projects/demo/roles/worker";
    let (code, _) = f.http("PUT", url, json!({"cli": "bogus"})).await;
    assert_eq!(code, 400);
    let (code, _) = f
        .http("PUT", "/api/sessions/nope/next-start", json!({}))
        .await;
    assert_eq!(code, 404);
}
