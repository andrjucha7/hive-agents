//! M6 S4d: what hive does when a CLI's subscription usage runs low: notify,
//! pause the queue, or hand off to a fallback CLI.

use hived::chat::{ChatDriver, ResumeAction, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::inbox::recorder::Recorder;
use hived::providers::usage::{UsageEntry, UsageStatus, UsageWindow, parse, unread};
use hived::providers::usage_policy::{Block, apply, gate, hold};
use hived::store::{Session, SessionRole, Store, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Answers every prompt with "ok" and records it, and the CLI it ran on.
#[derive(Default)]
struct ScriptedDriver(Mutex<Vec<String>>, Mutex<Vec<String>>);

impl ChatDriver for ScriptedDriver {
    fn run_turn(
        &self,
        _session: &Session,
        prompt: &str,
        cli: &str,
        _opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        self.1.lock().unwrap().push(cli.to_string());
        self.0.lock().unwrap().push(prompt.to_string());
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<ScriptedDriver>,
    addr: std::net::SocketAddr,
    sid: String,
}

async fn fixture() -> Fixture {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hived-usage-{}", std::process::id()));
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("HIVE_HOME", dir) };
    });
    let driver = Arc::new(ScriptedDriver::default());
    let sup = common::supervisor(Some(driver.clone()));
    let sid = sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role: SessionRole::Chat,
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

    async fn put(&self, cli: &str, body: Value) -> (u16, Value) {
        let path = format!("/api/providers/{cli}/usage-policy");
        self.http("PUT", &path, body).await
    }

    async fn policy(&self, body: Value) {
        let (code, body) = self.put("claude", body).await;
        assert_eq!(code, 200, "{body}");
    }

    async fn prompt(&self, p: &str) -> i64 {
        let path = format!("/api/sessions/{}/prompt", self.sid);
        let (code, body) = self.http("POST", &path, json!({ "prompt": p })).await;
        assert_eq!(code, 202, "{body}");
        body["item"]["id"].as_i64().unwrap()
    }

    async fn resume(&self, action: &str) {
        let path = format!("/api/sessions/{}/queue/resume", self.sid);
        let (code, body) = self.http("POST", &path, json!({ "action": action })).await;
        assert_eq!(code, 200, "{body}");
    }

    async fn paused(&self) -> Value {
        let path = format!("/api/sessions/{}/messages", self.sid);
        self.http("GET", &path, json!({})).await.1["paused"].clone()
    }

    async fn wait_paused(&self) -> Value {
        let started = Instant::now();
        loop {
            let p = self.paused().await;
            if !p.is_null() {
                return p;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "never paused");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The pause is stored before its event is sent, so the event may come later.
    async fn wait_pause_event(&self, want: &Value) {
        let started = Instant::now();
        loop {
            let last = self.events("queue_changed").pop();
            if last.as_ref().is_some_and(|e| e["paused"] == *want) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "last event {last:?}, want paused {want}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_ran(&self, want: &[&str]) {
        let started = Instant::now();
        while *self.driver.0.lock().unwrap() != want {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "ran {:?}, want {want:?}",
                self.driver.0.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn ran_nothing(&self) -> bool {
        self.driver.0.lock().unwrap().is_empty()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let events = &self.sup.events;
        let (_, start, _) = events.subscribe(Some(0), Some(events.boot_id()));
        let Start::Replay(all) = start else {
            panic!("expected replay")
        };
        all.iter()
            .map(|e| serde_json::from_str::<Value>(e).unwrap())
            .filter(|e| e["type"] == kind)
            .collect()
    }

    fn read(&self, remaining: u32, resets_at: Option<&str>) {
        apply(&self.sup, &[reading("claude", remaining, resets_at)]);
    }
}

fn reading(cli: &str, remaining: u32, resets_at: Option<&str>) -> UsageEntry {
    UsageEntry {
        cli: cli.into(),
        status: UsageStatus::Ok,
        reason: None,
        windows: vec![UsageWindow {
            id: "five_hour".into(),
            name: "session".into(),
            used_pct: 100 - remaining,
            remaining_pct: remaining,
            resets_at: resets_at.map(Into::into),
            alert_only: false,
            group: None,
        }],
        refreshed_at: Some(unix_now()),
        stale: false,
        failed: false,
    }
}

fn unavailable(cli: &str) -> UsageEntry {
    UsageEntry {
        status: UsageStatus::Unavailable,
        reason: Some("not reported".into()),
        windows: vec![],
        ..reading(cli, 0, None)
    }
}

/// An RFC 3339 time `secs` from now.
fn at(secs: i64) -> String {
    chrono::DateTime::from_timestamp(unix_now() + secs, 0)
        .unwrap()
        .to_rfc3339()
}

const HOUR: i64 = 3600;

#[tokio::test]
async fn a_policy_defaults_to_notify_at_ten_percent_and_can_be_set() {
    let f = fixture().await;
    let path = "/api/providers/claude/usage-policy";
    let (code, body) = f.http("GET", path, json!({})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["cli"], "claude");
    assert_eq!(body["action"], "notify");
    assert_eq!(body["threshold_pct"], 10);
    assert_eq!(body["fallback_cli"], Value::Null);

    let want = json!({"action": "fallback", "threshold_pct": 25, "fallback_cli": "codex"});
    f.policy(want).await;
    let (_, body) = f.http("GET", path, json!({})).await;
    assert_eq!(body["action"], "fallback");
    assert_eq!(body["threshold_pct"], 25);
    assert_eq!(body["fallback_cli"], "codex");
    assert!(body["updated_at"].as_i64().unwrap() > 0);
    // Another CLI keeps its own policy.
    let (_, body) = f
        .http("GET", "/api/providers/codex/usage-policy", json!({}))
        .await;
    assert_eq!(body["action"], "notify");
}

#[tokio::test]
async fn a_policy_checks_its_input() {
    let f = fixture().await;
    for bad in [
        json!({"action": "pause", "threshold_pct": 0}),
        json!({"action": "pause", "threshold_pct": 100}),
        json!({"action": "pause", "threshold_pct": -5}),
        json!({"action": "pause"}),
        json!({"action": "explode", "threshold_pct": 10}),
        json!({"action": "fallback", "threshold_pct": 10}),
        json!({"action": "fallback", "threshold_pct": 10, "fallback_cli": "claude"}),
        json!({"action": "fallback", "threshold_pct": 10, "fallback_cli": "bash"}),
        json!({"action": "pause", "threshold_pct": 10, "fallback_cli": "bash"}),
    ] {
        let (code, body) = f.put("claude", bad.clone()).await;
        assert_eq!(code, 400, "{bad}: {body}");
        assert!(body["error"].is_string(), "{bad}: {body}");
    }
    for ok in [1, 99] {
        f.policy(json!({"action": "pause", "threshold_pct": ok}))
            .await;
    }
    let body = json!({"action": "pause", "threshold_pct": 10});
    assert_eq!(f.put("bash", body).await.0, 404);
    assert_eq!(
        f.http("GET", "/api/providers/bash/usage-policy", json!({}))
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn repeated_readings_below_the_threshold_alert_once_per_window() {
    let f = fixture().await;
    let reset = at(HOUR);
    f.read(50, Some(&reset));
    assert!(f.events("usage_alert").is_empty());
    f.read(9, Some(&reset));
    f.read(9, Some(&reset));
    // The reported reset time may move by seconds within one window.
    f.read(4, Some(&at(HOUR + 20)));
    let alerts = f.events("usage_alert");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["cli"], "claude");
    assert_eq!(alerts[0]["window"], "session");
    assert_eq!(alerts[0]["remaining_pct"], 9);
    assert_eq!(alerts[0]["resets_at"], json!(reset));
    assert_eq!(alerts[0]["action"], "notify");

    // An unavailable reading in between, or one back up in the same window, is no reset.
    apply(&f.sup, &[unavailable("claude")]);
    f.read(10, Some(&reset));
    f.read(8, Some(&reset));
    assert_eq!(f.events("usage_alert").len(), 1);

    // The next window alerts again.
    f.read(100, Some(&at(6 * HOUR)));
    f.read(3, Some(&at(6 * HOUR)));
    assert_eq!(f.events("usage_alert").len(), 2);
}

#[tokio::test]
async fn a_window_without_a_reset_time_alerts_again_after_it_went_back_up() {
    let f = fixture().await;
    f.read(5, None);
    f.read(5, None);
    assert_eq!(f.events("usage_alert").len(), 1);
    f.read(100, None);
    f.read(5, None);
    assert_eq!(f.events("usage_alert").len(), 2);
}

#[tokio::test]
async fn an_old_reading_of_a_window_that_has_reset_neither_alerts_nor_blocks() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 10}))
        .await;
    f.read(2, Some(&at(-60)));
    f.read(2, Some(&at(-60)));
    assert!(f.events("usage_alert").is_empty());
    assert!(gate(&f.sup.store, "claude").is_none());
}

#[tokio::test]
async fn pause_holds_the_prompt_until_a_reading_is_back_above_the_threshold() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    let reset = at(HOUR);
    f.read(19, Some(&reset));
    let qid = f.prompt("one").await;
    // The held prompt is not in the chat, so the pause carries its text (M6-R49).
    let want = json!({
        "reason": "usage", "prompt_id": qid, "resets_at": reset, "prompt": "one", "cli": "claude"
    });
    assert_eq!(f.wait_paused().await, want);
    f.wait_pause_event(&want).await;
    f.prompt("two").await;

    f.read(18, Some(&reset));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.paused().await, want);
    assert!(f.ran_nothing());

    let before = f.events("queue_changed").len();
    f.read(100, Some(&at(6 * HOUR)));
    f.wait_ran(&["one", "two"]).await;
    let lifted = &f.events("queue_changed")[before];
    assert_eq!(lifted["paused"], Value::Null);
    assert_eq!(lifted["items"][0]["id"], qid);
}

