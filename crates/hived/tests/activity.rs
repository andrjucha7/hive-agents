//! M6 S9c: the activity history records what happened (never deltas or
//! queue churn), is searchable over HTTP, and is pruned; notification
//! settings with quiet hours.

use hived::events::EventHub;
use hived::inbox::activity::{self, Filter, Retention};
use hived::inbox::recorder::Recorder;
use hived::permissions::approvals::ApprovalHub;
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::StartSessionRequest;
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn http(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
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

fn setup() -> (Arc<Store>, Arc<EventHub>, Recorder) {
    let store = Arc::new(Store::memory().unwrap());
    let events = Arc::new(EventHub::new());
    ApprovalHub::new(store.clone(), events.clone());
    let rec = Recorder::new(store.clone(), events.clone());
    (store, events, rec)
}

fn session(store: &Store, id: &str, project: &str, slice: Option<&str>) {
    let s: Session = serde_json::from_value(json!({
        "id": id, "project": project, "slice": slice, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap();
    store.insert_session(&s).unwrap();
}

/// Publishes `evs`, lets the recorder handle them, and returns (type, summary) newest first.
fn recorded(
    events: &EventHub,
    rec: &mut Recorder,
    store: &Store,
    evs: &[Value],
) -> Vec<(String, String)> {
    for e in evs {
        events.publish(e.clone());
    }
    rec.pump();
    let rows = activity::list(store, &Filter::default()).unwrap();
    rows.into_iter().map(|a| (a.r#type, a.summary)).collect()
}

fn one(t: &str, s: &str) -> Vec<(String, String)> {
    vec![(t.to_string(), s.to_string())]
}

#[test]
fn a_session_start_publishes_session_created_and_is_recorded() {
    let sup = common::supervisor(None);
    let mut rec = Recorder::new(sup.store.clone(), sup.events.clone());
    let s = sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: Some("m1-s1".into()),
            role: SessionRole::Chat,
            worktree: String::new(),
            command: Vec::new(),
            env: HashMap::new(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap();
    rec.pump();
    let rows = activity::list(&sup.store, &Filter::default()).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].r#type, "session_created");
    assert_eq!(rows[0].session_id.as_deref(), Some(s.id.as_str()));
    assert_eq!(rows[0].project.as_deref(), Some("demo"));
}

#[test]
fn archived_and_failed_sessions_are_recorded_other_statuses_are_not() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", Some("m1-s1"));
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "session_status", "session_id": "s1", "status": "running"}),
            json!({"type": "session_status", "session_id": "s1", "status": "failed"}),
            json!({"type": "session_status", "session_id": "s1", "status": "archived"}),
        ],
    );
    assert_eq!(
        got,
        vec![
            (
                "session_archived".to_string(),
                "Session m1-s1 archived".to_string()
            ),
            (
                "session_failed".to_string(),
                "Session m1-s1 failed".to_string()
            ),
        ]
    );
}

#[test]
fn a_finished_turn_is_summarised_by_its_prompt_never_its_output() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", None);
    let prompt = format!("Fix the login bug {}", "x".repeat(200));
    store
        .append_chat_message("s1", 1, "user", "user", &prompt, None)
        .unwrap();
    let m = store
        .append_chat_message(
            "s1",
            1,
            "assistant",
            "assistant",
            "SECRET tool output",
            None,
        )
        .unwrap();
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[json!({"type": "chat_message", "message": m})],
    );
    let want: String = prompt.chars().take(120).collect();
    assert_eq!(got, one("turn_finished", &want));
    let row = &activity::list(&store, &Filter::default()).unwrap()[0];
    assert_eq!(row.project.as_deref(), Some("demo"));
    assert!(!row.data.to_string().contains("SECRET"), "{}", row.data);
}

#[test]
fn a_failed_turn_is_recorded() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", None);
    store
        .append_chat_message("s1", 1, "user", "user", "deploy", None)
        .unwrap();
    let m = store
        .append_chat_message("s1", 1, "assistant", "error", "boom", None)
        .unwrap();
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[json!({"type": "chat_message", "message": m})],
    );
    assert_eq!(got, one("turn_failed", "deploy"));
}

#[test]
fn approvals_are_recorded_when_requested_and_resolved() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", Some("m1-s1"));
    let a = json!({"id": "a1", "session_id": "s1", "tool": "Bash", "input": {"command": "rm x"},
                   "status": "pending"});
    let mut done = a.clone();
    done["status"] = json!("allowed");
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "approval_requested", "approval": a}),
            json!({"type": "approval_resolved", "approval": done}),
        ],
    );
    assert_eq!(
        got,
        vec![
            (
                "approval_resolved".to_string(),
                "Bash in m1-s1: allowed".to_string()
            ),
            (
                "approval_requested".to_string(),
                "Bash in m1-s1".to_string()
            ),
        ]
    );
}

