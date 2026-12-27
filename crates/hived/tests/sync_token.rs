//! The read-only key for the settings sync (M6-R130).

mod common;
use common::serve;
use hived::coordinator::sync::{self, Member};
use hived::coordinator::sync_token::{create, list, revoke};
use hived::inbox::activity;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const GLOBAL: &str = "/api/config/global";

async fn start(store: Arc<Store>, cfg: AuthConfig) -> (Arc<Supervisor>, SocketAddr) {
    let runtime = Arc::new(FakeRuntime::default());
    let sup = Supervisor::new(store, runtime, RestartPolicy::default()).with_auth_config(cfg);
    let sup = Arc::new(sup);
    (sup.clone(), serve(sup).await)
}

fn login_required() -> AuthConfig {
    AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() }
}

/// The status and body of one request; `headers` are whole lines.
async fn send(addr: SocketAddr, method: &str, path: &str, headers: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (head.split(' ').nth(1).unwrap().parse().unwrap(), body.into())
}

/// Sends a real RFC 6455 WebSocket upgrade request and returns the HTTP status code.
async fn send_upgrade(addr: SocketAddr, path: &str, headers: &str) -> u16 {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\n{headers}\
         Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before HTTP response headers");
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf);
    head.split(' ').nth(1).unwrap().parse().unwrap()
}

fn bearer(key: &str) -> String {
    format!("Authorization: Bearer {key}\r\n")
}

/// Every path given to `.route(` in the sources, with its parameters filled in.
fn all_routes() -> Vec<String> {
    fn scan(dir: &Path, out: &mut Vec<String>) {
        let route = regex::Regex::new(r#"\.route\(\s*"([^"]+)""#).unwrap();
        let param = regex::Regex::new(r"\{[^}]+\}").unwrap();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                // A path that is not a literal would escape this test.
                let calls = text.matches(".route(").count();
                let found: Vec<_> = route.captures_iter(&text).collect();
                assert_eq!(calls, found.len(), "unreadable route in {}", path.display());
                out.extend(found.iter().map(|c| param.replace_all(&c[1], "x").into_owned()));
            }
        }
    }
    let mut out = Vec::new();
    scan(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out
}

#[tokio::test]
async fn the_key_opens_only_the_global_config() {
    let store = Arc::new(Store::memory().unwrap());
    let routes = all_routes();
    for known in [GLOBAL, "/api/sessions", "/api/ws/terminal", "/api/auth/me", "/healthz"] {
        assert!(routes.iter().any(|r| r == known), "{known} not found");
    }
    // Also on a daemon that asks nobody to sign in.
    for cfg in [login_required(), AuthConfig::disabled_for_tests()] {
        let open = !cfg.require_auth;
        let (_, addr) = start(store.clone(), cfg).await;
        let auth = bearer(&create(&store, "box-1").unwrap());
        let (code, body) = send(addr, "GET", GLOBAL, &auth).await;
        assert_eq!(code, 200, "{body}");
        for path in &routes {
            for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
                if (method, path.as_str()) != ("GET", GLOBAL) {
                    let code = send(addr, method, path, &auth).await.0;
                    assert_eq!(code, 401, "{method} {path}");
                }
            }
        }
        for path in [
            "/api/config/global/",
            "/api//config/global",
            "//api/config/global",
            "/api/config/%67lobal",
            "/api/config%2Fglobal",
            "/api/config/../config/global",
            "/api/config/sync/",
            "/API/config/global",
            "/no/such/route",
        ] {
            assert_eq!(send(addr, "GET", path, &auth).await.0, 401, "{path}");
        }
        if open {
            assert_eq!(send_upgrade(addr, "/api/ws/events", "").await, 101, "upgrade sanity");
        }
        for path in routes.iter().filter(|r| r.contains("ws") || r.contains("events")) {
            assert_eq!(send_upgrade(addr, path, &auth).await, 401, "websocket {path}");
        }
        revoke(&store, "box-1").unwrap();
        assert_eq!(send(addr, "GET", GLOBAL, &auth).await.0, 401, "revoked");
    }
}