#[tokio::test]
async fn a_usage_pause_names_the_cli_of_the_prompt_before_the_one_of_the_session() {
    let f = fixture().await;
    let (code, body) = f
        .put("codex", json!({"action": "pause", "threshold_pct": 20}))
        .await;
    assert_eq!(code, 200, "{body}");
    apply(&f.sup, &[reading("codex", 5, Some(&at(HOUR)))]);
    let path = format!("/api/sessions/{}/prompt", f.sid);
    let (code, body) = f
        .http("POST", &path, json!({"prompt": "one", "cli": "codex"}))
        .await;
    assert_eq!(code, 202, "{body}");
    assert_eq!(f.wait_paused().await["cli"], "codex");
}

#[tokio::test]
async fn a_lower_threshold_lifts_the_pause() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 99}))
        .await;
    f.read(98, Some(&at(HOUR)));
    f.prompt("one").await;
    assert_eq!(f.wait_paused().await["reason"], "usage");
    f.policy(json!({"action": "pause", "threshold_pct": 1}))
        .await;
    f.wait_ran(&["one"]).await;
    assert!(f.paused().await.is_null());
}

#[tokio::test]
async fn a_usage_pause_lifts_in_a_sleeping_session_and_stays_in_an_archived_one() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    f.read(5, Some(&at(HOUR)));
    f.prompt("one").await;
    f.wait_paused().await;
    f.sup.sleep_session(&f.sid, "idle").unwrap();
    f.read(90, Some(&at(6 * HOUR)));
    f.wait_ran(&["one"]).await;

    f.read(5, Some(&at(12 * HOUR)));
    f.prompt("two").await;
    f.wait_paused().await;
    f.sup.archive_session(&f.sid).unwrap();
    f.read(90, Some(&at(18 * HOUR)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    f.wait_ran(&["one"]).await;
}

#[tokio::test]
async fn retry_continue_and_cancel_end_a_usage_pause_like_other_pauses() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    f.read(5, Some(&at(HOUR)));
    let one = f.prompt("one").await;
    f.wait_paused().await;
    // Still below the threshold: the gate holds the same prompt again.
    f.resume("retry").await;
    assert_eq!(f.wait_paused().await["prompt_id"], one);
    // Continue keeps the held prompt too: it never ran (M6-R47).
    f.resume("continue").await;
    assert_eq!(f.wait_paused().await["prompt_id"], one);
    let two = f.prompt("two").await;
    f.resume("cancel").await;
    let started = Instant::now();
    while f.paused().await["prompt_id"] != two {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(f.ran_nothing());
}

#[tokio::test]
async fn a_steer_or_stop_that_lands_before_the_hold_does_not_drop_the_prompt() {
    for (mark, want) in [("steering", "usage"), ("stopping", "stopped")] {
        let f = fixture().await;
        let store = &f.sup.store;
        let req = serde_json::from_value(json!({"prompt": "one"})).unwrap();
        let id = store.enqueue_prompt(&f.sid, &req).unwrap().id;
        store.pop_next_queued_prompt(&f.sid).unwrap();
        store.mark_interrupt(&f.sid, mark, None).unwrap();
        let block = Block {
            reason: "usage",
            resets_at: None,
        };
        hold(store, id, &block).unwrap();
        let held = store.paused_prompt(&f.sid).unwrap();
        assert_eq!(held.expect(mark).status, want);
    }
}

impl Fixture {
    /// Waits until `n` turns ran and the queue is empty; returns their CLIs.
    async fn wait_clis(&self, n: usize) -> Vec<String> {
        let started = Instant::now();
        loop {
            let clis = self.driver.1.lock().unwrap().clone();
            if clis.len() >= n && !self.sup.turn_active(&self.sid) {
                return clis;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "ran {clis:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn last_prompt(&self) -> String {
        self.driver.0.lock().unwrap().last().unwrap().clone()
    }
}

fn fallback_policy() -> Value {
    json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "codex"})
}

#[tokio::test]
async fn fallback_hands_off_to_fallback_cli_and_runs_held_prompt() {
    let f = fixture().await;
    f.policy(fallback_policy()).await;
    f.read(5, Some(&at(HOUR)));
    f.prompt("one").await;
    // The handoff document comes from claude, the held prompt runs on codex.
    assert_eq!(f.wait_clis(2).await, ["claude", "codex"]);
    assert!(f.last_prompt().contains("<handoff>"));
    assert!(f.last_prompt().ends_with("one"));
    assert!(f.paused().await.is_null());
    let s = f.sup.store.get_session(&f.sid).unwrap().unwrap();
    assert_eq!(s.cli.as_deref(), Some("codex"));

    // A later prompt that still names claude goes to codex without a second handoff.
    let path = format!("/api/sessions/{}/prompt", f.sid);
    let body = json!({"prompt": "two", "cli": "claude", "model": "opus"});
    assert_eq!(f.http("POST", &path, body).await.0, 202);
    assert_eq!(f.wait_clis(3).await, ["claude", "codex", "codex"]);
    assert_eq!(f.last_prompt(), "two");
}

#[tokio::test]
async fn fallback_waits_while_the_fallback_cli_is_low_too() {
    let f = fixture().await;
    f.policy(fallback_policy()).await;
    let body = json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "claude"});
    assert_eq!(f.put("codex", body).await.0, 200);
    f.read(5, Some(&at(HOUR)));
    apply(&f.sup, &[reading("codex", 5, Some(&at(HOUR)))]);
    f.prompt("one").await;
    assert_eq!(f.wait_paused().await["reason"], "usage_fallback");
    assert!(f.ran_nothing());
    // codex is free again: the next reading moves the prompt there.
    apply(&f.sup, &[reading("codex", 90, Some(&at(6 * HOUR)))]);
    assert_eq!(f.wait_clis(2).await, ["claude", "codex"]);
}

