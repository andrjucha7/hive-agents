//! M6 S8b: the Director's scans of the user's messages, and its proposals.

use hived::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::director::proposals::list_open;
use hived::director::runner::{Outcome, PROJECT, Runner};
use hived::director::scan::threshold;
use hived::events::Start;
use hived::inbox::{Inbox, recorder::Recorder};
use hived::permissions::approvals::Decision;
use hived::providers::usage::{UsageEntry, UsageStatus, UsageWindow};
use hived::providers::usage_policy::apply;
use hived::store::{Session, SessionRole, unix_now};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One turn the driver ran.
#[derive(Debug, Clone)]
struct Call {
    project: String,
    prompt: String,
    cli: String,
    model: Option<String>,
    mode: Option<String>,
    perms: BTreeMap<String, String>,
    mcp_args: Vec<String>,
    mcp_config: Option<String>,
    mcp_env: BTreeMap<String, String>,
    /// The working folder, and what was in it during the turn.
    folder: std::path::PathBuf,
    files: Option<usize>,
}

/// Proposes a lesson for the first `propose` messages of each scan prompt.
#[derive(Default)]
struct Scripted {
    calls: Mutex<Vec<Call>>,
    propose: Mutex<usize>,
    /// Sent in place of the proposals when set.
    reply: Mutex<Option<String>>,
    exit_code: Mutex<i32>,
}

/// The messages a scan prompt lists: (message_id, text).
fn listed(prompt: &str) -> Vec<(i64, String)> {
    prompt
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|m| Some((m["message_id"].as_i64()?, m["text"].as_str()?.to_string())))
        .collect()
}

impl ChatDriver for Scripted {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let mcp_config = opts
            .mcp
            .args
            .windows(2)
            .find(|w| w[0] == "--mcp-config")
            .and_then(|w| std::fs::read_to_string(&w[1]).ok());
        self.calls.lock().unwrap().push(Call {
            project: session.project.clone(),
            prompt: prompt.into(),
            cli: cli.into(),
            model: opts.model.clone(),
            mode: opts.permission_mode.clone(),
            perms: opts.permissions.clone(),
            mcp_args: opts.mcp.args.clone(),
            mcp_config,
            mcp_env: opts.mcp.env.clone(),
            folder: session.worktree.clone().into(),
            files: std::fs::read_dir(&session.worktree).ok().map(Iterator::count),
        });
        let proposals: Vec<Value> = listed(prompt)
            .into_iter()
            .take(*self.propose.lock().unwrap())
            .map(|(id, text)| {
                json!({"message_id": id, "wording": text, "meaning": format!("means {text}"),
                       "scope": "project:demo"})
            })
            .collect();
        let reply = self.reply.lock().unwrap().clone();
        TurnOutput {
            assistant_text: reply.unwrap_or_else(|| {
                format!("Here:\n```json\n{}\n```", json!({"proposals": proposals}))
            }),
            native_session_id: Some("native".into()),
            exit_code: *self.exit_code.lock().unwrap(),
        }
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<Scripted>,
    runner: Runner,
    /// The user's own chat session.
    sid: String,
    addr: SocketAddr,
    now: i64,
}

async fn fixture(config: Value) -> Fixture {
    let driver = Arc::new(Scripted::default());
    let sup = supervisor(Some(driver.clone()));
    let f = fixture_on(sup, driver).await;
    f.config(config).await;
    f
}

/// A fixture whose store holds `config` as an older daemon saved it.
async fn fixture_stored(config: Value) -> Fixture {
    let driver = Arc::new(Scripted::default());
    let f = fixture_on(common::supervisor_with_config(driver.clone(), &config), driver).await;
    let (_, d) = f.http("GET", "/api/director", json!({})).await;
    assert_eq!(d["cli"], config["cli"]);
    f
}

async fn fixture_on(sup: Arc<Supervisor>, driver: Arc<Scripted>) -> Fixture {
    let sid = chat(&sup, "demo");
    let addr = serve(sup.clone()).await;
    Fixture {
        runner: Runner::new(sup.clone()),
        sup,
        driver,
        sid,
        addr,
        now: unix_now(),
    }
}

