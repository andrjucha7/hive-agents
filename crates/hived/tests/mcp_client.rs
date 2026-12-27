//! M6 S6b: the MCP test connection (stdio and streamable HTTP), the stored
//! status and tools, the per-server logs, and secret redaction.

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use hived::events::Start;
use hived::mcp::ServerInput;
use hived::mcp::client::{LogLine, Status, probe, set_timeout};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const KEY: &str = "sk-VERY-SECRET-42";

fn fake() -> String {
    format!("{}/tests/fixtures/fake_mcp.sh", env!("CARGO_MANIFEST_DIR"))
}

fn input(v: Value) -> ServerInput {
    serde_json::from_value(v).unwrap()
}

fn stdio(name: &str, mode: &str) -> ServerInput {
    input(json!({
        "name": name, "transport": "stdio", "command": fake(),
        "args": [mode], "env_keys": ["API_KEY"], "auth": "env"
    }))
}

fn secrets() -> BTreeMap<String, String> {
    BTreeMap::from([("API_KEY".to_string(), KEY.to_string())])
}

fn all(lines: &[LogLine]) -> String {
    lines
        .iter()
        .map(|l| format!("{} {}\n", l.level, l.line))
        .collect()
}

#[test]
fn stdio_lists_tools_and_hides_secrets() {
    let (out, logs) = probe(&stdio("a", "ok"), &secrets(), Duration::from_secs(10));
    assert_eq!(out.status, Status::Ok, "{:?}", out.error);
    let names: Vec<_> = out.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["echo", "add"]);
    assert_eq!(
        out.tools[1].description.as_deref(),
        Some("Adds two numbers")
    );
    let text = all(&logs);
    assert!(text.contains("initialize"), "{text}");
    assert!(text.contains("tools/list"), "{text}");
    assert!(text.contains("stderr env API_KEY=***"), "{text}");
    assert!(!text.contains(KEY), "{text}");
}

#[test]
fn stdio_hang_times_out() {
    let t = Instant::now();
    let (out, logs) = probe(&stdio("a", "hang"), &secrets(), Duration::from_secs(1));
    assert_eq!(out.status, Status::Error);
    assert!(out.error.unwrap().contains("no answer"));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(!all(&logs).contains(KEY));
}

#[test]
fn stdio_exit_reports_stderr_without_the_secret() {
    let (out, logs) = probe(&stdio("a", "exit"), &secrets(), Duration::from_secs(10));
    assert_eq!(out.status, Status::Error);
    let err = out.error.unwrap();
    assert!(err.contains("code 3"), "{err}");
    assert!(err.contains("fatal: bad key ***"), "{err}");
    let text = all(&logs);
    assert!(text.contains("stderr fatal: bad key ***"), "{text}");
    assert!(!text.contains(KEY), "{text}");
}

#[test]
fn wrong_command_is_an_error() {
    let mut def = stdio("a", "ok");
    def.command = Some("/nonexistent/mcp-server".into());
    let (out, logs) = probe(&def, &secrets(), Duration::from_secs(5));
    assert_eq!(out.status, Status::Error);
    assert!(out.error.unwrap().contains("cannot start"));
    assert!(!logs.is_empty());
}

#[test]
fn oauth_needs_the_cli_login() {
    let def = input(json!({
        "name": "a", "transport": "http", "url": "http://127.0.0.1:1/mcp", "auth": "oauth"
    }));
    let (out, _) = probe(&def, &BTreeMap::new(), Duration::from_secs(5));
    assert_eq!(out.status, Status::AuthRequired);
    assert!(out.error.unwrap().contains("log in through the CLI"));
}