#[tokio::test]
async fn fallback_only_pauses_when_its_handoff_is_turned_off() {
    let f = fixture().await;
    let off = json!({"on_usage_exhausted": false});
    assert_eq!(f.http("PUT", "/api/settings/context", off).await.0, 200);
    f.policy(fallback_policy()).await;
    f.read(5, Some(&at(HOUR)));
    f.prompt("one").await;
    assert_eq!(f.wait_paused().await["reason"], "usage_fallback");
    assert!(f.ran_nothing());
    f.read(90, Some(&at(6 * HOUR)));
    f.wait_ran(&["one"]).await;
}

#[tokio::test]
async fn fallback_uses_session_cli_when_prompt_leaves_cli_unset() {
    let f = fixture().await;
    f.sup
        .store
        .update_session_runtime_opts(&f.sid, Some("codex"), None, None, None, None)
        .unwrap();
    let body = json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "claude"});
    assert_eq!(f.put("codex", body).await.0, 200);
    apply(&f.sup, &[reading("codex", 5, Some(&at(HOUR)))]);
    f.prompt("one").await;
    assert_eq!(f.wait_clis(2).await, ["codex", "claude"]);
    assert!(f.last_prompt().ends_with("one"));
    let s = f.sup.store.get_session(&f.sid).unwrap().unwrap();
    assert_eq!(s.cli.as_deref(), Some("claude"));
}