#[tokio::test]
async fn the_key_works_only_as_bearer() {
    let store = Arc::new(Store::memory().unwrap());
    let key = create(&store, "box-1").unwrap();
    let (_, addr) = start(store, login_required()).await;
    let cookie = format!("Cookie: hive_session={key}\r\n");
    assert_eq!(send(addr, "GET", GLOBAL, &cookie).await.0, 401, "cookie");
    for param in ["token", "key", "access_token"] {
        let path = format!("{GLOBAL}?{param}={key}");
        assert_eq!(send(addr, "GET", &path, "").await.0, 401, "{param}");
    }
    let basic = format!("Authorization: Basic {key}\r\n");
    assert_eq!(send(addr, "GET", GLOBAL, &basic).await.0, 401);
}

#[tokio::test]
async fn a_member_syncs_with_the_key_until_it_is_revoked() {
    let store = Arc::new(Store::memory().unwrap());
    let key = create(&store, "box-1").unwrap();
    assert_eq!(list(&store).unwrap()[0].last_used, None);
    let snippet = serde_json::json!({ "name": "one", "content": "do it" });
    store.create_snippet(&serde_json::from_value(snippet).unwrap()).unwrap();
    let (_, coord) = start(store.clone(), login_required()).await;
    let (member, addr) = start(Arc::new(Store::memory().unwrap()), AuthConfig::disabled_for_tests()).await;
    let to = Member { url: format!("http://{coord}"), token: Some(key.clone()), access: None };
    sync::configure(&member.store, Some(&to)).unwrap();
    let poll = || {
        let (sup, to) = (member.clone(), to.clone());
        tokio::task::spawn_blocking(move || sync::poll(&sup, &to, None))
    };

    poll().await.unwrap().unwrap();
    assert!(send(addr, "GET", "/api/snippets", "").await.1.contains("\"one\""));
    assert!(list(&store).unwrap()[0].last_used.is_some());

    revoke(&store, "box-1").unwrap();
    let err = poll().await.unwrap().unwrap_err();
    assert_eq!(err, "the coordinator refused the sync key");
    let status = send(addr, "GET", "/api/config/sync", "").await.1;
    assert!(status.contains(&err) && !status.contains(&key), "{status}");
    // What was synced stays.
    assert!(send(addr, "GET", "/api/snippets", "").await.1.contains("\"one\""));
    for s in [&store, &member.store] {
        let rows = activity::list(s, &activity::Filter::default()).unwrap();
        assert!(!serde_json::to_string(&rows).unwrap().contains(&key));
    }
}

