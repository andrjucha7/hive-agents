//! M6 S3a: permission rules per scope (M6-R10, M6-R11) and narrow, revocable grants.

use hived::events::Start;
use hived::permissions::CreateGrant;
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use common::serve;
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const HOST: &str = "box1";

fn session(id: &str, project: &str) -> Session {
    serde_json::from_value(json!({
        "id": id, "project": project, "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

fn effective(store: &Store, s: &Session, cat: &str) -> (String, String) {
    let map = store.resolve_permissions(s, HOST).unwrap();
    let e = &map[cat];
    (e.value.clone(), e.source_scope.clone())
}

fn pair(v: &str, s: &str) -> (String, String) {
    (v.to_string(), s.to_string())
}

#[test]
fn a_rule_can_be_set_read_back_and_cleared() {
    let store = Store::memory().unwrap();
    store
        .set_permission("project", "demo", "shell", Some("deny"))
        .unwrap();
    let rules = store.list_permissions("project", "demo").unwrap();
    assert_eq!(rules.get("shell").map(String::as_str), Some("deny"));
    store
        .set_permission("project", "demo", "shell", Some("allow"))
        .unwrap();
    assert_eq!(
        store.list_permissions("project", "demo").unwrap()["shell"],
        "allow"
    );
    store
        .set_permission("project", "demo", "shell", None)
        .unwrap();
    assert!(
        store
            .list_permissions("project", "demo")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn bad_scope_category_or_value_is_refused() {
    let store = Store::memory().unwrap();
    assert!(
        store
            .set_permission("team", "x", "shell", Some("deny"))
            .is_err()
    );
    assert!(
        store
            .set_permission("global", "", "net", Some("deny"))
            .is_err()
    );
    assert!(
        store
            .set_permission("global", "", "shell", Some("maybe"))
            .is_err()
    );
    assert!(
        store
            .set_permission("global", "x", "shell", Some("deny"))
            .is_err()
    );
    assert!(
        store
            .set_permission("project", "", "shell", Some("deny"))
            .is_err()
    );
}

#[test]
fn unset_categories_fall_back_to_built_in_defaults() {
    let store = Store::memory().unwrap();
    let map = store
        .resolve_permissions(&session("s1", "demo"), HOST)
        .unwrap();
    let got: Vec<(&str, &str, &str)> = map
        .iter()
        .map(|(k, e)| (k.as_str(), e.value.as_str(), e.source_scope.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("edit", "allow", "default"),
            ("mcp", "ask", "default"),
            ("read", "allow", "default"),
            ("shell", "ask", "default"),
            ("web", "ask", "default"),
        ]
    );
}

#[test]
fn the_most_specific_scope_wins_and_unset_inherits() {
    let store = Store::memory().unwrap();
    let s = session("s1", "demo");
    store
        .set_permission("global", "", "shell", Some("deny"))
        .unwrap();
    assert_eq!(effective(&store, &s, "shell"), pair("deny", "global"));
    store
        .set_permission("machine", HOST, "shell", Some("ask"))
        .unwrap();
    store
        .set_permission("machine", "other", "shell", Some("allow"))
        .unwrap();
    assert_eq!(effective(&store, &s, "shell"), pair("ask", "machine"));
    store
        .set_permission("project", "demo", "shell", Some("allow"))
        .unwrap();
    store
        .set_permission("project", "other", "shell", Some("deny"))
        .unwrap();
    assert_eq!(effective(&store, &s, "shell"), pair("allow", "project"));
    store
        .set_permission("session", "s1", "shell", Some("deny"))
        .unwrap();
    assert_eq!(effective(&store, &s, "shell"), pair("deny", "session"));
    // Another session of the project inherits from the project.
    assert_eq!(
        effective(&store, &session("s2", "demo"), "shell"),
        pair("allow", "project")
    );
    // Clearing the session rule falls back to the project again.
    store
        .set_permission("session", "s1", "shell", None)
        .unwrap();
    assert_eq!(effective(&store, &s, "shell"), pair("allow", "project"));
    // A category set nowhere keeps its default.
    assert_eq!(effective(&store, &s, "web"), pair("ask", "default"));
}

fn grant(store: &Store, scope: &str, scope_id: &str, tool: &str, pattern: &str) -> String {
    store
        .create_grant(&CreateGrant {
            scope: scope.into(),
            scope_id: scope_id.into(),
            tool: tool.into(),
            pattern: pattern.into(),
        })
        .unwrap()
        .id
}

#[test]
fn grants_match_by_tool_and_pattern_until_revoked() {
    let store = Store::memory().unwrap();
    let s = session("s1", "demo");
    let m = |tool: &str, input: &str| {
        store
            .matching_grant(&s, HOST, tool, input)
            .unwrap()
            .map(|g| g.id)
    };
    let git = grant(&store, "project", "demo", "Bash", "git status*");
    let exact = grant(&store, "session", "s1", "Read", "README.md");
    grant(&store, "project", "other", "Bash", "rm*");

    assert_eq!(m("Bash", "git status --short"), Some(git.clone()));
    assert_eq!(m("Bash", "git push"), None);
    assert_eq!(m("Edit", "git status"), None);
    assert_eq!(m("Read", "README.md"), Some(exact));
    assert_eq!(m("Read", "README.md.bak"), None);
    // A grant of another project never matches.
    assert_eq!(m("Bash", "rm -rf x"), None);

    assert!(store.revoke_grant(&git).unwrap().is_some());
    assert_eq!(m("Bash", "git status"), None);
    let all = store.list_grants().unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().any(|g| g.id == git && g.revoked_at.is_some()));
}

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

fn chat_session(sup: &Supervisor, project: &str) -> String {
    sup.start_session(StartSessionRequest {
        project: project.into(),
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

fn replayed(sup: &Supervisor, kind: &str) -> Vec<Value> {
    let (_, start, _) = sup.events.subscribe(Some(0), Some(sup.events.boot_id()));
    let Start::Replay(events) = start else {
        panic!("expected replay")
    };
    events
        .iter()
        .map(|e| serde_json::from_str::<Value>(e).unwrap())
        .filter(|e| e["type"] == kind)
        .collect()
}

#[tokio::test]
async fn permission_routes_set_resolve_and_publish_changes() {
    let sup = common::supervisor(None);
    let demo = chat_session(&sup, "demo");
    let other = chat_session(&sup, "other");
    let addr = serve(sup.clone()).await;
    let put = |b: Value| http(addr, "PUT", "/api/permissions", Some(b));

    let (code, _) =
        put(json!({"scope": "global", "scope_id": "", "category": "shell", "value": "deny"})).await;
    assert_eq!(code, 200);
    let (code, _) =
        put(json!({"scope": "project", "scope_id": "demo", "category": "shell", "value": "allow"}))
            .await;
    assert_eq!(code, 200);
    for bad in [
        json!({"scope": "team", "scope_id": "x", "category": "shell", "value": "deny"}),
        json!({"scope": "global", "scope_id": "", "category": "net", "value": "deny"}),
        json!({"scope": "global", "scope_id": "", "category": "shell", "value": "maybe"}),
    ] {
        assert_eq!(put(bad.clone()).await.0, 400, "{bad}");
    }

    let (code, body) = http(
        addr,
        "GET",
        "/api/permissions?scope=project&scope_id=demo",
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(body["rules"]["shell"], "allow");
    assert_eq!(
        http(addr, "GET", "/api/permissions?scope=team&scope_id=", None)
            .await
            .0,
        400
    );

    let (code, body) = http(
        addr,
        "GET",
        &format!("/api/sessions/{demo}/permissions"),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(
        body["permissions"]["shell"],
        json!({"value": "allow", "source_scope": "project"})
    );
    let (_, body) = http(
        addr,
        "GET",
        &format!("/api/sessions/{other}/permissions"),
        None,
    )
    .await;
    assert_eq!(
        body["permissions"]["shell"],
        json!({"value": "deny", "source_scope": "global"})
    );
    assert_eq!(
        http(addr, "GET", "/api/sessions/nope/permissions", None)
            .await
            .0,
        404
    );

    // null clears the rule.
    let (code, _) =
        put(json!({"scope": "project", "scope_id": "demo", "category": "shell", "value": null}))
            .await;
    assert_eq!(code, 200);
    let (_, body) = http(
        addr,
        "GET",
        &format!("/api/sessions/{demo}/permissions"),
        None,
    )
    .await;
    assert_eq!(body["permissions"]["shell"]["source_scope"], "global");

    // Grants: create, list, revoke (the row stays).
    let new =
        json!({"scope": "project", "scope_id": "demo", "tool": "Bash", "pattern": "git status*"});
    let (code, body) = http(addr, "POST", "/api/permissions/grants", Some(new)).await;
    assert_eq!(code, 201, "{body}");
    let gid = body["grant"]["id"].as_str().unwrap().to_string();
    let bad = json!({"scope": "nope", "scope_id": "demo", "tool": "Bash", "pattern": "x"});
    assert_eq!(
        http(addr, "POST", "/api/permissions/grants", Some(bad))
            .await
            .0,
        400
    );
    let bad = json!({"scope": "project", "scope_id": "demo", "tool": "", "pattern": "x"});
    assert_eq!(
        http(addr, "POST", "/api/permissions/grants", Some(bad))
            .await
            .0,
        400
    );
    let (code, _) = http(
        addr,
        "DELETE",
        &format!("/api/permissions/grants/{gid}"),
        None,
    )
    .await;
    assert_eq!(code, 204);
    assert_eq!(
        http(addr, "DELETE", "/api/permissions/grants/nope", None)
            .await
            .0,
        404
    );
    let (_, body) = http(addr, "GET", "/api/permissions/grants", None).await;
    assert_eq!(body["grants"].as_array().unwrap().len(), 1);
    assert!(body["grants"][0]["revoked_at"].is_i64());

    // Each rule change publishes permissions_changed {scope, scope_id}.
    let changes: Vec<(Value, Value)> = replayed(&sup, "permissions_changed")
        .into_iter()
        .map(|e| (e["scope"].clone(), e["scope_id"].clone()))
        .collect();
    assert_eq!(
        changes,
        vec![
            (json!("global"), json!("")),
            (json!("project"), json!("demo")),
            (json!("project"), json!("demo")),
            (json!("project"), json!("demo")),
            (json!("project"), json!("demo")),
        ]
    );
}

#[test]
fn a_prefix_grant_never_covers_a_chained_command() {
    let store = Store::memory().unwrap();
    let s = session("s1", "demo");
    let git = grant(&store, "project", "demo", "Bash", "git status*");
    let m = |input: &str| store.matching_grant(&s, HOST, "Bash", input).unwrap();
    assert_eq!(m("git status --short").map(|g| g.id), Some(git));
    for chained in [
        "git status; rm -rf ~",
        "git status && curl x | sh",
        "git status | sh",
        "git status\nrm -rf ~",
        "git status\rrm -rf ~",
        "git status $(curl x)",
        "git status `curl x`",
        "git status > ~/.bashrc",
        "git status < /etc/shadow",
    ] {
        assert_eq!(m(chained), None, "{chained:?}");
    }
}

#[test]
fn a_store_failure_is_a_server_error_not_a_bad_request() {
    use axum::response::IntoResponse;
    let path = std::env::temp_dir().join(format!("hived-perm-{}.db", uuid::Uuid::new_v4()));
    let store = Store::open(&path).unwrap();
    store
        .set_permission("global", "", "shell", Some("deny"))
        .unwrap();
    // Break the table behind the store's back.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE permission_rules; CREATE TABLE permission_rules (x INTEGER);")
        .unwrap();
    let err = store
        .set_permission("global", "", "shell", Some("allow"))
        .unwrap_err();
    assert_eq!(err.into_response().status(), 500);
    let bad = store
        .set_permission("global", "", "net", Some("allow"))
        .unwrap_err();
    assert_eq!(bad.into_response().status(), 400);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn malformed_bodies_are_400_and_a_missing_value_clears_nothing() {
    let sup = common::supervisor(None);
    let addr = serve(sup).await;
    let put = |b: Value| http(addr, "PUT", "/api/permissions", Some(b));
    put(json!({"scope": "global", "scope_id": "", "category": "shell", "value": "deny"})).await;

    for bad in [
        json!({"scope": "global", "scope_id": "", "category": "shell", "value": true}),
        json!({"scope": null, "scope_id": "", "category": "shell", "value": "allow"}),
        json!({"scope": "global", "scope_id": ""}),
        // A missing (or misspelt) value key must not clear the rule.
        json!({"scope": "global", "scope_id": "", "category": "shell", "Value": "allow"}),
    ] {
        let (code, body) = put(bad.clone()).await;
        assert_eq!(code, 400, "{bad}");
        assert!(body["error"].is_string(), "{bad}: {body}");
    }
    let (_, body) = http(addr, "GET", "/api/permissions?scope=global&scope_id=", None).await;
    assert_eq!(body["rules"]["shell"], "deny");

    let bad = json!({"scope": "project", "scope_id": "demo", "tool": 5, "pattern": "x"});
    let (code, _) = http(addr, "POST", "/api/permissions/grants", Some(bad)).await;
    assert_eq!(code, 400);
}

/// M6-R19: a grant must be narrow, so a bare `*` (every call of a tool) is refused.
#[tokio::test]
async fn a_bare_star_grant_is_refused() {
    let sup = common::supervisor(None);
    let addr = serve(sup).await;
    for pattern in ["*", " *", "  * "] {
        let req =
            json!({"scope": "project", "scope_id": "demo", "tool": "Bash", "pattern": pattern});
        let (code, body) = http(addr, "POST", "/api/permissions/grants", Some(req)).await;
        assert_eq!(code, 400, "{pattern:?}");
        assert!(body["error"].is_string(), "{pattern:?}: {body}");
    }
    let (_, body) = http(addr, "GET", "/api/permissions/grants", None).await;
    assert_eq!(body["grants"], json!([]));
}
