//! How long a sign-in lasts (30 days after its last use, 90 days at most), and the list of devices.

mod common;

use common::{Ws, passkey::register_first, serve};
use futures_util::StreamExt;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::{Store, unix_now};
use hived::supervisor::{RestartPolicy, Supervisor};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
/// Seconds that a slow test may take.
const SLACK: i64 = 30;

struct Daemon {
    store: Arc<Store>,
    path: PathBuf,
    addr: SocketAddr,
    /// A first sign-in, and its passkey.
    token: String,
    cred: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn daemon() -> Daemon {
    let path = std::env::temp_dir().join(format!("hived-lasts-{}.db", uuid::Uuid::new_v4()));
    let store = Arc::new(Store::open(&path).unwrap());
    let cfg = AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() };
    let token = register_first(&store, &cfg);
    let cred = store.verify_auth_session(&token).unwrap().unwrap();
    let sup = Supervisor::new(store.clone(), Arc::new(FakeRuntime::default()), RestartPolicy::default());
    let addr = serve(Arc::new(sup.with_auth_config(cfg))).await;
    Daemon { store, path, addr, token, cred }
}

impl Daemon {
    fn db(&self) -> Connection {
        let db = Connection::open(&self.path).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db
    }

    /// Sets the times of a sign-in, as seconds from now.
    fn set(&self, token: &str, began: i64, used: Option<i64>, ends: i64) {
        let now = unix_now();
        let sql = "UPDATE auth_sessions SET created_at = ?2, last_used = ?3, expires_at = ?4 WHERE token_hash = ?1";
        let row = rusqlite::params![hived::passkey::hash_token(token), now + began, used.map(|t| now + t), now + ends];
        assert_eq!(self.db().execute(sql, row).unwrap(), 1);
    }

    /// Last use and end of a sign-in, as seconds from now.
    fn times(&self, token: &str) -> (Option<i64>, i64) {
        let sql = "SELECT last_used, expires_at FROM auth_sessions WHERE token_hash = ?1";
        let now = unix_now();
        let read = |r: &rusqlite::Row| Ok((r.get::<_, Option<i64>>(0)?.map(|t| t - now), r.get::<_, i64>(1)? - now));
        self.db().query_row(sql, [hived::passkey::hash_token(token)], read).unwrap()
    }

    async fn call_full(
        &self,
        method: &'static str,
        path: &str,
        headers: &[(&'static str, String)],
    ) -> (u16, Option<String>, Option<String>, Value) {
        let mut req = ureq::http::Request::builder().method(method).uri(format!("http://{}{path}", self.addr));
        for (name, value) in headers {
            req = req.header(*name, value);
        }
        let send = move || {
            let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
            let mut resp = agent.run(req.body(()).unwrap()).unwrap();
            let cookie = resp.headers().get("set-cookie").map(|v| v.to_str().unwrap().to_string());
            let cache = resp.headers().get("cache-control").map(|v| v.to_str().unwrap().to_string());
            let body = resp.body_mut().read_to_string().unwrap();
            (resp.status().as_u16(), cookie, cache, serde_json::from_str(&body).unwrap_or(Value::Null))
        };
        tokio::task::spawn_blocking(send).await.unwrap()
    }

    async fn call(&self, method: &'static str, path: &str, headers: &[(&'static str, String)]) -> (u16, Option<String>, Value) {
        let (code, cookie, _, body) = self.call_full(method, path, headers).await;
        (code, cookie, body)
    }

    async fn status(&self, token: &str) -> u16 {
        self.call("GET", "/api/status", &[bearer(token)]).await.0
    }

    async fn devices(&self, token: &str) -> Vec<Value> {
        let (code, _, body) = self.call("GET", "/api/auth/devices", &[bearer(token)]).await;
        assert_eq!(code, 200, "{body}");
        body["devices"].as_array().unwrap().clone()
    }

    async fn ws(&self, path: &str, token: &str) -> Ws {
        let mut req = format!("ws://{}{path}", self.addr).into_client_request().unwrap();
        req.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
        tokio_tungstenite::connect_async(req).await.unwrap().0
    }

    async fn events(&self, token: &str) -> Ws {
        self.ws("/api/ws/events", token).await
    }

    async fn terminal(&self, token: &str) -> Ws {
        self.ws("/api/ws/terminal", token).await
    }
}

