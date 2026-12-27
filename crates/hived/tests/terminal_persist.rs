//! M6-R4: terminals live in the daemon and outlive their sockets.

use futures_util::{SinkExt, StreamExt};
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use hived::terminal::{SCROLLBACK_CAP, decode_utf8, plain_tail, trim_scrollback};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

mod common;
use common::{Ws, serve, supervisor};

async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, String) {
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
    (code, body.to_string())
}

async fn create(addr: std::net::SocketAddr) -> String {
    let (code, body) = http(
        addr,
        "POST",
        "/api/terminals",
        Some(json!({"target": "host", "cwd": "/tmp", "cols": 80, "rows": 24})),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["id"].as_str().unwrap().to_string()
}

async fn list(addr: std::net::SocketAddr) -> Vec<Value> {
    let (code, body) = http(addr, "GET", "/api/terminals", None).await;
    assert_eq!(code, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["terminals"].as_array().unwrap().clone()
}

async fn attach(addr: std::net::SocketAddr, id: &str) -> Ws {
    let url = format!("ws://{addr}/api/ws/terminal?id={id}");
    tokio_tungstenite::connect_async(&url).await.unwrap().0
}

/// Reads frames until the collected text contains `needle`; returns all text read.
async fn read_until(ws: &mut Ws, needle: &str) -> String {
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !seen.contains(needle) {
        let msg = tokio::time::timeout_at(deadline, ws.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {needle:?}; saw {seen:?}"));
        match msg {
            Some(Ok(Message::Text(t))) => seen.push_str(&t),
            Some(Ok(_)) => {}
            _ => panic!("socket ended before {needle:?}; saw {seen:?}"),
        }
    }
    seen
}

async fn send(ws: &mut Ws, text: &str) {
    ws.send(Message::Text(text.to_string().into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn create_list_and_delete_a_terminal() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let all = list(addr).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["id"], id.as_str());
    assert_eq!(all[0]["alive"], true);
    assert_eq!(all[0]["cwd"], "/tmp");
    assert!(all[0]["created_at"].as_i64().unwrap() > 0);
    assert!(all[0].get("title").is_some() && all[0].get("session_id").is_some());

    let (code, _) = http(addr, "DELETE", &format!("/api/terminals/{id}"), None).await;
    assert_eq!(code, 200);
    assert!(list(addr).await.is_empty());
    let (code, _) = http(addr, "DELETE", &format!("/api/terminals/{id}"), None).await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn closing_the_socket_keeps_the_shell_and_reattach_replays_scrollback() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut ws = attach(addr, &id).await;
    send(&mut ws, "echo h''i-one\r").await;
    read_until(&mut ws, "hi-one").await;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(list(addr).await[0]["alive"], true);
    let mut ws = attach(addr, &id).await;
    let first = match ws.next().await {
        Some(Ok(Message::Text(t))) => t.to_string(),
        other => panic!("expected scrollback, got {other:?}"),
    };
    assert!(first.contains("hi-one"), "scrollback first: {first:?}");
    send(&mut ws, "echo h''i-two\r").await;
    let live = read_until(&mut ws, "hi-two").await;
    assert!(
        !live.contains("hi-one"),
        "no duplicate of scrollback: {live:?}"
    );
}

#[tokio::test]
async fn two_sockets_share_one_terminal() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut a = attach(addr, &id).await;
    let mut b = attach(addr, &id).await;
    send(&mut a, "echo from-''a\r").await;
    read_until(&mut a, "from-a").await;
    read_until(&mut b, "from-a").await;
    send(&mut b, "echo from-''b\r").await;
    read_until(&mut a, "from-b").await;
    read_until(&mut b, "from-b").await;

    // The last resize wins.
    send(&mut a, r#"{"type":"resize","cols":100,"rows":30}"#).await;
    send(&mut b, r#"{"type":"resize","cols":90,"rows":20}"#).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    send(&mut a, "stty size | sed 's/ /x/'\r").await;
    read_until(&mut a, "20x90").await;
}

#[tokio::test]
async fn an_exited_shell_is_not_alive_and_attach_gets_scrollback_and_exit_line() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut ws = attach(addr, &id).await;
    send(&mut ws, "echo bye-''now; exit\r").await;
    read_until(&mut ws, "[process exited").await;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(list(addr).await[0]["alive"], false);

    let mut ws = attach(addr, &id).await;
    let text = read_until(&mut ws, "[process exited").await;
    assert!(text.contains("bye-now"), "{text:?}");

    let (code, _) = http(addr, "DELETE", &format!("/api/terminals/{id}"), None).await;
    assert_eq!(code, 200);
    assert!(list(addr).await.is_empty());
}

#[tokio::test]
async fn delete_ends_the_terminal_even_when_a_background_job_holds_the_pty() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut ws = attach(addr, &id).await;
    send(&mut ws, "sleep 30 & echo job-''started\r").await;
    read_until(&mut ws, "job-started").await;

    let (code, _) = http(addr, "DELETE", &format!("/api/terminals/{id}"), None).await;
    assert_eq!(code, 200);
    // The terminal's output ends (and frees the PTY), even though `sleep` keeps it open.
    read_until(&mut ws, "[process exited").await;
}

#[tokio::test]
async fn a_shell_that_exits_with_a_background_job_is_not_alive() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut ws = attach(addr, &id).await;
    send(&mut ws, "sleep 30 & echo last-''words; exit\r").await;
    let text = read_until(&mut ws, "[process exited").await;
    assert!(text.contains("last-words"), "{text:?}");
    assert_eq!(list(addr).await[0]["alive"], false);
}

#[tokio::test]
async fn a_client_that_falls_behind_keeps_its_ephemeral_shell() {
    let addr = serve(supervisor(None)).await;
    let url = format!("ws://{addr}/api/ws/terminal?target=host&cwd=/tmp");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    // Flood the socket while the client does not read, so the live channel overflows.
    send(&mut ws, "head -c 10000000 /dev/zero | tr '\\0' x; echo\r").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    send(&mut ws, "echo still-''here\r").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut tail = String::new();
    loop {
        match tokio::time::timeout_at(deadline, ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => tail.push_str(&t),
            Ok(Some(Ok(_))) => {}
            other => panic!("socket ended during the flood: {other:?}"),
        }
        if tail.contains("still-here") {
            break;
        }
        let keep = tail.len().saturating_sub(64);
        tail.drain(..tail.floor_char_boundary(keep));
    }
}

#[tokio::test]
async fn the_old_socket_without_id_still_opens_an_ephemeral_shell() {
    let addr = serve(supervisor(None)).await;
    let url = format!("ws://{addr}/api/ws/terminal?target=host&cwd=/tmp");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    send(&mut ws, "echo eph''emeral\r").await;
    read_until(&mut ws, "ephemeral").await;
    assert!(
        list(addr).await.is_empty(),
        "ephemeral terminals are not listed"
    );
}

#[tokio::test]
async fn output_returns_the_last_lines_without_ansi() {
    let addr = serve(supervisor(None)).await;
    let id = create(addr).await;
    let mut ws = attach(addr, &id).await;
    send(
        &mut ws,
        "printf '\\033[31mred-''line\\033[0m\\nl2\\nl3\\n'\r",
    )
    .await;
    read_until(&mut ws, "red-line").await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (code, body) = http(
        addr,
        "GET",
        &format!("/api/terminals/{id}/output?lines=50"),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert!(body.contains("red-line\nl2\nl3"), "{body:?}");
    assert!(!body.contains('\x1b') && !body.contains('\r'), "{body:?}");

    let (_, body) = http(
        addr,
        "GET",
        &format!("/api/terminals/{id}/output?lines=2"),
        None,
    )
    .await;
    assert_eq!(body.lines().count(), 2, "{body:?}");
}

#[tokio::test]
async fn at_most_32_terminals() {
    let addr = serve(supervisor(None)).await;
    for _ in 0..32 {
        create(addr).await;
    }
    let (code, _) = http(addr, "POST", "/api/terminals", Some(json!({"cwd": "/tmp"}))).await;
    assert_eq!(code, 429);
}

const FULL: &str = "at most 32 terminals";

/// Opens a short-lived terminal; `None` if hived refused it with a message.
async fn open_short(addr: std::net::SocketAddr) -> Option<Ws> {
    let url = format!("ws://{addr}/api/ws/terminal?target=host&cwd=/tmp");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    // A refused socket can be closed already.
    let _ = ws.send(Message::Text("echo rea''dy\r".into())).await;
    let mut seen = String::new();
    while !seen.contains("ready") {
        match tokio::time::timeout(Duration::from_secs(60), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => seen.push_str(&t),
            Ok(Some(Ok(_))) => {}
            _ => panic!("no shell and no message; saw {seen:?}"),
        }
        if seen.contains(FULL) {
            return None;
        }
    }
    Some(ws)
}

/// Waits for the place of a terminal that ends.
async fn open_short_soon(addr: std::net::SocketAddr) -> Ws {
    for _ in 0..100 {
        if let Some(ws) = open_short(addr).await {
            return ws;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no place became free");
}

#[tokio::test(flavor = "multi_thread")]
async fn registered_and_short_lived_terminals_share_one_limit() {
    let addr = serve(supervisor(None)).await;
    let body = json!({"target": "host", "cwd": "/tmp"});
    let posts = (0..20).map(|_| http(addr, "POST", "/api/terminals", Some(body.clone())));
    let (posts, shorts) = tokio::join!(
        futures_util::future::join_all(posts),
        futures_util::future::join_all((0..20).map(|_| open_short(addr))),
    );
    let ids: Vec<String> = (posts.iter().filter(|(code, _)| *code == 200))
        .map(|(_, b)| serde_json::from_str::<Value>(b).unwrap()["id"].as_str().unwrap().to_string())
        .collect();
    let mut shorts: Vec<Ws> = shorts.into_iter().flatten().collect();
    assert_eq!(ids.len() + shorts.len(), 32);
    let (code, text) = http(addr, "POST", "/api/terminals", Some(body)).await;
    assert!(code == 429 && text.contains(FULL), "{code} {text}");
    assert!(open_short(addr).await.is_none());

    // A socket that breaks off, one that says goodbye, and a deleted terminal each free a place.
    drop(shorts.pop().unwrap());
    let a = open_short_soon(addr).await;
    shorts.pop().unwrap().close(None).await.unwrap();
    let b = open_short_soon(addr).await;
    http(addr, "DELETE", &format!("/api/terminals/{}", ids[0]), None).await;
    let c = open_short_soon(addr).await;
    assert!(open_short(addr).await.is_none());
    drop((a, b, c));
}

#[tokio::test]
async fn a_failed_start_frees_its_place() {
    let addr = serve(supervisor(None)).await;
    for _ in 0..33 {
        // A container terminal without a session cannot start.
        let url = format!("ws://{addr}/api/ws/terminal?target=container");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        read_until(&mut ws, "session_id required").await;
    }
    for _ in 0..31 {
        create(addr).await;
    }
    open_short_soon(addr).await;
}

#[tokio::test]
async fn refused_terminal_strips_control_bytes_and_closes_on_client_close() {
    let addr = serve(supervisor(None)).await;
    let url = format!("ws://{addr}/api/ws/terminal?target=container&session_id=%1b]0;bad%07x");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let msg = read_until(&mut ws, "not found:").await;
    assert!(!msg.contains('\x1b') && !msg.contains('\x07'), "{msg:?}");
    ws.send(Message::Close(None)).await.unwrap();
    let end = tokio::time::timeout(Duration::from_secs(2), async {
        while matches!(ws.next().await, Some(Ok(_))) {}
    })
    .await;
    assert!(end.is_ok(), "server did not close promptly after client Close");
}

#[tokio::test]
async fn open_terminals_count_includes_short_lived_ones() {
    let addr = serve(supervisor(None)).await;
    let count = || async {
        let (code, body) = http(addr, "GET", "/api/system/update", None).await;
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["waiting"]["terminals"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(count().await, 0);
    let ws = open_short(addr).await.expect("short-lived terminal opened");
    assert_eq!(count().await, 1);
    let id = create(addr).await;
    assert_eq!(count().await, 2);
    drop(ws);
    let mut left = count().await;
    for _ in 0..100 {
        if left == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        left = count().await;
    }
    assert_eq!(left, 1);
    http(addr, "DELETE", &format!("/api/terminals/{id}"), None).await;
    assert_eq!(count().await, 0);
}

#[tokio::test]
async fn terminals_need_auth() {
    let cfg = AuthConfig {
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    };
    let sup = Supervisor::new(
        Arc::new(Store::memory().unwrap()),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_auth_config(cfg);
    let addr = serve(Arc::new(sup)).await;
    let (code, _) = http(addr, "GET", "/api/terminals", None).await;
    assert_eq!(code, 401);
    let (code, _) = http(addr, "POST", "/api/terminals", Some(json!({}))).await;
    assert_eq!(code, 401);
    let err = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/terminal?id=x"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");
}

#[test]
fn a_multibyte_char_split_across_reads_is_not_lost() {
    let mut pending = Vec::new();
    let bytes = "aé€b".as_bytes();
    let a = decode_utf8(&mut pending, &bytes[..2]);
    let b = decode_utf8(&mut pending, &bytes[2..4]);
    let c = decode_utf8(&mut pending, &bytes[4..]);
    assert_eq!(format!("{a}{b}{c}"), "aé€b");
    assert_eq!(decode_utf8(&mut Vec::new(), b"x\xffy"), "x\u{FFFD}y");
}

#[test]
fn scrollback_keeps_the_newest_bytes_on_a_char_boundary() {
    let mut s = "ab€€".to_string();
    trim_scrollback(&mut s, 4);
    assert_eq!(s, "€");
    let mut big = "x".repeat(SCROLLBACK_CAP + 10);
    trim_scrollback(&mut big, SCROLLBACK_CAP);
    assert_eq!(big.len(), SCROLLBACK_CAP);
}

#[test]
fn plain_tail_strips_ansi_and_keeps_the_last_lines() {
    let t = "one\r\n\x1b[31mtwo\x1b[0m\r\n\x1b]0;title\x07three";
    assert_eq!(plain_tail(t, 2), "two\nthree");
    assert_eq!(plain_tail(t, 9), "one\ntwo\nthree");
}
