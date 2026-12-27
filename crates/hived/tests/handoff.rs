//! M6 S5b: a handoff turn writes a document, and the next turn starts a fresh
//! CLI session from it.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::events::Start;
use hived::providers::usage::{UsageEntry, UsageStatus, UsageWindow};
use hived::providers::usage_policy;
use hived::store::{Session, SessionRole, unix_now};
use hived::stream::{TurnPiece, TurnUsage};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One turn as the CLI saw it.
#[derive(Debug, Clone)]
struct Ran {
    prompt: String,
    cli: String,
    model: Option<String>,
    permission_mode: Option<String>,
    native: Option<String>,
}

/// Answers a handoff turn with `doc` (or fails it when None), "fail…" with exit 1
/// and the rest with "ok". Every claude turn reports a native session.
struct ScriptedDriver {
    ran: Mutex<Vec<Ran>>,
    doc: Mutex<Option<String>>,
    /// If set, handoff turns emit this text, wait until cancelled, and return `exit`.
    block_handoff: Mutex<Option<(String, i32)>>,
    /// If set, prompts starting with "hold" wait until released.
    block_prompt: Mutex<bool>,
    /// If set, handoff turns report this usage.
    handoff_usage: Mutex<Option<TurnUsage>>,
    /// If set, failed handoff turns return this error text.
    fail_text: Mutex<String>,
    cancelled: Mutex<bool>,
    wake: Condvar,
}

impl ChatDriver for ScriptedDriver {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let idx = {
            let mut ran = self.ran.lock().unwrap();
            ran.push(Ran {
                prompt: prompt.into(),
                cli: cli.into(),
                model: opts.model.clone(),
                permission_mode: opts.permission_mode.clone(),
                native: session.native_session_id.clone(),
            });
            ran.len()
        };
        if prompt.starts_with("hold") && *self.block_prompt.lock().unwrap() {
            let mut c = self.cancelled.lock().unwrap();
            while !*c {
                let (g, t) = self.wake.wait_timeout(c, Duration::from_secs(10)).unwrap();
                c = g;
                if t.timed_out() {
                    break;
                }
            }
            return TurnOutput {
                assistant_text: "ok".into(),
                native_session_id: Some(format!("native-{idx}")),
                exit_code: 0,
            };
        }
        if is_handoff(prompt) {
            if let Some((stream, exit_code)) = self.block_handoff.lock().unwrap().take() {
                emit(TurnPiece::Text(stream.clone()));
                emit(TurnPiece::Flush);
                let mut c = self.cancelled.lock().unwrap();
                while !*c {
                    let (g, t) = self.wake.wait_timeout(c, Duration::from_secs(10)).unwrap();
                    c = g;
                    if t.timed_out() {
                        break;
                    }
                }
                return TurnOutput {
                    assistant_text: stream,
                    native_session_id: None,
                    exit_code,
                };
            }
            if let Some(u) = self.handoff_usage.lock().unwrap().take() {
                emit(TurnPiece::Usage(u));
            }
        }
        let doc = self.doc.lock().unwrap().clone();
        let (text, exit_code) = match doc {
            Some(d) if is_handoff(prompt) => {
                emit(TurnPiece::Text(d.clone()));
                emit(TurnPiece::Flush);
                (d, 0)
            }
            None if is_handoff(prompt) => (self.fail_text.lock().unwrap().clone(), 1),
            _ if prompt.starts_with("fail") => ("boom".into(), 1),
            _ => ("ok".into(), 0),
        };
        TurnOutput {
            assistant_text: text,
            native_session_id: Some(format!("native-{idx}")),
            exit_code,
        }
    }

    fn cancel(&self, _session: &Session) {
        *self.cancelled.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

fn is_handoff(prompt: &str) -> bool {
    prompt.contains("Write a handoff document")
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
        let dir = std::env::temp_dir().join(format!("hived-handoff-{}", std::process::id()));
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("HIVE_HOME", dir) };
    });
    let driver = Arc::new(ScriptedDriver {
        ran: Mutex::default(),
        doc: Mutex::new(Some("# Where we are".into())),
        block_handoff: Mutex::default(),
        block_prompt: Mutex::default(),
        handoff_usage: Mutex::default(),
        fail_text: Mutex::new("claude is out of credit".into()),
        cancelled: Mutex::default(),
        wake: Condvar::new(),
    });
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
            model: Some("opus".into()),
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

    async fn post(&self, what: &str, body: Value) -> (u16, Value) {
        let path = format!("/api/sessions/{}/{what}", self.sid);
        self.http("POST", &path, body).await
    }

    /// Sends a prompt and waits until the queue is empty or paused.
    async fn prompt(&self, body: Value) {
        let (code, answer) = self.post("prompt", body).await;
        assert_eq!(code, 202, "{answer}");
        self.settle().await;
    }

    async fn handoff(&self, body: Value) {
        let (code, answer) = self.post("handoff", body).await;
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

    fn ran(&self) -> Vec<Ran> {
        self.driver.ran.lock().unwrap().clone()
    }

    fn clis(&self) -> Vec<String> {
        self.ran().into_iter().map(|r| r.cli).collect()
    }

    fn session(&self) -> Session {
        self.sup.store.get_session(&self.sid).unwrap().unwrap()
    }

    fn messages(&self, kind: &str) -> Vec<hived::chat::ChatMessage> {
        let all = self.sup.store.list_chat_messages(&self.sid).unwrap();
        all.into_iter().filter(|m| m.kind == kind).collect()
    }

    async fn paused(&self) -> Value {
        let path = format!("/api/sessions/{}/messages", self.sid);
        self.http("GET", &path, json!({})).await.1["paused"].clone()
    }

    async fn on_cli_switch(&self, on: bool) {
        let body = json!({ "on_cli_switch": on });
        let (code, answer) = self.http("PUT", "/api/settings/context", body).await;
        assert_eq!(code, 200, "{answer}");
    }
}