#[tokio::test]
async fn fallback_never_moves_a_director_session() {
    let f = fixture().await;
    let mut dir = f.sup.store.get_session(&f.sid).unwrap().unwrap();
    dir.id = "director-fallback-test".into();
    dir.project = hived::director::runner::PROJECT.into();
    f.sup.store.insert_session(&dir).unwrap();
    f.policy(fallback_policy()).await;
    f.read(5, Some(&at(HOUR)));
    let req = serde_json::from_value(json!({"prompt": "scan"})).unwrap();
    f.sup.store.enqueue_prompt(&dir.id, &req).unwrap();
    f.sup.drain_session_queue(&dir.id).unwrap();
    assert!(f.ran_nothing());
    let paused = f.sup.store.paused_prompt(&dir.id).unwrap().unwrap();
    assert_eq!(paused.status, "usage_fallback");
    let s = f.sup.store.get_session(&dir.id).unwrap().unwrap();
    assert_eq!(s.cli.as_deref(), Some("claude"));
}

#[tokio::test]
async fn fallback_to_claude_skips_handoff_when_session_cli_is_unset() {
    let mut f = fixture().await;
    f.sid = f
        .sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role: SessionRole::Chat,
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
    let body = json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "claude"});
    assert_eq!(f.put("codex", body).await.0, 200);
    apply(&f.sup, &[reading("codex", 5, Some(&at(HOUR)))]);
    let path = format!("/api/sessions/{}/prompt", f.sid);
    let req = json!({"prompt": "one", "cli": "codex", "model": "gpt-6-sol"});
    assert_eq!(f.http("POST", &path, req).await.0, 202);
    assert_eq!(f.wait_clis(1).await, ["claude"]);
    assert_eq!(f.last_prompt(), "one");
}

