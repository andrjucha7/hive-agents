//! M6 S12b: the release check against a local fake release server.

use hived::events::Start;
use hived::supervisor::Supervisor;
use hived::updates::{Source, check, routes, spawn, status};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
mod common;
use common::supervisor;

const CURRENT: &str = env!("CARGO_PKG_VERSION");

type Gate = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// Answers each path with its set body; an unknown path gets 500.
#[derive(Clone)]
struct Releases {
    addr: SocketAddr,
    pages: Arc<Mutex<HashMap<String, String>>>,
    hits: Arc<Mutex<Vec<String>>>,
    /// The request heads, in the order of `hits`.
    heads: Arc<Mutex<Vec<String>>>,
    gate: Arc<Mutex<Option<Gate>>>,
}

impl Releases {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake = Releases {
            addr: listener.local_addr().unwrap(),
            pages: Arc::default(),
            hits: Arc::default(),
            heads: Arc::default(),
            gate: Arc::default(),
        };
        let me = fake.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let me = me.clone();
                std::thread::spawn(move || me.answer(stream.unwrap()));
            }
        });
        fake
    }

    fn answer(&self, mut stream: TcpStream) {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).to_string();
        let path = head.split(' ').nth(1).unwrap_or_default().to_string();
        let page = self.pages.lock().unwrap().get(&path).cloned();
        self.hits.lock().unwrap().push(path.clone());
        self.heads.lock().unwrap().push(head.to_lowercase());
        if path == "/latest"
            && let Some((entered, release)) = self.gate.lock().unwrap().take()
        {
            let _ = entered.send(());
            let _ = release.recv();
        }
        if let Some(raw) = page.as_ref().filter(|p| p.starts_with("HTTP/1.1 ")) {
            let _ = stream.write_all(raw.as_bytes());
            return;
        }
        let (code, body) = match page {
            Some(body) => ("200 OK", body),
            None => ("500 Internal Server Error", String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    fn url(&self) -> String {
        format!("http://{}/latest", self.addr)
    }

    fn set_raw(&self, path: &str, body: impl Into<String>) {
        let mut pages = self.pages.lock().unwrap();
        pages.insert(path.into(), body.into());
    }

    fn set(&self, path: &str, body: Value) {
        self.set_raw(path, body.to_string());
    }

    fn hold_next_latest(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (enter_tx, enter_rx) = tokio::sync::oneshot::channel();
        let (rel_tx, rel_rx) = std::sync::mpsc::channel();
        *self.gate.lock().unwrap() = Some((enter_tx, rel_rx));
        (enter_rx, rel_tx)
    }

    /// Publishes `version` as the latest release, with a manifest.
    fn release(&self, version: &str, prerelease: bool) {
        self.set("/manifest.json", json!({ "api_version": 7 }));
        self.set(
            "/latest",
            json!({
                "tag_name": format!("v{version}"),
                "html_url": format!("https://example.com/notes/{version}"),
                "draft": false,
                "prerelease": prerelease,
                "assets": [
                    {"name": "hived.tar.gz", "browser_download_url": "http://127.0.0.1:1/no"},
                    {"name": "manifest.json",
                     "browser_download_url": format!("http://{}/manifest.json", self.addr)},
                ],
            }),
        );
    }

    fn checks(&self) -> usize {
        let hits = self.hits.lock().unwrap();
        hits.iter().filter(|p| *p == "/latest").count()
    }
}

/// The versions announced by `update_available` events so far.
fn announced(sup: &Supervisor) -> Vec<String> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == "update_available")
        .map(|e| e["latest"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn newer_release_reported() {
    let (sup, fake) = (supervisor(None), Releases::start());
    let before = serde_json::to_value(status(&sup.store).unwrap()).unwrap();
    assert_eq!(
        before,
        json!({"current": CURRENT, "latest": null, "api_version_of_latest": null,
               "notes_url": null, "checked_at": null, "update_available": false, "error": null})
    );

    fake.release("99.10.0", false);
    let got = serde_json::to_value(check(&sup, fake.url()).unwrap()).unwrap();
    assert!(got["checked_at"].as_i64().unwrap() > 0);
    assert_eq!(
        got,
        json!({"current": CURRENT, "latest": "99.10.0", "api_version_of_latest": 7,
               "notes_url": "https://example.com/notes/99.10.0",
               "checked_at": got["checked_at"], "update_available": true, "error": null})
    );
}

#[test]
fn same_version_not_available() {
    let (sup, fake) = (supervisor(None), Releases::start());
    for version in [CURRENT, "0.0.9"] {
        fake.release(version, false);
        let got = check(&sup, fake.url()).unwrap();
        assert_eq!(got.latest.as_deref(), Some(version));
        assert!(!got.update_available, "{version}");
    }
    assert!(announced(&sup).is_empty());
}

#[test]
fn prerelease_ignored() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.release("99.1.0", false);
    check(&sup, fake.url()).unwrap();
    // One marked by the source, one marked only by its version.
    for (version, flag) in [("99.2.0", true), ("99.2.0-rc.1", false)] {
        fake.release(version, flag);
        let got = check(&sup, fake.url()).unwrap();
        assert_eq!(got.latest.as_deref(), Some("99.1.0"), "{version}");
        assert_eq!(got.error, None);
    }
    // An untagged draft is ignored too, without recording an error.
    fake.set("/latest", json!({ "draft": true, "prerelease": false }));
    let got = check(&sup, fake.url()).unwrap();
    assert_eq!(got.latest.as_deref(), Some("99.1.0"));
    assert_eq!(got.error, None);
    assert_eq!(announced(&sup), ["99.1.0"]);
}

#[test]
fn network_failure_keeps_last_result() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.release("99.1.0", false);
    let good = check(&sup, fake.url()).unwrap();

    // Nothing listens on port 1; then the source answers 500; then not JSON; then no tag_name.
    fake.pages.lock().unwrap().clear();
    fake.set_raw("/bad", "not json {");
    fake.set("/no-tag", json!("not a release"));
    let bad_url = format!("http://{}/bad", fake.addr);
    let no_tag_url = format!("http://{}/no-tag", fake.addr);
    for url in ["http://127.0.0.1:1/latest", &fake.url(), &bad_url, &no_tag_url] {
        let got = check(&sup, url).unwrap();
        assert!(got.error.as_ref().is_some_and(|e| !e.is_empty()), "{url}");
        if url == bad_url {
            assert!(
                got.error.as_deref().unwrap().contains("not JSON"),
                "{:?}",
                got.error
            );
        }
        assert_eq!(got.latest, good.latest);
        assert_eq!(got.api_version_of_latest, good.api_version_of_latest);
        assert_eq!(got.notes_url, good.notes_url);
        assert_eq!(got.checked_at, good.checked_at);
        assert!(got.update_available);
    }

    fake.release("99.1.0", false);
    assert_eq!(check(&sup, fake.url()).unwrap().error, None);
}

