//! M6 S4c: subscription usage limits from `quota-axi --json`, captured on kvm8.

use hived::providers::usage::{
    UsageEntry, UsageStatus, parse, read_usage_with, spawn_poller, unread,
};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/quota_axi/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

fn entry<'a>(all: &'a [UsageEntry], cli: &str) -> &'a UsageEntry {
    all.iter().find(|e| e.cli == cli).unwrap()
}

#[test]
fn parses_each_cli_from_the_kvm8_capture() {
    let all = parse(&fixture("quota.json"), 1_000);
    let clis: Vec<&str> = all.iter().map(|e| e.cli.as_str()).collect();
    assert_eq!(clis, ["claude", "pi", "codex", "agy"]);

    let claude = entry(&all, "claude");
    assert_eq!(claude.status, UsageStatus::Ok);
    assert_eq!(claude.reason, None);
    assert_eq!(claude.refreshed_at, Some(1_000));
    assert!(!claude.stale);
    let w: Vec<(&str, u32, u32)> = claude
        .windows
        .iter()
        .map(|w| (w.name.as_str(), w.used_pct, w.remaining_pct))
        .collect();
    assert_eq!(
        w,
        [("session", 2, 98), ("week", 23, 77), ("Fable week", 5, 95)]
    );
    assert_eq!(
        claude.windows[0].resets_at.as_deref(),
        Some("2026-12-21T20:30:00+00:00")
    );

    let codex = entry(&all, "codex");
    assert_eq!(codex.status, UsageStatus::Ok);
    assert_eq!(codex.windows.len(), 2);
    assert_eq!(codex.windows[1].remaining_pct, 84);

    let agy = entry(&all, "agy");
    assert_eq!(agy.status, UsageStatus::Ok);
    assert_eq!(agy.windows.len(), 4);
    assert_eq!(agy.windows[2].resets_at, None);

    let pi = entry(&all, "pi");
    assert_eq!(pi.status, UsageStatus::Unavailable);
    assert_eq!(pi.reason.as_deref(), Some("not reported"));
    assert!(pi.windows.is_empty());
}

#[test]
fn a_provider_not_set_up_or_in_error_is_unavailable() {
    let mut v: Value = serde_json::from_str(&fixture("quota.json")).unwrap();
    v["providers"][0]["notSetUp"] = Value::Bool(true);
    v["providers"][1]["state"] =
        serde_json::json!({"status": "auth_required", "error": "sign-in required"});
    v["providers"][1]["windows"] = serde_json::json!([]);
    let all = parse(&v.to_string(), 5);
    let claude = entry(&all, "claude");
    assert_eq!(claude.status, UsageStatus::Unavailable);
    assert_eq!(claude.reason.as_deref(), Some("not set up"));
    assert!(claude.windows.is_empty());
    let codex = entry(&all, "codex");
    assert_eq!(codex.status, UsageStatus::Unavailable);
    assert_eq!(codex.reason.as_deref(), Some("sign-in required"));
}

#[test]
fn unreadable_output_makes_every_cli_unavailable() {
    let all = parse("not json", 5);
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|e| e.status == UsageStatus::Unavailable
        && e.reason.as_deref() == Some("quota-axi output unreadable")));
}

#[test]
fn spending_cost_and_credit_fields_never_show() {
    let all = parse(&fixture("with_spending.json"), 5);
    assert_eq!(entry(&all, "claude").status, UsageStatus::Ok);
    // quota-axi lists Claude's extra usage and Codex's credit cap as windows of
    // kind "credits": they measure spending, so they are dropped.
    let names = |cli| -> Vec<String> {
        entry(&all, cli)
            .windows
            .iter()
            .map(|w| w.name.clone())
            .collect()
    };
    assert_eq!(names("claude"), ["session", "week", "Fable week"]);
    assert_eq!(names("codex"), ["session"]);
    let out = serde_json::to_string(&all).unwrap().to_lowercase();
    for word in ["cost", "spend", "credit", "usd", "balance", "extra", "42.5", "12.34"] {
        assert!(!out.contains(word), "{word} in {out}");
    }
}

#[test]
fn before_the_first_read_every_cli_is_stale() {
    let all = unread();
    assert_eq!(all.len(), 4);
    for e in &all {
        assert!(e.stale);
        assert_eq!(e.status, UsageStatus::Unavailable);
        assert_eq!(e.refreshed_at, None);
    }
}

