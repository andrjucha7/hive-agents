//! M6 S7a: the snippet library over HTTP.

use hived::events::Start;
use hived::store::Store;
use serde_json::{Value, json};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    // Bodies may be chunked: keep the JSON between the first '{' and the last '}'.
    let json = match (body.find('{'), body.rfind('}')) {
        (Some(a), Some(b)) => serde_json::from_str(&body[a..=b]).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    (code, json)
}

fn review() -> Value {
    json!({
        "name": "Review",
        "kind": "sequence",
        "folder": "work/review",
        "favorite": true,
        "slash": "review",
        "shortcut": "Mod+Shift+R",
        "tags": ["code"],
        "steps": ["Read {{file}}", "Review {{file}} for {{focus}}"],
        "variables": [
            {"name": "file", "description": "the file"},
            {"name": "focus", "default": "bugs"}
        ]
    })
}

#[tokio::test]
async fn create_update_filter_and_find_by_slash() {
    let addr = serve(supervisor(None)).await;
    let (code, body) = http(addr, "POST", "/api/snippets", Some(review())).await;
    assert_eq!(code, 201, "{body}");
    let id = body["snippet"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["snippet"]["kind"], "sequence");
    http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "Plain", "content": "hello"})),
    )
    .await;

    let (_, list) = http(addr, "GET", "/api/snippets?favorite=true", None).await;
    assert_eq!(list["snippets"].as_array().unwrap().len(), 1);
    let (_, list) = http(addr, "GET", "/api/snippets?folder=work", None).await;
    assert_eq!(list["snippets"][0]["name"], "Review");
    let (_, list) = http(addr, "GET", "/api/snippets?folder=", None).await;
    assert_eq!(list["snippets"].as_array().unwrap().len(), 2);
    let (_, list) = http(addr, "GET", "/api/snippets?q=plain", None).await;
    assert_eq!(list["snippets"][0]["name"], "Plain");

    let (code, found) = http(addr, "GET", "/api/snippets/by-slash/review", None).await;
    assert_eq!(code, 200);
    assert_eq!(found["snippet"]["id"], id);
    let (code, _) = http(addr, "GET", "/api/snippets/by-slash/nope", None).await;
    assert_eq!(code, 404);

    let mut changed = review();
    changed["name"] = json!("Review 2");
    changed["slash"] = json!("rev");
    let (code, body) = http(addr, "PUT", &format!("/api/snippets/{id}"), Some(changed)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["snippet"]["name"], "Review 2");
    let (code, _) = http(addr, "GET", "/api/snippets/by-slash/rev", None).await;
    assert_eq!(code, 200);
    let (code, _) = http(addr, "PUT", "/api/snippets/missing", Some(review())).await;
    assert_eq!(code, 404);
}

#[tokio::test]
async fn duplicate_slash_or_shortcut_is_409_and_bad_variables_400() {
    let addr = serve(supervisor(None)).await;
    let (code, _) = http(addr, "POST", "/api/snippets", Some(review())).await;
    assert_eq!(code, 201);
    let mut dup = review();
    dup["shortcut"] = Value::Null;
    let (code, _) = http(addr, "POST", "/api/snippets", Some(dup)).await;
    assert_eq!(code, 409);
    let mut dup = review();
    dup["slash"] = json!("other");
    let (code, _) = http(addr, "POST", "/api/snippets", Some(dup)).await;
    assert_eq!(code, 409);

    let (_, b) = http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "B", "content": "x"})),
    )
    .await;
    let bid = b["snippet"]["id"].as_str().unwrap().to_string();
    let (code, _) = http(
        addr,
        "PUT",
        &format!("/api/snippets/{bid}"),
        Some(json!({"name": "B", "content": "x", "slash": "review"})),
    )
    .await;
    assert_eq!(code, 409);

    let bad = json!({"name": "V", "content": "hi {{who}}"});
    let (code, _) = http(addr, "POST", "/api/snippets", Some(bad)).await;
    assert_eq!(code, 400);
    let bad = json!({"name": "V", "content": "hi", "slash": "Bad Slash"});
    let (code, _) = http(addr, "POST", "/api/snippets", Some(bad)).await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn export_then_import_into_an_empty_daemon() {
    let addr = serve(supervisor(None)).await;
    http(addr, "POST", "/api/snippets", Some(review())).await;
    let (code, export) = http(addr, "GET", "/api/snippets/export", None).await;
    assert_eq!(code, 200);
    assert_eq!(export["version"], 1);
    let first = &export["snippets"][0];
    assert!(
        first.get("id").is_none()
            && first.get("created_at").is_none()
            && first.get("updated_at").is_none()
    );
    assert_eq!(first["slash"], "review");

    let other = serve(supervisor(None)).await;
    let mut req = export.clone();
    req["mode"] = json!("merge");
    let (code, body) = http(other, "POST", "/api/snippets/import", Some(req)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["imported"], 1);
    let (_, again) = http(other, "GET", "/api/snippets/export", None).await;
    assert_eq!(again["snippets"], export["snippets"]);
}