#[tokio::test]
async fn check_endpoint_forces_check() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.release("99.1.0", false);
    let app = axum::Router::new()
        .merge(routes(fake.url()))
        .with_state(sup);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/api/system/update",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let releases = fake.clone();
    tokio::task::spawn_blocking(move || {
        let json = |mut r: ureq::http::Response<ureq::Body>| -> Value {
            serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap()
        };
        let get = || json(ureq::get(&base).call().unwrap());
        let force = || json(ureq::post(format!("{base}/check")).send_empty().unwrap());
        assert_eq!(get()["latest"], Value::Null);
        assert_eq!(releases.checks(), 0, "GET must not check");
        assert_eq!(force()["latest"], "99.1.0");
        releases.release("99.2.0", false);
        assert_eq!(get()["latest"], "99.1.0");
        assert_eq!(force()["latest"], "99.2.0");
        assert_eq!(get()["latest"], "99.2.0");
        assert_eq!(releases.checks(), 2);
    })
    .await
    .unwrap();
}

#[test]
fn event_once_per_version() {
    let (sup, fake) = (supervisor(None), Releases::start());
    // Also check a rollback back to an already-announced version does not re-emit.
    for version in ["99.1.0", "99.1.0", "99.2.0", "99.2.0", "99.1.0"] {
        fake.release(version, false);
        check(&sup, fake.url()).unwrap();
    }
    assert_eq!(announced(&sup), ["99.1.0", "99.2.0"]);

    // A daemon restart on the same store does not announce it again.
    let restarted = Supervisor::new(
        sup.store.clone(),
        sup.runtime.clone(),
        hived::supervisor::RestartPolicy::default(),
    );
    assert!(check(&restarted, fake.url()).unwrap().update_available);
    assert!(announced(&restarted).is_empty());
}

#[test]
fn manifest_url_rejects_other_hosts_and_downgrade() {
    let (sup, fake, other) = (supervisor(None), Releases::start(), Releases::start());
    other.set("/manifest.json", json!({ "api_version": 99 }));
    fake.set(
        "/latest",
        json!({
            "tag_name": "v99.1.0",
            "html_url": "https://example.com/notes/99.1.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": "manifest.json",
                "browser_download_url": format!("http://{}/manifest.json", other.addr),
            }],
        }),
    );
    let got = check(&sup, fake.url()).unwrap();
    assert!(got.error.is_some(), "disallowed manifest host must error");
    assert_eq!(got.latest, None);
    assert!(
        other.hits.lock().unwrap().is_empty(),
        "must not contact disallowed manifest host"
    );
}

