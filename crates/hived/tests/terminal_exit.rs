//! M6-R166: hived reports the end of a shell with a close code, and only that.

use futures_util::{SinkExt, StreamExt};
use hived::terminal::EXIT_CLOSE_CODE;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

mod common;
use common::{Ws, serve, supervisor};

const EPHEMERAL: &str = "target=host&cwd=/tmp";

async fn http(addr: SocketAddr, method: &str, path: &str, body: &str) -> Value {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    serde_json::from_str(out.split_once("\r\n\r\n").unwrap().1).unwrap()
}

/// A registered terminal, as the query of its socket.
async fn create(addr: SocketAddr) -> (String, String) {
    let body = json!({"target": "host", "cwd": "/tmp"}).to_string();
    let t = http(addr, "POST", "/api/terminals", &body).await;
    let id = t["id"].as_str().unwrap().to_string();
    (format!("id={id}"), id)
}

async fn attach(addr: SocketAddr, query: &str) -> Ws {
    let url = format!("ws://{addr}/api/ws/terminal?{query}");
    tokio_tungstenite::connect_async(&url).await.unwrap().0
}

async fn send(ws: &mut Ws, text: &str) {
    ws.send(Message::Text(text.to_string().into())).await.unwrap();
}

/// Reads to the end of the socket: its text, and the code hived closed it with.
async fn read_end(ws: &mut Ws) -> (String, Option<u16>) {
    let mut seen = String::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(60), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => seen.push_str(&t),
            Ok(Some(Ok(Message::Close(frame)))) => return (seen, frame.map(|f| f.code.into())),
            Ok(Some(Ok(_))) => {}
            Ok(_) => return (seen, None),
            Err(_) => panic!("the socket did not end; saw {seen:?}"),
        }
    }
}

#[tokio::test]
async fn the_end_of_a_shell_closes_its_socket_with_its_own_code() {
    let addr = serve(supervisor(None)).await;
    let (registered, _) = create(addr).await;
    for query in [EPHEMERAL, registered.as_str()] {
        let mut ws = attach(addr, query).await;
        send(&mut ws, "false; exit\r").await;
        let (text, code) = read_end(&mut ws).await;
        assert!(text.contains("[process exited with code 1]"), "{text:?}");
        assert_eq!(code, Some(EXIT_CLOSE_CODE), "{query}");
    }
    // Who attaches later gets the same code.
    let (_, code) = read_end(&mut attach(addr, &registered).await).await;
    assert_eq!(code, Some(EXIT_CLOSE_CODE));
}

#[tokio::test]
async fn ctrl_d_and_an_exit_beside_a_background_job_are_reported() {
    let addr = serve(supervisor(None)).await;
    for input in ["\x04", "sleep 30 & exit\r"] {
        let mut ws = attach(addr, EPHEMERAL).await;
        // Bash reads Ctrl+D as the end of input only at its prompt.
        while !matches!(ws.next().await, Some(Ok(Message::Text(_)))) {}
        send(&mut ws, input).await;
        assert_eq!(read_end(&mut ws).await.1, Some(EXIT_CLOSE_CODE), "{input:?}");
    }
}

#[tokio::test]
async fn an_exit_ends_only_its_own_shell() {
    let addr = serve(supervisor(None)).await;
    let mut a = attach(addr, EPHEMERAL).await;
    let mut b = attach(addr, EPHEMERAL).await;
    send(&mut a, "exit\r").await;
    assert_eq!(read_end(&mut a).await.1, Some(EXIT_CLOSE_CODE));
    send(&mut b, "echo still-''here; exit 3\r").await;
    let (text, code) = read_end(&mut b).await;
    assert!(text.contains("still-here"), "{text:?}");
    assert_eq!(code, Some(EXIT_CLOSE_CODE));
}

/// A shell reads its profile from HOME, so this runs in a process of its own.
#[test]
fn a_shell_that_ends_before_any_key_is_not_reported() {
    let home = std::env::temp_dir().join(format!("hived-exit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join(".bash_profile"), "echo bad-profile; sleep 1; exit 7\n").unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "with_a_profile_that_exits"])
        .env("HOME", &home)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[tokio::test]
#[ignore = "run by a_shell_that_ends_before_any_key_is_not_reported"]
async fn with_a_profile_that_exits() {
    let addr = serve(supervisor(None)).await;
    let (registered, _) = create(addr).await;
    for query in [EPHEMERAL, registered.as_str()] {
        let mut ws = attach(addr, query).await;
        // A resize is not a key.
        send(&mut ws, r#"{"type":"resize","cols":90,"rows":20}"#).await;
        let (text, code) = read_end(&mut ws).await;
        assert!(text.contains("bad-profile"), "{text:?}");
        assert!(text.contains("[process exited with code 7]"), "{text:?}");
        assert_ne!(code, Some(EXIT_CLOSE_CODE), "{query}");
    }
}

#[tokio::test]
async fn a_shell_that_is_closed_or_killed_is_not_reported() {
    let addr = serve(supervisor(None)).await;
    let (registered, id) = create(addr).await;
    let mut ws = attach(addr, &registered).await;
    send(&mut ws, "echo typed\r").await;
    http(addr, "DELETE", &format!("/api/terminals/{id}"), "").await;
    assert_ne!(read_end(&mut ws).await.1, Some(EXIT_CLOSE_CODE));

    // As when the system stops: a signal ends the shell, not its user.
    let mut ws = attach(addr, EPHEMERAL).await;
    send(&mut ws, "kill -9 $$\r").await;
    assert_ne!(read_end(&mut ws).await.1, Some(EXIT_CLOSE_CODE));
}

#[tokio::test]
async fn stopping_hived_is_not_reported() {
    let dir = std::env::temp_dir().join(format!("hived-stop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_hived"))
        .env("HIVE_HOME", &dir)
        .env("HIVED_DB", dir.join("hived.db"))
        .env("HIVED_LISTEN", addr.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    // Wait for hived to accept WebSocket connections.
    let mut ws = None;
    for _ in 0..100 {
        if let Ok((sock, _)) =
            tokio_tungstenite::connect_async(&format!("ws://{addr}/api/ws/terminal?{EPHEMERAL}"))
                .await
        {
            ws = Some(sock);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut ws = ws.expect("hived did not accept websocket");
    send(&mut ws, "echo stop-''check\r").await;
    let mut saw = String::new();
    while !saw.contains("stop-check") {
        match tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => saw.push_str(&t),
            other => panic!("did not see output before stopping hived: {other:?}"),
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let (_, code) = read_end(&mut ws).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert_ne!(code, Some(EXIT_CLOSE_CODE));
}
