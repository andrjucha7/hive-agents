//! M6 S8a: the Director's mode and settings, the Learnings store and the
//! graduation offers.

use hived::chat::FakeChatDriver;
use hived::director::CreateDirectorRule;
use hived::director::config::{Mode, add_reviewed_turns, load};
use hived::director::learnings::{NewLearning, create_learning, list_learnings};
use hived::events::Start;
use hived::incus::FakeRuntime;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DIRECTOR: &str = "/api/director";
const LEARNINGS: &str = "/api/director/learnings";

/// Sends one request and returns the status code and the JSON body (Null if none).
async fn http(addr: SocketAddr, method: &str, path: &str, body: Value) -> (u16, Value) {
    http_as(addr, method, path, body, "application/json").await
}

async fn http_as(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Value,
    content_type: &str,
) -> (u16, Value) {
    let body = match body {
        Value::Null => String::new(),
        b => b.to_string(),
    };
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn get(addr: SocketAddr, path: &str) -> Value {
    let (code, body) = http(addr, "GET", path, Value::Null).await;
    assert_eq!(code, 200, "GET {path}: {body}");
    body
}

/// The number of `director_changed` events so far.
fn changes(sup: &Supervisor) -> usize {
    let boot = sup.events.boot_id().to_string();
    match sup.events.subscribe(Some(0), Some(&boot)).1 {
        Start::Replay(events) => events
            .iter()
            .filter(|e| e.contains("\"director_changed\""))
            .count(),
        Start::Resync => panic!("expected replay"),
    }
}

fn learning(wording: &str, auto: bool) -> NewLearning {
    serde_json::from_value(json!({
        "wording": wording, "meaning": "m", "scope": "global", "auto": auto
    }))
    .unwrap()
}

#[tokio::test]
async fn mode_defaults_off() {
    let addr = serve(supervisor(None)).await;
    let d = get(addr, DIRECTOR).await;
    assert_eq!(d["mode"], "off");
    assert_eq!(d["budget"], 48);
    assert_eq!(d["interval_min"], 30);
    assert_eq!(d["watch_hive"], true);
    assert_eq!(d["reviewed_turns"], 0);
    assert_eq!(d["offer"], Value::Null);
}

#[tokio::test]
async fn put_changes_only_the_given_fields() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let body = json!({"mode": "learning", "cli": "codex", "model": "x", "fallback_cli": "claude",
                      "budget": 5, "interval_min": 15, "watch_hive": false});
    let (code, d) = http(addr, "PUT", DIRECTOR, body.clone()).await;
    assert_eq!(code, 200, "{d}");
    for (k, v) in body.as_object().unwrap() {
        assert_eq!(&d[k], v, "{k}");
    }
    assert_eq!(changes(&sup), 1);
    http(addr, "PUT", DIRECTOR, json!({"model": null})).await;
    let d = get(addr, DIRECTOR).await;
    assert_eq!(d["model"], Value::Null);
    assert_eq!((&d["mode"], &d["budget"]), (&json!("learning"), &json!(5)));

    // A model belongs to its CLI: a new CLI without a model drops it.
    http(addr, "PUT", DIRECTOR, json!({"model": "y"})).await;
    let (_, d) = http(addr, "PUT", DIRECTOR, json!({"cli": "codex"})).await;
    assert_eq!(d["model"], "y", "the same CLI keeps it");
    let (_, d) = http(addr, "PUT", DIRECTOR, json!({"cli": "pi"})).await;
    assert_eq!((&d["cli"], &d["model"]), (&json!("pi"), &Value::Null));
}

#[tokio::test]
async fn put_refuses_bad_values() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let before = get(addr, DIRECTOR).await;
    for bad in [
        json!({"cli": "nope"}),
        json!({"cli": "agy"}),
        json!({"fallback_cli": "agy"}),
        json!({"mode": "learning", "cli": "agy"}),
        json!({"fallback_cli": "nope"}),
        json!({"fallback_cli": before["cli"]}),
        json!({"interval_min": 0}),
        json!({"budget": 0}),
        json!({"budget": -1}),
        json!({"mode": "observe"}),
        json!({"reviewed_turns": 30}),
        json!({"no_such_field": null}),
        json!([]),
    ] {
        let (code, body) = http(addr, "PUT", DIRECTOR, bad.clone()).await;
        assert_eq!(code, 400, "{bad}");
        if bad.get("cli") == Some(&json!("nope")) || bad.get("fallback_cli") == Some(&json!("nope")) {
            let msg = body["error"].as_str().unwrap_or_default();
            assert!(!msg.contains("agy"), "error should not advertise agy: {msg}");
        }
    }
    assert_eq!(get(addr, DIRECTOR).await, before);
    assert_eq!(changes(&sup), 0);
}