#[test]
fn unsafe_notes_url_dropped() {
    let (sup, fake) = (supervisor(None), Releases::start());
    for (version, raw, expected) in [
        ("99.1.0", "javascript:alert(1)", None),
        ("99.2.0", "http://example.com/notes", None),
        ("99.3.0", "file:///etc/passwd", None),
        (
            "99.4.0",
            "https://example.com/notes/99.4.0",
            Some("https://example.com/notes/99.4.0"),
        ),
    ] {
        fake.set(
            "/latest",
            json!({
                "tag_name": format!("v{version}"),
                "html_url": raw,
                "draft": false,
                "prerelease": false,
                "assets": [],
            }),
        );
        let got = check(&sup, fake.url()).unwrap();
        assert_eq!(got.notes_url.as_deref(), expected, "{raw}");
    }
    let (_, Start::Replay(events), _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()))
    else {
        panic!("expected replay");
    };
    let first: Value = events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .find(|e| e["type"] == "update_available" && e["latest"] == "99.1.0")
        .unwrap();
    assert_eq!(first["notes_url"], Value::Null);
}

#[tokio::test]
async fn concurrent_force_check_rejects_overlap() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.release("99.1.0", false);
    let (entered, release) = fake.hold_next_latest();
    let app = axum::Router::new()
        .merge(routes(fake.url()))
        .with_state(sup);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let check_url = format!(
        "http://{}/api/system/update/check",
        listener.local_addr().unwrap()
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let u1 = check_url.clone();
    let first = tokio::task::spawn_blocking(move || {
        ureq::post(&u1).send_empty().unwrap().status().as_u16()
    });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();

    let u2 = check_url.clone();
    let second_status = tokio::task::spawn_blocking(move || {
        let cfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(2)))
            .build();
        let agent: ureq::Agent = cfg.into();
        agent.post(&u2).send_empty().unwrap().status().as_u16()
    })
    .await
    .unwrap();
    assert_eq!(second_status, 429);
    assert_eq!(fake.checks(), 1);

    release.send(()).unwrap();
    assert_eq!(first.await.unwrap(), 200);

    // After completion, another forced check runs normally.
    let third_status = tokio::task::spawn_blocking(move || {
        ureq::post(&check_url).send_empty().unwrap().status().as_u16()
    })
    .await
    .unwrap();
    assert_eq!(third_status, 200);
    assert_eq!(fake.checks(), 2);
}

#[tokio::test]
async fn checks_at_start_and_on_every_interval() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.release("99.1.0", false);
    spawn(sup.clone(), fake.url(), Duration::from_millis(50));
    for _ in 0..100 {
        if fake.checks() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(fake.checks() >= 2);
    assert_eq!(announced(&sup), ["99.1.0"]);
}

/// A made-up value, not a real token.
const TOKEN: &str = "made-up-value";

/// An answer without a body, such as a redirect or a refusal.
fn bare(status: &str, headers: &str) -> String {
    format!("HTTP/1.1 {status}\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n")
}

impl Releases {
    /// This server stands in for `https://api.github.com`.
    fn api(&self, token: Option<&str>) -> Source {
        Source::new(self.url(), token, &format!("http://{}", self.addr))
    }

    /// A private release: the manifest loads only through its API address, which redirects.
    fn private_release(&self) {
        let base = format!("http://{}", self.addr);
        self.set(
            "/latest",
            json!({
                "tag_name": "v99.1.0",
                "assets": [{
                    "name": "manifest.json",
                    "url": format!("{base}/assets/1"),
                    "browser_download_url": format!("{base}/browser/manifest.json"),
                }],
            }),
        );
        let to = format!("Location: {base}/storage/1\r\n");
        self.set_raw("/assets/1", bare("302 Found", &to));
        self.set("/storage/1", json!({ "api_version": 7 }));
    }

    /// Path, whether the token was sent, whether the raw file was asked for.
    fn seen(&self) -> Vec<(String, bool, bool)> {
        let (hits, heads) = (self.hits.lock().unwrap(), self.heads.lock().unwrap());
        let auth = format!("\r\nauthorization: bearer {TOKEN}\r\n");
        hits.iter()
            .zip(heads.iter())
            .map(|(path, head)| {
                assert_eq!(head.contains("authorization"), head.contains(&auth));
                let raw = head.contains("\r\naccept: application/octet-stream\r\n");
                (path.clone(), head.contains(&auth), raw)
            })
            .collect()
    }
}