fn chat(sup: &Supervisor, project: &str) -> String {
    sup.start_session(StartSessionRequest {
        project: project.into(),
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
    .id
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

    async fn config(&self, fields: Value) {
        let (code, body) = self.http("PUT", "/api/director", fields).await;
        assert_eq!(code, 200, "{body}");
    }

    async fn decide(&self, id: &str, action: &str, body: Value) -> (u16, Value) {
        let path = format!("/api/director/proposals/{id}/{action}");
        self.http("POST", &path, body).await
    }

    /// Stores `n` messages of the user in their chat.
    fn say(&self, n: usize) {
        for i in 0..n {
            self.say_text(&format!("always do thing {i}"));
        }
    }

    fn say_text(&self, text: &str) -> i64 {
        let store = &self.sup.store;
        let turn = store.next_turn_number(&self.sid).unwrap();
        store
            .append_chat_message(&self.sid, turn, "user", "user", text, None)
            .unwrap()
            .id
    }

    /// Lets one interval pass and wakes the runner.
    fn wake(&mut self) -> Option<Outcome> {
        self.now += 30 * 60;
        self.runner.poll(self.now)
    }

    fn propose(&self, n: usize) {
        *self.driver.propose.lock().unwrap() = n;
    }

    fn calls(&self) -> Vec<Call> {
        self.driver.calls.lock().unwrap().clone()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let boot = self.sup.events.boot_id().to_string();
        match self.sup.events.subscribe(Some(0), Some(&boot)).1 {
            Start::Replay(all) => all
                .iter()
                .map(|e| serde_json::from_str::<Value>(e).unwrap())
                .filter(|e| e["type"] == kind)
                .collect(),
            Start::Resync => panic!("expected replay"),
        }
    }
}

#[tokio::test]
async fn off_mode_runs_nothing() {
    let mut f = fixture(json!({})).await;
    f.say(50);
    assert_eq!(f.wake(), None);
    assert!(f.calls().is_empty());
    assert_eq!(f.sup.store.list_sessions().unwrap().len(), 1);
}

#[tokio::test]
async fn no_new_founder_messages_skips_turn() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    assert_eq!(f.calls().len(), 1, "no new message, no turn");
}

#[tokio::test]
async fn it_wakes_every_interval_min() {
    let mut f = fixture(json!({"mode": "learning", "interval_min": 10})).await;
    let t = f.now;
    assert_eq!(f.runner.poll(t), Some(Outcome::Waiting));
    assert_eq!(f.runner.poll(t + 599), None);
    assert_eq!(f.runner.poll(t + 600), Some(Outcome::Waiting));
}

#[tokio::test]
async fn cadence_follows_lesson_count() {
    assert_eq!([0, 29].map(|n| threshold(n, 0)), [20, 20]);
    assert_eq!([30, 69].map(|n| threshold(n, 0)), [30, 30]);
    assert_eq!([70, 500].map(|n| threshold(n, 0)), [40, 40]);

    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(19);
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    f.say(1);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));

    for i in 0..30 {
        let l = json!({"wording": format!("w{i}"), "meaning": "m", "scope": "global"});
        let (code, _) = f.http("POST", "/api/director/learnings", l).await;
        assert_eq!(code, 201);
    }
    f.say(29);
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    f.say(1);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
}

#[tokio::test]
async fn empty_scans_back_off() {
    assert_eq!(
        [0, 1, 2, 3, 9].map(|e| threshold(0, e)),
        [20, 20, 30, 40, 40]
    );
    assert_eq!([2, 3].map(|e| threshold(70, e)), [60, 80]);

    let mut f = fixture(json!({"mode": "learning"})).await;
    for _ in 0..2 {
        f.say(20);
        assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    }
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Waiting), "two empty scans: 30");
    f.say(10);
    f.propose(1);
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)), "a find resets it");
}

#[tokio::test]
async fn first_scan_caps_at_12() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.propose(15);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(12)));
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)), "later: one at a time");
    assert_eq!(list_open(&f.sup.store).unwrap().len(), 13);
    assert_eq!(f.events("director_proposal").len(), 13);
}

#[tokio::test]
async fn proposals_keep_source_wording_and_scope() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let id = f.say_text("Push to main, ALWAYS.  No branches");
    f.say(19);
    let item = |id: i64, wording: &str, scope: &str| json!({"message_id": id, "wording": wording, "meaning": "m", "scope": scope});
    let items = json!({"proposals": [
        item(id, "Push to main, ALWAYS.", "global"),
        item(id, "push to main always", "project:other"),
        item(id, "No branches", "role:guard"),
        item(id, "No branches", "role:chat"),
        item(9999, "never said", "global"),
        item(id, "No branches", "project:demo").as_object().map(|o| {
            let mut o = o.clone();
            o["meaning"] = json!(" ");
            Value::Object(o)
        }),
    ]});
    *f.driver.reply.lock().unwrap() = Some(items.to_string());
    assert_eq!(f.wake(), Some(Outcome::Scanned(4)));
    let got = list_open(&f.sup.store).unwrap();
    let got: Vec<_> = got
        .iter()
        .map(|p| (p.wording.as_str(), p.scope.as_str()))
        .collect();
    // A changed quote falls back to the whole message, a foreign scope to the project.
    assert_eq!(
        got,
        [
            ("Push to main, ALWAYS.", "global"),
            ("Push to main, ALWAYS.  No branches", "project:demo"),
            ("No branches", "project:demo"),
            ("No branches", "role:chat"),
        ]
    );
    let p = &list_open(&f.sup.store).unwrap()[0];
    assert_eq!((p.session_id.as_str(), p.message_id), (f.sid.as_str(), id));
}

