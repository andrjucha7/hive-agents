//! Login checks: who may register a passkey, and what a login must prove.

mod common;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::{KeyPair, RSA_PKCS1_SHA256, RsaKeyPair};
use common::passkey::{Authenticator, Login, UP_UV, b64};
use common::serve;
use hived::incus::FakeRuntime;
use hived::passkey::{AccessKeys, AuthConfig};
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const ORIGIN: &str = "https://box.example.com";
const RP_ID: &str = "example.com";

fn config() -> AuthConfig {
    AuthConfig {
        rp_id: RP_ID.into(),
        origin: Some(ORIGIN.into()),
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    }
}

async fn start(cfg: AuthConfig) -> SocketAddr {
    start_on(Arc::new(Store::memory().unwrap()), cfg).await
}

async fn start_on(store: Arc<Store>, cfg: AuthConfig) -> SocketAddr {
    let sup = Supervisor::new(
        store,
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_auth_config(cfg);
    serve(Arc::new(sup)).await
}

async fn send(addr: SocketAddr, method: &str, path: &str, headers: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn post(addr: SocketAddr, path: &str, token: Option<&str>, body: &Value) -> (u16, Value) {
    let headers = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    send(addr, "POST", path, &headers, body).await
}

/// A registration challenge, asked for with an optional session.
async fn register_challenge(addr: SocketAddr, token: Option<&str>) -> String {
    let (code, body) = post(addr, "/api/auth/register/start", token, &json!({})).await;
    assert_eq!(code, 200, "{body}");
    body["challenge"].as_str().unwrap().to_string()
}

async fn passkey_count(addr: SocketAddr) -> u64 {
    let (_, me) = send(addr, "GET", "/api/auth/me", "", &json!({})).await;
    me["passkey_count"].as_u64().unwrap()
}

#[tokio::test]
async fn only_the_first_registration_is_open() {
    let addr = start(config()).await;
    let (one, two) = (Authenticator::ec("one"), Authenticator::ec("two"));
    // Two people start while no passkey exists; only the first finish counts.
    let first = register_challenge(addr, None).await;
    let late = register_challenge(addr, None).await;
    let (code, body) =
        post(addr, "/api/auth/register/finish", None, &one.register(&first, ORIGIN, RP_ID)).await;
    assert_eq!(code, 201, "{body}");
    let token = body["token"].as_str().unwrap().to_string();

    for bad in [None, Some("not-a-session")] {
        let (code, _) = post(addr, "/api/auth/register/start", bad, &json!({})).await;
        assert_eq!(code, 401, "start with {bad:?}");
        let (code, _) =
            post(addr, "/api/auth/register/finish", bad, &two.register(&late, ORIGIN, RP_ID)).await;
        assert_eq!(code, 401, "finish with {bad:?}");
    }
    assert_eq!(passkey_count(addr).await, 1);

    // A signed-in session adds the next passkey.
    let next = register_challenge(addr, Some(&token)).await;
    let (code, body) =
        post(addr, "/api/auth/register/finish", Some(&token), &two.register(&next, ORIGIN, RP_ID)).await;
    assert_eq!(code, 201, "{body}");
    assert_eq!(passkey_count(addr).await, 2);
}

/// Registers `key` as the first passkey.
async fn enrol(addr: SocketAddr, key: &Authenticator) {
    let challenge = register_challenge(addr, None).await;
    let body = key.register(&challenge, ORIGIN, RP_ID);
    let (code, body) = post(addr, "/api/auth/register/finish", None, &body).await;
    assert_eq!(code, 201, "{body}");
}

async fn login_challenge(addr: SocketAddr) -> String {
    let (_, body) = post(addr, "/api/auth/login/start", None, &json!({})).await;
    body["challenge"].as_str().unwrap().to_string()
}

fn good(challenge: &str) -> Login<'_> {
    Login { challenge, kind: "webauthn.get", origin: ORIGIN, rp_id: RP_ID, flags: UP_UV, count: 0 }
}

async fn login(addr: SocketAddr, body: &Value) -> (u16, Value) {
    post(addr, "/api/auth/login/finish", None, body).await
}

#[tokio::test]
async fn a_signed_login_opens_a_session_for_both_key_types() {
    for key in [Authenticator::ec("ec"), Authenticator::rsa("rsa")] {
        let addr = start(config()).await;
        enrol(addr, &key).await;
        let challenge = login_challenge(addr).await;
        let (code, body) = login(addr, &key.login(&good(&challenge))).await;
        assert_eq!(code, 200, "{body}");
        let auth = format!("Authorization: Bearer {}\r\n", body["token"].as_str().unwrap());
        assert_eq!(send(addr, "GET", "/api/status", &auth, &json!({})).await.0, 200);
    }
}

#[tokio::test]
async fn a_forged_login_gets_401() {
    let addr = start(config()).await;
    let key = Authenticator::ec("one");
    enrol(addr, &key).await;

    // Signed by another key that claims the same passkey id.
    let challenge = login_challenge(addr).await;
    let other = Authenticator::ec("one").login(&good(&challenge));
    assert_eq!(login(addr, &other).await.0, 401, "wrong key");

    // Fields missing, empty, or changed after the signature.
    for (field, value) in [
        ("signature", Value::Null),
        ("signature", json!("")),
        ("authenticator_data", Value::Null),
        ("authenticator_data", json!(b64([0; 4]))),
        ("credential_id", json!("unknown")),
    ] {
        let challenge = login_challenge(addr).await;
        let mut body = key.login(&good(&challenge));
        body[field] = value.clone();
        if value.is_null() {
            body.as_object_mut().unwrap().remove(field);
        }
        assert_eq!(login(addr, &body).await.0, 401, "{field} = {value}");
    }
    let (first, second) = (login_challenge(addr).await, login_challenge(addr).await);
    let mut mixed = key.login(&good(&first));
    mixed["client_data_json"] = key.login(&good(&second))["client_data_json"].clone();
    assert_eq!(login(addr, &mixed).await.0, 401, "client data of another login");
}

#[tokio::test]
async fn a_login_for_another_place_or_without_the_user_gets_401() {
    let addr = start(config()).await;
    let key = Authenticator::ec("one");
    enrol(addr, &key).await;
    let challenge = &login_challenge(addr).await;
    let register = &register_challenge_of(addr, &key).await;
    for (why, bad) in [
        ("origin", Login { origin: "https://evil.example.com", ..good(challenge) }),
        ("rp id", Login { rp_id: "evil.com", ..good(&login_challenge(addr).await) }),
        ("type", Login { kind: "webauthn.create", ..good(&login_challenge(addr).await) }),
        ("user not verified", Login { flags: 0x01, ..good(&login_challenge(addr).await) }),
        ("user not present", Login { flags: 0x04, ..good(&login_challenge(addr).await) }),
        ("unknown challenge", good("bm90LWlzc3VlZA")),
        ("registration challenge", good(register)),
    ] {
        assert_eq!(login(addr, &key.login(&bad)).await.0, 401, "{why}");
    }
}

/// A registration challenge asked for by the signed-in owner of `key`.
async fn register_challenge_of(addr: SocketAddr, key: &Authenticator) -> String {
    let challenge = login_challenge(addr).await;
    let (_, body) = login(addr, &key.login(&good(&challenge))).await;
    register_challenge(addr, body["token"].as_str()).await
}

#[tokio::test]
async fn a_replayed_login_or_an_old_counter_gets_401() {
    let addr = start(config()).await;
    let key = Authenticator::ec("one");
    enrol(addr, &key).await;
    let challenge = login_challenge(addr).await;
    let body = key.login(&Login { count: 5, ..good(&challenge) });
    assert_eq!(login(addr, &body).await.0, 200);
    assert_eq!(login(addr, &body).await.0, 401, "same login again");
    for (count, expected) in [(5, 401), (4, 401), (0, 401), (6, 200)] {
        let challenge = login_challenge(addr).await;
        let body = key.login(&Login { count, ..good(&challenge) });
        assert_eq!(login(addr, &body).await.0, expected, "counter {count} after 5");
    }
}

#[tokio::test]
async fn without_a_set_origin_only_https_on_the_rp_domain_passes() {
    let addr = start(AuthConfig { origin: None, ..config() }).await;
    let key = Authenticator::ec("one");
    enrol(addr, &key).await;
    for (origin, expected) in [
        (ORIGIN, 200),
        ("https://example.com", 200),
        ("http://box.example.com", 401),
        ("https://notexample.com", 401),
        ("https://example.com.evil.com", 401),
        ("https://user@box.example.com", 401),
        ("https://box.example.com/path", 401),
        ("https://box.example.com?q=1", 401),
        ("https://box.example.com#frag", 401),
    ] {
        let challenge = login_challenge(addr).await;
        let body = key.login(&Login { origin, ..good(&challenge) });
        assert_eq!(login(addr, &body).await.0, expected, "{origin}");
    }

    let local = start(AuthConfig { origin: None, rp_id: "localhost".into(), ..config() }).await;
    let local_key = Authenticator::ec("local");
    let ch = register_challenge(local, None).await;
    let reg = local_key.register(&ch, "http://localhost:5173", "localhost");
    assert_eq!(post(local, "/api/auth/register/finish", None, &reg).await.0, 201);
    for (origin, expected) in [
        ("http://localhost:5173", 200),
        ("https://localhost", 200),
        ("ftp://localhost", 401),
        ("http://user@localhost", 401),
    ] {
        let challenge = login_challenge(local).await;
        let body = local_key.login(&Login {
            origin,
            rp_id: "localhost",
            ..good(&challenge)
        });
        assert_eq!(login(local, &body).await.0, expected, "{origin}");
    }
}

#[tokio::test]
async fn a_registration_without_a_usable_key_is_refused() {
    let addr = start(config()).await;
    let key = Authenticator::ec("one");
    for (field, value) in [
        ("public_key", json!("pk")),
        ("credential_id", json!(b64("two"))),
        ("client_data_json", json!(b64("{}"))),
    ] {
        let challenge = register_challenge(addr, None).await;
        let mut body = key.register(&challenge, ORIGIN, RP_ID);
        body[field] = value;
        assert_eq!(post(addr, "/api/auth/register/finish", None, &body).await.0, 400, "{field}");
    }
    let challenge = register_challenge(addr, None).await;
    let body = key.register(&challenge, ORIGIN, "evil.com");
    assert_eq!(post(addr, "/api/auth/register/finish", None, &body).await.0, 400, "rp id");
    assert_eq!(passkey_count(addr).await, 0);
}

const TEAM: &str = "team.cloudflareaccess.com";
const AUD: &str = "aud-1";

/// A signing key of the Access team.
struct TeamKey {
    kid: &'static str,
    pair: RsaKeyPair,
}

impl TeamKey {
    fn new(kid: &'static str) -> Self {
        Self { kid, pair: RsaKeyPair::generate(KeySize::Rsa2048).unwrap() }
    }

    fn jwk(&self) -> Value {
        let public = self.pair.public_key();
        json!({
            "kid": self.kid, "kty": "RSA", "alg": "RS256", "use": "sig",
            "n": b64(public.modulus().big_endian_without_leading_zero()),
            "e": b64(public.exponent().big_endian_without_leading_zero()),
        })
    }

    fn token(&self, claims: &Value) -> String {
        let header = json!({ "alg": "RS256", "kid": self.kid, "typ": "JWT" });
        let signed = format!("{}.{}", b64(header.to_string()), b64(claims.to_string()));
        let mut sig = vec![0; self.pair.public_modulus_len()];
        self.pair
            .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signed.as_bytes(), &mut sig)
            .unwrap();
        format!("{signed}.{}", b64(sig))
    }
}