#[tokio::test]
async fn handoff_turn_stores_doc_and_clears_native_id() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    assert_eq!(f.session().native_session_id.as_deref(), Some("native-1"));

    let body =
        json!({"to_cli": "codex", "model": "gpt-6-sol", "effort": "high", "reason": "review"});
    f.handoff(body).await;

    // The turn resumed the current CLI session with the saved template.
    let turn = f.ran().pop().unwrap();
    assert_eq!(turn.cli, "claude");
    assert_eq!(turn.model.as_deref(), Some("opus"));
    assert_eq!(turn.native.as_deref(), Some("native-1"));
    assert!(is_handoff(&turn.prompt));

    let docs = f.messages("handoff");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].content, "# Where we are");
    let meta = docs[0].meta.clone().unwrap();
    assert_eq!(meta["from_cli"], "claude");
    assert_eq!(meta["to_cli"], "codex");
    assert_eq!(meta["reason"], "review");
    let path = std::path::PathBuf::from(meta["path"].as_str().unwrap());
    let dir = hive_core::hive_home().join("handoffs").join(&f.sid);
    assert_eq!(path.parent().unwrap(), dir);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Where we are");

    let s = f.session();
    assert_eq!(s.native_session_id, None);
    assert_eq!(s.cli.as_deref(), Some("codex"));
    assert_eq!(s.model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(s.effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn handoff_uses_the_saved_template_and_instructions() {
    let f = fixture().await;
    let body = json!({"template": "Write a handoff document in German.", "instructions": "Name the open PRs."});
    f.http("PUT", "/api/settings/context", body).await;
    f.prompt(json!({"prompt": "one"})).await;
    f.handoff(json!({"reason": "review"})).await;
    let prompt = f.ran().pop().unwrap().prompt;
    assert!(prompt.contains("Write a handoff document in German."));
    assert!(prompt.contains("Name the open PRs."));
    // Without a target the session keeps its CLI and model.
    assert_eq!(f.session().cli.as_deref(), Some("claude"));
    assert_eq!(f.session().model.as_deref(), Some("opus"));
    assert_eq!(f.session().native_session_id, None);
}

#[tokio::test]
async fn bad_handoffs_are_refused() {
    let f = fixture().await;
    let bad = json!({"to_cli": "vim", "reason": "x"});
    assert_eq!(f.post("handoff", bad).await.0, 400);
    let resume = json!({"action": "handoff"});
    assert_eq!(f.post("queue/resume", resume).await.0, 409);
    f.prompt(json!({"prompt": "fail"})).await;
    assert_eq!(f.post("handoff", json!({"reason": "x"})).await.0, 409);
    let bad = json!({"action": "handoff", "cli": "vim"});
    assert_eq!(f.post("queue/resume", bad).await.0, 400);
    // Non-string cli must be rejected, not treated as omitted.
    let bad = json!({"action": "handoff", "cli": 123});
    assert_eq!(f.post("queue/resume", bad).await.0, 400);
    // Unknown field, TOML-injecting effort, and oversized reason are refused.
    assert_eq!(
        f.post("handoff", json!({"reason": "x", "extra": 1}))
            .await
            .0,
        400
    );
    let bad_effort = json!({"to_cli": "codex", "effort": "high\"\nfoo=1", "reason": "x"});
    assert_eq!(f.post("handoff", bad_effort).await.0, 400);
    let long = json!({"reason": "r".repeat(300)});
    assert_eq!(f.post("handoff", long).await.0, 400);
    let path = "/api/sessions/nope/handoff";
    assert_eq!(f.http("POST", path, json!({"reason": "x"})).await.0, 404);
    assert_eq!(f.ran().len(), 1);
}

#[tokio::test]
async fn next_turn_on_new_cli_gets_doc_preamble_once() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    f.handoff(json!({"reason": "fresh start"})).await;

    f.prompt(json!({"prompt": "two"})).await;
    f.prompt(json!({"prompt": "three"})).await;
    let ran = f.ran();
    assert_eq!(ran[2].native, None);
    assert!(
        ran[2].prompt.contains("# Where we are"),
        "{}",
        ran[2].prompt
    );
    assert!(ran[2].prompt.ends_with("two"));
    assert_eq!(ran[3].prompt, "three");
    assert_eq!(ran[3].native.as_deref(), Some("native-3"));
    // The chat shows what the user typed.
    assert_eq!(f.messages("user").last().unwrap().content, "three");
    assert!(f.messages("user").iter().any(|m| m.content == "two"));
}

#[tokio::test]
async fn a_failed_first_turn_keeps_the_doc_for_the_retry() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    f.handoff(json!({"to_cli": "codex", "reason": "x"})).await;
    *f.driver.doc.lock().unwrap() = None;
    // The next handoff turn runs on codex and fails: it has no session to resume.
    f.handoff(json!({"to_cli": "pi", "reason": "x"})).await;
    let (code, _) = f.post("queue/resume", json!({"action": "cancel"})).await;
    assert_eq!(code, 200);
    f.prompt(json!({"prompt": "two"})).await;
    let last = f.ran().pop().unwrap();
    assert_eq!(last.cli, "codex");
    assert!(last.prompt.contains("# Where we are"));
}

