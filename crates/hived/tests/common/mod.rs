//! Helpers shared by the hived integration tests.
#![allow(dead_code)]

pub mod passkey;

use futures_util::StreamExt;
use hived::chat::ChatDriver;
use hived::incus::FakeRuntime;
use hived::server::router;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

pub type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Serves the daemon's router on a free local port.
pub async fn serve(sup: Arc<Supervisor>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router(sup)).await;
    });
    addr
}

/// A supervisor on an in-memory store, with an optional chat driver.
pub fn supervisor(driver: Option<Arc<dyn ChatDriver>>) -> Arc<Supervisor> {
    let store = Arc::new(Store::memory().unwrap());
    let sup = Supervisor::new(
        store,
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    );
    Arc::new(match driver {
        Some(d) => sup.with_chat_driver(d),
        None => sup,
    })
}

/// A supervisor on a database that already holds `config` as the Director's settings.
pub fn supervisor_with_config(driver: Arc<dyn ChatDriver>, config: &Value) -> Arc<Supervisor> {
    let path = std::env::temp_dir().join(format!("hived-director-{}.db", uuid::Uuid::new_v4()));
    let store = Store::open(&path).unwrap();
    let sql = "UPDATE director_state SET config_json = ?1 WHERE id = 1";
    let db = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(db.execute(sql, [config.to_string()]).unwrap(), 1);
    // The store keeps its open file.
    let _ = std::fs::remove_file(&path);
    let sup = Supervisor::new(
        Arc::new(store),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    );
    Arc::new(sup.with_chat_driver(driver))
}

/// The next JSON text frame, or a panic after 3 s.
pub async fn next_json(ws: &mut Ws) -> Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for event")
            .expect("socket closed")
            .expect("socket error");
        if let Message::Text(t) = msg {
            return serde_json::from_str(&t).unwrap();
        }
    }
}
