//! M6 S12a: the API-version handshake. An `X-Hive-Api` header below
//! `MIN_CLIENT_API` is the only version check that refuses a request.

mod common;
use common::{serve, supervisor};
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Kept as literals: clients depend on these values.
const API_VERSION: u32 = 1;
const MIN_CLIENT_API: u32 = 1;

async fn get(addr: SocketAddr, path: &str, api: Option<&str>) -> (u16, Value) {
    let header = api.map(|v| format!("X-Hive-Api: {v}\r\n")).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{header}Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn healthz_reports_api_version() {
    let addr = serve(supervisor(None)).await;
    let (code, body) = get(addr, "/healthz", None).await;
    assert_eq!(code, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["api_version"], API_VERSION);
    assert_eq!(body["min_client_api"], MIN_CLIENT_API);
}

#[tokio::test]
async fn status_reports_api_version() {
    let addr = serve(supervisor(None)).await;
    let (code, body) = get(addr, "/api/status", None).await;
    assert_eq!(code, 200);
    assert_eq!(body["api_version"], API_VERSION);
    assert_eq!(body["min_client_api"], MIN_CLIENT_API);
}

#[tokio::test]
async fn old_client_header_gets_426() {
    let addr = serve(supervisor(None)).await;
    let old = (MIN_CLIENT_API - 1).to_string();
    for path in ["/api/status", "/api/auth/me", "/healthz"] {
        let (code, body) = get(addr, path, Some(&old)).await;
        assert_eq!(code, 426, "{path}");
        assert_eq!(
            body,
            json!({ "api_version": API_VERSION, "min_client_api": MIN_CLIENT_API }),
            "{path}"
        );
    }
}

/// An old client must learn that it is too old, not that it must log in.
#[tokio::test]
async fn old_client_gets_426_before_the_login_check() {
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
    let old = (MIN_CLIENT_API - 1).to_string();
    assert_eq!(get(addr, "/api/status", Some(&old)).await.0, 426);
    // A supported version does not replace the login.
    let current = MIN_CLIENT_API.to_string();
    for api in [None, Some(current.as_str())] {
        assert_eq!(get(addr, "/api/status", api).await.0, 401, "{api:?}");
    }
}

#[tokio::test]
async fn missing_header_passes() {
    let addr = serve(supervisor(None)).await;
    let current = MIN_CLIENT_API.to_string();
    // A newer client and an unreadable value pass too: only "too old" blocks.
    for api in [None, Some(current.as_str()), Some("999"), Some("abc")] {
        let (code, _) = get(addr, "/api/status", api).await;
        assert_eq!(code, 200, "{api:?}");
    }
}