#[tokio::test]
async fn resume_queue_handoff_runs_held_prompt_on_target_cli() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "fail this", "model": "opus"}))
        .await;
    assert_eq!(f.paused().await["reason"], "failed");

    let body = json!({"action": "handoff", "cli": "codex"});
    let (code, answer) = f.post("queue/resume", body).await;
    assert_eq!(code, 200, "{answer}");
    f.settle().await;

    let ran = f.ran();
    assert_eq!(f.clis(), ["claude", "claude", "codex"]);
    assert!(is_handoff(&ran[1].prompt));
    assert!(ran[2].prompt.contains("# Where we are"));
    assert!(ran[2].prompt.ends_with("fail this"));
    // claude's model does not fit codex.
    assert_eq!(ran[2].model, None);
}

#[tokio::test]
async fn cli_switch_hands_off_when_enabled() {
    let f = fixture().await;
    // Nothing to hand off before the first claude session exists.
    f.prompt(json!({"prompt": "zero", "cli": "codex"})).await;
    f.prompt(json!({"prompt": "one", "cli": "claude"})).await;
    assert_eq!(f.clis(), ["codex", "claude"]);

    f.prompt(json!({"prompt": "two", "cli": "codex", "model": "gpt-6-sol"}))
        .await;
    let ran = f.ran();
    assert_eq!(f.clis(), ["codex", "claude", "claude", "codex"]);
    assert!(is_handoff(&ran[2].prompt));
    assert!(ran[3].prompt.contains("# Where we are"));
    assert!(ran[3].prompt.ends_with("two"));
    assert_eq!(ran[3].model.as_deref(), Some("gpt-6-sol"));
    let meta = f.messages("handoff")[0].meta.clone().unwrap();
    assert_eq!(meta["reason"], "cli_switch");
}