fn bearer(token: &str) -> (&'static str, String) {
    ("Authorization", format!("Bearer {token}"))
}

fn cookie(token: &str) -> (&'static str, String) {
    ("Cookie", format!("hive_session={token}"))
}

fn near(got: i64, want: i64) -> bool {
    (got - want).abs() <= SLACK
}

fn max_age(cookie: &str) -> i64 {
    cookie.split("Max-Age=").nth(1).unwrap().split(';').next().unwrap().parse().unwrap()
}

async fn closes(ws: &mut Ws, wait: Duration) -> bool {
    let read = async { while let Some(Ok(_)) = ws.next().await {} };
    tokio::time::timeout(wait, read).await.is_ok()
}

const SOON: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread")]
async fn use_extends_a_sign_in_and_writes_at_most_once_an_hour() {
    let d = daemon().await;
    assert!(near(d.times(&d.token).1, 30 * DAY), "a new one has 30 days");

    d.set(&d.token, -10 * DAY, Some(-HOUR + 60), 20 * DAY);
    assert_eq!(d.status(&d.token).await, 200);
    let (used, ends) = d.times(&d.token);
    assert!(near(used.unwrap(), -HOUR + 60) && near(ends, 20 * DAY), "written within the hour");

    d.set(&d.token, -10 * DAY, Some(-HOUR - 60), 20 * DAY);
    assert_eq!(d.status(&d.token).await, 200);
    let (used, ends) = d.times(&d.token);
    assert!(near(used.unwrap(), 0) && near(ends, 30 * DAY), "not extended: {used:?} {ends}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cookie_lasts_as_long_as_the_sign_in() {
    let d = daemon().await;
    d.set(&d.token, -70 * DAY, Some(-2 * HOUR), 5 * DAY);
    let (code, set, cache, _) = d.call_full("GET", "/api/status", &[cookie(&d.token)]).await;
    let set = set.expect("no cookie");
    let cache = cache.expect("no Cache-Control with Set-Cookie");
    assert_eq!(code, 200);
    assert!(set.starts_with(&format!("hive_session={};", d.token)), "{set}");
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"), "{set}");
    assert!(cache.contains("private") && cache.contains("no-store"), "{cache}");
    assert!(near(max_age(&set), 20 * DAY), "{set}");

    // The Mac app has no cookie, and a refused one is not set again.
    assert_eq!(d.call("GET", "/api/status", &[bearer(&d.token)]).await.1, None);
    let (code, set, _) = d.call("GET", "/api/status", &[cookie("unknown")]).await;
    assert_eq!((code, set), (401, None));
}

#[tokio::test(flavor = "multi_thread")]
async fn ninety_days_after_its_start_a_sign_in_ends() {
    let d = daemon().await;
    d.set(&d.token, -89 * DAY, Some(-2 * HOUR), DAY);
    assert_eq!(d.status(&d.token).await, 200);
    assert!(near(d.times(&d.token).1, DAY), "extended over the 90 days");

    // Also with a later end in the row.
    d.set(&d.token, -90 * DAY, Some(-60), 20 * DAY);
    assert_eq!(d.status(&d.token).await, 401);
    // Thirty days without use.
    d.set(&d.token, -40 * DAY, Some(-30 * DAY), 0);
    assert_eq!(d.status(&d.token).await, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clock_that_was_set_back_does_not_make_a_sign_in_longer() {
    let d = daemon().await;
    // A small correction of the clock ends nothing.
    d.set(&d.token, 60, Some(60), 30 * DAY);
    assert_eq!(d.status(&d.token).await, 200);
    d.set(&d.token, 10 * DAY, Some(10 * DAY), 40 * DAY);
    assert_eq!(d.status(&d.token).await, 401, "began in the future");
    d.set(&d.token, -DAY, Some(10 * DAY), 40 * DAY);
    assert_eq!(d.status(&d.token).await, 401, "used in the future");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_from_before_the_update_keeps_its_old_end() {
    let path = std::env::temp_dir().join(format!("hived-old-{}.db", uuid::Uuid::new_v4()));
    let now = unix_now();
    Connection::open(&path).unwrap().execute_batch(&format!(
        "CREATE TABLE webauthn_keys (credential_id TEXT PRIMARY KEY, public_key TEXT NOT NULL,
           sign_count INTEGER NOT NULL DEFAULT 0, label TEXT NOT NULL, created_at INTEGER NOT NULL);
         CREATE TABLE auth_sessions (token_hash TEXT PRIMARY KEY,
           credential_id TEXT NOT NULL REFERENCES webauthn_keys(credential_id) ON DELETE CASCADE,
           expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL);
         INSERT INTO webauthn_keys VALUES ('c', 'pk', 0, 'x', 1);
         INSERT INTO auth_sessions VALUES ('{}', 'c', {}, {});",
        hived::passkey::hash_token("old"), now + 5 * HOUR, now - 7 * HOUR,
    )).unwrap();
    let store = Store::open(&path).unwrap();
    let used = store.use_auth_session("old", Some("Firefox on Linux")).unwrap().unwrap();
    assert_eq!(used.ends_at, now + 5 * HOUR);
    let listed = store.list_auth_sessions().unwrap();
    assert_eq!((listed[0].last_used, listed[0].ends_at), (None, now + 5 * HOUR));
    drop(store);
    Store::open(&path).expect("opens again");
    let _ = std::fs::remove_file(&path);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_socket_is_use_until_the_ninety_days() {
    let d = daemon().await;
    d.set(&d.token, -10 * DAY, Some(-60), 20 * DAY);
    let mut events = d.events(&d.token).await;
    let mut term = d.terminal(&d.token).await;
    // An hour passes, and the old end is near: only the sockets use this sign-in.
    d.set(&d.token, -10 * DAY, Some(-2 * HOUR), 8);
    assert!(!closes(&mut events, Duration::from_secs(12)).await, "events closed at the old end");
    assert!(!closes(&mut term, Duration::from_secs(1)).await, "terminal closed at the old end");
    assert!(near(d.times(&d.token).1, 30 * DAY));

    d.set(&d.token, -90 * DAY + 2, Some(-2 * HOUR), 20 * DAY);
    assert!(closes(&mut events, SOON).await, "events open after 90 days");
    assert!(closes(&mut term, SOON).await, "terminal open after 90 days");
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_are_listed_and_signed_out_one_by_one() {
    let d = daemon().await;
    let phone = d.store.create_auth_session(&d.cred, 30 * DAY).unwrap();
    let ended = d.store.create_auth_session(&d.cred, 30 * DAY).unwrap();
    d.set(&ended, -90 * DAY, Some(-DAY), DAY);
    let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
    d.call("GET", "/api/status", &[bearer(&phone), ("User-Agent", safari.into())]).await;
    // The first use names the device.
    d.call("GET", "/api/status", &[bearer(&phone), ("User-Agent", "curl/8.0".into())]).await;

    let list = d.devices(&d.token).await;
    assert_eq!(list.len(), 2, "{list:?}");
    let of = |current: bool| list.iter().find(|x| x["current"] == current).unwrap();
    assert_eq!(of(false)["label"], "Safari on iPhone");
    assert!(near(of(false)["began"].as_i64().unwrap(), unix_now()));
    assert!(near(of(false)["last_used"].as_i64().unwrap(), unix_now()));
    let text = json!(list).to_string();
    for secret in [&phone, &d.token] {
        assert!(!text.contains(secret.as_str()) && !text.contains(&hived::passkey::hash_token(secret)));
    }

    let (mut mine, mut other, mut other_term) =
        (d.events(&d.token).await, d.events(&phone).await, d.terminal(&phone).await);
    let path = format!("/api/auth/devices/{}", of(false)["id"].as_str().unwrap());
    assert_eq!(d.call("DELETE", &path, &[]).await.0, 401, "needs a sign-in");
    assert_eq!(d.call("DELETE", &path, &[bearer(&d.token)]).await.0, 204);
    assert!(closes(&mut other, Duration::from_secs(3)).await, "its event socket is open");
    assert!(closes(&mut other_term, Duration::from_secs(3)).await, "its terminal socket is open");
    assert_eq!(d.status(&phone).await, 401);
    assert!(!closes(&mut mine, Duration::from_secs(1)).await);
    assert_eq!(d.call("DELETE", &path, &[bearer(&d.token)]).await.0, 404, "it is gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn all_devices_are_signed_out_at_once() {
    let d = daemon().await;
    let phone = d.store.create_auth_session(&d.cred, 30 * DAY).unwrap();
    let (mut mine, mut other, mut other_term) =
        (d.events(&d.token).await, d.events(&phone).await, d.terminal(&phone).await);
    assert_eq!(d.call("DELETE", "/api/auth/devices", &[]).await.0, 401, "needs a sign-in");
    let (code, set, _) = d.call("DELETE", "/api/auth/devices", &[cookie(&d.token)]).await;
    assert_eq!(code, 204);
    assert_eq!(max_age(&set.unwrap()), 0, "the cookie goes too");
    for ws in [&mut mine, &mut other, &mut other_term] {
        assert!(closes(ws, Duration::from_secs(3)).await, "a socket is open");
    }
    assert_eq!((d.status(&d.token).await, d.status(&phone).await), (401, 401));
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_this_device_by_id_clears_its_cookie() {
    let d = daemon().await;
    let id = hived::passkey::device_id(&d.token);
    let (code, set, _) = d.call("DELETE", &format!("/api/auth/devices/{id}"), &[cookie(&d.token)]).await;
    assert_eq!(code, 204);
    let set = set.expect("cookie not cleared");
    assert_eq!(max_age(&set), 0, "re-emitted revoked cookie: {set}");
    assert_eq!(d.status(&d.token).await, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn ends_at_and_cookie_max_age_never_exceed_ninety_days() {
    let d = daemon().await;
    let long = d.store.create_auth_session(&d.cred, 120 * DAY).unwrap();
    assert!(near(d.times(&long).1, 90 * DAY), "create_auth_session exceeded 90 days");

    // Within the 1-hour step (!moves), a row whose expires_at is past 90d is still clamped.
    d.set(&d.token, -85 * DAY, Some(-60), 20 * DAY);
    let (code, set, _) = d.call("GET", "/api/status", &[cookie(&d.token)]).await;
    assert_eq!(code, 200);
    assert!(near(max_age(&set.unwrap()), 5 * DAY), "cookie Max-Age exceeded 90-day cap");

    let list = d.devices(&d.token).await;
    let mine = list.iter().find(|x| x["current"] == true).unwrap();
    assert!(near(mine["ends_at"].as_i64().unwrap() - unix_now(), 5 * DAY), "ends_at exceeded 90-day cap");
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_fails_when_the_store_cannot_revoke_the_session() {
    let d = daemon().await;
    d.db()
        .execute_batch(
            "CREATE TRIGGER block_delete BEFORE DELETE ON auth_sessions
             BEGIN SELECT RAISE(ABORT, 'disk is full'); END;",
        )
        .unwrap();
    let (code, set, _) = d.call("POST", "/api/auth/logout", &[cookie(&d.token)]).await;
    assert_eq!(code, 500, "logout succeeded despite store error");
    assert_eq!(set, None, "cookie cleared even though revocation failed");
    assert_eq!(d.status(&d.token).await, 200);

    d.db().execute_batch("DROP TRIGGER block_delete;").unwrap();
    let (code, set, _) = d.call("POST", "/api/auth/logout", &[cookie(&d.token)]).await;
    assert_eq!(code, 200);
    assert_eq!(max_age(&set.unwrap()), 0);
    assert_eq!(d.status(&d.token).await, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_valid_sign_in_signs_devices_out() {
    let d = daemon().await;
    let id = hived::passkey::device_id(&d.token);
    let signed_out = d.store.create_auth_session(&d.cred, 30 * DAY).unwrap();
    d.store.revoke_auth_session(&signed_out).unwrap();
    let too_old = d.store.create_auth_session(&d.cred, 30 * DAY).unwrap();
    d.set(&too_old, -90 * DAY, Some(-60), 20 * DAY);
    for token in [signed_out.as_str(), &too_old, "unknown", &id] {
        for header in [bearer(token), cookie(token)] {
            for (method, path) in [("GET", "/api/auth/devices".to_string()), ("DELETE", "/api/auth/devices".into()), ("DELETE", format!("/api/auth/devices/{id}"))] {
                assert_eq!(d.call(method, &path, std::slice::from_ref(&header)).await.0, 401, "{method} {path}");
            }
        }
    }
    assert_eq!(d.status(&d.token).await, 200, "the valid one was signed out");
}
