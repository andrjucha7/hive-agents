//! M6 S2a: the turn queue is shared state: every change is an event, and it
//! can be edited and reordered over HTTP.

use hived::chat::{ChatDriver, TurnOutput};
use hived::events::Start;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::{Session, SessionRole, Store};
use hived::stream::TurnPiece;
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Records each prompt it runs; the first turn waits until the test lets it go.
struct RecordingDriver {
    ran: Arc<Mutex<Vec<String>>>,
    gate: Mutex<Option<mpsc::Receiver<()>>>,
}

impl ChatDriver for RecordingDriver {
    fn run_turn(
        &self,
        _session: &Session,
        prompt: &str,
        _cli: &str,
        _opts: &hived::chat::TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        if let Some(gate) = self.gate.lock().unwrap().take() {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        }
        self.ran.lock().unwrap().push(prompt.to_string());
        TurnOutput {
            assistant_text: "ok".into(),
            native_session_id: None,
            exit_code: 0,
        }
    }
}

fn chat_session(sup: &Supervisor) -> String {
    sup.start_session(StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: String::new(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    })
    .unwrap()
    .id
}

/// Sends one request and returns the status code and the JSON body (Null if none).
async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn enqueue(addr: std::net::SocketAddr, sid: &str, prompt: &str) -> i64 {
    let (code, body) = http(
        addr,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({"prompt": prompt})),
    )
    .await;
    assert_eq!(code, 202, "{body}");
    body["item"]["id"].as_i64().unwrap()
}

/// The `queue_changed` events of `sid` a client replaying from seq 0 sees.
fn replayed_queue_events(sup: &Supervisor, sid: &str) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == "queue_changed" && e["session_id"] == json!(sid))
        .collect()
}

fn ids(items: &Value) -> Vec<i64> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn queued_prompts_can_be_edited_and_reordered_and_every_change_is_an_event() {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let (release, gate) = mpsc::channel();
    let sup = common::supervisor(Some(Arc::new(RecordingDriver {
        ran: ran.clone(),
        gate: Mutex::new(Some(gate)),
    })));
    let sid = chat_session(&sup);
    let addr = serve(sup.clone()).await;

    let a = enqueue(addr, &sid, "a").await;
    // Wait until "a" runs, so b, c and d stay queued behind it.
    let started = Instant::now();
    while http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None)
        .await
        .1["queue"][0]["status"]
        != "running"
    {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "turn a never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let b = enqueue(addr, &sid, "b").await;
    let c = enqueue(addr, &sid, "c").await;
    let d = enqueue(addr, &sid, "d").await;

    // A reload shows the queue in order, with positions.
    let (_, page) = http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None).await;
    assert_eq!(ids(&page["queue"]), vec![a, b, c, d]);
    let pos: Vec<i64> = page["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["position"].as_i64().unwrap())
        .collect();
    assert!(pos.windows(2).all(|w| w[0] < w[1]), "{pos:?}");

    // Edit a queued prompt; a running one is refused.
    let q = |qid: i64| format!("/api/sessions/{sid}/queue/{qid}");
    let (code, _) = http(addr, "PATCH", &q(c), Some(json!({"prompt": "c2"}))).await;
    assert_eq!(code, 200);
    let (code, _) = http(addr, "PATCH", &q(a), Some(json!({"prompt": "nope"}))).await;
    assert_eq!(code, 409);
    let (code, _) = http(addr, "PATCH", &q(9999), Some(json!({"prompt": "nope"}))).await;
    assert_eq!(code, 404);

    // Reorder takes exactly the queued set.
    let reorder = format!("/api/sessions/{sid}/queue/reorder");
    for bad in [
        json!([d, b]),
        json!([d, b, c, a]),
        json!([d, b, b]),
        json!([d, b, c, 9999]),
    ] {
        let (code, _) = http(addr, "POST", &reorder, Some(json!({"ids": bad}))).await;
        assert_eq!(code, 400, "{bad}");
    }
    let (code, _) = http(addr, "POST", &reorder, Some(json!({"ids": [d, b, c]}))).await;
    assert_eq!(code, 200);
    let (_, page) = http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None).await;
    assert_eq!(ids(&page["queue"]), vec![a, d, b, c]);
    assert_eq!(page["queue"][3]["prompt"], "c2");

    // Cancel one, then let the drain run the rest in the new order.
    let e = enqueue(addr, &sid, "e").await;
    let (code, _) = http(addr, "DELETE", &q(e), None).await;
    assert_eq!(code, 204);
    release.send(()).unwrap();
    let started = Instant::now();
    while ran.lock().unwrap().len() < 4
        || !http(addr, "GET", &format!("/api/sessions/{sid}/messages"), None)
            .await
            .1["queue"]
            .as_array()
            .unwrap()
            .is_empty()
    {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "drain did not finish: {:?}",
            ran.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*ran.lock().unwrap(), vec!["a", "d", "b", "c2"]);

    // A done prompt cannot be edited.
    let (code, _) = http(addr, "PATCH", &q(d), Some(json!({"prompt": "late"}))).await;
    assert_eq!(code, 409);

    // Replaying from 0 shows each change: enqueue a, start a, enqueue b c d,
    // edit, reorder, enqueue e, cancel e, done a, then start and done for d b c.
    let events = replayed_queue_events(&sup, &sid);
    assert_eq!(events.len(), 16, "{events:#?}");
    assert!(
        events
            .windows(2)
            .all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64())
    );
    assert_eq!(ids(&events[0]["items"]), vec![a]);
    assert_eq!(events[1]["items"][0]["status"], "running");
    assert_eq!(events[5]["items"][2]["prompt"], "c2");
    assert_eq!(ids(&events[6]["items"]), vec![a, d, b, c]);
    assert_eq!(ids(&events[7]["items"]), vec![a, d, b, c, e]);
    assert_eq!(ids(&events[8]["items"]), vec![a, d, b, c]);
    assert_eq!(ids(&events[9]["items"]), vec![d, b, c]);
    let last = events.last().unwrap();
    assert_eq!(last["items"], json!([]));
    for ev in &events {
        for item in ev["items"].as_array().unwrap() {
            for key in ["id", "prompt", "status", "position"] {
                assert!(!item[key].is_null(), "{key} missing in {item}");
            }
        }
    }
}