#[tokio::test]
async fn cli_switch_off_keeps_old_behavior() {
    let f = fixture().await;
    f.on_cli_switch(false).await;
    f.prompt(json!({"prompt": "one"})).await;
    f.prompt(json!({"prompt": "two", "cli": "codex"})).await;
    let ran = f.ran();
    assert_eq!(f.clis(), ["claude", "codex"]);
    assert_eq!(ran[1].prompt, "two");
    assert!(f.messages("handoff").is_empty());
    // claude still resumes its own session, also with the setting on again.
    f.on_cli_switch(true).await;
    f.prompt(json!({"prompt": "three", "cli": "claude"})).await;
    let last = f.ran().pop().unwrap();
    assert_eq!(last.prompt, "three");
    assert_eq!(last.native.as_deref(), Some("native-1"));
}

#[tokio::test]
async fn handoff_doc_redacts_token_like_strings() {
    let f = fixture().await;
    let secrets = [
        concat!("sk-", "ant-api03-abcdefghijklmnop1234"),
        concat!("sk_", "live_51AbCdEfGhIjKlMnOpQrStUvWx"),
        concat!("ghp", "_abcdefghijklmnopqrstuvwxyz0123456789"),
        concat!("xoxb", "-1234567890-123456789012-AbCdEfGhIjKlMnOpQrStUvWx"),
        concat!("glpat", "-AbCdEfGh1234567890_-"),
        concat!("AIza", "SyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe"),
        concat!("AKIA", "IOSFODNN7EXAMPLE"),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dozjgNryP4J3jVmN",
        "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "0x9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYzEXAMPLEKEY9",
        "aB3dE6fG9hI2jK5-lM8nO1pQ4_rS7tU0vW3xY6zA9=",
    ];
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7M\nAAAAshort\n-----END RSA PRIVATE KEY-----";
    let kept = [
        "crates/hived/src/providers/usage_policy.rs",
        "/root/.hive/worktrees/hive/m6-s5b/crates/hived/src/handoff.rs",
        "apps/desktop/src/components/SettingsPageProviders.tsx",
        "2b1c9a4e-7d3f-4c1a-9a57-0c8d8f4b6e21",
        "resume_queue_handoff_runs_held_prompt_on_target_cli",
        "3fa98c1",
    ];
    let doc = format!(
        "Header: Bearer abc.def-123456\nAuthorization: Basic dXNlcjpwYXNz\nhttps://alice:s3cr3tpass@example.com/repo\n{pem}\n{}\n{}",
        secrets.join("\n"),
        kept.join("\n")
    );
    *f.driver.doc.lock().unwrap() = Some(doc);
    f.prompt(json!({"prompt": "one"})).await;
    f.handoff(json!({"reason": "x"})).await;

    let msg = f.messages("handoff").remove(0);
    let path = msg.meta.unwrap()["path"].as_str().unwrap().to_string();
    let file = std::fs::read_to_string(path).unwrap();
    f.prompt(json!({"prompt": "two"})).await;
    let preamble = f.ran().pop().unwrap().prompt;
    for text in [&msg.content, &file, &preamble] {
        assert!(!text.contains("abc.def-123456"), "{text}");
        assert!(!text.contains("dXNlcjpwYXNz"), "{text}");
        assert!(!text.contains("s3cr3tpass"), "{text}");
        assert!(!text.contains("AAAAshort"), "{text}");
        assert!(!text.contains("BEGIN RSA PRIVATE KEY"), "{text}");
        for s in secrets {
            assert!(!text.contains(s), "{s} in {text}");
        }
        for k in kept {
            assert!(text.contains(k), "{k} not in {text}");
        }
    }
}

#[tokio::test]
async fn failed_handoff_pauses_queue() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    *f.driver.doc.lock().unwrap() = None;
    f.prompt(json!({"prompt": "two", "cli": "codex"})).await;

    assert_eq!(f.paused().await["reason"], "failed");
    let error = f.messages("error").remove(0);
    assert!(error.content.contains("claude is out of credit"));
    assert!(f.messages("handoff").is_empty());
    let s = f.session();
    assert_eq!(s.cli.as_deref(), Some("claude"));
    assert!(s.native_session_id.is_some());

    // The user's prompt is still queued; continue tries the handoff again.
    *f.driver.doc.lock().unwrap() = Some("# Second try".into());
    let (code, _) = f.post("queue/resume", json!({"action": "continue"})).await;
    assert_eq!(code, 200);
    f.settle().await;
    let ran = f.ran();
    assert_eq!(f.clis(), ["claude", "claude", "claude", "codex"]);
    assert!(is_handoff(&ran[2].prompt));
    assert!(ran[3].prompt.contains("# Second try"));
    assert!(ran[3].prompt.ends_with("two"));
}