#[tokio::test]
async fn merge_renames_a_slash_clash_and_replace_drops_the_rest() {
    let addr = serve(supervisor(None)).await;
    http(addr, "POST", "/api/snippets", Some(review())).await;
    http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "Keep?", "content": "x"})),
    )
    .await;
    let mut incoming = review();
    incoming["shortcut"] = Value::Null;
    incoming["name"] = json!("Review import");

    let req = json!({"version": 1, "mode": "merge", "snippets": [incoming.clone()]});
    let (code, body) = http(addr, "POST", "/api/snippets/import", Some(req)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["renamed"][0]["from"], "review");
    assert_eq!(body["renamed"][0]["to"], "review-2");
    let (code, _) = http(addr, "GET", "/api/snippets/by-slash/review-2", None).await;
    assert_eq!(code, 200);

    let req = json!({"version": 1, "mode": "replace", "snippets": [incoming]});
    let (code, _) = http(addr, "POST", "/api/snippets/import", Some(req)).await;
    assert_eq!(code, 200);
    let (_, list) = http(addr, "GET", "/api/snippets", None).await;
    let names: Vec<_> = list["snippets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("Review import")]);
}

#[tokio::test]
async fn import_validates_everything_before_writing() {
    let addr = serve(supervisor(None)).await;
    http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "Old", "content": "x"})),
    )
    .await;
    let req = json!({"version": 1, "mode": "replace", "snippets": [
        {"name": "Good", "content": "fine"},
        {"name": "Bad", "content": "uses {{undeclared}}"}
    ]});
    let (code, _) = http(addr, "POST", "/api/snippets/import", Some(req)).await;
    assert_eq!(code, 400);
    let (_, list) = http(addr, "GET", "/api/snippets", None).await;
    let names: Vec<_> = list["snippets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("Old")]);
    let (code, _) = http(
        addr,
        "POST",
        "/api/snippets/import",
        Some(json!({"version": 2, "mode": "merge", "snippets": []})),
    )
    .await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn changes_publish_snippets_changed() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let before = sup.events.last_seq();
    let (_, b) = http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "A", "content": "x"})),
    )
    .await;
    let id = b["snippet"]["id"].as_str().unwrap().to_string();
    assert_eq!(sup.events.last_seq(), before + 1);
    http(
        addr,
        "PUT",
        &format!("/api/snippets/{id}"),
        Some(json!({"name": "A", "content": "y"})),
    )
    .await;
    http(
        addr,
        "POST",
        "/api/snippets/import",
        Some(json!({"version": 1, "mode": "merge", "snippets": []})),
    )
    .await;
    http(addr, "DELETE", &format!("/api/snippets/{id}"), None).await;
    assert_eq!(sup.events.last_seq(), before + 4);
    let (_, start, _rx) = sup
        .events
        .subscribe(Some(before), Some(sup.events.boot_id()));
    let Start::Replay(replay) = start else {
        panic!("expected replay")
    };
    assert_eq!(replay.len(), 4);
    assert!(
        replay.iter().all(|e| e.contains("\"snippets_changed\"")),
        "{replay:?}"
    );
}

#[test]
fn old_rows_migrate_as_prompts() {
    let dir = std::env::temp_dir().join(format!("hived-snip-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("old.db");
    let _ = std::fs::remove_file(&path);
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE snippets (id TEXT PRIMARY KEY, name TEXT NOT NULL, tags_json TEXT NOT NULL,
               content TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             INSERT INTO snippets VALUES ('s1', 'Old', '[\"t\"]', 'hello', 1, 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let s = store.get_snippet("s1").unwrap().unwrap();
    assert_eq!(serde_json::to_value(&s).unwrap()["kind"], "prompt");
    assert_eq!(s.folder, "");
    assert!(!s.favorite && s.slash.is_none() && s.variables.is_empty());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_replace_import_that_clashes_keeps_the_old_library() {
    let addr = serve(supervisor(None)).await;
    http(
        addr,
        "POST",
        "/api/snippets",
        Some(json!({"name": "Old", "content": "x"})),
    )
    .await;
    // Both entries are valid alone; the clash shows only after the replace delete ran.
    let req = json!({"version": 1, "mode": "replace", "snippets": [
        {"name": "A", "content": "a", "shortcut": "Mod+K"},
        {"name": "B", "content": "b", "shortcut": "Mod+K"}
    ]});
    let (code, _) = http(addr, "POST", "/api/snippets/import", Some(req)).await;
    assert_eq!(code, 409);
    let (_, list) = http(addr, "GET", "/api/snippets", None).await;
    let names: Vec<_> = list["snippets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("Old")]);
}

#[tokio::test]
async fn search_finds_a_sequence_by_its_step_text() {
    let addr = serve(supervisor(None)).await;
    http(addr, "POST", "/api/snippets", Some(review())).await;
    let (_, list) = http(addr, "GET", "/api/snippets?q=for%20%7B%7Bfocus", None).await;
    assert_eq!(list["snippets"].as_array().unwrap().len(), 1, "{list}");
}

#[test]
fn a_half_done_migration_finishes_on_the_next_start() {
    let dir = std::env::temp_dir().join(format!("hived-snip-half-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("half.db");
    let _ = std::fs::remove_file(&path);
    {
        // The old schema plus only the first new column, as after a crash mid-migration.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE snippets (id TEXT PRIMARY KEY, name TEXT NOT NULL, tags_json TEXT NOT NULL,
               content TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             ALTER TABLE snippets ADD COLUMN kind TEXT NOT NULL DEFAULT 'prompt';
             INSERT INTO snippets (id, name, tags_json, content, created_at, updated_at)
               VALUES ('s1', 'Old', '[]', 'hello', 1, 1);",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let s = store.get_snippet("s1").unwrap().unwrap();
    assert_eq!(s.folder, "");
    assert!(s.steps.is_empty());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
