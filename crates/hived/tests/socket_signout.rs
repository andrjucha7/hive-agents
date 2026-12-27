//! A sign-out, or the end of a sign-in, closes the sockets that were opened with it.

mod common;

use common::{Ws, passkey::register_first, serve};
use futures_util::{SinkExt, StreamExt};
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// A daemon that asks for a sign-in, and the token of a first one.
async fn daemon() -> (Arc<Store>, SocketAddr, String) {
    let store = Arc::new(Store::memory().unwrap());
    let cfg = AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() };
    let token = register_first(&store, &cfg);
    let sup = Supervisor::new(store.clone(), Arc::new(FakeRuntime::default()), RestartPolicy::default());
    (store, serve(Arc::new(sup.with_auth_config(cfg))).await, token)
}

async fn post(addr: SocketAddr, path: &str, token: &str, body: Value) -> Value {
    let (url, auth) = (format!("http://{addr}{path}"), format!("Bearer {token}"));
    let send = move || {
        let req = ureq::post(url).header("Authorization", auth).header("Content-Type", "application/json");
        req.send(body.to_string()).unwrap().body_mut().read_to_string().unwrap()
    };
    serde_json::from_str(&tokio::task::spawn_blocking(send).await.unwrap()).unwrap()
}

async fn open(addr: SocketAddr, path: &str, header: (&'static str, String)) -> Ws {
    let mut req = format!("ws://{addr}{path}").into_client_request().unwrap();
    req.headers_mut().insert(header.0, header.1.parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

fn bearer(token: &str) -> (&'static str, String) {
    ("Authorization", format!("Bearer {token}"))
}

/// Reads until the socket is closed; false if it stays open for `wait`.
async fn closes(ws: &mut Ws, wait: Duration) -> bool {
    let read = async { while let Some(Ok(_)) = ws.next().await {} };
    tokio::time::timeout(wait, read).await.is_ok()
}

/// Runs `echo` in the shell and waits for its output.
async fn answers(ws: &mut Ws, word: &str) {
    ws.send(Message::Text(format!("echo {word}-$((40+2))\n").into())).await.unwrap();
    let want = format!("{word}-42");
    let read = async {
        let mut seen = String::new();
        while !seen.contains(&want) {
            seen.push_str(ws.next().await.expect("closed").expect("broken").to_text().unwrap());
        }
    };
    tokio::time::timeout(Duration::from_secs(20), read).await.expect("no answer of the shell");
}

const SOON: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
async fn sign_out_closes_its_sockets_and_the_shell_goes_on() {
    let (store, addr, mine) = daemon().await;
    let cred = store.verify_auth_session(&mine).unwrap().unwrap();
    let other = store.create_auth_session(&cred, 3600).unwrap();
    let id = post(addr, "/api/terminals", &mine, json!({})).await["id"].as_str().unwrap().to_string();
    let shell = format!("/api/ws/terminal?id={id}");

    let mut events = open(addr, "/api/ws/events", ("Cookie", format!("hive_session={mine}"))).await;
    let mut term = open(addr, &shell, bearer(&mine)).await;
    let mut short_lived = open(addr, "/api/ws/terminal", bearer(&mine)).await;
    let mut other_events = open(addr, "/api/ws/events", bearer(&other)).await;
    let mut other_term = open(addr, &shell, bearer(&other)).await;
    answers(&mut term, "before").await;
    answers(&mut short_lived, "short").await;

    post(addr, "/api/auth/logout", &mine, json!({})).await;
    for ws in [&mut events, &mut term, &mut short_lived] {
        assert!(closes(ws, SOON).await, "still open after the sign-out");
    }

    // Another sign-in keeps its sockets, and the shell runs on.
    assert!(!closes(&mut other_events, Duration::from_secs(1)).await);
    answers(&mut other_term, "after").await;
    let new = store.create_auth_session(&cred, 3600).unwrap();
    answers(&mut open(addr, &shell, bearer(&new)).await, "again").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_sign_in_closes_its_sockets() {
    let (store, addr, first) = daemon().await;
    let cred = store.verify_auth_session(&first).unwrap().unwrap();
    let short = store.create_auth_session(&cred, 2).unwrap();
    let mut events = open(addr, "/api/ws/events", bearer(&short)).await;
    let mut term = open(addr, "/api/ws/terminal", bearer(&short)).await;
    for ws in [&mut events, &mut term] {
        assert!(closes(ws, SOON).await, "still open after its end");
    }
}