#[tokio::test]
async fn a_handoff_turn_without_a_reply_fails() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    // What the driver answers when the CLI printed nothing.
    *f.driver.doc.lock().unwrap() = Some("(claude exited with status 0)".into());
    f.handoff(json!({"reason": "x"})).await;
    assert_eq!(f.paused().await["reason"], "failed");
    assert!(f.session().native_session_id.is_some());
}

#[tokio::test]
async fn a_failed_handoff_resumed_as_a_handoff_keeps_its_target() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    *f.driver.doc.lock().unwrap() = None;
    f.handoff(json!({"to_cli": "codex", "model": "gpt-6-sol", "reason": "x"}))
        .await;
    *f.driver.doc.lock().unwrap() = Some("# Doc".into());
    let (code, _) = f.post("queue/resume", json!({"action": "handoff"})).await;
    assert_eq!(code, 200);
    f.settle().await;
    // The handoff ran once more, and nothing after it.
    assert_eq!(f.clis(), ["claude", "claude", "claude"]);
    assert_eq!(f.session().cli.as_deref(), Some("codex"));
    assert_eq!(f.session().model.as_deref(), Some("gpt-6-sol"));
}

#[tokio::test]
async fn a_handoff_without_a_cli_session_gets_the_transcript() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "too old to fit"})).await;
    f.handoff(json!({"to_cli": "codex", "reason": "x"})).await;
    assert!(!f.ran()[1].prompt.contains("<transcript>"));

    // Two-byte letters: the prompt is one argument, which Linux limits to 128 KiB.
    f.prompt(json!({"prompt": "é".repeat(40_000)})).await;
    f.prompt(json!({"prompt": "fix the login"})).await;
    f.handoff(json!({"to_cli": "claude", "reason": "x"})).await;
    let prompt = f.ran().pop().unwrap().prompt;
    assert!(is_handoff(&prompt));
    assert!(prompt.contains("user: fix the login\n\nassistant: ok"));
    assert!(!prompt.contains("too old to fit"));
    assert!(prompt.len() < 70_000, "{}", prompt.len());
    // Only the prompt has it, and no handoff reads as text of the user (M6-R129).
    let all = f.sup.store.list_chat_messages(&f.sid).unwrap();
    assert!(!all.iter().any(|m| m.content.contains("<transcript>")));
    let typed: Vec<_> = f.messages("user").into_iter().map(|m| m.content).collect();
    let sent = [
        "too old to fit".into(),
        "é".repeat(40_000),
        "fix the login".into(),
    ];
    assert!(typed == sent, "{} user messages", typed.len());
}

#[tokio::test]
async fn cancelling_a_failed_switch_handoff_runs_the_prompt_without_looping() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    *f.driver.doc.lock().unwrap() = None;
    f.prompt(json!({"prompt": "two", "cli": "codex"})).await;
    assert_eq!(f.paused().await["reason"], "failed");

    let (code, answer) = f.post("queue/resume", json!({"action": "cancel"})).await;
    assert_eq!(code, 200, "{answer}");
    f.settle().await;
    assert_eq!(f.paused().await, Value::Null);
    assert_eq!(f.clis(), ["claude", "claude", "codex"]);
    assert_eq!(f.ran().last().unwrap().prompt, "two");
}