#[tokio::test]
async fn unavailable_usage_and_notify_never_block() {
    let f = fixture().await;
    f.read(1, Some(&at(HOUR)));
    f.prompt("notify").await;
    f.wait_ran(&["notify"]).await;

    f.policy(json!({"action": "pause", "threshold_pct": 99}))
        .await;
    // The daemon has not read yet: what it knew before the restart still counts.
    apply(&f.sup, &unread());
    assert!(gate(&f.sup.store, "claude").is_some());
    apply(&f.sup, &[unavailable("claude")]);
    f.prompt("unavailable").await;
    f.wait_ran(&["notify", "unavailable"]).await;
    // Another CLI's low usage does not matter.
    apply(&f.sup, &[reading("codex", 0, Some(&at(HOUR)))]);
    f.prompt("other").await;
    f.wait_ran(&["notify", "unavailable", "other"]).await;
}

#[tokio::test]
async fn a_window_of_one_model_alerts_but_never_pauses() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    let quota = json!({"providers": [{"provider": "claude", "windows": [
        {"label": "week", "kind": "weekly", "percentRemaining": 77, "resetsAt": at(HOUR)},
        {"label": "Fable week", "kind": "model", "percentRemaining": 3, "resetsAt": at(HOUR)}]}]});
    let usage = parse(&quota.to_string(), unix_now());
    assert!(!serde_json::to_string(&usage).unwrap().contains("model"));
    apply(&f.sup, &usage);
    assert_eq!(f.events("usage_alert")[0]["window"], "Fable week");
    f.prompt("one").await;
    f.wait_ran(&["one"]).await;
}

/// An agy reading: what is left of each window, by label.
fn agy(windows: &[(&str, u32, i64)]) -> Vec<UsageEntry> {
    let windows: Vec<Value> = windows
        .iter()
        .map(|(label, left, reset)| {
            json!({"label": label, "kind": "session", "percentRemaining": left, "resetsAt": at(*reset)})
        })
        .collect();
    let quota = json!({"providers": [{"provider": "agy", "windows": windows}]});
    parse(&quota.to_string(), unix_now())
}

