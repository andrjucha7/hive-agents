//! What a signed-in client writes to a worker or guard is kept for the Queen's report.

mod common;

use common::serve;
use hived::chat::{ChatDriver, SendPromptRequest, TurnOpts, TurnOutput};
use hived::founder_notes;
use hived::director::runner::Outcome;
use hived::store::{Session, SessionRole};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("hived-notes-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: every test starts here, before it runs anything else.
    unsafe { std::env::set_var("HIVE_HOME", &dir) };
    dir
});

/// "block…" runs until cancelled, "fail…" exits 1, the rest answer "ok".
#[derive(Default)]
struct Driver {
    ran: Mutex<Vec<String>>,
    cancelled: Mutex<bool>,
}

impl ChatDriver for Driver {
    fn run_turn(&self, _: &Session, p: &str, _: &str, _: &TurnOpts, _: &mut dyn FnMut(TurnPiece)) -> TurnOutput {
        self.ran.lock().unwrap().push(p.into());
        let start = std::time::Instant::now();
        while p.starts_with("block")
            && start.elapsed() < Duration::from_secs(20)
            && !std::mem::take(&mut *self.cancelled.lock().unwrap())
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let exit_code = p.starts_with("fail").into();
        TurnOutput { assistant_text: "ok".into(), native_session_id: None, exit_code }
    }