#[tokio::test]
async fn budget_stops_for_the_day() {
    let mut f = fixture(json!({"mode": "learning", "budget": 1})).await;
    f.say(20);
    f.runner.poll(f.now);
    assert_eq!(f.calls().len(), 1);
    f.say(20);
    // A later wake of the same day: a new runner has no interval to wait for.
    for _ in 0..2 {
        let spent = Runner::new(f.sup.clone()).poll(f.now);
        assert_eq!(spent, Some(Outcome::BudgetSpent));
    }
    assert_eq!(f.calls().len(), 1);
    let inbox = Inbox::new(f.sup.store.clone(), f.sup.events.clone());
    let items = inbox.list(Some("open"), Some("failure")).unwrap();
    assert_eq!(items.len(), 1, "one failure a day: {items:?}");
    assert_eq!(items[0].source, "director");

    let tomorrow = f.now + 86_400;
    assert_eq!(f.runner.poll(tomorrow), Some(Outcome::Scanned(0)));
}

fn low(cli: &str) -> UsageEntry {
    UsageEntry {
        cli: cli.into(),
        status: UsageStatus::Ok,
        reason: None,
        windows: vec![UsageWindow {
            id: "five_hour".into(),
            name: "session".into(),
            used_pct: 99,
            remaining_pct: 1,
            resets_at: None,
            alert_only: false,
            group: None,
        }],
        refreshed_at: Some(unix_now()),
        stale: false,
        failed: false,
    }
}

#[tokio::test]
async fn fallback_cli_when_primary_paused() {
    let mut f = fixture(json!({"mode": "learning", "model": "opus"})).await;
    f.say(20);
    f.wake();
    for cli in ["claude", "codex"] {
        let path = format!("/api/providers/{cli}/usage-policy");
        let p = json!({"action": "pause", "threshold_pct": 10});
        assert_eq!(f.http("PUT", &path, p).await.0, 200);
    }
    apply(&f.sup, &[low("claude")]);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::UsagePaused), "no fallback set");
    f.config(json!({"fallback_cli": "codex"})).await;
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let ran: Vec<_> = f.calls().into_iter().map(|c| (c.cli, c.model)).collect();
    // The model belongs to the primary CLI (M6-R122).
    let want = [
        ("claude".into(), Some("opus".into())),
        ("codex".into(), None),
    ];
    assert_eq!(ran, want);
    apply(&f.sup, &[low("codex")]);
    f.say(40);
    assert_eq!(f.wake(), Some(Outcome::UsagePaused));
}

#[tokio::test]
async fn a_cleared_model_is_not_used_again() {
    let mut f = fixture(json!({"mode": "learning", "model": "opus"})).await;
    f.say(20);
    f.wake();
    f.config(json!({"model": null})).await;
    f.say(20);
    f.wake();
    assert_eq!(f.calls()[1].model, None);
}

#[tokio::test]
async fn a_failed_turn_keeps_the_messages_for_the_next_wake() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    *f.driver.exit_code.lock().unwrap() = 1;
    assert_eq!(f.wake(), Some(Outcome::Failed));
    *f.driver.exit_code.lock().unwrap() = 0;
    f.propose(12);
    assert_eq!(f.wake(), Some(Outcome::Scanned(12)), "still the first scan");
}

#[tokio::test]
async fn approve_correct_skip_update_learnings_and_count() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.propose(3);
    f.say(20);
    f.wake();
    let (_, body) = f.http("GET", "/api/director/proposals", json!({})).await;
    let ids: Vec<String> = (body["proposals"].as_array().unwrap().iter())
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 3);

    let (code, _) = f.decide(&ids[0], "correct", json!({"meaning": " "})).await;
    assert_eq!(code, 400, "a refused correction keeps the proposal open");
    assert_eq!(list_open(&f.sup.store).unwrap().len(), 3);

    assert_eq!(f.decide(&ids[0], "approve", json!({})).await.0, 200);
    let fix = json!({"meaning": "only in demo", "scope": "global"});
    assert_eq!(f.decide(&ids[1], "correct", fix).await.0, 200);
    assert_eq!(f.decide(&ids[2], "skip", json!({})).await.0, 200);

    let (_, body) = f.http("GET", "/api/director/learnings", json!({})).await;
    let got: Vec<_> = (body["learnings"].as_array().unwrap().iter())
        .map(|l| {
            (
                l["wording"].clone(),
                l["meaning"].clone(),
                l["scope"].clone(),
                l["auto"].clone(),
            )
        })
        .collect();
    let want = [
        (
            json!("always do thing 1"),
            json!("only in demo"),
            json!("global"),
            json!(false),
        ),
        (
            json!("always do thing 0"),
            json!("means always do thing 0"),
            json!("project:demo"),
            json!(true),
        ),
    ];
    assert_eq!(got, want);
    assert_eq!(body["learnings"][0]["session_id"], json!(f.sid));

    let (_, d) = f.http("GET", "/api/director", json!({})).await;
    assert_eq!(d["reviewed_turns"], 3);
    assert!(list_open(&f.sup.store).unwrap().is_empty());
    let last: Vec<_> = f.events("director_proposal")[3..]
        .iter()
        .map(|e| e["proposal"]["status"].clone())
        .collect();
    assert_eq!(last, ["approved", "corrected", "skipped"]);

    assert_eq!(f.decide(&ids[0], "skip", json!({})).await.0, 409);
    assert_eq!(f.decide("nope", "skip", json!({})).await.0, 404);
    let (_, d) = f.http("GET", "/api/director", json!({})).await;
    assert_eq!(d["reviewed_turns"], 3, "a second click counts nothing");
}