/// After a rollback the older daemon must keep the settings it knows, also when
/// it saves the state again.
#[test]
fn a_config_from_a_newer_daemon_keeps_the_known_settings() {
    let dir = std::env::temp_dir().join(format!("hived-director-{}", uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hived.db");
    drop(Store::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE director_state SET config_json = ?1",
            [json!({"mode": "learning", "budget": 5, "from_the_future": 1}).to_string()],
        )
        .unwrap();
    let sup = Supervisor::new(
        Arc::new(Store::open(&path).unwrap()),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    );
    add_reviewed_turns(&sup, 1).unwrap();
    let state = load(&sup.store).unwrap();
    assert_eq!(
        (state.config.mode, state.config.budget),
        (Mode::Learning, 5)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn put_cannot_set_autonomous() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let body = json!({"mode": "autonomous", "confirm": true});
    assert_eq!(http(addr, "PUT", DIRECTOR, body).await.0, 400);
    // Serde also reads a unit variant from a map with a null.
    let body = json!({"mode": {"autonomous": null}});
    assert_eq!(http(addr, "PUT", DIRECTOR, body).await.0, 400);
    let body = json!({"mode": "autonomous"});
    assert_eq!(http(addr, "PUT", DIRECTOR, body.clone()).await.0, 400);
    assert_eq!(get(addr, DIRECTOR).await["mode"], "off");

    // Also refused when it already is autonomous; other fields stay editable.
    let click = json!({"mode": "autonomous", "confirm": true});
    http(addr, "POST", "/api/director/mode", click).await;
    assert_eq!(http(addr, "PUT", DIRECTOR, body).await.0, 400);
    let (code, d) = http(addr, "PUT", DIRECTOR, json!({"budget": 3})).await;
    assert_eq!((code, &d["mode"]), (200, &json!("autonomous")));
    let (_, d) = http(addr, "PUT", DIRECTOR, json!({"mode": "off"})).await;
    assert_eq!(d["mode"], "off");
}

#[tokio::test]
async fn autonomous_needs_confirm_click() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let path = "/api/director/mode";
    for bad in [
        json!({"mode": "autonomous"}),
        json!({"mode": "autonomous", "confirm": false}),
        json!({"mode": "autonomous", "confirm": "true"}),
        json!({"mode": "learning", "confirm": true}),
        json!({"confirm": true}),
        Value::Null,
    ] {
        assert_eq!(http(addr, "POST", path, bad.clone()).await.0, 400, "{bad}");
    }
    assert_eq!(get(addr, DIRECTOR).await["mode"], "off");
    assert_eq!(changes(&sup), 0);

    let body = json!({"mode": "autonomous", "confirm": true});
    let (code, d) = http(addr, "POST", path, body).await;
    assert_eq!((code, &d["mode"]), (200, &json!("autonomous")));
    assert_eq!(get(addr, DIRECTOR).await["mode"], "autonomous");
    assert_eq!(changes(&sup), 1);
}

/// A web page can send a cross-site POST without a preflight only when the
/// content type is not JSON, so such a body must never be read as JSON.
#[tokio::test]
async fn a_body_without_json_content_type_is_refused() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let learning = json!({"wording": "w", "meaning": "m", "scope": "global"});
    for (method, path, body) in [
        (
            "POST",
            "/api/director/mode",
            json!({"mode": "autonomous", "confirm": true}),
        ),
        ("PUT", DIRECTOR, json!({"budget": 3})),
        ("POST", LEARNINGS, learning),
    ] {
        let (code, _) = http_as(addr, method, path, body, "text/plain").await;
        assert_eq!(code, 400, "{method} {path}");
    }
    assert_eq!(get(addr, DIRECTOR).await["mode"], "off");
    assert_eq!(changes(&sup), 0);
}

#[tokio::test]
async fn learning_keeps_original_wording() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let wording = "  pls dont EVER squash,\n ok?? ";
    let body = json!({"session_id": "s1", "message_id": 7, "wording": wording,
                      "meaning": "Never squash", "scope": "project:hive"});
    let (code, r) = http(addr, "POST", LEARNINGS, body).await;
    assert_eq!(code, 201, "{r}");
    let l = &r["learning"];
    assert_eq!(l["wording"], wording);
    assert_eq!(
        (&l["source"], &l["session_id"], &l["message_id"]),
        (&json!("chat"), &json!("s1"), &json!(7))
    );
    assert_eq!((&l["uses"], &l["auto"]), (&json!(0), &json!(false)));
    assert!(l["created_at"].as_i64().unwrap() > 0);

    let path = format!("{LEARNINGS}/{}", l["id"].as_str().unwrap());
    let (code, _) = http(addr, "PUT", &path, json!({"wording": "Never squash"})).await;
    assert_eq!(code, 400, "the wording cannot be edited");
    let edit = json!({"meaning": "Keep commits", "scope": "role:worker"});
    let (code, r) = http(addr, "PUT", &path, edit).await;
    assert_eq!(code, 200, "{r}");
    let r = get(addr, &path).await;
    assert_eq!(r["learning"]["wording"], wording);
    assert_eq!(r["learning"]["meaning"], "Keep commits");
    assert_eq!(r["learning"]["scope"], "role:worker");

    assert_eq!(http(addr, "DELETE", &path, Value::Null).await.0, 204);
    assert_eq!(get(addr, LEARNINGS).await["learnings"], json!([]));
    assert_eq!(changes(&sup), 3, "create, edit and delete");
    for (method, body) in [
        ("GET", Value::Null),
        ("PUT", json!({"meaning": "x"})),
        ("DELETE", Value::Null),
    ] {
        assert_eq!(http(addr, method, &path, body).await.0, 404, "{method}");
    }
    assert_eq!(changes(&sup), 3, "a refused write sends no event");
}