#[tokio::test]
async fn queue_routes_need_auth() {
    let cfg = AuthConfig {
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    };
    let sup = Arc::new(
        Supervisor::new(
            Arc::new(Store::memory().unwrap()),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_auth_config(cfg),
    );
    let sid = chat_session(&sup);
    let addr = serve(sup).await;
    let (code, _) = http(
        addr,
        "PATCH",
        &format!("/api/sessions/{sid}/queue/1"),
        Some(json!({"prompt": "x"})),
    )
    .await;
    assert_eq!(code, 401);
    let (code, _) = http(
        addr,
        "POST",
        &format!("/api/sessions/{sid}/queue/reorder"),
        Some(json!({"ids": []})),
    )
    .await;
    assert_eq!(code, 401);
}

#[test]
fn an_old_queue_without_positions_keeps_its_order() {
    let path = std::env::temp_dir().join(format!("hived-queue-{}.db", uuid::Uuid::new_v4()));
    let sid = {
        let sup = Supervisor::new(
            Arc::new(Store::open(&path).unwrap()),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        );
        let sid = chat_session(&sup);
        for p in ["one", "two"] {
            sup.store
                .enqueue_prompt(
                    &sid,
                    &hived::chat::SendPromptRequest {
                        prompt: p.into(),
                        cli: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                    },
                )
                .unwrap();
        }
        sid
    };
    // Turn the table back into the shape it had before the position column.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("ALTER TABLE prompt_queue DROP COLUMN position;")
        .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    let queue = store.list_queued_prompts(&sid).unwrap();
    let prompts: Vec<&str> = queue.iter().map(|q| q.prompt.as_str()).collect();
    assert_eq!(prompts, vec!["one", "two"]);
    assert!(queue[0].position < queue[1].position);
    let _ = std::fs::remove_file(&path);
}

/// Two changes that publish at the same time must not leave an old snapshot as
/// the last `queue_changed`: a client would show a stale queue until the next change.
#[test]
fn the_last_queue_event_shows_the_queue_after_concurrent_changes() {
    for _ in 0..400 {
        let sup = common::supervisor(None);
        let sid = chat_session(&sup);
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let (sup, sid) = (sup.clone(), sid.clone());
                std::thread::spawn(move || {
                    let req = hived::chat::SendPromptRequest {
                        prompt: format!("p{i}"),
                        cli: None,
                        model: None,
                        effort: None,
                        permission_mode: None,
                    };
                    sup.store.enqueue_prompt(&sid, &req).unwrap();
                    hived::chat::publish_queue(&sup.store, &sup.events, &sid);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let last = replayed_queue_events(&sup, &sid).pop().unwrap();
        let now: Vec<i64> = sup
            .store
            .list_queued_prompts(&sid)
            .unwrap()
            .iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(ids(&last["items"]), now);
    }
}
