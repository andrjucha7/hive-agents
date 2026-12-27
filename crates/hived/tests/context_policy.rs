//! M6 S5c: what hive does when a session's context fills up: alert, compact,
//! and hand off after a context-limit error.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::providers::usage::parse;
use hived::providers::usage_policy::apply;
use hived::store::{Session, SessionRole, unix_now};
use hived::stream::{TurnPiece, TurnUsage};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const COMPACT: &str = "/compact";
const HANDOFF: &str = "<handoff turn>";

/// Prompts are orders: "<n>k" reports n thousand tokens, "fail <text>" fails with
/// that text while `failures` lasts. A native compaction reports no usage, as claude does.
struct ScriptedDriver {
    model: Mutex<&'static str>,
    failures: Mutex<u32>,
    /// prompt, cli, native session.
    ran: Mutex<Vec<(String, String, Option<String>)>>,
}

impl ChatDriver for ScriptedDriver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        _opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let handoff = prompt.contains("Write a handoff document");
        // The order comes after the handoff document, if there is one.
        let order = prompt.rsplit("\n\n").next().unwrap();
        let native = session.native_session_id.clone();
        let shown = if handoff { HANDOFF } else { order };
        (self.ran.lock().unwrap()).push((shown.into(), cli.into(), native));
        let (mut text, mut exit_code) = ("ok".to_string(), 0);
        if order == "huge" {
            emit(TurnPiece::Usage(TurnUsage {
                tokens: i64::MAX / 2,
                model: Some(self.model.lock().unwrap().to_string()),
            }));
        } else if let Some(k) = order.strip_suffix('k').and_then(|n| n.parse::<i64>().ok()) {
            emit(TurnPiece::Usage(TurnUsage {
                tokens: k * 1000,
                model: Some(self.model.lock().unwrap().to_string()),
            }));
        }
        let mut failures = self.failures.lock().unwrap();
        if let Some(e) = order.strip_prefix("fail ").filter(|_| *failures > 0) {
            *failures -= 1;
            (text, exit_code) = (e.into(), 1);
        }
        TurnOutput {
            assistant_text: text,
            native_session_id: Some("native".into()),
            exit_code,
        }
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<ScriptedDriver>,
    addr: std::net::SocketAddr,
    sid: String,
}