#[tokio::test]
async fn a_bad_learning_is_refused() {
    let addr = serve(supervisor(None)).await;
    let ok = json!({"wording": "w", "meaning": "m", "scope": "global"});
    for (key, bad) in [
        ("wording", json!(" ")),
        ("meaning", json!("")),
        ("scope", json!("project:")),
        ("scope", json!("role:boss")),
        ("scope", json!("machine:x")),
        ("message_id", json!(3)),
        ("source", json!("rule")),
    ] {
        let mut body = ok.clone();
        body[key] = bad;
        let (code, _) = http(addr, "POST", LEARNINGS, body.clone()).await;
        assert_eq!(code, 400, "{body}");
    }
    let (code, r) = http(addr, "POST", LEARNINGS, ok).await;
    assert_eq!((code, &r["learning"]["source"]), (201, &json!("manual")));
}

#[tokio::test]
async fn auto_lessons_are_marked() {
    let sup = supervisor(None);
    create_learning(&sup, &learning("found by a scan", true)).unwrap();
    create_learning(&sup, &learning("taught by hand", false)).unwrap();
    assert_eq!(changes(&sup), 2);
    let addr = serve(sup).await;
    let r = get(addr, LEARNINGS).await;
    let all = r["learnings"].as_array().unwrap();
    assert_eq!(all.len(), 2);
    for l in all {
        assert_eq!(l["auto"], l["wording"] == "found by a scan", "{l}");
    }
    // An edit cannot remove the mark.
    let id = all.iter().find(|l| l["auto"] == true).unwrap()["id"]
        .as_str()
        .unwrap();
    let path = format!("{LEARNINGS}/{id}");
    let (code, _) = http(addr, "PUT", &path, json!({"auto": false})).await;
    assert_eq!(code, 400);
}