/// A streamable HTTP server: bearer auth, a session id, a JSON and an SSE answer.
async fn mcp_http(headers: HeaderMap, Json(req): Json<Value>) -> Response {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if auth != Some(&format!("Bearer {KEY}")) {
        return (StatusCode::UNAUTHORIZED, "no").into_response();
    }
    let id = req["id"].clone();
    match req["method"].as_str() {
        Some("initialize") => (
            [("mcp-session-id", "s-1")],
            Json(json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-06-18", "serverInfo": {"name": "web", "version": "2"}}})),
        )
            .into_response(),
        Some("tools/list") => {
            assert_eq!(headers.get("mcp-session-id").unwrap(), "s-1");
            let msg = json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [
                {"name": "search", "description": "Searches"}]}});
            let body = format!("event: message\ndata: {msg}\n\n");
            ([("content-type", "text/event-stream")], body).into_response()
        }
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

async fn http_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/mcp", post(mcp_http));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/mcp")
}

#[tokio::test(flavor = "multi_thread")]
async fn http_with_bearer_lists_tools() {
    let url = http_server().await;
    let def = input(json!({
        "name": "web", "transport": "http", "url": url,
        "header_keys": ["Authorization"], "auth": "bearer"
    }));
    let with = BTreeMap::from([("Authorization".to_string(), KEY.to_string())]);
    let d = def.clone();
    let (out, logs) = tokio::task::spawn_blocking(move || probe(&d, &with, Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(out.status, Status::Ok, "{:?} {}", out.error, all(&logs));
    assert_eq!(out.tools[0].name, "search");
    assert!(!all(&logs).contains(KEY));

    let (out, _) =
        tokio::task::spawn_blocking(move || probe(&def, &BTreeMap::new(), Duration::from_secs(5)))
            .await
            .unwrap();
    assert_eq!(out.status, Status::AuthRequired);
}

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

#[tokio::test(flavor = "multi_thread")]
async fn post_test_stores_tools_rules_and_logs() {
    set_timeout(Duration::from_secs(3));
    let sup = supervisor(None);
    let s = sup.store.create_mcp_server(&stdio("fake", "ok")).unwrap();
    sup.store
        .set_mcp_secrets(&s.id, &[("API_KEY".into(), Some(KEY.into()))])
        .unwrap();
    sup.store
        .set_mcp_tool_rule(&s.id, "gone", Some("deny"))
        .unwrap();
    sup.store
        .set_mcp_tool_rule(&s.id, "add", Some("ask"))
        .unwrap();
    let addr = serve(sup.clone()).await;
    let before = sup.events.last_seq();

    let (code, body) = http(addr, "POST", &format!("/api/mcp/servers/{}/test", s.id)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["status"], "ok");
    assert!(body["checked_at"].as_i64().unwrap() > 0);
    assert_eq!(body["tools"].as_array().unwrap().len(), 2);
    assert_eq!(sup.events.last_seq(), before + 1);
    let (_, Start::Replay(r), _) = sup
        .events
        .subscribe(Some(before), Some(sup.events.boot_id()))
    else {
        panic!("no replay")
    };
    assert!(r[0].contains("\"mcp_changed\""));

    let (code, body) = http(addr, "GET", &format!("/api/mcp/servers/{}/tools", s.id)).await;
    assert_eq!(code, 200);
    assert_eq!(body["status"], "ok");
    let tools = body["tools"].as_array().unwrap();
    let find = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap().clone();
    assert_eq!(find("echo")["rule"], "inherit");
    assert_eq!(find("echo")["missing"], false);
    assert_eq!(find("add")["rule"], "ask");
    assert_eq!(find("gone")["rule"], "deny");
    assert_eq!(find("gone")["missing"], true);

    let (code, body) = http(
        addr,
        "GET",
        &format!("/api/mcp/servers/{}/logs?limit=2", s.id),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(body["logs"].as_array().unwrap().len(), 2);
    let (_, body) = http(addr, "GET", &format!("/api/mcp/servers/{}/logs", s.id)).await;
    let text = body.to_string();
    assert!(
        text.contains("initialize") && text.contains("API_KEY=***"),
        "{text}"
    );
    assert!(!text.contains(KEY));

    let (code, _) = http(addr, "POST", "/api/mcp/servers/nope/test").await;
    assert_eq!(code, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn hanging_and_exiting_servers_store_error() {
    set_timeout(Duration::from_secs(2));
    let sup = supervisor(None);
    let hang = sup.store.create_mcp_server(&stdio("hang", "hang")).unwrap();
    let exit = sup.store.create_mcp_server(&stdio("exit", "exit")).unwrap();
    let addr = serve(sup.clone()).await;

    let path = format!("/api/mcp/servers/{}/test", hang.id);
    let pending = tokio::spawn(async move { http(addr, "POST", &path).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = Instant::now();
    let (code, _) = http(addr, "GET", "/api/mcp/servers").await;
    assert_eq!(code, 200);
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "the runtime is blocked"
    );
    let (code, body) = pending.await.unwrap();
    assert_eq!(code, 200);
    assert_eq!(body["status"], "error");
    assert!(body["error"].as_str().unwrap().contains("no answer"));

    let (_, body) = http(addr, "POST", &format!("/api/mcp/servers/{}/test", exit.id)).await;
    assert_eq!(body["status"], "error");
    let (_, body) = http(addr, "GET", &format!("/api/mcp/servers/{}/tools", exit.id)).await;
    assert_eq!(body["status"], "error");
    let (_, logs) = http(addr, "GET", &format!("/api/mcp/servers/{}/logs", exit.id)).await;
    assert!(logs.to_string().contains("fatal: bad key"), "{logs}");
}

#[tokio::test(flavor = "multi_thread")]
async fn oauth_test_stores_no_token() {
    let sup = supervisor(None);
    let def = input(json!({
        "name": "o", "transport": "http", "url": "http://127.0.0.1:1/mcp", "auth": "oauth"
    }));
    let s = sup.store.create_mcp_server(&def).unwrap();
    let addr = serve(sup.clone()).await;
    let (_, body) = http(addr, "POST", &format!("/api/mcp/servers/{}/test", s.id)).await;
    assert_eq!(body["status"], "auth_required");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("log in through the CLI")
    );
    let got = sup.store.get_mcp_server(&s.id).unwrap().unwrap();
    assert!(got.secrets.is_empty(), "hive stores no OAuth token");
}

#[test]
fn logs_keep_the_newest_500_per_server() {
    let store = hived::store::Store::memory().unwrap();
    let a = store.create_mcp_server(&stdio("a", "ok")).unwrap();
    let b = store.create_mcp_server(&stdio("b", "ok")).unwrap();
    let lines: Vec<LogLine> = (0..600)
        .map(|i| LogLine::new("info", format!("line {i}")))
        .collect();
    store.append_mcp_logs(&a.id, &lines).unwrap();
    store.append_mcp_logs(&b.id, &lines[..3]).unwrap();
    let got = store.mcp_logs(&a.id, 1000).unwrap();
    assert_eq!(got.len(), 500);
    assert_eq!(got[0].line, "line 100");
    assert_eq!(got[499].line, "line 599");
    assert_eq!(store.mcp_logs(&b.id, 1000).unwrap().len(), 3);
    assert_eq!(store.mcp_logs(&a.id, 2).unwrap()[1].line, "line 599");
}

/// A server that answers every request slowly and always offers one more page,
/// redirects `/hop` to `/away`, and echoes the key in a 400 on `/echo`.
async fn tricky_server(hits: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> String {
    use axum::routing::any;
    use std::sync::atomic::Ordering;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let slow = |Json(req): Json<Value>| async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": {
            "protocolVersion": "2025-06-18", "tools": [], "nextCursor": "more"}}))
    };
    let echo = |headers: HeaderMap| async move {
        let key = headers
            .get("x-api-key")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        (
            StatusCode::BAD_REQUEST,
            format!("{}{key} was refused", "x".repeat(190)),
        )
    };
    let away = move |headers: HeaderMap| async move {
        if headers.contains_key("x-api-key") {
            hits.fetch_add(1, Ordering::SeqCst);
        }
        StatusCode::OK
    };
    let app = axum::Router::new()
        .route("/slow", post(slow))
        .route("/echo", post(echo))
        .route(
            "/hop",
            any(|| async { (StatusCode::FOUND, [("location", "/away")]) }),
        )
        .route("/away", any(away));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn probe_http(
    base: &str,
    path: &str,
    timeout: Duration,
) -> (hived::mcp::client::Outcome, Vec<LogLine>) {
    let def = input(json!({
        "name": "web", "transport": "http", "url": format!("{base}{path}"),
        "header_keys": ["X-Api-Key"], "auth": "env"
    }));
    let with = BTreeMap::from([("X-Api-Key".to_string(), KEY.to_string())]);
    tokio::task::spawn_blocking(move || probe(&def, &with, timeout))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn http_test_keeps_one_deadline_across_requests() {
    let base = tricky_server(Default::default()).await;
    let t = Instant::now();
    let (out, _) = probe_http(&base, "/slow", Duration::from_secs(1)).await;
    assert_eq!(out.status, Status::Error);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn http_test_follows_no_redirect_with_the_secret() {
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let base = tricky_server(hits.clone()).await;
    let (out, _) = probe_http(&base, "/hop", Duration::from_secs(5)).await;
    assert_eq!(out.status, Status::Error);
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the key went to /away"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn http_error_body_hides_a_secret_cut_by_the_limit() {
    let base = tricky_server(Default::default()).await;
    let (out, logs) = probe_http(&base, "/echo", Duration::from_secs(5)).await;
    assert_eq!(out.status, Status::Error);
    let err = out.error.unwrap();
    assert!(!err.contains(&KEY[..8]), "{err}");
    assert!(!all(&logs).contains(&KEY[..8]));
}

#[test]
fn stderr_flood_keeps_the_log_small() {
    let (out, logs) = probe(&stdio("a", "flood"), &secrets(), Duration::from_secs(10));
    assert_eq!(out.status, Status::Ok, "{:?}", out.error);
    assert!(logs.len() <= 500, "{} lines", logs.len());
    assert!(logs.iter().all(|l| l.line.len() <= 4096));
    assert!(all(&logs).contains("<- tools/list"));
}

/// Answers every request over SSE and keeps the stream open afterwards.
async fn open_sse(Json(req): Json<Value>) -> Response {
    use futures_util::StreamExt;
    if req.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let msg = json!({"jsonrpc": "2.0", "id": req["id"], "result": {
        "protocolVersion": "2025-06-18", "tools": [{"name": "open"}]}});
    let first = format!("event: message\ndata: {msg}\n\n");
    let stream = futures_util::stream::once(async move { Ok::<_, std::io::Error>(first) })
        .chain(futures_util::stream::pending());
    let body = axum::body::Body::from_stream(stream);
    ([("content-type", "text/event-stream")], body).into_response()
}

#[tokio::test(flavor = "multi_thread")]
async fn http_sse_answer_on_an_open_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/mcp", post(open_sse));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let t = Instant::now();
    let (out, logs) = probe_http(&format!("http://{addr}"), "/mcp", Duration::from_secs(3)).await;
    assert_eq!(out.status, Status::Ok, "{:?} {}", out.error, all(&logs));
    assert_eq!(out.tools[0].name, "open");
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

#[test]
fn stderr_hides_a_secret_that_spans_lines() {
    let pem = "-----BEGIN KEY-----\nMIIBOgIBAAJBAKj34GkxFhD9\n-----END KEY-----";
    let with = BTreeMap::from([("API_KEY".to_string(), pem.to_string())]);
    let (out, logs) = probe(&stdio("a", "ok"), &with, Duration::from_secs(10));
    assert_eq!(out.status, Status::Ok, "{:?}", out.error);
    assert!(
        !all(&logs).contains("MIIBOgIBAAJBAKj34GkxFhD9"),
        "{}",
        all(&logs)
    );
}
