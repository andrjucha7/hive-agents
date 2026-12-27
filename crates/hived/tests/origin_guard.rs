//! Which web pages and host names may talk to hived: the Origin and Host checks.

mod common;
use common::serve;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const SLEEP: &str = r#"{"mode":"auto","idle_minutes":45}"#;
const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n\
    Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

/// Method, path, extra headers, body, and the status with login off.
const TARGETS: [(&str, &str, &str, &str, u16); 4] = [
    ("GET", "/api/ws/terminal?id=none", UPGRADE, "", 101),
    ("GET", "/api/ws/events", UPGRADE, "", 101),
    ("GET", "/api/status", "", "", 200),
    ("PUT", "/api/settings/sleep", "Content-Type: application/json\r\n", SLEEP, 200),
];

async fn start(auth: AuthConfig) -> SocketAddr {
    let sup = Supervisor::new(
        Arc::new(Store::memory().unwrap()),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_auth_config(auth);
    serve(Arc::new(sup)).await
}

fn login_on(origin: Option<&str>) -> AuthConfig {
    AuthConfig {
        rp_id: "example.com".into(),
        origin: origin.map(Into::into),
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    }
}

/// The status of one request; `headers` are whole lines, Host included.
async fn send(addr: SocketAddr, target: (&str, &str, &str, &str), headers: &str) -> u16 {
    send_raw(addr, target, headers).await.0
}

/// The status and raw response header block (lowercased) of one request.
async fn send_raw(addr: SocketAddr, target: (&str, &str, &str, &str), headers: &str) -> (u16, String) {
    let (method, path, extra, body) = target;
    let req = format!(
        "{method} {path} HTTP/1.1\r\n{headers}{extra}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    let status = status_line.split(' ').nth(1).unwrap().parse().unwrap();
    let mut resp_headers = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        resp_headers.push_str(&line.to_ascii_lowercase());
    }
    (status, resp_headers)
}

/// Sends the request to both WebSockets, a read and a write. With login on, a request
/// that passes the guard has no session, so it gets 401.
async fn check(addr: SocketAddr, login: bool, host: &str, origin: Option<&str>, passes: bool) {
    let origin_line = origin.map(|o| format!("Origin: {o}\r\n")).unwrap_or_default();
    for (method, path, extra, body, ok) in TARGETS {
        let want = match (passes, login) {
            (false, _) => 403,
            (true, true) => 401,
            (true, false) => ok,
        };
        let headers = format!("Host: {host}\r\n{origin_line}");
        let got = send(addr, (method, path, extra, body), &headers).await;
        assert_eq!(got, want, "{method} {path} host={host} origin={origin:?} login={login}");
    }
}

#[tokio::test]
async fn origin_with_login_off() {
    let addr = start(AuthConfig::disabled_for_tests()).await;
    let host = addr.to_string();
    let own = format!("http://{addr}");
    for (origin, passes) in [
        (None, true),
        (Some(own.as_str()), true),
        (Some("tauri://localhost"), true),
        (Some("http://localhost:1420"), true),
        (Some("https://evil.example"), false),
        (Some("null"), false),
        (Some(""), false),
        (Some("http://127.0.0.1:1"), false),
        (Some("http://127.0.0.1"), false),
        (Some("http://localhost:3000"), false),
        (Some("tauri://localhost.evil.example"), false),
        (Some("http://localhost:1420.evil.example"), false),
    ] {
        check(addr, false, &host, origin, passes).await;
    }
    let user = format!("http://user@{addr}");
    check(addr, false, &host, Some(&user), false).await;
    let path = format!("http://{addr}/x");
    check(addr, false, &host, Some(&path), false).await;
}

#[tokio::test]
async fn host_with_login_off() {
    let addr = start(AuthConfig::disabled_for_tests()).await;
    for (host, passes) in [
        ("localhost", true),
        ("LOCALHOST:7879", true),
        ("127.0.0.1:1", true),
        ("[::1]", true),
        ("[::1]:7879", true),
        ("evil.example", false),
        ("evil.example:7879", false),
        ("localhost.evil.example", false),
        ("127.0.0.1.evil.example", false),
        // The RP ID's domain counts only with login on.
        ("box.hosts.example", false),
        ("user@localhost", false),
        ("", false),
    ] {
        check(addr, false, host, None, passes).await;
    }
    // The page's own name does not help a foreign host.
    check(addr, false, "evil.example", Some("http://evil.example"), false).await;
    check(addr, false, "[::1]:7879", Some("http://[::1]:7879"), true).await;
}

#[tokio::test]
async fn login_on_with_a_set_origin() {
    let addr = start(login_on(Some("https://box.example.com/"))).await;
    for (host, origin, passes) in [
        ("box.example.com", None, true),
        ("box.example.com", Some("https://box.example.com"), true),
        ("box.example.com:443", Some("https://box.example.com"), true),
        ("box.example.com", Some("tauri://localhost"), true),
        // A proxy that sends the local host name, and the update's health check.
        ("127.0.0.1:7879", Some("https://box.example.com"), true),
        ("127.0.0.1:7879", None, true),
        ("box.example.com", Some("https://other.example.com"), false),
        ("box.example.com", Some("http://box.example.com"), false),
        ("box.example.com", Some("https://box.example.com:8443"), false),
        ("box.example.com", Some("https://evil.example"), false),
        ("box.example.com", Some("null"), false),
        ("other.example.com", None, false),
        ("evil.example", None, false),
    ] {
        check(addr, true, host, origin, passes).await;
    }
}

#[tokio::test]
async fn login_on_without_a_set_origin() {
    let addr = start(login_on(None)).await;
    for (host, origin, passes) in [
        ("example.com", None, true),
        ("box.example.com", Some("https://box.example.com"), true),
        ("box.example.com", Some("https://other.example.com"), false),
        ("box.example.com", Some("http://box.example.com"), false),
        ("localhost:7879", Some("http://localhost:7879"), true),
        ("evilexample.com", None, false),
        ("example.com.evil.example", None, false),
    ] {
        check(addr, true, host, origin, passes).await;
    }
}

#[tokio::test]
async fn every_route_is_behind_the_guard() {
    for auth in [AuthConfig::disabled_for_tests(), login_on(None)] {
        let addr = start(auth).await;
        for path in ["/", "/healthz", "/assets/x.js", "/api/auth/me", "/no/such/route"] {
            for headers in [
                "Host: localhost\r\nOrigin: https://evil.example\r\n",
                "Host: evil.example\r\n",
                "",
                "Host: localhost\r\nHost: evil.example\r\n",
                // One good header does not cover a second, foreign one.
                "Host: localhost\r\nOrigin: tauri://localhost\r\nOrigin: https://evil.example\r\n",
            ] {
                assert_eq!(send(addr, ("GET", path, "", ""), headers).await, 403, "{path} {headers}");
            }
        }
        assert_eq!(send(addr, ("GET", "/healthz", "", ""), "Host: 127.0.0.1\r\n").await, 200);
    }
}

#[tokio::test]
async fn malformed_hosts_and_origins_are_refused() {
    let addr = start(AuthConfig::disabled_for_tests()).await;
    for (host, origin) in [
        ("[::1].evil.example", None),
        ("[::1].evil.example", Some("http://[::1].evil.example")),
        ("[::1]evil.example:7879", None),
        ("127.0.0.1:notaport", None),
        ("127.0.0.1:99999", None),
        ("127.0.0.1:+7879", None),
        ("127.0.0.1:", None),
        ("127.0.0.1:0", None),
        ("127.0.0.1", Some("http://127.0.0.1:99999")),
        ("127.0.0.1", Some("http://127.0.0.1:notaport")),
        ("127.0.0.1", Some("http://127.0.0.1:+80")),
        ("[::1]", Some("http://[::1].evil.example")),
    ] {
        check(addr, false, host, origin, false).await;
    }

    let addr = start(login_on(None)).await;
    check(addr, true, "evil.example,box.example.com", None, false).await;
}

#[tokio::test]
async fn sec_fetch_site_and_framing_headers() {
    let nav = "Sec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n";
    let iframe = "Sec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: iframe\r\n";
    let image = "Sec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: image\r\n";
    let script = "Sec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: script\r\n";

    // Login off (local daemon): curl, same-origin, link to '/' and device approve pass;
    // foreign/same-site images, scripts, iframes and API navigations get 403.
    let addr = start(AuthConfig::disabled_for_tests()).await;
    for (method, path, extra, passes) in [
        // curl / CLI: no Sec-Fetch headers.
        ("GET", "/api/status", "", true),
        ("GET", "/healthz", "", true),
        // Same-origin and direct navigation.
        ("GET", "/api/status", "Sec-Fetch-Site: same-origin\r\n", true),
        ("GET", "/", "Sec-Fetch-Site: none\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n", true),
        // Link from another site to '/' and device sign-in link '/?approve=...'.
        ("GET", "/", &format!("Sec-Fetch-Site: cross-site\r\n{nav}"), true),
        ("GET", "/?approve=ABCD", &format!("Sec-Fetch-Site: cross-site\r\n{nav}"), true),
        ("GET", "/", &format!("Sec-Fetch-Site: same-site\r\n{nav}"), true),
        // Foreign and same-site iframe loads.
        ("GET", "/", &format!("Sec-Fetch-Site: cross-site\r\n{iframe}"), false),
        ("GET", "/", &format!("Sec-Fetch-Site: same-site\r\n{iframe}"), false),
        // Foreign and same-site image and script loads.
        ("GET", "/assets/colony.png", &format!("Sec-Fetch-Site: cross-site\r\n{image}"), false),
        ("GET", "/assets/index.js", &format!("Sec-Fetch-Site: cross-site\r\n{script}"), false),
        ("GET", "/api/status", &format!("Sec-Fetch-Site: cross-site\r\n{image}"), false),
        ("GET", "/api/status", &format!("Sec-Fetch-Site: same-site\r\n{script}"), false),
        // Top-level navigation to API or healthz, or non-GET to '/'.
        ("GET", "/api/status", &format!("Sec-Fetch-Site: cross-site\r\n{nav}"), false),
        ("GET", "/healthz", &format!("Sec-Fetch-Site: cross-site\r\n{nav}"), false),
        ("POST", "/", &format!("Sec-Fetch-Site: cross-site\r\n{nav}"), false),
    ] {
        let headers = format!("Host: 127.0.0.1:7879\r\n{extra}");
        let (status, resp_headers) = send_raw(addr, (method, path, "", ""), &headers).await;
        if passes {
            assert_ne!(status, 403, "{method} {path} {extra}");
        } else {
            assert_eq!(status, 403, "{method} {path} {extra}");
        }
        assert!(
            resp_headers.contains("content-security-policy: frame-ancestors 'none'\r\n"),
            "missing CSP frame-ancestors on {method} {path} ({status}): {resp_headers}"
        );
        assert!(
            resp_headers.contains("x-frame-options: deny\r\n"),
            "missing X-Frame-Options on {method} {path} ({status}): {resp_headers}"
        );
    }

    // Login on: Cloudflare Access return (cross-site or same-site GET '/') passes;
    // framing headers also appear on 401 and 403 answers.
    let addr = start(login_on(Some("https://box.example.com"))).await;
    for site in ["cross-site", "same-site"] {
        let headers = format!("Host: box.example.com\r\nSec-Fetch-Site: {site}\r\n{nav}");
        let (status, resp_headers) = send_raw(addr, ("GET", "/", "", ""), &headers).await;
        assert_ne!(status, 403, "CF Access return {site}");
        assert!(resp_headers.contains("content-security-policy: frame-ancestors 'none'\r\n"));
        assert!(resp_headers.contains("x-frame-options: deny\r\n"));
    }
    let (status, resp_headers) = send_raw(addr, ("GET", "/api/status", "", ""), "Host: box.example.com\r\n").await;
    assert_eq!(status, 401);
    assert!(resp_headers.contains("content-security-policy: frame-ancestors 'none'\r\n"));
    assert!(resp_headers.contains("x-frame-options: deny\r\n"));
}