async fn fixture_as(role: SessionRole, project: &str, slice: Option<&str>) -> Fixture {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hived-ctx-policy-{}", std::process::id()));
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("HIVE_HOME", dir) };
    });
    let driver = Arc::new(ScriptedDriver {
        model: Mutex::new("claude-haiku-4-5"),
        failures: Mutex::new(1),
        ran: Mutex::default(),
    });
    let sup = common::supervisor(Some(driver.clone()));
    let sid = sup
        .start_session(StartSessionRequest {
            project: project.into(),
            slice: slice.map(Into::into),
            role,
            worktree: String::new(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap()
        .id;
    let addr = serve(sup.clone()).await;
    Fixture {
        sup,
        driver,
        addr,
        sid,
    }
}

async fn fixture() -> Fixture {
    fixture_as(SessionRole::Chat, "demo", None).await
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

    async fn settings(&self, body: Value) {
        let (code, answer) = self.http("PUT", "/api/settings/context", body).await;
        assert_eq!(code, 200, "{answer}");
    }

    /// Sends a prompt and waits until the queue is empty or paused.
    async fn prompt_on(&self, cli: &str, prompt: &str) {
        let path = format!("/api/sessions/{}/prompt", self.sid);
        let body = json!({"prompt": prompt, "cli": cli});
        let (code, answer) = self.http("POST", &path, body).await;
        assert_eq!(code, 202, "{answer}");
        self.settle().await;
    }

    async fn settle(&self) {
        let started = Instant::now();
        while self.sup.turn_active(&self.sid) {
            assert!(started.elapsed() < Duration::from_secs(5), "never idle");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn prompt(&self, prompt: &str) {
        self.prompt_on("claude", prompt).await;
    }

    /// The turns that ran since the last call.
    fn ran(&self) -> Vec<String> {
        let ran = std::mem::take(&mut *self.driver.ran.lock().unwrap());
        ran.into_iter().map(|r| r.0).collect()
    }

    fn alerts(&self) -> Vec<Value> {
        let events = &self.sup.events;
        let (_, start, _) = events.subscribe(Some(0), Some(events.boot_id()));
        let Start::Replay(all) = start else {
            panic!("expected replay")
        };
        all.iter()
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .filter(|e| e["type"] == "context_alert")
            .collect()
    }

    fn paused(&self) -> Option<String> {
        let paused = self.sup.store.paused_prompt(&self.sid).unwrap();
        paused.map(|p| p.status)
    }
}

#[tokio::test]
async fn notify_threshold_alerts_once_per_crossing() {
    let f = fixture().await;
    f.prompt("139k").await;
    assert!(f.alerts().is_empty());
    f.prompt("140k").await;
    f.prompt("150k").await;
    let alerts = f.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["session_id"], json!(f.sid));
    assert_eq!(alerts[0]["pct"], 70);
    assert_eq!(alerts[0]["tokens"], 140_000);
    // Back below, then up again: a new crossing.
    f.prompt("20k").await;
    f.prompt("145k").await;
    assert_eq!(f.alerts().len(), 2);
}

/// Such a model compacts near 400K tokens, so that is its 100% (M6-R124).
#[tokio::test]
async fn a_1m_model_counts_against_its_compact_point() {
    let f = fixture().await;
    *f.driver.model.lock().unwrap() = "claude-opus-5-6";
    f.prompt("279k").await;
    assert!(f.alerts().is_empty());
    f.prompt("280k").await;
    assert_eq!(f.alerts()[0]["pct"], 70);
    f.prompt("339k").await;
    assert_eq!(f.ran(), ["279k", "280k", "339k"]);
    f.prompt("340k").await;
    assert_eq!(f.ran(), ["340k", COMPACT]);
}

#[tokio::test]
async fn compact_threshold_queues_native_compact_for_claude() {
    let f = fixture().await;
    f.prompt("169k").await;
    assert_eq!(f.ran(), ["169k"]);
    f.prompt("170k").await;
    let ran = f.driver.ran.lock().unwrap().clone();
    assert_eq!(ran[1].0, COMPACT);
    assert_eq!(ran[1].1, "claude");
    assert_eq!(ran[1].2.as_deref(), Some("native"), "on the same session");
    // The compaction starts no other one, and the next crossing compacts again.
    assert_eq!(f.ran().len(), 2);
    f.prompt("180k").await;
    assert_eq!(f.ran(), ["180k", COMPACT]);
}

#[tokio::test]
async fn compact_threshold_hands_off_when_native_off() {
    let f = fixture().await;
    f.settings(json!({"native_compaction": {"claude": false}}))
        .await;
    f.prompt("170k").await;
    assert_eq!(f.ran(), ["170k", HANDOFF]);
    let s = f.sup.store.get_session(&f.sid).unwrap().unwrap();
    assert_eq!(s.cli.as_deref(), Some("claude"));
    assert_eq!(s.native_session_id, None);
}

/// codex reports turn totals, which read too high to act on (M6-R135).
#[tokio::test]
async fn codex_alerts_but_never_compacts() {
    let f = fixture().await;
    *f.driver.model.lock().unwrap() = "gpt-6-sol";
    f.settings(json!({"native_compaction": {"codex": true}}))
        .await;
    f.prompt_on("codex", "270k").await;
    assert_eq!(f.ran(), ["270k"]);
    assert_eq!(f.alerts().len(), 1);
}

#[tokio::test]
async fn token_mode_uses_absolute_counts() {
    let f = fixture().await;
    // An unknown limit switches off the percentages only (M6-R91).
    *f.driver.model.lock().unwrap() = "claude-next";
    f.prompt("900k").await;
    assert!(f.alerts().is_empty());
    let body = json!({"mode": "tokens", "notify_tokens": 50_000, "compact_tokens": 60_000});
    f.settings(body).await;
    f.prompt("49k").await;
    assert!(f.alerts().is_empty());
    f.prompt("50k").await;
    assert_eq!(f.alerts()[0]["tokens"], 50_000);
    assert_eq!(f.alerts()[0]["pct"], Value::Null);
    f.ran();
    f.prompt("60k").await;
    assert_eq!(f.ran(), ["60k", COMPACT]);
}

#[tokio::test]
async fn context_limit_error_hands_off_and_retries() {
    let errors = include_str!("fixtures/context_limit_errors.json");
    let errors: Vec<Value> = serde_json::from_str(errors).unwrap();
    for e in errors {
        let f = fixture().await;
        let cli = e["cli"].as_str().unwrap();
        let prompt = format!("fail {}", e["text"].as_str().unwrap());
        f.prompt_on(cli, &prompt).await;
        let ran = f.driver.ran.lock().unwrap().clone();
        let prompts: Vec<_> = ran.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(prompts, [prompt.as_str(), HANDOFF, prompt.as_str()], "{e}");
        assert!(ran.iter().all(|r| r.1 == cli), "{ran:?}");
        // The full session cannot answer: the handoff works from the transcript.
        assert_eq!(ran[1].2, None);
        assert_eq!(f.paused(), None);
    }
}

#[tokio::test]
async fn a_context_limit_error_is_retried_once_and_only_when_on() {
    let f = fixture().await;
    *f.driver.failures.lock().unwrap() = 9;
    f.prompt("fail Prompt is too long").await;
    assert_eq!(f.ran().len(), 3);
    assert_eq!(f.paused().as_deref(), Some("failed"));

    for (on, error) in [(false, "Prompt is too long"), (true, "rate limit reached")] {
        let f = fixture().await;
        f.settings(json!({ "on_context_limit": on })).await;
        f.prompt(&format!("fail {error}")).await;
        assert_eq!(f.ran().len(), 1, "{error}");
        assert_eq!(f.paused().as_deref(), Some("failed"));
    }
}

fn question(project: &str, slice: &str) -> std::path::PathBuf {
    let dir = hive_core::hive_home().join("state").join(project);
    let dir = dir.join("slices").join(slice);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("question.md")
}

#[tokio::test]
async fn a_pending_gate_holds_the_triggers_of_role_sessions() {
    for (role, slice) in [
        (SessionRole::Worker, Some("s1")),
        (SessionRole::Queen, None),
    ] {
        let project = format!("gate-{}", role.as_str());
        let f = fixture_as(role, &project, slice).await;
        let q = question(&project, "s1");
        std::fs::write(&q, "A or B?").unwrap();
        f.prompt("170k").await;
        assert_eq!(f.ran(), ["170k"]);
        assert!(f.alerts().is_empty());
        f.prompt("fail Prompt is too long").await;
        assert_eq!(f.ran().len(), 1);
        assert_eq!(f.paused().as_deref(), Some("failed"));
        f.sup
            .store
            .resume_queue(&f.sid, &hived::chat::ResumeAction::Cancel)
            .unwrap();
        // The answer closes the gate; the next turn fires what was held (M6-R134).
        std::fs::remove_file(&q).unwrap();
        f.prompt("171k").await;
        assert_eq!(f.ran(), ["171k", COMPACT]);
        assert_eq!(f.alerts().len(), 1);
    }
    // A question of another slice does not hold a worker.
    let f = fixture_as(SessionRole::Worker, "gate-other", Some("s1")).await;
    std::fs::write(question("gate-other", "s2"), "?").unwrap();
    f.prompt("170k").await;
    assert_eq!(f.ran(), ["170k", COMPACT]);
}

#[tokio::test]
async fn a_pending_approval_holds_the_queen_but_not_a_chat() {
    for (role, held) in [(SessionRole::Queen, true), (SessionRole::Chat, false)] {
        let f = fixture_as(role, "approve", None).await;
        let (hub, s) = (f.sup.approvals.clone(), f.sup.get_session(&f.sid));
        let mut s = s.unwrap().0;
        // A worker of the same project asks.
        s.id = f
            .sup
            .start_session(StartSessionRequest {
                project: "approve".into(),
                slice: Some("s1".into()),
                role: SessionRole::Worker,
                worktree: String::new(),
                command: Vec::new(),
                env: Default::default(),
                cli: None,
                model: None,
                effort: None,
                permission_mode: None,
            })
            .unwrap()
            .id;
        let asker = s.id.clone();
        let input = json!({"command": "ls"});
        let ask = std::thread::spawn(move || hub.decide(&s, "Bash", input, "ask"));
        let started = Instant::now();
        while f
            .sup
            .approvals
            .list(Some("pending"), None)
            .unwrap()
            .is_empty()
        {
            assert!(started.elapsed() < Duration::from_secs(5), "never asked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        f.prompt("170k").await;
        assert_eq!(f.ran().len(), if held { 1 } else { 2 });
        f.sup.approvals.cancel_session(&asker);
        ask.join().unwrap();
    }
}

#[tokio::test]
async fn a_pending_gate_holds_the_usage_fallback_until_it_closes() {
    let f = fixture_as(SessionRole::Worker, "gate-usage", Some("s1")).await;
    let q = question("gate-usage", "s1");
    std::fs::write(&q, "A or B?").unwrap();
    let body = json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "codex"});
    let path = "/api/providers/claude/usage-policy";
    assert_eq!(f.http("PUT", path, body).await.0, 200);
    let quota = json!({"providers": [{"provider": "claude", "windows": [
        {"label": "week", "kind": "weekly", "percentRemaining": 5}]}]});
    let low = parse(&quota.to_string(), unix_now());
    apply(&f.sup, &low);
    f.prompt("1k").await;
    assert_eq!(f.paused().as_deref(), Some("usage_fallback"));
    assert!(f.ran().is_empty());
    std::fs::remove_file(&q).unwrap();
    apply(&f.sup, &low);
    f.settle().await;
    assert_eq!(f.ran(), [HANDOFF, "1k"]);
}

#[tokio::test]
async fn director_sessions_ignore_context_triggers() {
    let f = fixture().await;
    let mut dir = f.sup.store.get_session(&f.sid).unwrap().unwrap();
    dir.id = "director-context-test".into();
    dir.project = hived::director::runner::PROJECT.into();
    f.sup.store.insert_session(&dir).unwrap();
    let req = serde_json::from_value(json!({"prompt": "170k", "cli": "claude"})).unwrap();
    f.sup.store.enqueue_prompt(&dir.id, &req).unwrap();
    f.sup.drain_session_queue(&dir.id).unwrap();
    assert_eq!(f.ran(), ["170k"]);
    assert!(f.alerts().is_empty());

    let req = serde_json::from_value(json!({"prompt": "fail Prompt is too long", "cli": "claude"}))
        .unwrap();
    f.sup.store.enqueue_prompt(&dir.id, &req).unwrap();
    f.sup.drain_session_queue(&dir.id).unwrap();
    assert_eq!(f.ran(), ["fail Prompt is too long"]);
    let paused = f.sup.store.paused_prompt(&dir.id).unwrap().unwrap();
    assert_eq!(paused.status, "failed");
}

#[tokio::test]
async fn huge_token_counts_do_not_overflow_threshold_math() {
    let f = fixture().await;
    f.prompt("huge").await;
    let alerts = f.alerts();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0]["pct"].as_i64().unwrap() > 100, "{alerts:?}");
    assert_eq!(f.ran(), ["huge", COMPACT]);
}

#[tokio::test]
async fn compact_skips_when_a_mid_turn_restart_changed_the_cli() {
    let f = fixture().await;
    f.prompt("10k").await;
    f.ran();
    let req = serde_json::from_value(json!({"prompt": "170k", "cli": "claude"})).unwrap();
    let item = f.sup.store.enqueue_prompt(&f.sid, &req).unwrap();
    f.sup.store.pop_next_queued_prompt(&f.sid).unwrap();
    f.sup.store.finish_queued_prompt(item.id, "done").unwrap();
    hived::context::record(
        &f.sup.store,
        &f.sup.events,
        &f.sid,
        Some(&TurnUsage {
            tokens: 170_000,
            model: Some("claude-haiku-4-5".into()),
        }),
    );
    // Mid-turn restart switched the session to codex while the old claude turn was finishing.
    f.sup
        .store
        .update_session_runtime_opts(&f.sid, Some("codex"), None, None, None, None)
        .unwrap();
    hived::context::policy::after_turn(&f.sup.store, &f.sup.events, &item, "claude", true, None);
    assert!(f.sup.store.list_queued_prompts(&f.sid).unwrap().is_empty());
}