fn claims() -> Value {
    json!({
        "iss": format!("https://{TEAM}"),
        "aud": [AUD],
        "exp": hived::store::unix_now() + 600,
    })
}

/// The team's key page: what it serves now, and how often it was read.
#[derive(Clone, Default)]
struct KeyPage {
    keys: Arc<Mutex<Vec<Value>>>,
    reads: Arc<AtomicUsize>,
}

/// A daemon behind Access, with a signed-in passkey session.
async fn behind_access(page: &KeyPage, min_refresh: Duration) -> (SocketAddr, String) {
    behind_access_on(Arc::new(Store::memory().unwrap()), page, min_refresh).await
}

async fn behind_access_on(
    store: Arc<Store>,
    page: &KeyPage,
    min_refresh: Duration,
) -> (SocketAddr, String) {
    let served = page.clone();
    let app = axum::Router::new().route(
        "/certs",
        axum::routing::get(move || async move {
            served.reads.fetch_add(1, Ordering::SeqCst);
            axum::Json(json!({ "keys": *served.keys.lock().unwrap() }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/certs", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let cfg = AuthConfig {
        cf_access_team: Some(TEAM.into()),
        cf_access_aud: Some(AUD.into()),
        cf_access_keys: Some(Arc::new(AccessKeys::new(url, min_refresh))),
        ..config()
    };
    let open = AuthConfig { origin: None, rp_id: "hosts.example".into(), ..config() };
    let session = common::passkey::register_first(&store, &open);
    (start_on(store, cfg).await, session)
}

async fn status(addr: SocketAddr, session: &str, jwt: &str) -> u16 {
    let headers =
        format!("Cf-Access-Jwt-Assertion: {jwt}\r\nCookie: hive_session={session}\r\n");
    send(addr, "GET", "/api/status", &headers, &json!({})).await.0
}

#[tokio::test]
async fn access_tokens_must_be_signed_by_the_team_for_this_app() {
    let key = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(key.jwk());
    let (addr, session) = behind_access(&page, Duration::ZERO).await;

    let good = key.token(&claims());
    assert_eq!(status(addr, &session, &good).await, 200);
    assert_eq!(status(addr, "no-session", &good).await, 401, "Access alone is not enough");
    assert_eq!(status(addr, &session, "").await, 401, "no token");

    let (signed, _) = good.rsplit_once('.').unwrap();
    assert_eq!(status(addr, &session, &format!("{signed}.")).await, 401, "no signature");
    assert_eq!(status(addr, &session, &format!("{signed}.c2ln")).await, 401, "bad signature");
    let none = format!("{}.{}.", b64(r#"{"alg":"none","kid":"k1"}"#), b64(claims().to_string()));
    assert_eq!(status(addr, &session, &none).await, 401, "alg none");
    let forged = TeamKey::new("k1").token(&claims());
    assert_eq!(status(addr, &session, &forged).await, 401, "another key with the same kid");

    for (claim, value) in [
        ("aud", json!(["aud-2"])),
        ("iss", json!("https://other.cloudflareaccess.com")),
        ("exp", json!(hived::store::unix_now() - 5)),
    ] {
        let mut changed = claims();
        changed[claim] = value;
        assert_eq!(status(addr, &session, &key.token(&changed)).await, 401, "wrong {claim}");
        changed.as_object_mut().unwrap().remove(claim);
        assert_eq!(status(addr, &session, &key.token(&changed)).await, 401, "no {claim}");
    }
}

#[tokio::test]
async fn a_sync_key_needs_access_first() {
    let team = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(team.jwk());
    let store = Arc::new(Store::memory().unwrap());
    let key = hived::coordinator::sync_token::create(&store, "box-1").unwrap();
    let (addr, _) = behind_access_on(store.clone(), &page, Duration::ZERO).await;
    let get = async |headers: String| {
        send(addr, "GET", "/api/config/global", &headers, &json!({})).await
    };
    let auth = format!("Authorization: Bearer {key}\r\n");
    let (code, body) = get(auth.clone()).await;
    assert_eq!(code, 401);
    assert!(body["error"].as_str().unwrap().contains("Access"), "{body}");
    let used = hived::coordinator::sync_token::list(&store).unwrap()[0].last_used;
    assert_eq!(used, None, "the key is not read before Access passes");
    let jwt = format!("Cf-Access-Jwt-Assertion: {}\r\n", team.token(&claims()));
    assert_eq!(get(jwt.clone()).await.0, 401, "Access alone is not enough");
    assert_eq!(get(jwt + &auth).await.0, 200);
}

#[tokio::test]
async fn a_member_does_not_blame_the_sync_key_when_access_refuses() {
    use hived::coordinator::sync::{self, Member};

    let team = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(team.jwk());
    let coord_store = Arc::new(Store::memory().unwrap());
    let key = hived::coordinator::sync_token::create(&coord_store, "box-1").unwrap();
    let (coord, _) = behind_access_on(coord_store, &page, Duration::ZERO).await;

    let member = Arc::new(
        Supervisor::new(
            Arc::new(Store::memory().unwrap()),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_auth_config(AuthConfig::disabled_for_tests()),
    );
    let to = Member {
        url: format!("http://{coord}"),
        token: Some(key.clone()),
        access: None,
    };
    sync::configure(&member.store, Some(&to)).unwrap();
    let err = tokio::task::spawn_blocking(move || sync::poll(&member, &to, None))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err, "the coordinator answered 401");
    assert!(!err.contains(&key));
}

#[tokio::test]
async fn access_keys_are_cached_and_read_again_for_an_unknown_kid() {
    let (old, new) = (TeamKey::new("k1"), TeamKey::new("k2"));
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(old.jwk());
    let (addr, session) = behind_access(&page, Duration::ZERO).await;
    for _ in 0..3 {
        assert_eq!(status(addr, &session, &old.token(&claims())).await, 200);
    }
    assert_eq!(page.reads.load(Ordering::SeqCst), 1);

    *page.keys.lock().unwrap() = vec![new.jwk()];
    assert_eq!(status(addr, &session, &new.token(&claims())).await, 200, "rotated key");
    assert_eq!(page.reads.load(Ordering::SeqCst), 2);
    assert_eq!(status(addr, &session, &old.token(&claims())).await, 401, "retired key");
}

#[tokio::test]
async fn unknown_kids_do_not_flood_the_key_page() {
    let page = KeyPage::default();
    let (addr, session) = behind_access(&page, Duration::from_secs(60)).await;
    let stranger = TeamKey::new("x").token(&claims());
    for _ in 0..3 {
        assert_eq!(status(addr, &session, &stranger).await, 401);
    }
    assert_eq!(page.reads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_half_set_access_config_names_the_missing_setting() {
    let read = |set: &[(&str, &str)]| {
        AuthConfig::from_vars(|k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
    };
    let (team, aud) = (("CF_ACCESS_TEAM", TEAM), ("CF_ACCESS_AUD", AUD));
    assert!(read(&[aud]).unwrap_err().contains("CF_ACCESS_TEAM"));
    assert!(read(&[team, ("CF_ACCESS_AUD", "")]).unwrap_err().contains("CF_ACCESS_AUD"));
    let both = read(&[team, aud]).unwrap();
    assert!(both.require_auth && both.cf_access_keys.is_some());
    let neither = read(&[]).unwrap();
    assert!(!neither.require_auth && neither.cf_access_keys.is_none());
}

#[test]
fn cookie_is_secure_without_set_origin_on_non_localhost() {
    let no_origin = AuthConfig {
        origin: None,
        rp_id: "hosts.example".into(),
        ..AuthConfig::disabled_for_tests()
    };
    assert!(no_origin.secure_cookie());

    let localhost = AuthConfig {
        origin: None,
        rp_id: "localhost".into(),
        ..AuthConfig::disabled_for_tests()
    };
    assert!(!localhost.secure_cookie());

    let http_origin = AuthConfig {
        origin: Some("http://localhost:7879".into()),
        rp_id: "localhost".into(),
        ..AuthConfig::disabled_for_tests()
    };
    assert!(!http_origin.secure_cookie());
    assert!(config().secure_cookie());
}

#[tokio::test]
async fn registration_keeps_the_initial_sign_counter() {
    let addr = start(config()).await;
    let key = Authenticator::ec("counted");
    let ch = register_challenge(addr, None).await;
    let body = key.register_with_count(&ch, ORIGIN, RP_ID, 10);
    let (code, resp) = post(addr, "/api/auth/register/finish", None, &body).await;
    assert_eq!(code, 201, "{resp}");
    assert_eq!(resp["credential"]["sign_count"], 10);

    for (count, expected) in [(10, 401), (5, 401), (0, 401), (11, 200)] {
        let challenge = login_challenge(addr).await;
        let req = key.login(&Login { count, ..good(&challenge) });
        assert_eq!(login(addr, &req).await.0, expected, "counter {count} after initial 10");
    }
}

#[tokio::test]
async fn rsa_leading_zero_works_and_invalid_keys_are_refused() {
    use ciborium::Value as Cbor;

    let addr = start(config()).await;
    let int = |n: i64| Cbor::Integer(n.into());
    let encode = |map: Vec<(Cbor, Cbor)>| {
        let mut out = Vec::new();
        ciborium::into_writer(&Cbor::Map(map), &mut out).unwrap();
        out
    };
    let bad_ec = encode(vec![
        (int(1), int(2)),
        (int(3), int(-7)),
        (int(-1), int(1)),
        (int(-2), Cbor::Bytes(vec![0; 32])),
        (int(-3), Cbor::Bytes(vec![0; 32])),
    ]);
    let bad_rsa = encode(vec![
        (int(1), int(3)),
        (int(3), int(-257)),
        (int(-1), Cbor::Bytes(vec![0xff; 64])),
        (int(-2), Cbor::Bytes(vec![1, 0, 1])),
    ]);
    let probe = Authenticator::ec("bad");
    for (name, cose) in [("off-curve ec", bad_ec), ("short rsa", bad_rsa)] {
        let ch = register_challenge(addr, None).await;
        let body = probe.register_with(&ch, ORIGIN, RP_ID, 0, cose);
        assert_eq!(post(addr, "/api/auth/register/finish", None, &body).await.0, 400, "{name}");
    }
    assert_eq!(passkey_count(addr).await, 0);

    let rsa = Authenticator::rsa("rsa-padded");
    let ch = register_challenge(addr, None).await;
    let body = rsa.register_with_rsa_leading_zero(&ch, ORIGIN, RP_ID);
    assert_eq!(post(addr, "/api/auth/register/finish", None, &body).await.0, 201);
    let ch = login_challenge(addr).await;
    assert_eq!(login(addr, &rsa.login(&good(&ch))).await.0, 200);
}

#[tokio::test]
async fn concurrent_first_registration_returns_401_for_the_loser() {
    use hived::passkey::{FinishRegisterRequest, RegisterError};

    let store = Arc::new(Store::memory().unwrap());
    let cfg = config();
    let (a, b) = (Authenticator::ec("a"), Authenticator::ec("b"));
    let (ch_a, ch_b) = (
        store.issue_challenge("register").unwrap(),
        store.issue_challenge("register").unwrap(),
    );
    let req_a: FinishRegisterRequest = serde_json::from_value(a.register(&ch_a, ORIGIN, RP_ID)).unwrap();
    let req_b: FinishRegisterRequest = serde_json::from_value(b.register(&ch_b, ORIGIN, RP_ID)).unwrap();
    assert!(store.finish_passkey_register(&req_a, &cfg).is_ok());
    assert_eq!(
        store.finish_passkey_register(&req_b, &cfg).unwrap_err(),
        RegisterError::AuthRequired
    );

    let addr = start(config()).await;
    let (c, d) = (Authenticator::ec("c"), Authenticator::ec("d"));
    let (ch_c, ch_d) = (register_challenge(addr, None).await, register_challenge(addr, None).await);
    let (body_c, body_d) = (c.register(&ch_c, ORIGIN, RP_ID), d.register(&ch_d, ORIGIN, RP_ID));
    let ((c1, _), (c2, _)) = tokio::join!(
        post(addr, "/api/auth/register/finish", None, &body_c),
        post(addr, "/api/auth/register/finish", None, &body_d),
    );
    let mut codes = [c1, c2];
    codes.sort();
    assert_eq!(codes, [201, 401]);
    assert_eq!(passkey_count(addr).await, 1);
}

#[tokio::test]
async fn access_is_required_on_auth_endpoints() {
    let key = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(key.jwk());
    let (addr, session) = behind_access(&page, Duration::ZERO).await;
    let cookie = format!("Cookie: hive_session={session}\r\n");

    for (method, path) in [
        ("GET", "/api/auth/me"),
        ("POST", "/api/auth/register/start"),
        ("POST", "/api/auth/register/finish"),
        ("POST", "/api/auth/login/start"),
        ("POST", "/api/auth/login/finish"),
        ("POST", "/api/auth/device/start"),
        ("POST", "/api/auth/device/poll"),
        ("POST", "/api/auth/logout"),
    ] {
        let (code, _) = send(addr, method, path, &cookie, &json!({})).await;
        assert_eq!(code, 401, "{method} {path} without Access JWT");
    }

    let jwt = key.token(&claims());
    let with_access = format!("Cf-Access-Jwt-Assertion: {jwt}\r\n{cookie}");
    assert_eq!(send(addr, "GET", "/api/auth/me", &with_access, &json!({})).await.0, 200);
    assert_eq!(
        send(addr, "POST", "/api/auth/register/start", &with_access, &json!({})).await.0,
        200
    );
    // Loopback health check stays open without Access.
    assert_eq!(send(addr, "GET", "/healthz", "", &json!({})).await.0, 200);
}

#[tokio::test]
async fn key_refresh_does_not_block_cached_keys_and_rejects_bad_alg_early() {
    let key = TeamKey::new("k1");
    let reads = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let jwk = key.jwk();

    let (r, e, rel) = (reads.clone(), entered.clone(), release.clone());
    let app = axum::Router::new().route(
        "/certs",
        axum::routing::get(move || {
            let (r, e, rel, jwk) = (r.clone(), e.clone(), rel.clone(), jwk.clone());
            async move {
                let n = r.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 2 {
                    e.notify_one();
                    rel.notified().await;
                }
                axum::Json(json!({ "keys": [jwk] }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/certs", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let cfg = AuthConfig {
        cf_access_team: Some(TEAM.into()),
        cf_access_aud: Some(AUD.into()),
        cf_access_keys: Some(Arc::new(AccessKeys::new(url, Duration::ZERO))),
        ..config()
    };
    let store = Arc::new(Store::memory().unwrap());
    let open = AuthConfig { origin: None, rp_id: "hosts.example".into(), ..config() };
    let session = common::passkey::register_first(&store, &open);
    let addr = start_on(store, cfg).await;

    // 1. Prime cache with k1.
    let good_jwt = key.token(&claims());
    assert_eq!(status(addr, &session, &good_jwt).await, 200);
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // 2. Non-RS256 header with unknown kid is rejected before reading keys.
    let bad_alg = format!("{}.{}.", b64(r#"{"alg":"none","kid":"nope"}"#), b64(claims().to_string()));
    assert_eq!(status(addr, &session, &bad_alg).await, 401);
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // 3. Unknown RS256 kid triggers a slow refresh; cached k1 must still succeed at once.
    let stranger = TeamKey::new("k-unknown").token(&claims());
    let slow = tokio::spawn({
        let session = session.clone();
        async move { status(addr, &session, &stranger).await }
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("refresh did not start");

    let cached_code = tokio::time::timeout(Duration::from_secs(1), status(addr, &session, &good_jwt))
        .await
        .expect("cached key blocked behind slow JWKS refresh");
    assert_eq!(cached_code, 200);

    release.notify_one();
    assert_eq!(slow.await.unwrap(), 401);
}

#[tokio::test]
async fn access_jwt_checks_nbf_and_team_config_rejects_bad_hosts() {
    let key = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(key.jwk());
    let (addr, session) = behind_access(&page, Duration::ZERO).await;

    let mut future = claims();
    future["nbf"] = json!(hived::store::unix_now() + 60);
    assert_eq!(status(addr, &session, &key.token(&future)).await, 401, "future nbf");

    let mut past = claims();
    past["nbf"] = json!(hived::store::unix_now() - 10);
    assert_eq!(status(addr, &session, &key.token(&past)).await, 200, "past nbf");

    // Redirect on the key page is not followed.
    let jwk = key.jwk();
    let redir_app = axum::Router::new()
        .route("/certs", axum::routing::get(|| async { axum::response::Redirect::temporary("/real") }))
        .route("/real", axum::routing::get(move || async move { axum::Json(json!({ "keys": [jwk] })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_url = format!("http://{}/certs", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, redir_app).await });
    let cfg = AuthConfig {
        cf_access_team: Some(TEAM.into()),
        cf_access_aud: Some(AUD.into()),
        cf_access_keys: Some(Arc::new(AccessKeys::new(redir_url, Duration::ZERO))),
        ..config()
    };
    let store = Arc::new(Store::memory().unwrap());
    let open = AuthConfig { origin: None, rp_id: "hosts.example".into(), ..config() };
    let redir_session = common::passkey::register_first(&store, &open);
    let redir_addr = start_on(store, cfg).await;
    assert_eq!(status(redir_addr, &redir_session, &key.token(&claims())).await, 401);

    // Startup rejects malformed CF_ACCESS_TEAM values.
    let read = |team: &str| {
        let set = [("CF_ACCESS_TEAM", team), ("CF_ACCESS_AUD", AUD)];
        AuthConfig::from_vars(|k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
    };
    for bad in [
        "http://team.cloudflareaccess.com",
        "user@team.cloudflareaccess.com",
        "team.cloudflareaccess.com/path",
        "team.cloudflareaccess.com?x=1",
        "https://",
    ] {
        let err = read(bad).unwrap_err();
        assert!(err.contains("CF_ACCESS_TEAM"), "{bad}: {err}");
    }
    assert!(read("https://team.cloudflareaccess.com/").is_ok());
    assert!(read("team.cloudflareaccess.com").is_ok());
}

#[test]
fn an_unknown_auth_required_value_is_refused() {
    let read = |v: &str| AuthConfig::from_vars(|k| (k == "HIVED_AUTH_REQUIRED").then(|| v.to_string()));
    for on in ["1", "true", "yes", "TRUE", "on"] {
        assert!(read(on).unwrap().require_auth, "{on}");
    }
    for off in ["", "0", "false", "no", "off"] {
        assert!(!read(off).unwrap().require_auth, "{off}");
    }
    assert!(read("enabled").unwrap_err().contains("HIVED_AUTH_REQUIRED"));
}

#[test]
fn a_new_sign_in_drops_the_ended_ones() {
    let path = std::env::temp_dir().join(format!("hived-ended-{}.db", uuid::Uuid::new_v4()));
    let store = Store::open(&path).unwrap();
    let first = common::passkey::register_first(&store, &AuthConfig::disabled_for_tests());
    let cred = store.verify_auth_session(&first).unwrap().unwrap();
    let live = store.create_auth_session(&cred, 60).unwrap();
    store.create_auth_session(&cred, -1).unwrap();
    store.create_auth_session(&cred, 60).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let rows: i64 = db.query_row("SELECT COUNT(*) FROM auth_sessions", [], |r| r.get(0)).unwrap();
    let _ = std::fs::remove_file(&path);
    // The first passkey's, `live` and the newest.
    assert_eq!(rows, 3);
    assert!(store.verify_auth_session(&live).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_cf_access_token_closes_its_sockets() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let key = TeamKey::new("k1");
    let page = KeyPage::default();
    page.keys.lock().unwrap().push(key.jwk());
    let (addr, session) = behind_access(&page, Duration::ZERO).await;

    let mut short = claims();
    short["exp"] = json!(hived::store::unix_now() + 2);
    let jwt = key.token(&short);

    let open = |path: &str| {
        let mut req = format!("ws://{addr}{path}").into_client_request().unwrap();
        let h = req.headers_mut();
        h.insert("Origin", ORIGIN.parse().unwrap());
        h.insert("Cf-Access-Jwt-Assertion", jwt.parse().unwrap());
        h.insert("Authorization", format!("Bearer {session}").parse().unwrap());
        async move { tokio_tungstenite::connect_async(req).await.unwrap().0 }
    };
    let mut events = open("/api/ws/events").await;
    let mut term = open("/api/ws/terminal").await;
    for ws in [&mut events, &mut term] {
        let closed = tokio::time::timeout(Duration::from_secs(6), async {
            while let Some(Ok(_)) = ws.next().await {}
        })
        .await;
        assert!(closed.is_ok(), "socket stayed open after Cloudflare Access JWT expired");
    }
}