#[test]
fn keys_are_long_named_and_logged_by_name_only() {
    let store = Store::memory().unwrap();
    let (one, two) = (create(&store, "box-1").unwrap(), create(&store, "box-2").unwrap());
    assert_ne!(one, two);
    // 32 bytes in base64url, without padding.
    assert_eq!(one.strip_prefix("hive_sync_").unwrap().len(), 43);
    assert!(create(&store, "box-1").is_err(), "a name is used once");
    for bad in ["", "  ", "a b", "a\nb", &"x".repeat(65), &one] {
        let err = create(&store, bad).unwrap_err();
        assert!(!err.contains(&one), "{err}");
    }
    let err = revoke(&store, &one).unwrap_err();
    assert!(!err.contains(&one), "{err}");
    revoke(&store, "box-1").unwrap();
    assert!(revoke(&store, "box-1").is_err());
    let names: Vec<_> = list(&store).unwrap().into_iter().map(|t| t.name).collect();
    assert_eq!(names, ["box-2"]);

    let rows = activity::list(&store, &activity::Filter::default()).unwrap();
    let seen: Vec<_> = rows.iter().rev().map(|a| (a.r#type.as_str(), a.summary.as_str())).collect();
    assert_eq!(
        seen,
        [
            ("sync_token_created", "Sync key box-1 created"),
            ("sync_token_created", "Sync key box-2 created"),
            ("sync_token_revoked", "Sync key box-1 revoked"),
        ]
    );
    assert!(!serde_json::to_string(&rows).unwrap().contains("hive_sync_"));
}

#[tokio::test]
async fn the_command_works_beside_a_running_daemon() {
    let dir = std::env::temp_dir().join(format!("hived-sync-token-{}", uuid::Uuid::new_v4()));
    let db: PathBuf = dir.join("hived.db");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_hived"))
            .arg("sync-token")
            .args(args)
            .env("HIVED_DB", &db)
            .env("HOME", &dir)
            .output()
            .unwrap();
        let text = |b| String::from_utf8(b).unwrap();
        (out.status.success(), text(out.stdout), text(out.stderr))
    };
    // A wrong HIVED_DB must not make a key that no daemon knows.
    assert!(!run(&["create", "box-1"]).0);
    assert!(!db.exists());

    // Made while the daemon is stopped, shown once it runs.
    drop(Store::open(&db).unwrap());
    let (ok, out, err) = run(&["create", "box-1"]);
    assert!(ok, "{err}");
    let key = out.trim();
    assert!(key.starts_with("hive_sync_") && !err.contains(key), "{out}{err}");
    let store = Arc::new(Store::open(&db).unwrap());
    let (_, open) = start(store.clone(), AuthConfig::disabled_for_tests()).await;
    let (_, addr) = start(store, login_required()).await;
    let history = async || send(open, "GET", "/api/activity", "").await.1;
    assert!(history().await.contains("Sync key box-1 created"));
    assert_eq!(send(addr, "GET", GLOBAL, &bearer(key)).await.0, 200);
    for file in std::fs::read_dir(&dir).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()), "key on disk");
    }

    let (ok, out, _) = run(&["list"]);
    assert!(ok && out.contains("box-1") && !out.contains("hive_sync_"), "{out}");
    assert!(run(&["revoke", "box-1"]).0);
    assert!(history().await.contains("Sync key box-1 revoked"));
    assert_eq!(send(addr, "GET", GLOBAL, &bearer(key)).await.0, 401);
    for bad in [&[][..], &["create"], &["list", "x"], &["delete", "box-1"]] {
        assert!(!run(bad).0, "{bad:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn verifying_avoids_ddl_and_throttles_last_used() {
    let dir = std::env::temp_dir().join(format!("hived-sync-verify-{}", uuid::Uuid::new_v4()));
    let db = dir.join("hived.db");
    let store = Arc::new(Store::open(&db).unwrap());
    let (_, addr) = start(store.clone(), login_required()).await;

    // A bogus sync key on a daemon with no keys must return 401 without creating sync_tokens.
    let bogus = bearer("hive_sync_not_a_real_key_at_all");
    assert_eq!(send(addr, "GET", GLOBAL, &bogus).await.0, 401);
    let raw = rusqlite::Connection::open(&db).unwrap();
    let has_table: bool = raw
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_tokens'")
        .unwrap()
        .exists([])
        .unwrap();
    assert!(!has_table, "verifying an unknown key must not run DDL");

    // A valid key records its first use, then skips redundant writes within 60s.
    let key = create(&store, "box-1").unwrap();
    let auth = bearer(&key);
    assert_eq!(send(addr, "GET", GLOBAL, &auth).await.0, 200);
    let recent = hived::store::unix_now() - 10;
    raw.execute("UPDATE sync_tokens SET last_used = ?1 WHERE name = 'box-1'", [recent]).unwrap();
    assert_eq!(send(addr, "GET", GLOBAL, &auth).await.0, 200);
    assert_eq!(list(&store).unwrap()[0].last_used, Some(recent), "throttled within 60s");

    let old = hived::store::unix_now() - 61;
    raw.execute("UPDATE sync_tokens SET last_used = ?1 WHERE name = 'box-1'", [old]).unwrap();
    assert_eq!(send(addr, "GET", GLOBAL, &auth).await.0, 200);
    assert!(list(&store).unwrap()[0].last_used.unwrap() > old, "updated after 60s");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn list_opens_the_database_read_only() {
    let dir = std::env::temp_dir().join(format!("hived-sync-ro-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("hived.db");
    // A bare SQLite file with no hived tables and default DELETE journal mode.
    drop(rusqlite::Connection::open(&db).unwrap());

    let out = Command::new(env!("CARGO_BIN_EXE_hived"))
        .args(["sync-token", "list"])
        .env("HIVED_DB", &db)
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("NAME") && stdout.contains("LAST USED"), "{stdout}");

    // Read-only list must not create tables or switch the database to WAL.
    let raw = rusqlite::Connection::open(&db).unwrap();
    let tables: i64 = raw
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tables, 0, "list must not create tables or run migrations");
    let mode: String = raw.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_ne!(mode.to_lowercase(), "wal", "list must not modify journal_mode");
    assert!(!dir.join("hived.db-wal").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