#[test]
fn loop_runs_and_pauses_are_recorded() {
    let (store, ev, mut rec) = setup();
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "loop_run_finished", "loop_id": "l1", "run_id": 3, "status": "ok", "exit_code": 0}),
            json!({"type": "loop_paused", "loop_id": "l1", "reason": "3 failures"}),
        ],
    );
    assert_eq!(
        got,
        vec![
            (
                "loop_paused".to_string(),
                "Loop l1 paused: 3 failures".to_string()
            ),
            ("loop_run".to_string(), "Loop l1: ok".to_string()),
        ]
    );
}

#[test]
fn snippet_runs_and_permission_changes_are_recorded() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", None);
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "snippet_run", "snippet_id": "sn1", "session_id": "s1", "kind": "command"}),
            json!({"type": "permissions_changed", "scope": "project", "scope_id": "demo"}),
        ],
    );
    assert_eq!(
        got,
        vec![
            (
                "permissions_changed".to_string(),
                "Permissions changed: project demo".to_string()
            ),
            (
                "snippet_run".to_string(),
                "Snippet sn1 ran in demo".to_string()
            ),
        ]
    );
}

#[test]
fn entries_name_the_session_the_loop_and_the_snippet() {
    let (store, ev, mut rec) = setup();
    let id = "0b9f6c1e-52d4-4a53-9d0e-6f1f5b1f7a10";
    session(&store, "s1", "demo", Some("Fix\nthe \u{202e}login\u{7}"));
    session(&store, id, "", None);
    let mut worker = store.get_session("s1").unwrap().unwrap();
    (worker.id, worker.role, worker.slice) = ("s2".into(), SessionRole::Worker, Some("m1".into()));
    store.insert_session(&worker).unwrap();
    let spec = json!({"name": "Night\ncheck", "cli": "claude", "prompt_or_cmd": "x", "interval_secs": 60});
    let lp = store.create_loop(&serde_json::from_value(spec).unwrap()).unwrap().id;
    let spec = json!({"name": "Run\n\ttests", "kind": "command", "content": "x"});
    let sn = store.create_snippet(&serde_json::from_value(spec).unwrap()).unwrap().id;
    let approval = json!({"id": "a1", "session_id": "s2", "tool": "Bash", "status": "pending"});
    let evs = [
        json!({"type": "session_created", "session_id": "s1"}),
        json!({"type": "session_created", "session_id": id}),
        json!({"type": "session_status", "session_id": "s2", "status": "archived"}),
        json!({"type": "approval_requested", "approval": approval}),
        json!({"type": "snippet_run", "snippet_id": sn, "session_id": "s1", "kind": "command"}),
        json!({"type": "loop_run_finished", "loop_id": lp, "run_id": 3, "status": "ok", "exit_code": 0}),
        json!({"type": "loop_paused", "loop_id": lp, "reason": "3 failures"}),
        // Deleted since.
        json!({"type": "snippet_run", "snippet_id": id, "session_id": id, "kind": "command"}),
        json!({"type": "loop_run_finished", "loop_id": id, "run_id": 4, "status": "failed", "exit_code": 1}),
    ];
    let mut got = recorded(&ev, &mut rec, &store, &evs);
    got.reverse();
    let got: Vec<&str> = got.iter().map(|(_, s)| s.as_str()).collect();
    let want = [
        "Session Fix the login created",
        "Session 0b9f6c1e created",
        "Session Worker · m1 archived",
        "Bash in Worker · m1",
        "Snippet Run tests ran in Fix the login",
        "Loop Night check: ok",
        "Loop Night check paused: 3 failures",
        "Snippet 0b9f6c1e ran in 0b9f6c1e",
        "Loop 0b9f6c1e: failed",
    ];
    assert_eq!(got, want);

    let find = |q: &str| {
        let f = Filter { q: Some(q.into()), ..Default::default() };
        activity::list(&store, &f).unwrap()
    };
    assert_eq!(find("fix the login").len(), 2);
    assert_eq!(find("worker · m1").len(), 2);
    assert_eq!(find("run tests")[0].data["snippet_id"], json!(sn));
    let run = &find("night check: ok")[0].data;
    assert_eq!((&run["loop_id"], &run["run_id"]), (&json!(lp), &json!(3)));
}

