//! The folder in which a shell is now, also after `cd` (M6-R196).

mod common;

use common::{serve, supervisor};
use futures_util::SinkExt;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use hived::terminal::folder_of;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

async fn http(addr: SocketAddr, method: &str, path: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn temp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-cwd-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    dir.canonicalize().unwrap()
}

/// Asks until the answer is as expected: the shell needs a moment for a command.
async fn until(addr: SocketAddr, id: &str, what: &str, ok: impl Fn(u16, &Value) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let (status, body) = http(addr, "GET", &format!("/api/terminals/{id}/cwd"), "").await;
        if ok(status, &body) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {what}: {status} {body}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn follows_a_cd_and_says_when_the_folder_or_the_shell_is_gone() {
    let dir = temp();
    let addr = serve(supervisor(None)).await;
    let body = json!({"target": "host", "cwd": dir}).to_string();
    let (_, made) = http(addr, "POST", "/api/terminals", &body).await;
    let id = made["id"].as_str().unwrap();
    until(addr, id, "the start", |s, b| s == 200 && b["cwd"] == json!(dir)).await;

    let url = format!("ws://{addr}/api/ws/terminal?id={id}");
    let mut ws = tokio_tungstenite::connect_async(&url).await.unwrap().0;
    let mut line = async |text: &str| ws.send(Message::Text(format!("{text}\r").into())).await.unwrap();
    line("cd sub").await;
    until(addr, id, "after cd", |s, b| s == 200 && b["cwd"] == json!(dir.join("sub"))).await;
    // What runs in the shell has its own folder.
    line("(cd / && sleep 1); cd ..").await;
    until(addr, id, "back", |s, b| s == 200 && b["cwd"] == json!(dir)).await;

    line("cd sub && rmdir ../sub").await;
    let says = |b: &Value, part: &str| b["error"].as_str().is_some_and(|e| e.contains(part));
    until(addr, id, "a deleted folder", |s, b| s == 409 && says(b, "no longer exists")).await;
    line("exit").await;
    until(addr, id, "a dead terminal", |s, b| s == 409 && says(b, "has ended")).await;
    let (status, body) = http(addr, "GET", "/api/terminals/nope/cwd", "").await;
    assert_eq!((status, says(&body, "no such terminal")), (404, true), "{body}");
}

/// Root reads each process, so as root this runs again as a user without rights.
#[test]
fn says_when_the_process_is_of_another_user() {
    if std::fs::metadata("/proc/self").unwrap().uid() != 0 {
        return as_another_user();
    }
    let copy = temp().join("test");
    std::fs::set_permissions(copy.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let out = std::process::Command::new(&copy)
        .args(["--ignored", "--exact", "as_another_user"])
        .current_dir("/")
        .uid(65534)
        .gid(65534)
        .output()
        .unwrap();
    std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
#[ignore = "run by says_when_the_process_is_of_another_user"]
fn as_another_user() {
    assert!(folder_of(1).unwrap_err().contains("another user"));
}

#[tokio::test]
async fn needs_a_sign_in() {
    let auth = AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() };
    let sup = Supervisor::new(Arc::new(Store::memory().unwrap()), Arc::new(FakeRuntime::default()), RestartPolicy::default())
        .with_auth_config(auth);
    let addr = serve(Arc::new(sup)).await;
    assert_eq!(http(addr, "GET", "/api/terminals/x/cwd", "").await.0, 401);
}
