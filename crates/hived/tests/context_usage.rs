//! M6 S5a: how full a session's context is, read at the end of each turn, and
//! the Context & handoff settings. The turns run the real CLI driver against
//! stand-ins on PATH that play back captured output.

use hived::chat::CliChatDriver;
use hived::store::SessionRole;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::{next_json, serve};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Once};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

/// Puts the stand-in CLIs first on PATH, once for the whole binary.
fn fake_clis() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hived-context-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (cli, run) in [
            ("claude", format!("cat {FIXTURES}/claude-usage.jsonl")),
            ("codex", format!("cat {FIXTURES}/codex-usage.jsonl")),
            ("pi", "echo hello".to_string()),
        ] {
            let bin = dir.join(cli);
            std::fs::write(&bin, format!("#!/bin/sh\n{run}\n")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("PATH", path) };
    });
}

struct Fixture {
    sup: Arc<Supervisor>,
    addr: std::net::SocketAddr,
    sid: String,
}

async fn fixture() -> Fixture {
    fake_clis();
    let sup = common::supervisor(Some(Arc::new(CliChatDriver::default())));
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
    Fixture { sup, addr, sid }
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

    async fn context(&self) -> Value {
        let path = format!("/api/sessions/{}/context", self.sid);
        let (code, body) = self.http("GET", &path, Value::Null).await;
        assert_eq!(code, 200, "{body}");
        body
    }

    /// Runs one turn to its end and returns the events it published.
    async fn turn(&self, cli: &str, model: Option<&str>) -> Vec<Value> {
        let url = format!("ws://{}/api/ws/events", self.addr);
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let path = format!("/api/sessions/{}/prompt", self.sid);
        let body = json!({"prompt": "hi", "cli": cli, "model": model});
        let (code, body) = self.http("POST", &path, body).await;
        assert_eq!(code, 202, "{body}");
        let mut seen = Vec::new();
        loop {
            let ev = next_json(&mut ws).await;
            let end = ev["type"] == "session_status" && ev["status"] == "idle";
            seen.push(ev);
            if end && seen.iter().any(|e| e["message"]["role"] == "assistant") {
                return seen;
            }
        }
    }
}

fn reading(f: &Fixture, tokens: Value, limit: Value, pct: Value) -> Value {
    json!({"session_id": f.sid, "tokens": tokens, "limit": limit, "pct": pct, "alert": false})
}

#[tokio::test]
async fn context_alert_field_follows_the_notify_threshold() {
    let f = fixture().await;
    f.turn("claude", None).await;
    let set = async |body: Value| f.http("PUT", "/api/settings/context", body).await.0;
    // 47564 tokens are 11% of the compact point of a 1M model (M6-R124), not 4%.
    for (notify_pct, alert) in [(11, true), (12, false)] {
        assert_eq!(set(json!({"notify_pct": notify_pct})).await, 200);
        assert_eq!(f.context().await["alert"], alert, "{notify_pct}%");
    }
    for (notify, alert) in [(47_564, true), (47_565, false)] {
        let body = json!({"mode": "tokens", "notify_tokens": notify, "compact_tokens": 90_000});
        assert_eq!(set(body).await, 200);
        assert_eq!(f.context().await["alert"], alert, "{notify} tokens");
    }
}