#[test]
fn provider_jobs_usage_alerts_and_mcp_changes_are_recorded() {
    let (store, ev, mut rec) = setup();
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "provider_job_finished", "cli": "codex", "action": "install", "status": "ok"}),
            json!({"type": "usage_alert", "cli": "claude", "message": "80% of the 5h limit"}),
            json!({"type": "mcp_changed"}),
        ],
    );
    assert_eq!(
        got,
        vec![
            ("mcp_changed".to_string(), "MCP servers changed".to_string()),
            ("usage_alert".to_string(), "80% of the 5h limit".to_string()),
            (
                "provider_job_finished".to_string(),
                "codex install: ok".to_string()
            ),
        ]
    );
}

#[test]
fn deltas_queue_churn_and_user_messages_are_not_recorded() {
    let (store, ev, mut rec) = setup();
    session(&store, "s1", "demo", None);
    let u = store
        .append_chat_message("s1", 1, "user", "user", "hi", None)
        .unwrap();
    let c = store
        .append_chat_message("s1", 2, "user", "command", "out", None)
        .unwrap();
    let got = recorded(
        &ev,
        &mut rec,
        &store,
        &[
            json!({"type": "chat_delta", "session_id": "s1", "text": "h"}),
            json!({"type": "queue_changed", "session_id": "s1", "items": [], "paused": null}),
            json!({"type": "queue_updated", "session_id": "s1"}),
            json!({"type": "chat_message", "message": u}),
            json!({"type": "chat_message", "message": c}),
            json!({"type": "loop_run_started", "loop_id": "l1", "run_id": 1}),
            json!({"type": "inbox_changed", "item": {}}),
            json!({"type": "providers_changed", "providers": []}),
        ],
    );
    assert_eq!(got, vec![]);
}

/// A row of `type` at `ts` for session `sid`.
fn put(store: &Store, seq: u64, ts: i64, ev: Value) {
    activity::record_at(store, seq, &ev, ts);
}