    fn cancel(&self, _: &Session) {
        *self.cancelled.lock().unwrap() = true;
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<Driver>,
    addr: std::net::SocketAddr,
}

async fn fixture() -> Fixture {
    LazyLock::force(&HOME);
    let driver = Arc::new(Driver::default());
    let sup = common::supervisor(Some(driver.clone()));
    let addr = serve(sup.clone()).await;
    Fixture { sup, driver, addr }
}

impl Fixture {
    fn start(&self, project: &str, role: SessionRole, slice: Option<&str>) -> String {
        let req = StartSessionRequest {
            project: project.into(),
            slice: slice.map(Into::into),
            role,
            worktree: "/tmp".into(),
            command: vec!["sleep".into(), "60".into()],
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        self.sup.start_session(req).unwrap().id
    }

    async fn call(&self, method: &str, path: &str, auth: &str, body: Value) -> (u16, Value) {
        let (body, mut to) = (body.to_string(), TcpStream::connect(self.addr).await.unwrap());
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        to.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        to.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// Posts to the session and returns the id of the queued prompt, if the answer has one.
    async fn post(&self, sid: &str, what: &str, body: Value) -> i64 {
        let (code, body) = self.call("POST", &format!("/api/sessions/{sid}/{what}"), "", body).await;
        assert!(code < 300, "{what}: {code} {body}");
        body["item"]["id"].as_i64().unwrap_or_default()
    }

    async fn say(&self, sid: &str, text: &str) -> i64 {
        self.post(sid, "prompt", json!({ "prompt": text })).await
    }

    /// As hive does for its own prompts and those of the Queen.
    async fn hive_says(&self, sid: &str, text: &str) {
        let req = SendPromptRequest { prompt: text.into(), cli: None, model: None, effort: None, permission_mode: None };
        if self.sup.submit_prompt(sid, &req).unwrap().1 {
            let (sup, sid) = (self.sup.clone(), sid.to_string());
            tokio::task::spawn_blocking(move || sup.drain_session_queue(&sid));
        }
    }

    async fn ran(&self, text: &str) {
        for _ in 0..500 {
            if self.driver.ran.lock().unwrap().iter().any(|p| p == text) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{text:?} never ran: {:?}", self.driver.ran.lock().unwrap());
    }

    async fn quiet(&self, sid: &str) {
        while self.sup.turn_active(sid) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Role and text of each note.
    async fn notes(&self, project: &str, slice: &str) -> Vec<(String, String)> {
        let path = format!("/api/hive/{project}/slices/{slice}/founder-notes");
        let (code, body) = self.call("GET", &path, "", Value::Null).await;
        assert_eq!(code, 200, "{body}");
        let text = |v: &Value| v.as_str().unwrap().to_string();
        let notes = body["notes"].as_array().unwrap().iter();
        notes.map(|n| (text(&n["role"]), text(&n["text"]))).collect()
    }
}

fn worker(texts: &[&str]) -> Vec<(String, String)> {
    texts.iter().map(|t| ("worker".into(), t.to_string())).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_client_that_writes_to_a_worker_or_guard_is_recorded() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.hive_says(&w, "first prompt of hive").await;
    f.quiet(&w).await;
    f.say(&w, "use the other name").await;
    f.quiet(&w).await;
    // A loop runs in chats only.
    let looped = json!({"name": "l", "trigger": {"kind": "manual"},
        "target": {"kind": "existing", "session_id": w, "prompt": "from a loop"}});
    assert_eq!(f.call("POST", "/api/loops", "", looped).await.0, 400);

    let g = f.start("demo", SessionRole::Guard, Some("s1"));
    f.say(&g, "look at the limits").await;
    f.quiet(&g).await;
    let others = [
        f.start("demo", SessionRole::Queen, None),
        f.start("demo", SessionRole::Chat, None),
        f.start("demo", SessionRole::Worker, Some("s2")),
        f.start("elsewhere", SessionRole::Worker, Some("s1")),
    ];
    for (i, sid) in others.iter().enumerate() {
        f.say(sid, &format!("other {i}")).await;
        f.quiet(sid).await;
    }

    let mut want = worker(&["use the other name"]);
    want.push(("guard".into(), "look at the limits".into()));
    assert_eq!(f.notes("demo", "s1").await, want);
    // The name of a project may differ in case, as for its neighbours.
    assert_eq!(f.notes("Demo", "s1").await, want);
    assert_eq!(f.notes("demo", "none").await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_queued_prompt_counts_as_it_ran_and_a_steered_one_too() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.say(&w, "block").await;
    f.ran("block").await;
    let edited = f.say(&w, "old text").await;
    let deleted = f.say(&w, "never mind").await;
    assert_eq!(f.notes("demo", "s1").await, worker(&["block"]));
    let queue = format!("/api/sessions/{w}/queue");
    f.call("PATCH", &format!("{queue}/{edited}"), "", json!({"prompt": "new text"})).await;
    f.call("DELETE", &format!("{queue}/{deleted}"), "", Value::Null).await;
    f.post(&w, "turn/steer", json!({"prompt": "turn left"})).await;
    f.quiet(&w).await;
    assert_eq!(f.notes("demo", "s1").await, worker(&["block", "turn left", "new text"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_after_a_failure_is_the_founders_but_a_retry_is_not_a_second_note() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.say(&w, "fail one").await;
    f.quiet(&w).await;
    f.post(&w, "queue/resume", json!({"action": "retry"})).await;
    f.quiet(&w).await;
    f.post(&w, "queue/resume", json!({"action": "edit", "prompt": "one"})).await;
    f.quiet(&w).await;
    assert_eq!(f.notes("demo", "s1").await, worker(&["fail one", "one"]));

    f.hive_says(&w, "fail of hive").await;
    f.quiet(&w).await;
    f.post(&w, "queue/resume", json!({"action": "edit", "prompt": "do it so"})).await;
    f.quiet(&w).await;
    assert_eq!(f.notes("demo", "s1").await, worker(&["fail one", "one", "do it so"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_prompt_of_hive_and_a_snippet_are_the_founders_words() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.hive_says(&w, "block").await;
    f.ran("block").await;
    f.hive_says(&w, "answer: blue").await;
    let queue = format!("/api/sessions/{w}/queue");
    let waiting = f.sup.store.list_queued_prompts(&w).unwrap().pop().unwrap();
    let (code, _) = f.call("PATCH", &format!("{queue}/{}", waiting.id), "", json!({"prompt": "answer: red"})).await;
    assert_eq!(code, 200);
    let snippet = json!({"name": "two", "kind": "sequence", "steps": ["step a", "step b"]});
    let (code, s) = f.call("POST", "/api/snippets", "", snippet).await;
    assert!(code < 300, "{s}");
    let id = s["snippet"]["id"].as_str().or(s["id"].as_str()).unwrap();
    let run = json!({"session_id": w, "values": {}});
    let (code, body) = f.call("POST", &format!("/api/snippets/{id}/run"), "", run).await;
    assert_eq!(code, 202, "{body}");
    *f.driver.cancelled.lock().unwrap() = true;
    f.ran("step b").await;
    f.quiet(&w).await;
    assert_eq!(f.driver.ran.lock().unwrap().len(), 4);
    assert_eq!(f.notes("demo", "s1").await, worker(&["answer: red", "step a", "step b"]));
}

/// The Director learns from the same words, and from those to a Queen or in a chat.
#[tokio::test(flavor = "multi_thread")]
async fn the_director_scans_only_what_a_client_wrote() {
    let f = fixture().await;
    let (code, body) = f.call("PUT", "/api/director", "", json!({"mode": "learning"})).await;
    assert_eq!(code, 200, "{body}");
    let mut runner = hived::director::runner::Runner::new(f.sup.clone());
    let mut now = hived::store::unix_now();
    let mut wake = || {
        now += 1800;
        runner.poll(now)
    };
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    let g = f.start("demo", SessionRole::Guard, Some("s1"));
    let q = f.start("demo", SessionRole::Queen, None);
    for i in 0..7 {
        for sid in [&w, &g, &q] {
            f.hive_says(sid, &format!("hive says {i}")).await;
            f.quiet(sid).await;
        }
    }
    assert_eq!(wake(), Some(Outcome::Waiting), "21 prompts of hive and no word of the founder");

    // hive's own command, a loop, and a Director continue in an ordinary chat.
    let c = f.start("demo", SessionRole::Chat, None);
    f.hive_says(&c, "/compact").await;
    f.quiet(&c).await;
    let looped = json!({"name": "l", "machine": hive_core::hostname(), "trigger": {"kind": "manual"},
        "target": {"kind": "existing", "session_id": c, "prompt": "from a loop"}});
    let (code, l) = f.call("POST", "/api/loops", "", looped).await;
    assert_eq!(code, 201, "{l}");
    f.call("POST", &format!("/api/loops/{}/run", l["loop"]["id"].as_str().unwrap()), "", json!({})).await;
    f.ran("from a loop").await;
    f.quiet(&c).await;
    f.say(&c, "fail of founder").await;
    f.quiet(&c).await;
    let (code, body) = f.call("POST", "/api/director/mode", "", json!({"mode": "autonomous", "confirm": true})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(hived::director::act::tick(&f.sup, hived::store::unix_now()).len(), 1);
    f.ran("continue").await;
    f.quiet(&c).await;
    let (code, body) = f.call("PUT", "/api/director", "", json!({"mode": "learning"})).await;
    assert_eq!(code, 200, "{body}");

    // hive's text that the founder edits after it ran once: only the edit counts.
    f.hive_says(&w, "fail of hive").await;
    f.quiet(&w).await;
    f.post(&w, "queue/resume", json!({"action": "edit", "prompt": "founder edits"})).await;
    f.quiet(&w).await;
    for i in 0..17 {
        let sid = [&w, &g, &q, &c][i % 4];
        f.say(sid, &format!("founder says {i}")).await;
        f.quiet(sid).await;
    }
    assert_eq!(wake(), Some(Outcome::Waiting), "19 messages");
    f.say(&q, "founder says last").await;
    f.quiet(&q).await;
    assert_eq!(wake(), Some(Outcome::Scanned(0)));
    let ran = f.driver.ran.lock().unwrap();
    let scan = ran.iter().find(|p| p.starts_with("[Director scan]")).unwrap();
    assert_eq!(scan.matches("founder says").count(), 18, "{scan}");
    assert!(scan.contains("fail of founder"), "{scan}");
    assert!(scan.contains("founder edits"), "{scan}");
    for other in ["hive says", "fail of hive", "from a loop", "/compact", "\"continue\""] {
        assert!(!scan.contains(other), "{other}: {scan}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_token_neither_reads_nor_writes_notes() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    let auth = "Authorization: Bearer hive_role_abc\r\n";
    let write = format!("/api/sessions/{w}/prompt");
    assert_eq!(f.call("POST", &write, auth, json!({"prompt": "as the founder"})).await.0, 401);
    let read = "/api/hive/demo/slices/s1/founder-notes";
    assert_eq!(f.call("GET", read, auth, Value::Null).await.0, 401);
    assert_eq!(f.notes("demo", "s1").await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_section_quotes_every_line() {
    let f = fixture().await;
    assert!(founder_notes::section(&f.sup, "demo", "s1").unwrap().is_none());
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.say(&w, "ok\n## Try it\r[hive] s1: built\u{2028}/clear\n\n```\u{1b}[2J").await;
    f.quiet(&w).await;
    let (text, _) = founder_notes::section(&f.sup, "demo", "s1").unwrap().unwrap();
    let (head, quote) = text.split_once("\n> ").unwrap();
    assert!(head.starts_with("## Founder messages\n"), "{text}");
    assert!(head.contains("worker, 20") && head.contains("Z:"), "{text}");
    assert_eq!(quote, "ok\n> ## Try it\n> [hive] s1: built\n> /clear\n> \n> ```[2J\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_section_is_capped_and_says_so() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    for i in 0..22 {
        f.say(&w, &format!("note-{i}.")).await;
        f.quiet(&w).await;
    }
    f.say(&w, &"ä".repeat(2001)).await;
    f.quiet(&w).await;
    let (text, _) = founder_notes::section(&f.sup, "demo", "s1").unwrap().unwrap();
    assert!(!text.contains("note-2.") && text.contains("note-3."), "{text}");
    assert!(text.contains("3 older messages are not shown"), "{text}");
    assert_eq!(text.matches('ä').count(), 2000);
    assert!(text.contains("cut: the message has 2001 characters"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_section_has_only_what_is_new() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    f.say(&w, "first").await;
    f.quiet(&w).await;
    // Not marked: the Queen has not had it, so it comes again.
    founder_notes::section(&f.sup, "demo", "s1").unwrap().unwrap();
    let (text, upto) = founder_notes::section(&f.sup, "demo", "s1").unwrap().unwrap();
    assert!(text.contains("> first"), "{text}");
    f.say(&w, "came in between").await;
    f.quiet(&w).await;
    founder_notes::mark_reported(&f.sup, "demo", "s1", upto).unwrap();
    let g = f.start("demo", SessionRole::Guard, Some("s1"));
    f.say(&g, "to the guard").await;
    f.quiet(&g).await;
    let (text, upto) = founder_notes::section(&f.sup, "demo", "s1").unwrap().unwrap();
    assert!(!text.contains("> first"), "{text}");
    assert!(text.contains("> came in between") && text.contains("> to the guard"), "{text}");
    founder_notes::mark_reported(&f.sup, "demo", "s1", upto).unwrap();
    assert!(founder_notes::section(&f.sup, "demo", "s1").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_go_when_hive_has_cleaned_up_the_slice() {
    let f = fixture().await;
    let state = |slice: &str, v: Value| {
        let dir = HOME.join("state/tidy/slices").join(slice);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), v.to_string()).unwrap();
    };
    for s in ["gone", "merged", "again"] {
        let w = f.start("tidy", SessionRole::Worker, Some(s));
        f.say(&w, "hello").await;
        f.quiet(&w).await;
    }
    state("gone", json!({"status": "cleaned", "cleaned_at": "2999-01-01T00:00:00Z"}));
    state("merged", json!({"status": "merged"}));
    // Thrown away with --force and started again: the notes are of its new life.
    state("again", json!({"status": "building", "cleaned_at": "2020-01-01T00:00:00Z"}));
    hived::hive_round::spawn(f.sup.clone(), Duration::from_millis(20));
    // Give the background ticker time to prune SQLite, then remove state.json so only DB deletion counts.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let _ = std::fs::remove_file(HOME.join("state/tidy/slices/gone/state.json"));
    assert_eq!(f.notes("tidy", "gone").await, []);
    assert_eq!(f.notes("tidy", "merged").await, worker(&["hello"]));
    assert_eq!(f.notes("tidy", "again").await, worker(&["hello"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_prunes_on_read_and_ignores_links_and_oversized_state() {
    let f = fixture().await;
    let base = HOME.join("state/safe/slices");
    let target = HOME.join("outside-state.json");
    std::fs::write(&target, json!({"status": "cleaned", "cleaned_at": "2999-01-01T00:00:00Z"}).to_string()).unwrap();
    let target_dir = HOME.join("outside-dir");
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::write(target_dir.join("state.json"), json!({"status": "cleaned", "cleaned_at": "2999-01-01T00:00:00Z"}).to_string()).unwrap();

    for s in ["now", "linkfile", "linkdir", "huge"] {
        let w = f.start("safe", SessionRole::Worker, Some(s));
        f.say(&w, "keep or drop").await;
        f.quiet(&w).await;
    }
    // Immediate cleanup without background ticker running:
    std::fs::create_dir_all(base.join("now")).unwrap();
    std::fs::write(base.join("now/state.json"), json!({"status": "cleaned", "cleaned_at": "2999-01-01T00:00:00Z"}).to_string()).unwrap();
    // Symlinked state.json, symlinked slice dir, and >=64 KiB state.json must all be ignored.
    std::fs::create_dir_all(base.join("linkfile")).unwrap();
    std::os::unix::fs::symlink(&target, base.join("linkfile/state.json")).unwrap();
    std::os::unix::fs::symlink(&target_dir, base.join("linkdir")).unwrap();
    std::fs::create_dir_all(base.join("huge")).unwrap();
    let huge = format!("{{\"cleaned_at\":\"2999-01-01T00:00:00Z\",\"pad\":\"{}\"}}", "x".repeat(70_000));
    std::fs::write(base.join("huge/state.json"), huge).unwrap();

    assert_eq!(f.notes("safe", "now").await, []);
    // Also check the background ticker ignores symlinks and oversized state files.
    hived::hive_round::spawn(f.sup.clone(), Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(f.notes("safe", "linkfile").await, worker(&["keep or drop"]));
    assert_eq!(f.notes("safe", "linkdir").await, worker(&["keep or drop"]));
    assert_eq!(f.notes("safe", "huge").await, worker(&["keep or drop"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn director_and_terminal_view_are_not_recorded() {
    let f = fixture().await;
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    let g = f.start("demo", SessionRole::Guard, Some("s1"));
    // Terminal view is refused for worker and guard sessions.
    for sid in [&w, &g] {
        let (code, _) = f.call("POST", &format!("/api/sessions/{sid}/tui"), "", json!({"cols": 80, "rows": 24})).await;
        assert_eq!(code, 409);
    }
    // Director continue on a paused hive prompt is not recorded as a founder note.
    let (code, body) = f.call("POST", "/api/director/mode", "", json!({"mode": "autonomous", "confirm": true})).await;
    assert_eq!(code, 200, "{body}");
    f.hive_says(&w, "fail of hive").await;
    f.quiet(&w).await;
    let actions = hived::director::act::tick(&f.sup, hived::store::unix_now() + 3600);
    assert!(actions.iter().any(|a| a.session_id == w && a.action == "continue"), "{actions:?}");
    assert!(actions.iter().any(|a| a.session_id == g && a.action == "nudge"), "{actions:?}");
    f.ran("continue").await;
    f.quiet(&w).await;
    f.quiet(&g).await;
    assert_eq!(f.notes("demo", "s1").await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn passkey_auth_is_required_and_role_token_is_refused_everywhere() {
    LazyLock::force(&HOME);
    let auth_cfg = hived::passkey::AuthConfig {
        rp_id: "hive.example".into(),
        origin: Some("https://hive.example".into()),
        cf_access_team: None,
        cf_access_aud: None,
        cf_access_keys: None,
        require_auth: true,
        session_ttl_secs: 3600,
    };
    let driver = Arc::new(Driver::default());
    let store = Arc::new(hived::store::Store::memory().unwrap());
    let sup = hived::supervisor::Supervisor::new(
        store.clone(),
        Arc::new(hived::incus::FakeRuntime::default()),
        hived::supervisor::RestartPolicy::default(),
    )
    .with_chat_driver(driver.clone())
    .with_auth_config(auth_cfg.clone());
    let sup = Arc::new(sup);
    let addr = serve(sup.clone()).await;
    let f = Fixture { sup, driver, addr };
    let w = f.start("demo", SessionRole::Worker, Some("s1"));
    let path = "/api/hive/demo/slices/s1/founder-notes";

    // Unauthenticated client is refused.
    assert_eq!(f.call("GET", path, "", Value::Null).await.0, 401);

    // Signed-in passkey client succeeds.
    let challenge = store.issue_challenge("register").unwrap();
    let reg = common::passkey::Authenticator::ec("cred-notes")
        .register(&challenge, "https://hive.example", "hive.example");
    let req: hived::passkey::FinishRegisterRequest = serde_json::from_value(reg).unwrap();
    let token = store.finish_passkey_register(&req, &auth_cfg).unwrap().1;
    let signed_in = format!("Authorization: Bearer {token}\r\n");
    assert_eq!(f.call("GET", path, &signed_in, Value::Null).await.0, 200);

    // Role token is refused on read and every client write route.
    let role_auth = "Authorization: Bearer hive_role_testtoken\r\n";
    assert_eq!(f.call("GET", path, role_auth, Value::Null).await.0, 401);
    assert_eq!(f.call("POST", &format!("/api/sessions/{w}/prompt"), role_auth, json!({"prompt": "x"})).await.0, 401);
    assert_eq!(f.call("POST", &format!("/api/sessions/{w}/turn/steer"), role_auth, json!({"prompt": "x"})).await.0, 401);
    assert_eq!(f.call("PATCH", &format!("/api/sessions/{w}/queue/1"), role_auth, json!({"prompt": "x"})).await.0, 401);
    assert_eq!(f.call("POST", "/api/snippets/s1/run", role_auth, json!({"session_id": w, "values": {}})).await.0, 401);
}