#[tokio::test]
async fn stopped_and_failed_handoffs_never_leak_secrets_or_orphan_files() {
    let f = fixture().await;
    let secret = concat!("sk-", "ant-api03-abcdefghijklmnop1234");
    f.prompt(json!({"prompt": "one"})).await;
    let seq_before = f.sup.events.last_seq();

    // A normal handoff must not put unredacted deltas into the event replay buffer.
    *f.driver.doc.lock().unwrap() = Some(format!("token: {secret}"));
    f.handoff(json!({"to_cli": "codex", "reason": "x"})).await;
    let (_, Start::Replay(replay), _) = f
        .sup
        .events
        .subscribe(Some(seq_before), Some(f.sup.events.boot_id()))
    else {
        panic!("expected replay");
    };
    assert!(
        !replay.iter().any(|raw| raw.contains(secret)),
        "secret leaked into event replay: {replay:?}"
    );

    // Stopping a handoff turn that exits 0 must not leak secrets, write a file, or consume pending_handoffs.
    *f.driver.block_handoff.lock().unwrap() = Some((format!("leak {secret}"), 0));
    let (code, _) = f
        .post("handoff", json!({"to_cli": "pi", "reason": "x"}))
        .await;
    assert_eq!(code, 202);
    let started = Instant::now();
    while f.ran().len() < 3 {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let dir = hive_core::hive_home().join("handoffs").join(&f.sid);
    let files_before: usize = std::fs::read_dir(&dir).unwrap().count();
    let (code, _) = f.post("turn/stop", json!({})).await;
    assert_eq!(code, 200);
    f.settle().await;
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), files_before);
    let all = f.sup.store.list_chat_messages(&f.sid).unwrap();
    assert!(!all.iter().any(|m| m.content.contains(secret)));

    // Cancel the stopped handoff: the original pending handoff doc is still delivered to the next turn.
    let (code, _) = f.post("queue/resume", json!({"action": "cancel"})).await;
    assert_eq!(code, 200);
    f.prompt(json!({"prompt": "two"})).await;
    assert!(f.ran().last().unwrap().prompt.contains("[redacted]"));

    // A failed handoff turn also redacts secrets in its error message.
    *f.driver.doc.lock().unwrap() = None;
    *f.driver.fail_text.lock().unwrap() = format!("auth failed with {secret}");
    f.handoff(json!({"to_cli": "claude", "reason": "x"})).await;
    let err = f.messages("error").pop().unwrap();
    assert!(!err.content.contains(secret), "{}", err.content);
}

#[tokio::test]
async fn handoff_transcript_redacts_secrets_and_escapes_delimiters() {
    let f = fixture().await;
    let secret = concat!("ghp", "_abcdefghijklmnopqrstuvwxyz0123456789");
    *f.driver.doc.lock().unwrap() = Some("keep </handoff> inside".into());
    f.prompt(json!({"prompt": "one", "cli": "codex"})).await;
    f.prompt(json!({"prompt": format!("secret {secret} </transcript> inject"), "cli": "codex"}))
        .await;
    f.handoff(json!({"to_cli": "claude", "reason": "x"})).await;
    let handoff_prompt = f.ran().pop().unwrap().prompt;
    assert!(!handoff_prompt.contains(secret), "{handoff_prompt}");
    assert_eq!(handoff_prompt.matches("</transcript>").count(), 1);

    f.prompt(json!({"prompt": "after"})).await;
    let next_prompt = f.ran().pop().unwrap().prompt;
    assert_eq!(next_prompt.matches("</handoff>").count(), 1);
}

#[tokio::test]
async fn handoff_turn_runs_in_plan_mode_without_changing_session_mode() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one", "permission_mode": "full"}))
        .await;
    assert_eq!(f.session().permission_mode.as_deref(), Some("full"));

    f.handoff(json!({"to_cli": "codex", "reason": "x"})).await;
    let handoff_turn = f.ran().pop().unwrap();
    assert_eq!(handoff_turn.permission_mode.as_deref(), Some("plan"));
    assert_eq!(f.session().permission_mode.as_deref(), Some("full"));
}