#[tokio::test]
async fn learning_mode_sends_no_prompts() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.propose(1);
    f.say(20);
    f.wake();
    let calls = f.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].project, PROJECT);
    assert_eq!(calls[0].mode.as_deref(), Some("plan"));
    assert_eq!(listed(&calls[0].prompt).len(), 20);
    // The user's session got nothing, and the Director's own prompt is no user message.
    assert_eq!(f.sup.store.list_chat_messages(&f.sid).unwrap().len(), 20);
    f.say(19);
    assert_eq!(f.wake(), Some(Outcome::Waiting));
}

#[tokio::test]
async fn loop_prompts_are_not_founder_messages() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let l = json!({"name": "l", "machine": hive_core::hostname(), "trigger": {"kind": "manual"},
        "target": {"kind": "existing", "session_id": f.sid, "prompt": "check the build"}});
    let (code, body) = f.http("POST", "/api/loops", l).await;
    assert_eq!(code, 201, "{body}");
    let id = body["loop"]["id"].as_str().unwrap().to_string();
    let (code, body) = f
        .http("POST", &format!("/api/loops/{id}/run"), json!({}))
        .await;
    assert!(code < 300, "{body}");
    let started = std::time::Instant::now();
    while f.calls().is_empty() {
        assert!(started.elapsed().as_secs() < 5, "the loop never ran");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    f.say(19);
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    f.say(1);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
}

#[tokio::test]
async fn watch_hive_off_leaves_role_sessions_out() {
    let mut f = fixture(json!({"mode": "learning", "watch_hive": false})).await;
    let queen = f
        .sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role: SessionRole::Queen,
            worktree: String::new(),
            command: Vec::new(),
            env: Default::default(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap();
    let chat = std::mem::replace(&mut f.sid, queen.id);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Waiting));
    f.sid = chat;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert_eq!(listed(&f.calls()[0].prompt).len(), 20);
}

#[tokio::test]
async fn a_long_history_fits_one_prompt() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    for i in 0..300 {
        f.say_text(&format!("{i} {}", "ü\"".repeat(2000)));
    }
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let prompt = &f.calls()[0].prompt;
    // Linux takes at most 128 KiB per argument.
    assert!(prompt.len() < 100_000, "{} bytes", prompt.len());
    let last = listed(prompt).pop().unwrap().1;
    assert!(last.starts_with("299 "), "the newest messages stay");
}

/// Queues a prompt by hand in the hidden session, as a daemon restart leaves it.
#[tokio::test]
async fn a_turn_cut_off_by_a_restart_does_not_block_the_next_scan() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    f.wake();
    let store = &f.sup.store;
    let all = store.list_sessions().unwrap();
    let own = all.iter().find(|s| s.project == PROJECT).unwrap();
    let req: SendPromptRequest = serde_json::from_value(json!({"prompt": "cut off"})).unwrap();
    store.enqueue_prompt(&own.id, &req).unwrap();
    store.pop_next_queued_prompt(&own.id).unwrap();
    store.end_interrupted_prompts().unwrap();
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert_eq!(f.calls().len(), 2);
}