#[tokio::test(flavor = "multi_thread")]
async fn search_matches_summary_project_and_session_label_case_insensitively() {
    let sup = common::supervisor(None);
    let store = &sup.store;
    session(store, "s1", "Alpha", Some("m1-login"));
    session(store, "s2", "beta", None);
    store
        .append_chat_message("s1", 1, "user", "user", "Fix the Checkout page", None)
        .unwrap();
    let m1 = store
        .append_chat_message("s1", 1, "assistant", "assistant", "ok", None)
        .unwrap();
    store
        .append_chat_message("s2", 1, "user", "user", "write docs", None)
        .unwrap();
    let m2 = store
        .append_chat_message("s2", 1, "assistant", "assistant", "ok", None)
        .unwrap();
    put(
        store,
        1,
        100,
        json!({"type": "chat_message", "message": m1}),
    );
    put(
        store,
        2,
        200,
        json!({"type": "chat_message", "message": m2}),
    );
    put(store, 3, 300, json!({"type": "mcp_changed"}));
    let addr = serve(sup.clone()).await;

    let summaries = |b: &Value| -> Vec<String> {
        b["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["summary"].as_str().unwrap().to_string())
            .collect()
    };
    let (code, b) = http(addr, "GET", "/api/activity?q=checkout", None).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(summaries(&b), vec!["Fix the Checkout page"]);
    let (_, b) = http(addr, "GET", "/api/activity?q=ALPHA", None).await;
    assert_eq!(summaries(&b), vec!["Fix the Checkout page"]);
    let (_, b) = http(addr, "GET", "/api/activity?q=Login", None).await;
    assert_eq!(summaries(&b), vec!["Fix the Checkout page"]);
    let (_, b) = http(addr, "GET", "/api/activity?type=turn_finished", None).await;
    assert_eq!(summaries(&b), vec!["write docs", "Fix the Checkout page"]);
    let (_, b) = http(addr, "GET", "/api/activity?session_id=s2", None).await;
    assert_eq!(summaries(&b), vec!["write docs"]);
    let (_, b) = http(addr, "GET", "/api/activity?project=beta", None).await;
    assert_eq!(summaries(&b), vec!["write docs"]);
    let (_, b) = http(addr, "GET", "/api/activity?since=150&until=250", None).await;
    assert_eq!(summaries(&b), vec!["write docs"]);
    let (_, b) = http(addr, "GET", "/api/activity", None).await;
    assert_eq!(
        summaries(&b),
        vec!["MCP servers changed", "write docs", "Fix the Checkout page"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn results_page_newest_first_by_id() {
    let sup = common::supervisor(None);
    for i in 1..=5 {
        put(
            &sup.store,
            i,
            100,
            json!({"type": "loop_paused", "loop_id": format!("l{i}"), "reason": "r"}),
        );
    }
    let addr = serve(sup.clone()).await;
    let ids = |b: &Value| -> Vec<i64> {
        b["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_i64().unwrap())
            .collect()
    };
    let (code, b) = http(addr, "GET", "/api/activity?limit=2", None).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(ids(&b), vec![5, 4]);
    assert_eq!(b["next_before"], 4);
    let (_, b) = http(addr, "GET", "/api/activity?limit=2&before=4", None).await;
    assert_eq!(ids(&b), vec![3, 2]);
    let (_, b) = http(addr, "GET", "/api/activity?limit=2&before=2", None).await;
    assert_eq!(ids(&b), vec![1]);
    assert_eq!(b["next_before"], Value::Null);
}

#[test]
fn rows_older_than_90_days_or_beyond_the_cap_are_pruned_hourly() {
    let store = Store::memory().unwrap();
    let day = 86_400;
    let now = 1_000 * day;
    put(&store, 1, now - 91 * day, json!({"type": "mcp_changed"}));
    for i in 2..=6 {
        put(&store, i, now, json!({"type": "mcp_changed"}));
    }
    let keep = Retention {
        max_age_secs: 90 * day,
        max_rows: 4,
    };
    // The first prune runs; another within the hour does nothing.
    assert_eq!(activity::prune_due(&store, now, &keep).unwrap(), 2);
    put(&store, 7, now, json!({"type": "mcp_changed"}));
    assert_eq!(activity::prune_due(&store, now + 3_599, &keep).unwrap(), 0);
    assert_eq!(activity::prune_due(&store, now + 3_600, &keep).unwrap(), 1);
    let ids: Vec<i64> = activity::list(&store, &Filter::default())
        .unwrap()
        .iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(ids, vec![7, 6, 5, 4]);
    assert_eq!(
        Retention::default(),
        Retention {
            max_age_secs: 90 * day,
            max_rows: 100_000
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn notification_settings_default_and_validate() {
    let sup = common::supervisor(None);
    let addr = serve(sup.clone()).await;
    let (code, b) = http(addr, "GET", "/api/settings/notifications", None).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(
        b["kinds"],
        json!({"approval": true, "question": true, "failure": true,
        "usage": true, "turn_done": false, "loop": false})
    );
    assert_eq!(b["quiet_hours"]["enabled"], false);
    assert_eq!(b["quiet_now"], false);
    assert_eq!(b["quiet_until"], Value::Null);

    let put = |qh: Value| {
        json!({"kinds": {"approval": true, "question": true, "failure": false,
        "usage": true, "turn_done": true, "loop": false}, "quiet_hours": qh})
    };
    let bad_tz = put(json!({"enabled": true, "start": "22:00", "end": "07:00", "tz": "Mars/Base"}));
    let (code, b) = http(addr, "PUT", "/api/settings/notifications", Some(bad_tz)).await;
    assert_eq!(code, 400, "{b}");
    let same = put(json!({"enabled": true, "start": "22:00", "end": "22:00", "tz": "UTC"}));
    let (code, _) = http(addr, "PUT", "/api/settings/notifications", Some(same)).await;
    assert_eq!(code, 400);
    let bad_time = put(json!({"enabled": true, "start": "25:00", "end": "07:00", "tz": "UTC"}));
    let (code, _) = http(addr, "PUT", "/api/settings/notifications", Some(bad_time)).await;
    assert_eq!(code, 400);

    // A window from an hour ago to an hour ahead is quiet now, at any time of day.
    let now = chrono::Utc::now();
    let hm = |t: chrono::DateTime<chrono::Utc>| t.format("%H:%M").to_string();
    let start = hm(now - chrono::Duration::hours(1));
    let around_now = put(
        json!({"enabled": true, "start": start, "end": hm(now + chrono::Duration::hours(1)), "tz": "UTC"}),
    );
    let (code, b) = http(addr, "PUT", "/api/settings/notifications", Some(around_now)).await;
    assert_eq!(code, 200, "{b}");
    assert_eq!(b["quiet_now"], true, "{b}");
    let (_, got) = http(addr, "GET", "/api/settings/notifications", None).await;
    assert_eq!(got["kinds"]["turn_done"], true);
    assert_eq!(got["quiet_hours"]["start"], start.as_str());
    assert_eq!(got["quiet_now"], true);
    assert!(got["quiet_until"].is_string(), "{got}");
}