#[tokio::test]
async fn claude_result_usage_sets_context_tokens() {
    let f = fixture().await;
    let none = reading(&f, Value::Null, Value::Null, Value::Null);
    assert_eq!(f.context().await, none, "no turn has run");
    f.turn("claude", None).await;
    // The last call's input + cache read + cache creation; the model comes from the stream.
    let want = reading(&f, json!(47564), json!(1_000_000), json!(4));
    assert_eq!(f.context().await, want);

    let (code, _) = f
        .http("GET", "/api/sessions/nope/context", Value::Null)
        .await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn codex_turn_completed_usage_counts() {
    let f = fixture().await;
    f.turn("codex", Some("gpt-6.1-sol")).await;
    let want = reading(&f, json!(40226), json!(500_000), json!(8));
    assert_eq!(f.context().await, want);
}

#[tokio::test]
async fn cli_without_usage_keeps_last_reading() {
    let f = fixture().await;
    // The switch to pi must not run a handoff turn, which has a reading of its own.
    let body = json!({"on_cli_switch": false});
    let (code, _) = f.http("PUT", "/api/settings/context", body).await;
    assert_eq!(code, 200);
    f.turn("claude", None).await;
    let before = f.context().await;
    let events = f.turn("pi", None).await;
    assert_eq!(f.context().await, before);
    assert!(!events.iter().any(|e| e["type"] == "context_usage"));
}

#[tokio::test]
async fn unknown_limit_reports_unavailable_pct() {
    let f = fixture().await;
    f.turn("codex", Some("gpt-99-new")).await;
    let want = reading(&f, json!(40226), Value::Null, Value::Null);
    assert_eq!(f.context().await, want);

    // An override in the settings makes the limit known (M6-R91).
    let body = json!({"limits": {"gpt-99": 80_000}});
    let (code, _) = f.http("PUT", "/api/settings/context", body).await;
    assert_eq!(code, 200);
    f.turn("codex", Some("gpt-99-new")).await;
    let want = reading(&f, json!(40226), json!(80_000), json!(50));
    assert_eq!(f.context().await, want);
}

#[tokio::test]
async fn context_settings_roundtrip_and_validation() {
    let f = fixture().await;
    let url = "/api/settings/context";
    let (code, d) = f.http("GET", url, Value::Null).await;
    assert_eq!(code, 200);
    assert_eq!(d["mode"], "percent");
    assert_eq!(
        (&d["notify_pct"], &d["compact_pct"]),
        (&json!(70), &json!(85))
    );
    assert_eq!(
        (&d["notify_tokens"], &d["compact_tokens"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        d["native_compaction"],
        json!({"claude": true, "codex": false, "pi": false, "agy": false})
    );
    for t in ["on_cli_switch", "on_context_limit", "on_usage_exhausted"] {
        assert_eq!(d[t], true, "{t}");
    }
    assert!(d["template"].as_str().unwrap().contains("Suggested skills"));
    assert_eq!(d["instructions"], "");

    let mut new = d.clone();
    new["mode"] = json!("tokens");
    new["notify_tokens"] = json!(100_000);
    new["compact_tokens"] = json!(150_000);
    new["native_compaction"]["claude"] = json!(false);
    new["on_cli_switch"] = json!(false);
    new["template"] = json!("# Mine");
    new["instructions"] = json!("Keep it short.");
    new["limits"] = json!({"gpt-99": 80_000});
    assert_eq!(f.http("PUT", url, new.clone()).await, (200, new.clone()));
    assert_eq!(f.http("GET", url, Value::Null).await, (200, new.clone()));

    for bad in [
        json!({"notify_pct": 85, "compact_pct": 85}),
        json!({"notify_pct": 0}),
        json!({"compact_pct": 101}),
        json!({"mode": "tokens"}),
        json!({"mode": "tokens", "notify_tokens": 0, "compact_tokens": 5}),
        json!({"mode": "tokens", "notify_tokens": 5, "compact_tokens": 5}),
        json!({"mode": "words"}),
        json!({"native_compaction": {"vim": true}}),
        json!({"limits": {"gpt-99": 0}}),
        json!({"nope": 1}),
    ] {
        let (code, body) = f.http("PUT", url, bad.clone()).await;
        assert_eq!(code, 400, "{bad} -> {body}");
        assert!(body["error"].is_string(), "{bad} -> {body}");
    }
    assert_eq!(f.http("GET", url, Value::Null).await, (200, new));
}

#[tokio::test]
async fn context_usage_event_published_after_turn() {
    let f = fixture().await;
    let events = f.turn("claude", None).await;
    let at = |want: &dyn Fn(&Value) -> bool| events.iter().position(want).unwrap();
    let usage = at(&|e| e["type"] == "context_usage");
    let reply = at(&|e| e["message"]["kind"] == "assistant");
    assert!(usage > reply, "{events:?}");
    let e = &events[usage];
    assert_eq!(e["session_id"], json!(f.sid));
    assert_eq!(
        (&e["tokens"], &e["limit"], &e["pct"]),
        (&json!(47564), &json!(1_000_000), &json!(4))
    );
    let count = events.iter().filter(|e| e["type"] == "context_usage");
    assert_eq!(count.count(), 1);
    drop(f.sup);
}