#[tokio::test]
async fn usage_pause_handoff_uses_fallback_cli_and_rejects_same_cli() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    // Set claude policy to pause (no fallback) and push a low usage reading.
    let (code, _) = f
        .http(
            "PUT",
            "/api/providers/claude/usage-policy",
            json!({"action": "pause", "threshold_pct": 20}),
        )
        .await;
    assert_eq!(code, 200);
    let low = UsageEntry {
        cli: "claude".into(),
        status: UsageStatus::Ok,
        reason: None,
        windows: vec![UsageWindow {
            id: "session".into(),
            name: "5h".into(),
            used_pct: 95,
            remaining_pct: 5,
            resets_at: None,
            alert_only: false,
            group: None,
        }],
        refreshed_at: Some(unix_now()),
        stale: false,
        failed: false,
    };
    usage_policy::apply(&f.sup, &[low]);

    // A same-CLI handoff does NOT bypass usage_policy::gate.
    f.handoff(json!({"reason": "same"})).await;
    assert_eq!(f.paused().await["reason"], "usage");
    assert_eq!(f.ran().len(), 1);
    let (code, _) = f.post("queue/resume", json!({"action": "cancel"})).await;
    assert_eq!(code, 200);

    // Queue a prompt on claude; it pauses for usage.
    f.prompt(json!({"prompt": "held"})).await;
    assert_eq!(f.paused().await["reason"], "usage");
    // Omitted cli (no fallback_cli) and same cli are both refused with 400.
    assert_eq!(
        f.post("queue/resume", json!({"action": "handoff"})).await.0,
        400
    );
    assert_eq!(
        f.post(
            "queue/resume",
            json!({"action": "handoff", "cli": "claude"})
        )
        .await
        .0,
        400
    );

    // Switch policy to fallback -> codex; omitted cli now hands off to codex and runs "held".
    let (code, _) = f
        .http(
            "PUT",
            "/api/providers/claude/usage-policy",
            json!({"action": "fallback", "threshold_pct": 20, "fallback_cli": "codex"}),
        )
        .await;
    assert_eq!(code, 200);
    let (code, answer) = f.post("queue/resume", json!({"action": "handoff"})).await;
    assert_eq!(code, 200, "{answer}");
    f.settle().await;
    assert_eq!(f.clis(), ["claude", "claude", "codex"]);
    assert!(f.ran()[2].prompt.contains("# Where we are"));
    assert!(f.ran()[2].prompt.ends_with("held"));
}

#[tokio::test]
async fn handoff_save_refuses_symlinks_and_enforces_private_modes() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one"})).await;
    let dir = hive_core::hive_home().join("handoffs").join(&f.sid);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Pre-create a symlink at the next prompt_queue id (id 2).
    let victim = hive_core::hive_home().join(format!("victim-{}.txt", f.sid));
    std::fs::write(&victim, "untouched").unwrap();
    let link = dir.join("2.md");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&victim, &link).unwrap();

    f.handoff(json!({"reason": "x"})).await;
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let file_mode = std::fs::symlink_metadata(&link)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
    assert!(
        !std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[tokio::test]
async fn oversized_handoff_doc_is_capped_for_argv_clis() {
    let f = fixture().await;
    *f.driver.doc.lock().unwrap() = Some("x".repeat(150_000));
    f.prompt(json!({"prompt": "one"})).await;
    f.handoff(json!({"to_cli": "codex", "reason": "x"})).await;
    f.prompt(json!({"prompt": "two"})).await;
    let next = f.ran().pop().unwrap().prompt;
    assert!(next.len() < 64_000, "prompt too big: {}", next.len());
    assert!(next.ends_with("two"));
}

#[tokio::test]
async fn queued_handoff_cannot_be_edited() {
    let f = fixture().await;
    *f.driver.block_prompt.lock().unwrap() = true;
    let (code, _) = f.post("prompt", json!({"prompt": "hold"})).await;
    assert_eq!(code, 202);
    let started = Instant::now();
    while f.ran().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (code, body) = f
        .post("handoff", json!({"to_cli": "codex", "reason": "x"}))
        .await;
    assert_eq!(code, 202);
    let qid = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["status"] == "queued")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let patch_path = format!("/api/sessions/{}/queue/{qid}", f.sid);
    let (code, _) = f
        .http("PATCH", &patch_path, json!({"prompt": "tampered"}))
        .await;
    assert_eq!(code, 400);
    f.driver.cancel(&f.session());
    f.settle().await;
}

#[tokio::test]
async fn handoff_turn_usage_uses_source_model_not_target_model() {
    let f = fixture().await;
    f.prompt(json!({"prompt": "one", "cli": "codex", "model": "gpt-6.1-sol"}))
        .await;
    *f.driver.handoff_usage.lock().unwrap() = Some(TurnUsage {
        tokens: 50_000,
        model: None,
    });
    f.handoff(json!({"to_cli": "claude", "model": "claude-opus-5-5", "reason": "x"}))
        .await;
    let path = format!("/api/sessions/{}/context", f.sid);
    let (code, ctx) = f.http("GET", &path, Value::Null).await;
    assert_eq!(code, 200);
    assert_eq!(ctx["limit"], 500_000, "{ctx}");
}