#[tokio::test]
async fn a_claude_or_gpt_window_neither_pauses_agy_nor_alerts() {
    let f = fixture().await;
    let (code, body) = f
        .put("agy", json!({"action": "pause", "threshold_pct": 20}))
        .await;
    assert_eq!(code, 200, "{body}");
    let usage = agy(&[
        ("Gemini 5-hour", 90, HOUR),
        ("Gemini weekly", 80, 9 * HOUR),
        ("Claude/GPT 5-hour", 0, HOUR),
        ("Claude/GPT weekly", 0, 8 * HOUR),
    ]);
    assert!(!serde_json::to_string(&usage).unwrap().contains("group"));
    apply(&f.sup, &usage);
    assert!(f.events("usage_alert").is_empty());
    assert_eq!(gate(&f.sup.store, "agy"), None);
    // Not even when agy reports no Gemini window at all.
    apply(&f.sup, &agy(&[("Claude/GPT weekly", 0, 8 * HOUR)]));
    assert!(f.events("usage_alert").is_empty());
    assert_eq!(gate(&f.sup.store, "agy"), None);
}

#[tokio::test]
async fn a_low_gemini_window_pauses_agy_and_alerts() {
    let f = fixture().await;
    let (code, body) = f
        .put("agy", json!({"action": "pause", "threshold_pct": 20}))
        .await;
    assert_eq!(code, 200, "{body}");
    let gate = || gate(&f.sup.store, "agy");

    // Free Claude/GPT windows do not keep agy running (M6-R59).
    let one = agy(&[
        ("Gemini 5-hour", 90, HOUR),
        ("Gemini weekly", 5, 9 * HOUR),
        ("Claude/GPT weekly", 100, 8 * HOUR),
    ]);
    apply(&f.sup, &one);
    let alerts = f.events("usage_alert");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["window"], "Gemini weekly");
    let resets_at = |all: &[UsageEntry], i: usize| {
        let entry = all.iter().find(|e| e.cli == "agy").unwrap();
        entry.windows[i].resets_at.clone()
    };
    assert_eq!(gate().unwrap().resets_at, resets_at(&one, 1));

    // Both low: the pause ends at the last Gemini reset, not at a Claude/GPT one.
    let both = agy(&[
        ("Gemini 5-hour", 5, HOUR),
        ("Gemini weekly", 5, 9 * HOUR),
        ("Claude/GPT weekly", 0, 20 * HOUR),
    ]);
    apply(&f.sup, &both);
    assert_eq!(gate().unwrap().resets_at, resets_at(&both, 1));

    // A window past its reset time is free, even before the next reading.
    apply(&f.sup, &agy(&[("Gemini weekly", 5, -60)]));
    assert_eq!(gate(), None);
}

#[test]
fn a_claude_or_gpt_window_stored_by_an_older_hive_does_not_pause_agy() {
    let path = std::env::temp_dir().join(format!("hived-old-usage-{}.db", uuid::Uuid::new_v4()));
    let store = Store::open(&path).unwrap();
    assert_eq!(gate(&store, "agy"), None); // Creates the tables.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO usage_policies VALUES ('agy', 'pause', 20, NULL, 0)",
        [],
    )
    .unwrap();
    let add = |id: &str, group: &str| {
        let sql = "INSERT INTO usage_windows VALUES ('agy', ?1, 0, ?2, 0, ?3, 1)";
        conn.execute(sql, [id, &at(HOUR), group]).unwrap();
    };
    add("claude_gpt_weekly", "Claude/GPT");
    assert_eq!(gate(&store, "agy"), None);
    add("gemini_weekly", "Gemini");
    assert!(gate(&store, "agy").is_some());
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn windows_that_share_a_name_are_kept_apart() {
    let f = fixture().await;
    let (code, body) = f
        .put("codex", json!({"action": "pause", "threshold_pct": 20}))
        .await;
    assert_eq!(code, 200, "{body}");
    let quota = json!({"providers": [{"provider": "codex", "windows": [
        {"id": "window:3d", "label": "3d window", "kind": "unknown", "percentRemaining": 2, "resetsAt": at(HOUR)},
        {"id": "window:3d_2", "label": "3d window", "kind": "unknown", "percentRemaining": 90, "resetsAt": at(60 * HOUR)}]}]});
    let usage = parse(&quota.to_string(), unix_now());
    apply(&f.sup, &usage);
    apply(&f.sup, &usage);
    assert_eq!(f.events("usage_alert").len(), 1);
    assert!(gate(&f.sup.store, "codex").is_some());
}