#[tokio::test]
async fn the_director_session_is_hidden() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    f.wake();
    assert_eq!(f.sup.store.list_sessions().unwrap().len(), 2);
    let (_, body) = f.http("GET", "/api/sessions", json!({})).await;
    assert_eq!(body["sessions"].as_array().unwrap().len(), 1);
    let (_, body) = f.http("GET", "/api/dashboard", json!({})).await;
    assert_eq!(body["sessions"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn director_turns_fire_no_loops() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let l = json!({"name": "l", "machine": hive_core::hostname(),
        "trigger": {"kind": "event", "event": "turn_finished"},
        "target": {"kind": "shell", "cmd": "true"}});
    let (code, body) = f.http("POST", "/api/loops", l).await;
    assert_eq!(code, 201, "{body}");
    f.sup.loops.attach(&f.sup);
    f.say(20);
    f.wake();
    let all = f.sup.store.list_sessions().unwrap();
    let own = all.iter().find(|s| s.project == PROJECT).unwrap();
    let runs = || {
        let boot = f.sup.events.boot_id().to_string();
        match f.sup.events.subscribe(Some(0), Some(&boot)).1 {
            Start::Replay(all) => all.iter().filter(|e| e.contains("\"loop_run_")).count(),
            Start::Resync => panic!("expected replay"),
        }
    };
    hived::loop_targets::fire(&f.sup, "turn_finished", &own.id);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(runs(), 0);
    hived::loop_targets::fire(&f.sup, "turn_finished", &f.sid);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(runs() > 0, "a turn of the user does");
}

#[tokio::test]
async fn director_project_name_is_reserved() {
    let f = fixture(json!({"mode": "learning"})).await;
    let body = json!({"project": PROJECT, "role": "chat", "worktree": ""});
    let (code, _) = f.http("POST", "/api/sessions", body).await;
    assert_eq!(code, 400);
    assert_eq!(f.sup.store.list_sessions().unwrap().len(), 1);
}

#[tokio::test]
async fn director_scans_deny_mcp_and_approvals() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let srv = json!({
        "name": "srv", "transport": "stdio", "command": "echo", "args": [],
        "env_keys": ["API_KEY"],
        "availability": {"roles": ["chat"], "clis": ["claude"]}
    });
    let (code, body) = f.http("POST", "/api/mcp/servers", srv).await;
    assert_eq!(code, 201, "{body}");
    let id = body["server"]["id"].as_str().unwrap();
    let (code, body) = f
        .http(
            "PUT",
            &format!("/api/mcp/servers/{id}/secrets"),
            json!({"API_KEY": "s3cr3t"}),
        )
        .await;
    assert_eq!(code, 200, "{body}");
    let rule = json!({"scope": "global", "category": "web", "value": "allow"});
    assert_eq!(f.http("PUT", "/api/permissions", rule).await.0, 200);

    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let call = &f.calls()[0];
    assert!(call.mcp_env.is_empty(), "MCP secrets must not reach Director");
    assert!(
        !call.mcp_config.as_deref().unwrap_or_default().contains("s3cr3t"),
        "MCP config must not contain secrets or servers: {:?}",
        call.mcp_config
    );
    for cat in ["edit", "shell", "web", "mcp"] {
        assert_eq!(call.perms.get(cat).map(String::as_str), Some("deny"), "{cat}");
    }
    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();
    let decision = f
        .sup
        .approvals
        .decide(&own, "WebFetch", json!({"url": "https://example.com"}), "plan");
    assert!(matches!(decision, Decision::Deny { .. }));
    let (_, body) = f.http("GET", "/api/approvals", json!({})).await;
    assert!(body["approvals"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn director_session_stays_hidden_everywhere() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let mut rec = Recorder::new(f.sup.store.clone(), f.sup.events.clone());
    f.say(20);
    *f.driver.exit_code.lock().unwrap() = 1;
    assert_eq!(f.wake(), Some(Outcome::Failed));
    rec.pump();

    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();
    assert!(
        f.sup.store.paused_prompt(&own.id).unwrap().is_none(),
        "failed Director turn must not leave its queue paused"
    );
    let inbox = Inbox::new(f.sup.store.clone(), f.sup.events.clone());
    assert!(
        inbox.list(Some("open"), Some("failure")).unwrap().is_empty(),
        "failed Director turn must not post a turn failure in Inbox"
    );
    let (_, act) = f.http("GET", "/api/activity", json!({})).await;
    let leaked = act["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["project"] == PROJECT || i["session_id"] == own.id);
    assert!(!leaked, "Director events leaked into activity: {act}");

    let (_, dash) = f.http("GET", "/api/dashboard", json!({})).await;
    assert!(
        dash["turn_activity"].get(&own.id).is_none(),
        "Director leaked into dashboard turn_activity"
    );
    assert_eq!(f.http("GET", &format!("/api/sessions/{}", own.id), json!({})).await.0, 404);
    assert_eq!(
        f.http("GET", &format!("/api/sessions/{}/messages", own.id), json!({})).await.0,
        404
    );
    assert_eq!(
        f.http(
            "POST",
            &format!("/api/sessions/{}/prompt", own.id),
            json!({"prompt": "hi"})
        )
        .await
        .0,
        404
    );
    let l = json!({"name": "l", "machine": hive_core::hostname(), "trigger": {"kind": "manual"},
        "target": {"kind": "existing", "session_id": own.id, "prompt": "hi"}});
    assert_eq!(f.http("POST", "/api/loops", l).await.0, 400);
}

#[tokio::test]
async fn usage_lift_ignores_director_session() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();
    let pause = json!({"action": "pause", "threshold_pct": 10});
    assert_eq!(f.http("PUT", "/api/providers/claude/usage-policy", pause).await.0, 200);
    apply(&f.sup, &[low("claude")]);
    let req: SendPromptRequest = serde_json::from_value(json!({"prompt": "held"})).unwrap();
    f.sup.submit_prompt(&own.id, &req).unwrap();
    f.sup.drain_session_queue(&own.id).unwrap();
    let notify = json!({"action": "notify", "threshold_pct": 10});
    assert_eq!(f.http("PUT", "/api/providers/claude/usage-policy", notify).await.0, 200);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(f.calls().len(), 1, "usage lift must not run Director turns");
}

#[tokio::test]
async fn proposal_decision_validates_and_commits_atomically() {
    let path = std::env::temp_dir().join(format!("hive-s8b-{}.db", uuid::Uuid::new_v4()));
    let driver = Arc::new(Scripted::default());
    let store = Arc::new(hived::store::Store::open(&path).unwrap());
    let sup = Arc::new(
        Supervisor::new(
            store,
            Arc::new(hived::incus::FakeRuntime::default()),
            hived::supervisor::RestartPolicy::default(),
        )
        .with_chat_driver(driver.clone()),
    );
    let sid = chat(&sup, "demo");
    let addr = serve(sup.clone()).await;
    let mut f = Fixture {
        runner: Runner::new(sup.clone()),
        sup,
        driver,
        sid,
        addr,
        now: unix_now(),
    };
    f.config(json!({"mode": "learning"})).await;
    f.propose(1);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
    let id = list_open(&f.sup.store).unwrap()[0].id.clone();

    let conn = rusqlite::Connection::open(&path).unwrap();
    // Refuse any status write so an invalid correction proves it validates first.
    conn.execute_batch(
        "CREATE TRIGGER no_touch BEFORE UPDATE ON director_proposals
         BEGIN SELECT RAISE(ABORT, 'touched'); END;",
    )
    .unwrap();
    let bad = json!({"meaning": "ok", "scope": "invalid"});
    let (code, _) = f.decide(&id, "correct", bad).await;
    assert_eq!(code, 400, "invalid scope must fail before touching proposal");
    conn.execute_batch("DROP TRIGGER no_touch;").unwrap();

    // Fail the reviewed_turns update to prove proposal + learning roll back together.
    conn.execute_batch(
        "CREATE TRIGGER fail_state BEFORE UPDATE ON director_state
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .unwrap();
    let (code, _) = f.decide(&id, "approve", json!({})).await;
    assert_eq!(code, 500);
    assert_eq!(list_open(&f.sup.store).unwrap().len(), 1);
    let (_, body) = f.http("GET", "/api/director/learnings", json!({})).await;
    assert!(body["learnings"].as_array().unwrap().is_empty());
    drop(conn);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn lessons_beat_open_proposals_and_parse_bounds_lengths() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let l = json!({"wording": "w", "meaning": "keep commits small", "scope": "global"});
    assert_eq!(f.http("POST", "/api/director/learnings", l).await.0, 201);

    let big_id = f.say_text(&"x".repeat(5000));
    f.say(19);
    let big_reply = json!({"proposals": [{
        "message_id": big_id, "wording": "not a quote",
        "meaning": "y".repeat(5000), "scope": "project:demo"
    }]});
    *f.driver.reply.lock().unwrap() = Some(big_reply.to_string());
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
    let p = &list_open(&f.sup.store).unwrap()[0];
    assert!(p.wording.chars().count() <= 1000, "wording must be bounded");
    assert!(p.meaning.chars().count() <= 1000, "meaning must be bounded");

    // Make 25 open proposals (~24 KB of meanings) so they exceed LESSONS_BYTES (20 KB).
    for _ in 0..25 {
        let mid = f.say_text("short");
        f.say(19);
        let r = json!({"proposals": [{
            "message_id": mid, "wording": "short",
            "meaning": "z".repeat(950), "scope": "global"
        }]});
        *f.driver.reply.lock().unwrap() = Some(r.to_string());
        assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
    }
    *f.driver.reply.lock().unwrap() = None;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert!(
        f.calls().last().unwrap().prompt.contains("keep commits small"),
        "approved lessons must not be evicted by open proposals"
    );
}

#[tokio::test]
async fn parse_ignores_braces_in_surrounding_prose() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let id = f.say_text("always run tests first");
    f.say(19);
    let reply = format!(
        "Checked {{project:demo}}:\n{}\nSummary {{done}}.",
        json!({"proposals": [{
            "message_id": id, "wording": "always run tests first",
            "meaning": "run tests first", "scope": "project:demo"
        }]})
    );
    *f.driver.reply.lock().unwrap() = Some(reply);
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
}

#[tokio::test]
async fn deleted_or_edited_loop_prompts_stay_excluded() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let l = json!({"name": "l", "machine": hive_core::hostname(), "trigger": {"kind": "manual"},
        "target": {"kind": "existing", "session_id": f.sid, "prompt": "check the build"}});
    let (code, body) = f.http("POST", "/api/loops", l).await;
    assert_eq!(code, 201, "{body}");
    let id = body["loop"]["id"].as_str().unwrap().to_string();
    assert!(f.http("POST", &format!("/api/loops/{id}/run"), json!({})).await.0 < 300);
    let started = std::time::Instant::now();
    while f.calls().is_empty() {
        assert!(started.elapsed().as_secs() < 5, "the loop never ran");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(f.http("DELETE", &format!("/api/loops/{id}"), json!({})).await.0, 204);
    f.say(19);
    assert_eq!(f.wake(), Some(Outcome::Waiting), "deleted loop prompt must stay excluded");
    // The founder manually sending the same text still counts as a founder message.
    f.say_text("check the build");
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
}

#[tokio::test]
async fn scan_prompt_includes_current_instructions() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert!(
        f.calls()[0].prompt.contains("You are the Director of Hive."),
        "built-in instructions should appear in the scan prompt"
    );
    let body = json!({"base_version": 0, "text": "Always keep answers to one line.\n"});
    let (code, resp) = f.http("POST", "/api/director/instructions", body).await;
    assert_eq!(code, 201, "{resp}");
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert!(
        f.calls()[1].prompt.contains("Always keep answers to one line."),
        "updated instructions should appear in the next scan prompt"
    );
}

#[tokio::test]
async fn percent_encoded_director_id_is_blocked_and_mode_forced() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();
    let enc = own.id.replace('-', "%2d");
    assert_ne!(enc, own.id);
    assert_eq!(f.http("GET", &format!("/api/sessions/{enc}"), json!({})).await.0, 404);
    assert_eq!(
        f.http(
            "POST",
            &format!("/api/sessions/{enc}/prompt"),
            json!({"prompt": "hi", "permission_mode": "full"})
        )
        .await
        .0,
        404
    );
    assert_eq!(
        f.http(
            "POST",
            &format!("/api/sessions/{enc}/handoff"),
            json!({"reason": "manual"})
        )
        .await
        .0,
        404
    );
    let req: SendPromptRequest =
        serde_json::from_value(json!({"prompt": "hi", "permission_mode": "full"})).unwrap();
    f.sup.submit_prompt(&own.id, &req).unwrap();
    f.sup.drain_session_queue(&own.id).unwrap();
    assert_eq!(f.calls().last().unwrap().mode.as_deref(), Some("plan"));
}