#[test]
fn token_loads_the_manifest_through_the_api_and_stays_off_the_redirect() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.private_release();
    let got = check(&sup, fake.api(Some(TOKEN))).unwrap();
    assert_eq!((got.error, got.api_version_of_latest), (None, Some(7)));
    assert_eq!(
        fake.seen(),
        [
            ("/latest".into(), true, false),
            ("/assets/1".into(), true, true),
            ("/storage/1".into(), false, false),
        ]
    );
}

#[test]
fn no_token_uses_the_browser_address() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.private_release();
    fake.set("/browser/manifest.json", json!({ "api_version": 8 }));
    let got = check(&sup, fake.api(None)).unwrap();
    assert_eq!((got.error, got.api_version_of_latest), (None, Some(8)));
    assert_eq!(
        fake.seen(),
        [
            ("/latest".into(), false, false),
            ("/browser/manifest.json".into(), false, false),
        ]
    );
}

#[test]
fn token_never_goes_to_a_custom_release_host() {
    let (sup, fake) = (supervisor(None), Releases::start());
    fake.private_release();
    fake.set("/browser/manifest.json", json!({ "api_version": 8 }));
    let source = Source::new(fake.url(), Some(TOKEN), "https://api.github.com");
    let got = check(&sup, source).unwrap();
    assert_eq!((got.error, got.api_version_of_latest), (None, Some(8)));
    assert_eq!(fake.seen().len(), 2);
    assert!(fake.seen().iter().all(|(_, auth, _)| !auth));
}

#[test]
fn token_never_goes_over_plain_http_or_to_another_host() {
    let (sup, fake, other) = (supervisor(None), Releases::start(), Releases::start());
    fake.private_release();
    fake.set("/browser/manifest.json", json!({ "api_version": 8 }));

    // Same host and port as token_origin, but plain http instead of https.
    let plain_http = Source::new(fake.url(), Some(TOKEN), &format!("https://{}", fake.addr));
    let got = check(&sup, plain_http).unwrap();
    assert_eq!((got.error, got.api_version_of_latest), (None, Some(8)));
    assert_eq!(fake.seen().len(), 2);
    assert!(fake.seen().iter().all(|(_, auth, _)| !auth));

    // Same scheme as token_origin, but another host.
    fake.hits.lock().unwrap().clear();
    fake.heads.lock().unwrap().clear();
    let other_host = Source::new(fake.url(), Some(TOKEN), &format!("http://{}", other.addr));
    let got = check(&sup, other_host).unwrap();
    assert_eq!((got.error, got.api_version_of_latest), (None, Some(8)));
    assert_eq!(fake.seen().len(), 2);
    assert!(fake.seen().iter().all(|(_, auth, _)| !auth));

    // An asset URL on another host is rejected without contacting it or sending the token.
    other.set("/manifest.json", json!({ "api_version": 9 }));
    fake.set(
        "/latest",
        json!({
            "tag_name": "v99.2.0",
            "assets": [{
                "name": "manifest.json",
                "url": format!("http://{}/manifest.json", other.addr),
            }],
        }),
    );
    let got = check(&sup, fake.api(Some(TOKEN))).unwrap();
    assert!(got.error.is_some());
    assert!(other.hits.lock().unwrap().is_empty());
}

#[test]
fn refusals_have_clear_messages_without_the_value() {
    let (sup, fake) = (supervisor(None), Releases::start());
    let refused = "GitHub refused HIVED_RELEASE_TOKEN.";
    let missing = "No release found. A private repo needs HIVED_RELEASE_TOKEN.";
    for (token, status, expected) in [
        (None, "404 Not Found", missing),
        (Some(TOKEN), "401 Unauthorized", refused),
        (Some(TOKEN), "403 Forbidden", refused),
        // Without a token this is GitHub's rate limit.
        (None, "403 Forbidden", "release check failed: http status: 403"),
        (Some(TOKEN), "404 Not Found", "release check failed: http status: 404"),
    ] {
        fake.set_raw("/latest", bare(status, ""));
        let got = check(&sup, fake.api(token)).unwrap();
        assert_eq!(got.error.as_deref(), Some(expected), "{status}");
    }
    // A custom host never gets the token, so its 404 does not ask for one.
    let got = check(&sup, fake.url()).unwrap();
    assert_eq!(got.error.as_deref(), Some("release check failed: http status: 404"));
    // A value that cannot be a header fails without showing it.
    let got = check(&sup, fake.api(Some("made-up\nvalue"))).unwrap();
    let error = got.error.unwrap();
    assert!(!error.contains("made-up"), "{error}");
}