/// A directory holding a fake `quota-axi` with this shell body.
fn fake_bin(name: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-usage-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("quota-axi");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn bin_path(dir: &Path) -> String {
    dir.display().to_string()
}

#[test]
fn reads_through_a_fake_quota_axi_with_the_agreed_flags() {
    let dir = fake_bin(
        "ok",
        &format!(
            "[ \"$*\" = '--json --max-age 5m' ] || exit 9\ncat {}/tests/fixtures/quota_axi/quota.json",
            env!("CARGO_MANIFEST_DIR")
        ),
    );
    let all = read_usage_with(&bin_path(&dir), Duration::from_secs(10));
    assert_eq!(entry(&all, "claude").status, UsageStatus::Ok, "{all:?}");
    assert_eq!(entry(&all, "claude").windows[1].remaining_pct, 77);
}

#[test]
fn missing_failed_or_hanging_quota_axi_is_unavailable_not_an_error() {
    let empty = std::env::temp_dir().join(format!("hived-usage-{}-none", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    let all = read_usage_with(&bin_path(&empty), Duration::from_secs(5));
    assert!(all.iter().all(|e| e.status == UsageStatus::Unavailable
        && e.reason.as_deref() == Some("quota-axi not installed")));

    let failing = fake_bin("fail", "echo boom >&2; exit 3");
    let all = read_usage_with(&bin_path(&failing), Duration::from_secs(5));
    assert!(
        all.iter()
            .all(|e| e.reason.as_deref() == Some("quota-axi failed"))
    );

    let hanging = fake_bin("hang", "sleep 30");
    let started = Instant::now();
    let all = read_usage_with(&bin_path(&hanging), Duration::from_secs(1));
    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(
        all.iter()
            .all(|e| e.reason.as_deref() == Some("quota-axi timed out"))
    );
}

/// Sends one request and returns the status code and the JSON body (Null if none).
async fn http(addr: std::net::SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = match (body.find('{'), body.rfind('}')) {
        (Some(a), Some(b)) => serde_json::from_str(&body[a..=b]).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    (code, json)
}

fn usage_events(sup: &hived::supervisor::Supervisor) -> Vec<Value> {
    let (_, start, _rx) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let hived::events::Start::Replay(replay) = start else {
        panic!("expected replay")
    };
    replay
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == "usage_changed")
        .collect()
}

async fn claude_remaining(addr: std::net::SocketAddr, want: u64) -> Value {
    for _ in 0..100 {
        let (_, body) = http(addr, "GET", "/api/providers/usage").await;
        if body["usage"][0]["windows"][0]["remaining_pct"] == want {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("claude never showed {want}% remaining");
}

#[tokio::test]
async fn poller_serves_publishes_changes_and_limits_refresh() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;

    // Like a daemon that has just restarted: nothing read yet.
    let (code, body) = http(addr, "GET", "/api/providers/usage").await;
    assert_eq!(code, 200, "{body}");
    assert!(
        body["usage"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["stale"] == true)
    );

    let data =
        std::env::temp_dir().join(format!("hived-usage-{}-current.json", std::process::id()));
    std::fs::write(&data, fixture("quota.json")).unwrap();
    let dir = fake_bin("poll", &format!("cat {}", data.display()));
    let rest = std::env::var("PATH").unwrap_or_default();
    // Only this test reads PATH in this binary; the others pass their own search path.
    unsafe { std::env::set_var("PATH", format!("{}:{rest}", dir.display())) };

    spawn_poller(sup.events.clone(), Duration::from_millis(100));
    let body = claude_remaining(addr, 98).await;
    let claude = &body["usage"][0];
    assert_eq!(claude["cli"], "claude");
    assert_eq!(claude["status"], "ok");
    assert_eq!(claude["stale"], false);
    assert_eq!(claude["windows"][0]["used_pct"], 2);
    assert_eq!(body["usage"][1]["status"], "unavailable");
    assert_eq!(body["usage"][1]["reason"], "not reported");

    // Unchanged values publish nothing more.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(usage_events(&sup).len(), 1);

    // A changed value is read by the poller and published.
    let changed =
        fixture("quota.json").replacen("\"percentRemaining\": 98", "\"percentRemaining\": 60", 1);
    std::fs::write(&data, changed).unwrap();
    claude_remaining(addr, 60).await;
    let events = usage_events(&sup);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["usage"][0]["windows"][0]["remaining_pct"], 60);

    let (code, body) = http(addr, "POST", "/api/providers/usage/refresh").await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["usage"][0]["windows"][0]["remaining_pct"], 60);
    let (code, body) = http(addr, "POST", "/api/providers/usage/refresh").await;
    assert_eq!(code, 429, "{body}");
}