#[tokio::test]
async fn director_scans_disable_mcp_on_codex_and_pi() {
    let mut f = fixture(json!({"mode": "learning", "cli": "codex"})).await;
    let srv = json!({
        "name": "srv", "transport": "stdio", "command": "echo", "args": [],
        "env_keys": ["API_KEY"],
        "availability": {"roles": ["chat"], "clis": ["claude", "codex", "pi", "agy"]}
    });
    let (code, body) = f.http("POST", "/api/mcp/servers", srv).await;
    assert_eq!(code, 201, "{body}");
    let id = body["server"]["id"].as_str().unwrap();
    assert_eq!(
        f.http("PUT", &format!("/api/mcp/servers/{id}/secrets"), json!({"API_KEY": "s3cr3t"}))
            .await
            .0,
        200
    );

    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let codex = f.calls().last().unwrap().clone();
    assert!(codex.mcp_env.is_empty());
    assert!(
        codex.mcp_args.iter().any(|a| a == "mcp_servers.srv.enabled=false"),
        "codex must disable registered MCP servers: {:?}",
        codex.mcp_args
    );

    f.config(json!({"cli": "pi"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let pi = f.calls().last().unwrap().clone();
    assert!(pi.mcp_env.is_empty());
    assert!(
        pi.mcp_args.iter().any(|a| a == "--no-mcp"),
        "pi must disable MCP: {:?}",
        pi.mcp_args
    );
}

#[tokio::test]
async fn director_session_skips_handoffs_and_pending_docs() {
    let path = std::env::temp_dir().join(format!("hive-s8b-ho-{}.db", uuid::Uuid::new_v4()));
    let driver = Arc::new(Scripted::default());
    let store = Arc::new(hived::store::Store::open(&path).unwrap());
    let sup = Arc::new(
        Supervisor::new(
            store,
            Arc::new(hived::incus::FakeRuntime::default()),
            hived::supervisor::RestartPolicy::default(),
        )
        .with_chat_driver(driver.clone()),
    );
    let sid = chat(&sup, "demo");
    let addr = serve(sup.clone()).await;
    let mut f = Fixture {
        runner: Runner::new(sup.clone()),
        sup,
        driver,
        sid,
        addr,
        now: unix_now(),
    };
    f.config(json!({"mode": "learning", "cli": "claude"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS pending_handoffs (
           session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
           doc TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO pending_handoffs (session_id, doc) VALUES (?1, ?2)",
        rusqlite::params![&own.id, "INJECTED_HANDOFF_DOC"],
    )
    .unwrap();
    drop(conn);

    // Direct CLI switch on __director must not trigger before_switch or prepend pending_handoffs.
    let req: SendPromptRequest =
        serde_json::from_value(json!({"prompt": "scan", "cli": "codex"})).unwrap();
    f.sup.submit_prompt(&own.id, &req).unwrap();
    f.sup.drain_session_queue(&own.id).unwrap();
    let _ = std::fs::remove_file(&path);
    let calls = f.calls();
    assert_eq!(calls.len(), 2, "must not insert an extra handoff turn on __director");
    assert_eq!(calls[1].cli, "codex");
    assert!(
        !calls[1].prompt.contains("INJECTED_HANDOFF_DOC"),
        "pending_handoffs must not be prepended to __director turns"
    );
}

#[tokio::test]
async fn director_events_stay_off_ws_and_skip_auto_sleep() {
    use futures_util::StreamExt;
    let mut f = fixture(json!({"mode": "learning"})).await;
    let url = format!("ws://{}/api/ws/events?since=0", f.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    // Drain initial hello/replay frames.
    while let Ok(Some(_)) =
        tokio::time::timeout(std::time::Duration::from_millis(50), ws.next()).await
    {}

    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    let own = f
        .sup
        .store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.project == PROJECT)
        .unwrap();

    let mut received = Vec::new();
    while let Ok(Some(Ok(msg))) =
        tokio::time::timeout(std::time::Duration::from_millis(100), ws.next()).await
    {
        if let tokio_tungstenite::tungstenite::Message::Text(t) = msg {
            received.push(t.to_string());
        }
    }
    assert!(
        !received.iter().any(|t| t.contains(&own.id) || t.contains("[Director scan]")),
        "WS leaked __director events: {received:?}"
    );

    // Auto-sleep must not put __director to sleep.
    let _ = f.sup.sleep_idle_tick_at(unix_now() + 86_400).unwrap();
    let after = f.sup.store.get_session(&own.id).unwrap().unwrap();
    assert_ne!(after.status, hived::store::SessionStatus::Sleeping);
}

#[tokio::test]
async fn director_scans_redact_secrets_before_sending() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    let id = f.say_text(&format!("use token {secret} for staging"));
    f.say(19);
    let reply = json!({"proposals": [{
        "message_id": id,
        "wording": "not an exact quote",
        "meaning": "use staging token",
        "scope": "project:demo"
    }]});
    *f.driver.reply.lock().unwrap() = Some(reply.to_string());
    assert_eq!(f.wake(), Some(Outcome::Scanned(1)));
    assert!(
        !f.calls()[0].prompt.contains(secret),
        "secret must be redacted from scan prompt"
    );
    let p = &list_open(&f.sup.store).unwrap()[0];
    assert!(
        !p.wording.contains(secret),
        "secret must not be copied into proposal wording"
    );
}

#[tokio::test]
async fn scan_prompt_keeps_long_instructions_past_4000_chars() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    let long = format!("{}## Learned from the user\n- PROMOTED_TAIL_RULE\n", "a".repeat(4500));
    let body = json!({"base_version": 0, "text": long});
    assert_eq!(f.http("POST", "/api/director/instructions", body).await.0, 201);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    assert!(
        f.calls()[0].prompt.contains("PROMOTED_TAIL_RULE"),
        "long instructions past 4000 chars must not drop promoted rules"
    );
}

fn failures(f: &Fixture) -> Vec<hived::inbox::InboxItem> {
    let inbox = Inbox::new(f.sup.store.clone(), f.sup.events.clone());
    inbox.list(Some("open"), Some("failure")).unwrap()
}

#[tokio::test]
async fn a_stored_agy_cli_runs_no_scan_and_reports_once() {
    let mut f = fixture_stored(json!({"mode": "learning", "cli": "agy", "fallback_cli": "claude"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::NoCli));
    assert_eq!(f.wake(), Some(Outcome::NoCli));
    assert!(f.calls().is_empty());
    let items = failures(&f);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].source, "director");

    // The messages wait for a CLI that may scan.
    f.config(json!({"cli": "codex"})).await;
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
}

#[tokio::test]
async fn a_stored_agy_fallback_never_runs() {
    let mut f = fixture_stored(json!({"mode": "learning", "cli": "claude", "fallback_cli": "agy"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)), "the main CLI still runs");
    assert!(failures(&f).is_empty());
    let p = json!({"action": "pause", "threshold_pct": 10});
    assert_eq!(f.http("PUT", "/api/providers/claude/usage-policy", p).await.0, 200);
    apply(&f.sup, &[low("claude")]);
    f.say(20);
    let before = failures(&f).len();
    assert_eq!(f.wake(), Some(Outcome::NoCli));
    assert_eq!(f.wake(), Some(Outcome::NoCli));
    assert_eq!(f.calls().len(), 1);
    assert_eq!(failures(&f).len(), before + 1);
}

#[tokio::test]
async fn a_usage_paused_stored_agy_still_reports_no_cli() {
    for config in [
        json!({"mode": "learning", "cli": "agy"}),
        json!({"mode": "learning", "cli": "agy", "fallback_cli": "claude"}),
    ] {
        let mut f = fixture_stored(config).await;
        let p = json!({"action": "pause", "threshold_pct": 10});
        assert_eq!(f.http("PUT", "/api/providers/agy/usage-policy", p).await.0, 200);
        apply(&f.sup, &[low("agy")]);
        f.say(20);
        assert_eq!(f.wake(), Some(Outcome::NoCli));
        assert!(f.calls().is_empty());
        assert_eq!(failures(&f).len(), 1);
    }

    let mut f = fixture_stored(json!({"mode": "learning", "cli": "claude", "fallback_cli": "agy"})).await;
    for cli in ["claude", "agy"] {
        let p = json!({"action": "pause", "threshold_pct": 10});
        assert_eq!(f.http("PUT", &format!("/api/providers/{cli}/usage-policy"), p).await.0, 200);
    }
    apply(&f.sup, &[low("claude"), low("agy")]);
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::NoCli));
    assert!(f.calls().is_empty());
    assert_eq!(failures(&f).len(), 1);
}

#[tokio::test]
async fn each_scan_runs_in_its_own_empty_folder_that_is_removed_after() {
    let mut f = fixture(json!({"mode": "learning"})).await;
    f.say(20);
    assert_eq!(f.wake(), Some(Outcome::Scanned(0)));
    f.say(20);
    *f.driver.exit_code.lock().unwrap() = 1;
    assert_eq!(f.wake(), Some(Outcome::Failed));
    let calls = f.calls();
    assert_eq!(calls.len(), 2);
    for c in &calls {
        assert!(c.folder.is_absolute(), "{:?}", c.folder);
        assert_eq!(c.files, Some(0), "the folder exists and is empty");
        assert!(!c.folder.ancestors().any(|d| d.join(".git").exists()), "no repo");
        assert!(!c.folder.exists(), "removed after the scan");
    }
    assert_ne!(calls[0].folder, calls[1].folder);
}