#[test]
fn approved_rules_migrate_once() {
    let dir = std::env::temp_dir().join(format!("hived-director-{}", uuid()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hived.db");
    // The table as an older daemon left it.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE director_rules (id TEXT PRIMARY KEY, pattern TEXT NOT NULL,
               answer TEXT NOT NULL, approved INTEGER NOT NULL DEFAULT 0,
               hit_count INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL);
             INSERT INTO director_rules VALUES ('a', 'run migrations', 'yes, go', 1, 4, 10, 20);
             INSERT INTO director_rules VALUES ('b', 'open', 'not approved', 0, 0, 10, 20);",
        )
        .unwrap();

    let store = Store::open(&path).unwrap();
    let all = list_learnings(&store).unwrap();
    assert_eq!(all.len(), 1, "only the approved rule");
    let l = &all[0];
    assert_eq!((l.source.as_str(), l.auto), ("rule", false));
    assert_eq!(
        (l.wording.as_str(), l.scope.as_str()),
        ("yes, go", "global")
    );
    assert!(l.meaning.contains("run migrations"));
    assert_eq!((l.uses, l.created_at), (4, 10));
    assert_eq!(store.list_director_rules().unwrap().len(), 2, "rules stay");
    drop(store);

    // A restart copies nothing again, even when the learning was deleted.
    assert_eq!(
        list_learnings(&Store::open(&path).unwrap()).unwrap().len(),
        1
    );
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM learnings", [])
        .unwrap();
    let store = Store::open(&path).unwrap();
    assert!(list_learnings(&store).unwrap().is_empty());

    // A rule approved through the old routes moves at the next start.
    store
        .create_director_rule(&CreateDirectorRule {
            pattern: "p".into(),
            answer: "later".into(),
            approved: true,
        })
        .unwrap();
    drop(store);
    let all = list_learnings(&Store::open(&path).unwrap()).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].wording, "later");
    let _ = std::fs::remove_dir_all(&dir);
}

fn uuid() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{}-{n}", std::process::id())
}

#[tokio::test]
async fn graduation_offer_at_10_20_30_and_dismiss() {
    let sup: Arc<Supervisor> = supervisor(None);
    let addr = serve(sup.clone()).await;
    let dismiss = "/api/director/offer/dismiss";
    http(addr, "PUT", DIRECTOR, json!({"mode": "learning"})).await;
    add_reviewed_turns(&sup, 9).unwrap();
    assert_eq!(get(addr, DIRECTOR).await["offer"], Value::Null);
    for at in [10, 20, 30] {
        let before = changes(&sup);
        add_reviewed_turns(&sup, 1).unwrap();
        assert_eq!(changes(&sup), before + 1);
        let d = get(addr, DIRECTOR).await;
        assert_eq!(d["reviewed_turns"], at);
        assert_eq!(d["offer"], json!({"at": at}));
        assert_eq!(d["mode"], "learning", "an offer never changes the mode");
        let (code, d) = http(addr, "POST", dismiss, Value::Null).await;
        assert_eq!((code, &d["offer"]), (200, &Value::Null));
        assert_eq!(d["mode"], "learning");
        assert_eq!(changes(&sup), before + 2);
        add_reviewed_turns(&sup, 9).unwrap();
        assert_eq!(get(addr, DIRECTOR).await["offer"], Value::Null);
    }
}

#[tokio::test]
async fn an_open_offer_moves_up_and_ends_in_autonomous_mode() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    add_reviewed_turns(&sup, 25).unwrap();
    assert_eq!(get(addr, DIRECTOR).await["offer"], json!({"at": 20}));
    let body = json!({"mode": "autonomous", "confirm": true});
    let (_, d) = http(addr, "POST", "/api/director/mode", body).await;
    assert_eq!(d["offer"], Value::Null);

    // Autonomous closed the offer (M6-R120): the next one comes at the next mark.
    let (_, d) = http(addr, "PUT", DIRECTOR, json!({"mode": "learning"})).await;
    assert_eq!(d["offer"], Value::Null);
    add_reviewed_turns(&sup, 5).unwrap();
    assert_eq!(get(addr, DIRECTOR).await["offer"], json!({"at": 30}));
}

/// A daemon before M6-R131 could store agy; the user must still be able to turn it off.
#[tokio::test]
async fn a_stored_agy_does_not_block_other_changes() {
    let driver = Arc::new(FakeChatDriver::default());
    let old = json!({"mode": "learning", "cli": "agy"});
    let addr = serve(common::supervisor_with_config(driver, &old)).await;
    let (code, d) = http(addr, "PUT", DIRECTOR, json!({"mode": "off"})).await;
    assert_eq!((code, &d["mode"]), (200, &json!("off")), "{d}");
    let (code, _) = http(addr, "PUT", DIRECTOR, json!({"cli": "agy"})).await;
    assert_eq!(code, 400);
}