#[tokio::test]
async fn the_alert_of_a_new_window_reaches_the_inbox_while_the_old_one_is_open() {
    let f = fixture().await;
    let mut inbox = Recorder::new(f.sup.store.clone(), f.sup.events.clone());
    f.read(5, Some(&at(HOUR)));
    f.read(3, Some(&at(6 * HOUR)));
    inbox.pump();
    let titles: Vec<String> = (inbox.inbox().list(Some("open"), None).unwrap().into_iter())
        .map(|i| i.title)
        .collect();
    assert_eq!(titles.len(), 2, "{titles:?}");
}

#[tokio::test]
async fn a_usage_pause_does_not_restart_a_session_the_user_stopped() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    f.read(5, Some(&at(HOUR)));
    let one = f.prompt("one").await;
    f.wait_paused().await;
    f.sup.stop_session(&f.sid, "user").unwrap();
    f.read(90, Some(&at(6 * HOUR)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.ran_nothing());
    assert_eq!(f.paused().await["prompt_id"], one);
    // The user can still run it.
    f.resume("retry").await;
    f.wait_ran(&["one"]).await;
}

#[tokio::test]
async fn a_resume_that_comes_after_the_lift_changes_nothing() {
    let f = fixture().await;
    let store = &f.sup.store;
    let req = serde_json::from_value(json!({"prompt": "one"})).unwrap();
    let id = store.enqueue_prompt(&f.sid, &req).unwrap().id;
    let block = Block {
        reason: "usage",
        resets_at: None,
    };
    hold(store, id, &block).unwrap();
    let seen = store.paused_prompt(&f.sid).unwrap().unwrap();
    // The watcher lifts the pause and the prompt starts before the resume writes.
    store.resume_queue(&f.sid, &ResumeAction::Retry).unwrap();
    store.pop_next_queued_prompt(&f.sid).unwrap();
    assert!(store.end_pause(&seen, "cancelled").is_err());
    assert_eq!(store.queued_status(id).unwrap().unwrap(), "running");
}

#[tokio::test]
async fn a_failed_read_keeps_the_last_reading_until_its_reset() {
    let f = fixture().await;
    f.policy(json!({"action": "pause", "threshold_pct": 20}))
        .await;
    let error =
        json!({"providers": [{"provider": "claude", "state": {"error": "HTTP 500"}}]}).to_string();
    let blocked = || gate(&f.sup.store, "claude").is_some();
    // A vendor error, and output that cannot be read (M6-R51).
    for out in [error.as_str(), "not json"] {
        f.read(2, Some(&at(HOUR)));
        apply(&f.sup, &parse(out, unix_now()));
        assert!(blocked(), "{out}");
        // Without a known reset time nothing would end the pause.
        f.read(2, None);
        assert!(blocked());
        apply(&f.sup, &parse(out, unix_now()));
        assert!(!blocked(), "{out}");
    }
    f.read(2, Some(&at(1)));
    apply(&f.sup, &parse(&error, unix_now()));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!blocked(), "past its reset");
    for state in [
        json!({"providers": []}),
        json!({"providers": [{"provider": "claude", "notSetUp": true}]}),
    ] {
        f.read(2, Some(&at(HOUR)));
        apply(&f.sup, &parse(&state.to_string(), unix_now()));
        assert!(!blocked(), "{state}");
    }
}

#[tokio::test]
async fn codex_code_review_limits_alert_but_never_pause() {
    let f = fixture().await;
    let body = json!({"action": "pause", "threshold_pct": 20});
    assert_eq!(f.put("codex", body).await.0, 200);
    let quota = json!({"providers": [{"provider": "codex", "windows": [
        {"id": "five_hour", "label": "session", "kind": "session", "percentRemaining": 80, "resetsAt": at(HOUR)},
        {"id": "code_review_weekly", "label": "code review week", "kind": "weekly", "percentRemaining": 0, "resetsAt": at(HOUR)}]}]});
    apply(&f.sup, &parse(&quota.to_string(), unix_now()));
    assert_eq!(f.events("usage_alert")[0]["window"], "code review week");
    assert!(gate(&f.sup.store, "codex").is_none());
}
