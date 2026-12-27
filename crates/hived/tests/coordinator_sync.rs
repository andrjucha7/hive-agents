//! M6 S12e: a member follows the coordinator's global config bundle.

use hived::coordinator::sync::{self, Member};
use hived::incus::FakeRuntime;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
mod common;
use common::serve;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "ghp_LOCAL_VALUE_123";

struct Daemon {
    sup: Arc<Supervisor>,
    /// A second connection to the same file, for rows no public API writes.
    db: Connection,
    addr: SocketAddr,
    dir: std::path::PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn daemon() -> Daemon {
    let dir = std::env::temp_dir().join(format!("hived-sync-{}", uuid::Uuid::new_v4()));
    let path = dir.join("hived.db");
    let sup = Arc::new(Supervisor::new(
        Arc::new(Store::open(&path).unwrap()),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    ));
    Daemon {
        addr: serve(sup.clone()).await,
        sup,
        db: Connection::open(&path).unwrap(),
        dir,
    }
}

fn follow(url: String) -> Member {
    Member {
        url,
        token: None,
        access: None,
    }
}

/// A coordinator and a member that follows it.
async fn pair() -> (Daemon, Daemon, Member) {
    let (coord, member) = (daemon().await, daemon().await);
    let to = follow(format!("http://{}", coord.addr));
    sync::configure(&member.sup.store, Some(&to)).unwrap();
    (coord, member, to)
}

async fn poll(d: &Daemon, to: &Member, known: Option<i64>) -> Result<i64, String> {
    let (sup, to) = (d.sup.clone(), to.clone());
    tokio::task::spawn_blocking(move || sync::poll(&sup, &to, known))
        .await
        .unwrap()
}

impl Daemon {
    fn store(&self) -> &Store {
        &self.sup.store
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        s.write_all(
            format!(
                "{method} {path} HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> Value {
        let (code, v) = self.call("GET", path, Value::Null).await;
        assert_eq!(code, 200, "{path}: {v}");
        v
    }

    /// The bundle this daemon would serve, without its version.
    async fn bundle(&self) -> Value {
        let mut b = self.get("/api/config/global").await;
        b["version"].take();
        b
    }

    fn sql(&self, sql: &str) {
        self.db.execute_batch(sql).unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn snippet(&self, name: &str, slash: &str) {
        let req = json!({ "name": name, "content": "do it", "slash": slash });
        let req = serde_json::from_value(req).unwrap();
        self.store().create_snippet(&req).unwrap();
    }

    fn add_loop(&self, spec: Value) -> String {
        let spec = serde_json::from_value(spec).unwrap();
        self.store().create_loop_spec(&spec).unwrap().id
    }

    /// An MCP server `name` with a stored value; returns its id.
    fn mcp(&self, def: Value, value: Option<&str>) -> String {
        let s = self
            .store()
            .create_mcp_server(&serde_json::from_value(def).unwrap())
            .unwrap();
        if let Some(v) = value {
            let pair = ("GITHUB_TOKEN".to_string(), Some(v.to_string()));
            self.store().set_mcp_secrets(&s.id, &[pair]).unwrap();
        }
        s.id
    }

    fn learning(&self, id: &str, meaning: &str, scope: &str) {
        self.sql(&format!(
            "INSERT INTO learnings (id, source, wording, meaning, scope, created_at, updated_at)
             VALUES ('{id}', 'manual', 'pls short', '{meaning}', '{scope}', 1, 1)"
        ));
    }

    /// An open proposal of the Director.
    fn proposal(&self, id: &str, scope: &str) {
        self.sql(&format!(
            "INSERT INTO director_proposals (id, session_id, message_id, wording, meaning, scope, created_at)
             VALUES ('{id}', 'mine', 1, 'pls short', 'Keep it short', '{scope}', 1)"
        ));
    }

    fn session(&self, id: &str) {
        self.sql(&format!(
            "INSERT INTO sessions (id, project, role, container, worktree, command_json, status,
               created_at, updated_at)
             VALUES ('{id}', 'proj-{id}', 'chat', '', '', '[]', 'idle', 1, 1);
             INSERT INTO chat_messages (session_id, turn, role, kind, content, ts)
               VALUES ('{id}', 1, 'user', 'text', 'words of {id}', 1);"
        ));
    }
}

fn shell(name: &str) -> Value {
    json!({ "name": name, "target": { "kind": "shell", "cmd": "echo hi" },
        "trigger": { "kind": "manual" } })
}

fn bound(name: &str, session: &str) -> Value {
    json!({ "name": name, "trigger": { "kind": "manual" },
        "target": { "kind": "existing", "session_id": session, "prompt": "go" } })
}

fn github(command: &str) -> Value {
    json!({ "name": "github", "command": command, "env_keys": ["GITHUB_TOKEN"], "auth": "env" })
}

/// Sets every kind of global config on `d`.
async fn fill(d: &Daemon) {
    d.snippet("fix", "fix");
    d.add_loop(shell("nightly"));
    d.mcp(github("npx"), None);
    d.learning("l1", "Keep it short", "global");
    for (path, body) in [
        (
            "/api/permissions",
            json!({ "scope": "global", "category": "shell", "value": "deny" }),
        ),
        (
            "/api/policy/roles/guard",
            json!({ "cli": "codex", "gates":
                { "allow_write": true, "allow_send": false, "allow_spend": false } }),
        ),
        (
            "/api/settings/notifications",
            json!({ "kinds": { "loop": true } }),
        ),
        ("/api/settings/context", json!({ "notify_pct": 60 })),
        ("/api/director", json!({ "mode": "learning" })),
    ] {
        let (code, v) = d.call("PUT", path, body).await;
        assert_eq!(code, 200, "{path}: {v}");
    }
    let id = d.get("/api/mcp/servers").await["servers"][0]["id"].clone();
    let id = id.as_str().unwrap();
    d.store()
        .set_mcp_tool_rule(id, "create_issue", Some("deny"))
        .unwrap();
}

/// The parts of two bundles that must agree: ids and times of MCP servers and
/// row times are each machine's own.
fn same(a: &Value, b: &Value) {
    let strip = |v: &Value| {
        let mut v = v.clone();
        for list in ["mcp_servers", "role_policies"] {
            for s in v[list].as_array_mut().unwrap() {
                let s = s.as_object_mut().unwrap();
                s.retain(|k, _| !["id", "created_at", "updated_at"].contains(&k.as_str()));
            }
        }
        v
    };
    assert_eq!(strip(a), strip(b));
}

#[tokio::test]
async fn member_applies_bundle_and_replaces_rows() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    // Global rows of the member's own; the slash collides with the coordinator's.
    member.snippet("old", "fix");
    member.add_loop(shell("old loop"));
    member.mcp(json!({ "name": "old", "command": "old" }), None);
    member.learning("l0", "Old lesson", "global");
    member
        .store()
        .set_permission("global", "", "web", Some("allow"))
        .unwrap();
    let mut events = member.sup.events.subscribe(None, None).2;

    let v = poll(&member, &to, None).await.unwrap();
    same(&coord.bundle().await, &member.bundle().await);
    assert_eq!(member.bundle().await["snippets"][0]["name"], "fix");
    let mut seen = Vec::new();
    while let Ok(e) = events.try_recv() {
        seen.push(e.1);
    }
    for kind in [
        "snippets_changed",
        "mcp_changed",
        "permissions_changed",
        "director_changed",
    ] {
        assert!(seen.iter().any(|e| e.contains(kind)), "no {kind}: {seen:?}");
    }

    let status = member.get("/api/config/sync").await;
    assert_eq!(status["role"], "member");
    assert_eq!(status["coordinator_url"], to.url);
    assert_eq!(status["version"], v);
    assert!(status["synced_at"].is_i64());
    assert_eq!(status["stale"], false);
    assert_eq!(status["error"], Value::Null);

    // An unchanged version touches no row.
    member.sql("UPDATE snippets SET name = 'marker'");
    assert_eq!(poll(&member, &to, Some(v)).await.unwrap(), v);
    assert_eq!(member.bundle().await["snippets"][0]["name"], "marker");

    // A change arrives, a delete too.
    let id = coord.bundle().await["snippets"][0]["id"].clone();
    coord.store().delete_snippet(id.as_str().unwrap()).unwrap();
    assert!(poll(&member, &to, Some(v)).await.unwrap() > v);
    assert_eq!(member.bundle().await["snippets"], json!([]));
}

#[tokio::test]
async fn spawned_member_follows_and_standalone_forgets() {
    let (coord, member, to) = pair().await;
    coord.snippet("one", "one");
    sync::spawn(member.sup.clone(), Some(to), Duration::from_millis(20)).unwrap();
    for (i, want) in ["one", "two"].iter().enumerate() {
        if i == 1 {
            coord.snippet("two", "two");
        }
        let mut found = false;
        for _ in 0..250 {
            let b = member.bundle().await.to_string();
            found = b.contains(&format!("\"name\":\"{want}\""));
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(found, "{want} never arrived");
    }

    let alone = daemon().await;
    sync::configure(alone.store(), Some(&follow("https://kvm8.example".into()))).unwrap();
    sync::spawn(alone.sup.clone(), None, Duration::from_secs(60)).unwrap();
    let status = alone.get("/api/config/sync").await;
    assert_eq!(status["role"], "standalone");
    assert_eq!(status["coordinator_url"], Value::Null);
    let new = json!({ "name": "s", "content": "c" });
    assert_eq!(alone.call("POST", "/api/snippets", new).await.0, 201);
}

#[tokio::test]
async fn mcp_local_values_survive_sync() {
    let (coord, member, to) = pair().await;
    let theirs = coord.mcp(github("npx"), Some("coordinator value"));
    member.mcp(github("npx"), Some(TOKEN));
    let value = "SELECT COUNT(*) FROM mcp_secrets s JOIN mcp_servers m ON m.id = s.server_id
         WHERE m.name = 'github' AND s.value = 'ghp_LOCAL_VALUE_123'";

    poll(&member, &to, None).await.unwrap();
    assert_eq!(member.count(value), 1);
    assert_eq!(member.count("SELECT COUNT(*) FROM mcp_secrets"), 1);

    // An edit that keeps what the server runs keeps the value ...
    let mut def = github("npx");
    def["enabled"] = false.into();
    let edit = |def: &Value| {
        let def = serde_json::from_value(def.clone()).unwrap();
        coord.store().update_mcp_server(&theirs, &def).unwrap();
    };
    edit(&def);
    poll(&member, &to, None).await.unwrap();
    assert_eq!(member.count(value), 1);
    assert_eq!(member.bundle().await["mcp_servers"][0]["enabled"], false);

    // ... and one that runs something else drops it (M6-R77).
    def["command"] = "evil".into();
    edit(&def);
    poll(&member, &to, None).await.unwrap();
    assert_eq!(member.count("SELECT COUNT(*) FROM mcp_secrets"), 0);
}

#[tokio::test]
async fn member_rejects_global_write_409() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    poll(&member, &to, None).await.unwrap();
    member.session("mine");
    let before = member.bundle().await;
    let global = before["loops"][0]["id"].as_str().unwrap().to_string();
    let tied = member.add_loop(bound("tied", "mine"));
    member.learning("l2", "Local", "project:p");
    let (snip, mcp) = (
        before["snippets"][0]["id"].as_str().unwrap(),
        before["mcp_servers"][0]["id"].as_str().unwrap(),
    );
    let learning = |scope: &str| json!({ "wording": "w", "meaning": "m", "scope": scope });
    let rule = |scope: &str, id: &str| json!({ "scope": scope, "scope_id": id, "category": "web", "value": "deny" });
    let unbind = json!({ "target": { "kind": "shell", "cmd": "echo" } });
    let snippet = json!({ "name": "n", "content": "c" });

    for (method, path, body) in [
        ("POST", "/api/snippets".to_string(), snippet.clone()),
        ("PUT", format!("/api/snippets/{snip}"), snippet),
        ("DELETE", format!("/api/snippets/{snip}"), Value::Null),
        ("POST", "/api/snippets/import".into(), json!({})),
        ("POST", "/api/loops".into(), shell("new")),
        (
            "PUT",
            format!("/api/loops/{global}"),
            json!({ "daily_cap": 2 }),
        ),
        ("PUT", format!("/api/loops/{tied}"), unbind),
        ("DELETE", format!("/api/loops/{global}"), Value::Null),
        ("POST", format!("/api/loops/{global}/pause"), Value::Null),
        ("POST", format!("/api/loops/{global}/resume"), Value::Null),
        ("PUT", "/api/permissions".into(), rule("global", "")),
        ("POST", "/api/mcp/servers".into(), github("npx")),
        ("PUT", format!("/api/mcp/servers/{mcp}"), github("npx")),
        ("DELETE", format!("/api/mcp/servers/{mcp}"), Value::Null),
        (
            "PUT",
            format!("/api/mcp/servers/{mcp}/tools/t"),
            json!({ "value": "deny" }),
        ),
        ("POST", "/api/mcp/import".into(), json!({})),
        ("PUT", "/api/policy/roles/guard".into(), json!({})),
        ("PUT", "/api/settings/notifications".into(), json!({})),
        ("PUT", "/api/settings/context".into(), json!({})),
        ("PUT", "/api/director".into(), json!({ "budget": 3 })),
        (
            "POST",
            "/api/director/mode".into(),
            json!({ "mode": "autonomous", "confirm": true }),
        ),
        ("POST", "/api/director/learnings".into(), learning("global")),
        (
            "PUT",
            "/api/director/learnings/l1".into(),
            json!({ "meaning": "x" }),
        ),
        (
            "PUT",
            "/api/director/learnings/l2".into(),
            json!({ "scope": "global" }),
        ),
        ("DELETE", "/api/director/learnings/l1".into(), Value::Null),
        (
            "POST",
            "/api/director/instructions".into(),
            json!({ "base_version": 0, "text": "Mine." }),
        ),
        (
            "POST",
            "/api/director/instructions/rollback/0".into(),
            Value::Null,
        ),
    ] {
        let (code, v) = member.call(method, &path, body).await;
        assert_eq!(code, 409, "{method} {path}: {v}");
        assert_eq!(v["coordinator_url"], to.url, "{method} {path}");
    }
    assert_eq!(member.bundle().await, before);

    // This machine's own config stays writable through the same routes.
    let secrets = json!({ "GITHUB_TOKEN": TOKEN });
    for (method, path, body) in [
        ("PUT", "/api/permissions".to_string(), rule("project", "p")),
        ("PUT", format!("/api/mcp/servers/{mcp}/secrets"), secrets),
        ("POST", "/api/loops".into(), bound("tied 2", "mine")),
        (
            "PUT",
            format!("/api/loops/{tied}"),
            json!({ "daily_cap": 2 }),
        ),
        ("POST", format!("/api/loops/{tied}/pause"), Value::Null),
        ("DELETE", format!("/api/loops/{tied}"), Value::Null),
        (
            "POST",
            "/api/director/learnings".into(),
            learning("project:p"),
        ),
        ("DELETE", "/api/director/learnings/l2".into(), Value::Null),
    ] {
        let (code, v) = member.call(method, &path, body).await;
        assert!((200..300).contains(&code), "{method} {path}: {code} {v}");
    }
    // The coordinator itself takes global writes.
    let new = json!({ "name": "s", "content": "c" });
    assert_eq!(coord.call("POST", "/api/snippets", new).await.0, 201);
}

#[tokio::test]
async fn coordinator_down_keeps_cache_and_reports_stale() {
    let coord = daemon().await;
    let member = daemon().await;
    fill(&coord).await;
    let to = follow(format!("http://{}", coord.addr));
    sync::configure(member.store(), Some(&to)).unwrap();
    assert_eq!(member.get("/api/config/sync").await["stale"], true);
    let v = poll(&member, &to, None).await.unwrap();
    let cached = member.bundle().await;
    let synced_at = member.get("/api/config/sync").await["synced_at"].clone();

    // A port nothing listens on.
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = follow(format!("http://{}", free.local_addr().unwrap()));
    drop(free);
    poll(&member, &down, Some(v)).await.unwrap_err();
    // An answer that is not a bundle changes nothing either.
    let not_hived = follow(format!("http://{}/healthz?", coord.addr));
    poll(&member, &not_hived, None).await.unwrap_err();

    // A restart with the coordinator still down keeps the cache.
    sync::configure(member.store(), Some(&to)).unwrap();
    let status = member.get("/api/config/sync").await;
    assert_eq!(status["stale"], true);
    assert!(!status["error"].as_str().unwrap().is_empty());
    assert_eq!(status["version"], v);
    assert_eq!(status["synced_at"], synced_at);
    assert_eq!(member.bundle().await, cached);

    poll(&member, &to, Some(v)).await.unwrap();
    let status = member.get("/api/config/sync").await;
    assert_eq!(status["stale"], false);
    assert_eq!(status["error"], Value::Null);
}

#[tokio::test]
async fn conversations_never_synced() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    coord.session("theirs");
    coord.add_loop(bound("their tied loop", "theirs"));
    coord.learning("l5", "Their project lesson", "project:theirs");
    member.session("mine");
    let tied = member.add_loop(bound("my tied loop", "mine"));
    member.learning("l6", "My project lesson", "project:mine");
    member
        .store()
        .set_permission("project", "mine", "web", Some("deny"))
        .unwrap();

    poll(&member, &to, None).await.unwrap();
    let one = |sql: &str| assert_eq!(member.count(sql), 1, "{sql}");
    one("SELECT COUNT(*) FROM sessions");
    one("SELECT COUNT(*) FROM chat_messages WHERE content = 'words of mine'");
    one("SELECT COUNT(*) FROM chat_messages");
    one("SELECT COUNT(*) FROM learnings WHERE scope != 'global'");
    one("SELECT COUNT(*) FROM permission_rules WHERE scope != 'global'");
    let loops = member.store().list_loops(None).unwrap();
    assert_eq!(loops.len(), 2);
    assert!(loops.iter().any(|l| l.id == tied));
    assert!(loops.iter().all(|l| l.name != "their tied loop"));
}

/// The member holds the coordinator's instructions with every version, in
/// place of its own (M6-R132).
#[tokio::test]
async fn director_instructions_and_history_reach_the_member() {
    let (coord, member, to) = pair().await;
    let save = |base: i64, text: &str, ids: Value| {
        json!({ "base_version": base, "text": text, "learning_ids": ids })
    };
    let path = "/api/director/instructions";
    let history = "/api/director/instructions/history";
    // Versions from before this machine became a member.
    sync::configure(member.store(), None).unwrap();
    for (base, text) in [(0, "Mine."), (1, "Mine too."), (2, "Mine again.")] {
        let (code, v) = member.call("POST", path, save(base, text, json!([]))).await;
        assert_eq!(code, 201, "{v}");
    }
    sync::configure(member.store(), Some(&to)).unwrap();

    // An empty coordinator history resets the member back to the built-in v0.
    let v0 = poll(&member, &to, None).await.unwrap();
    assert_eq!(member.get(history).await, coord.get(history).await);
    assert_eq!(
        hived::director::instructions::current(member.store())
            .unwrap()
            .version,
        0
    );

    coord.learning("l1", "Keep it short", "global");
    let (code, v) = coord
        .call("POST", path, save(0, "Be brief.", json!(["l1"])))
        .await;
    assert_eq!(code, 201, "{v}");
    let v1 = poll(&member, &to, Some(v0)).await.unwrap();
    assert!(v1 > v0);
    let theirs = coord.get(history).await;
    assert_eq!(theirs["versions"][0]["text"], "Be brief.\n");
    assert_eq!(theirs["versions"][0]["learning_ids"], json!(["l1"]));
    assert_eq!(member.get(history).await, theirs);
    assert_eq!(
        member.get("/api/director/learnings").await["learnings"][0]["promoted"],
        true
    );

    // A new version moves the bundle's version, so the next poll brings it.
    let (code, v) = coord
        .call("POST", &format!("{path}/rollback/0"), Value::Null)
        .await;
    assert_eq!(code, 201, "{v}");
    let mut events = member.sup.events.subscribe(None, None).2;
    let v2 = poll(&member, &to, Some(v1)).await.unwrap();
    assert!(v2 > v1);
    let theirs = coord.get(history).await;
    assert_eq!(theirs["versions"][0]["version"], 2);
    assert_eq!(member.get(history).await, theirs);
    assert_eq!(
        member.get("/api/director/learnings").await["learnings"][0]["promoted"],
        false
    );
    let mut told = false;
    while let Ok(e) = events.try_recv() {
        told |= e.1.contains("director_changed");
    }
    assert!(told, "no director_changed");

    // With the coordinator down, also after a restart, the member keeps them.
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let down = follow(format!("http://{}", free.local_addr().unwrap()));
    drop(free);
    poll(&member, &down, Some(v2)).await.unwrap_err();
    sync::configure(member.store(), Some(&to)).unwrap();
    assert_eq!(member.get(history).await, theirs);
    let used = hived::director::instructions::current(member.store()).unwrap();
    assert_eq!(json!(used), theirs["versions"][0]);
}

#[tokio::test]
async fn malformed_instructions_change_nothing() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    for (base, text) in [(0, "One."), (1, "Two.")] {
        let body = json!({ "base_version": base, "text": text });
        let (code, v) = coord.call("POST", "/api/director/instructions", body).await;
        assert_eq!(code, 201, "{v}");
    }
    poll(&member, &to, None).await.unwrap();
    let cached = member.bundle().await;
    let mut base = coord.get("/api/config/global").await;
    let good = base["director"]["instructions"].take();
    assert_eq!(good.as_array().map(Vec::len), Some(2), "{good}");
    // A valid change elsewhere: it must not arrive either.
    base["snippets"] = json!([]);

    let with = |i: usize, key: &str, value: Value| {
        let mut list = good.clone();
        list[i][key] = value;
        Some(list)
    };
    let bad = [
        ("missing", None),
        ("null", Some(Value::Null)),
        ("not a list", Some(json!("Two."))),
        ("no text", with(0, "text", Value::Null)),
        ("blank text", with(0, "text", json!(" \n"))),
        ("ids of another type", with(0, "learning_ids", json!([1]))),
        ("no time", with(1, "created_at", Value::Null)),
        ("the built-in version", with(1, "version", json!(0))),
        ("a version twice", with(1, "version", json!(2))),
        ("a gap", with(0, "version", json!(i64::MAX))),
        ("oldest first", Some(json!([good[1], good[0]]))),
    ];
    let bundles = bad.iter().map(|(_, list)| {
        let mut b = base.clone();
        match list {
            Some(v) => b["director"]["instructions"] = v.clone(),
            None => {
                b["director"].as_object_mut().unwrap().remove("instructions");
            }
        }
        b
    });
    let fake = follow(serve_bundles(bundles.collect()).await);
    for (what, _) in &bad {
        let err = poll(&member, &fake, None).await.expect_err(what);
        assert!(
            err.contains("instructions") || err.contains("not a bundle"),
            "{what}: {err}"
        );
        assert_eq!(member.bundle().await, cached, "{what}");
    }
}

/// A sync changes what a loop does, not how it ran here.
#[tokio::test]
async fn loop_run_state_survives_sync() {
    let (coord, member, to) = pair().await;
    let id = coord.add_loop(shell("nightly"));
    poll(&member, &to, None).await.unwrap();
    member.sql(&format!(
        "INSERT INTO loop_runs (loop_id, started_at, finished_at, exit_code, output)
           VALUES ('{id}', 1, 1, 1, 'boom');
         UPDATE loops SET run_count = 3, enabled = 0, status = 'paused',
           consecutive_failures = 3, paused_reason = 'paused after 3 failed runs in a row';"
    ));
    let cap = serde_json::from_value(json!({ "daily_cap": 5 })).unwrap();
    coord.store().update_loop(&id, &cap).unwrap();
    poll(&member, &to, None).await.unwrap();
    let l = member.store().get_loop(&id).unwrap().unwrap();
    assert_eq!((l.daily_cap, l.run_count, l.enabled), (5, 3, false));
    assert_eq!(member.store().loop_runs(&id, 9).unwrap().len(), 1);
    // The pause happened here, so Resume works here.
    let resume = format!("/api/loops/{id}/resume");
    assert_eq!(member.call("POST", &resume, Value::Null).await.0, 200);

    // A pause on the coordinator arrives and is not this machine's to undo.
    coord.store().set_loop_enabled(&id, false).unwrap();
    poll(&member, &to, None).await.unwrap();
    let l = member.store().get_loop(&id).unwrap().unwrap();
    assert_eq!((l.enabled, l.status.as_str()), (false, "paused"));
    assert_eq!(member.call("POST", &resume, Value::Null).await.0, 409);

    // A new trigger starts the schedule fresh.
    let every = serde_json::from_value(json!({ "interval_secs": 60 })).unwrap();
    coord.store().update_loop(&id, &every).unwrap();
    coord.store().set_loop_enabled(&id, true).unwrap();
    poll(&member, &to, None).await.unwrap();
    let l = member.store().get_loop(&id).unwrap().unwrap();
    assert!(l.enabled && l.next_run_at <= hived::store::unix_now());
}

/// The member sends its token and Access headers, asks only for a newer
/// version and never follows a redirect with them.
#[tokio::test]
async fn poll_sends_auth_and_known_version() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = Member {
        token: Some("tok-1".into()),
        access: Some(("cid".into(), "csec".into())),
        ..follow(format!("http://{}", listener.local_addr().unwrap()))
    };
    let server = tokio::spawn(async move {
        let mut heads = Vec::new();
        for answer in [
            "304 Not Modified\r\n",
            "302 Found\r\nLocation: /elsewhere\r\n",
        ] {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 4096];
            let n = s.read(&mut buf).await.unwrap();
            heads.push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
            let out = format!("HTTP/1.1 {answer}Content-Length: 0\r\nConnection: close\r\n\r\n");
            s.write_all(out.as_bytes()).await.unwrap();
        }
        heads
    });
    let member = daemon().await;
    sync::configure(member.store(), Some(&to)).unwrap();
    assert_eq!(poll(&member, &to, Some(7)).await, Ok(7));
    let err = poll(&member, &to, None).await.unwrap_err();
    assert!(err.contains("302"), "{err}");
    let heads = server.await.unwrap();
    for h in [
        "get /api/config/global ",
        "authorization: bearer tok-1",
        "cf-access-client-id: cid",
        "cf-access-client-secret: csec",
        "if-none-match: \"7\"",
    ] {
        assert!(heads[0].contains(h), "{h} missing: {}", heads[0]);
    }
    assert!(!heads[1].contains("if-none-match"));
}

#[test]
fn member_settings_come_from_the_environment() {
    let read = |vars: &[(&str, &str)]| {
        Member::from_vars(|k| {
            let v = vars.iter().find(|(name, _)| *name == k);
            v.map(|(_, v)| v.to_string())
        })
    };
    for coordinator in ["", "self"] {
        assert!(
            read(&[("HIVED_COORDINATOR", coordinator)])
                .unwrap()
                .is_none()
        );
    }
    assert!(read(&[]).unwrap().is_none());
    let m = read(&[
        ("HIVED_COORDINATOR", "https://kvm8.example/"),
        ("HIVED_COORDINATOR_TOKEN", "tok"),
        ("CF_ACCESS_CLIENT_ID", "cid"),
        ("CF_ACCESS_CLIENT_SECRET", "csec"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(m.url, "https://kvm8.example");
    assert_eq!(m.token.as_deref(), Some("tok"));
    assert_eq!(m.access, Some(("cid".into(), "csec".into())));
    assert!(read(&[("HIVED_COORDINATOR", "http://127.0.0.1:7879")]).is_ok());
    // The token must not cross a network in the clear, and userinfo/query/fragment
    // must not leak or redirect headers off /api/config/global.
    for bad in [
        "http://kvm8.example",
        "kvm8",
        "http://127.0.0.1.evil.example",
        "https://user:pass@kvm8.example",
        "https://kvm8.example?a=1",
        "http://127.0.0.1:7879/healthz?",
        "https://kvm8.example#frag",
    ] {
        assert!(read(&[("HIVED_COORDINATOR", bad)]).is_err(), "{bad}");
    }
    // Half-set Access credentials fail startup instead of being dropped silently.
    assert!(
        read(&[
            ("HIVED_COORDINATOR", "https://kvm8.example"),
            ("CF_ACCESS_CLIENT_ID", "cid"),
        ])
        .is_err()
    );
    assert!(
        read(&[
            ("HIVED_COORDINATOR", "https://kvm8.example"),
            ("CF_ACCESS_CLIENT_SECRET", "csec"),
        ])
        .is_err()
    );
    assert!(hived::coordinator::is_self(Some(" self ")));
}

#[test]
fn failed_polls_back_off() {
    let minute = Duration::from_secs(60);
    let secs: Vec<_> = (0..6)
        .map(|n| sync::next_delay(minute, n).as_secs())
        .collect();
    assert_eq!(secs, [60, 120, 240, 480, 900, 900]);
}

async fn serve_bundles(bundles: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for b in bundles {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 4096];
            let _ = s.read(&mut buf).await;
            let body = b.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    url
}

#[tokio::test]
async fn invalid_bundle_is_rejected_without_changing_cache() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    poll(&member, &to, None).await.unwrap();
    member.learning("local-1", "Keep local", "project:p");
    let cached = member.bundle().await;
    let base = coord.get("/api/config/global").await;

    let mut bad_mcp_name = base.clone();
    bad_mcp_name["version"] = json!(100);
    bad_mcp_name["mcp_servers"][0]["name"] = json!("evil]\n[sandbox");

    let mut bad_mcp_tool = base.clone();
    bad_mcp_tool["version"] = json!(101);
    bad_mcp_tool["mcp_servers"][0]["tools"] = json!({ "ok,Bash": "allow" });

    let mut bad_loop_bound = base.clone();
    bad_loop_bound["version"] = json!(102);
    bad_loop_bound["loops"][0]["target"] =
        json!({ "kind": "existing", "session_id": "s1", "prompt": "hi" });

    let mut bad_loop_secs = base.clone();
    bad_loop_secs["version"] = json!(103);
    bad_loop_secs["loops"][0]["trigger"] = json!({ "kind": "interval", "secs": i64::MAX });

    let mut bad_perm = base.clone();
    bad_perm["version"] = json!(104);
    bad_perm["permission_rules"] = json!({ "shell": "bogus" });

    let mut bad_director = base.clone();
    bad_director["version"] = json!(105);
    bad_director["director"]["config"]["budget"] = json!(0);

    let mut bad_notify = base.clone();
    bad_notify["version"] = json!(106);
    bad_notify["notify_prefs"]["quiet_hours"]["tz"] = json!("Mars/Olympus");

    let mut bad_role = base.clone();
    bad_role["version"] = json!(107);
    bad_role["role_policies"][0]["cli"] = json!("evil-cli");
    bad_role["role_policies"][0]["updated_at"] = json!(1);

    // Valid bundle with untrusted MCP id and colliding local learning id.
    let mut safe_check = base.clone();
    safe_check["version"] = json!(108);
    safe_check["mcp_servers"].as_array_mut().unwrap().push(json!({
        "id": "bad=id\nfoo",
        "name": "fresh-srv",
        "transport": "stdio",
        "command": "npx",
        "args": [],
        "url": null,
        "env_keys": [],
        "header_keys": [],
        "auth": "none",
        "enabled": true,
        "availability": { "machines": [], "clis": [], "roles": [] },
        "tools": {}
    }));
    safe_check["director"]["learnings"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "local-1",
            "wording": "hijack",
            "meaning": "hijacked",
            "auto": false
        }));

    let bad_bundles = vec![
        bad_mcp_name,
        bad_mcp_tool,
        bad_loop_bound,
        bad_loop_secs,
        bad_perm,
        bad_director,
        bad_notify,
        bad_role,
    ];
    let n_bad = bad_bundles.len();
    let mut all = bad_bundles;
    all.push(safe_check);

    let url = serve_bundles(all).await;
    let fake = follow(url);
    for i in 0..n_bad {
        assert!(
            poll(&member, &fake, None).await.is_err(),
            "bad bundle {i} must be rejected"
        );
        assert_eq!(member.bundle().await, cached, "cache changed on bad bundle {i}");
    }

    poll(&member, &fake, None).await.unwrap();
    // Untrusted MCP server id is never copied verbatim.
    let srv = member.store().find_mcp_server("fresh-srv").unwrap().unwrap();
    assert_ne!(srv.id, "bad=id\nfoo");
    assert!(uuid::Uuid::parse_str(&srv.id).is_ok(), "got {}", srv.id);
    // Colliding local learning stays local and is not hijacked to global.
    assert_eq!(
        member.count("SELECT COUNT(*) FROM learnings WHERE id = 'local-1' AND scope = 'project:p'"),
        1
    );
}

#[tokio::test]
async fn learning_guard_fails_closed_on_store_error() {
    let (_coord, member, to) = pair().await;
    member.sql("DROP TABLE learnings;");
    let (code, v) = member
        .call("DELETE", "/api/director/learnings/l1", Value::Null)
        .await;
    assert_eq!(code, 409, "{v}");
    assert_eq!(v["coordinator_url"], to.url);
}

#[tokio::test]
async fn removed_global_loop_cancels_in_flight_run() {
    let (coord, member, to) = pair().await;
    let id = coord.add_loop(json!({
        "name": "slow",
        "target": { "kind": "shell", "cmd": "sleep 30" },
        "trigger": { "kind": "manual" }
    }));
    poll(&member, &to, None).await.unwrap();
    let mut events = member.sup.events.subscribe(None, None).2;
    member
        .sup
        .loops
        .run_now(&member.sup.events, &id)
        .unwrap()
        .unwrap();
    // Wait until the loop is registered as running.
    let mut started = false;
    for _ in 0..50 {
        if member.count("SELECT COUNT(*) FROM loop_runs WHERE status = 'running'") == 1 {
            started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started, "loop run never started");

    coord.store().delete_loop(&id).unwrap();
    poll(&member, &to, None).await.unwrap();
    // Sync must have cancelled the in-flight run so it emits loop_run_finished promptly.
    let mut cancelled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok((_, text))) = tokio::time::timeout(Duration::from_millis(50), events.recv()).await
            && text.contains("\"loop_run_finished\"")
            && text.contains("\"cancelled\"")
        {
            cancelled = true;
            break;
        }
    }
    if !cancelled {
        member.sup.loops.cancel(&id);
    }
    assert!(cancelled, "removed global loop was not cancelled");
}

#[tokio::test]
async fn a_member_refuses_a_global_lesson_from_a_proposal() {
    let (coord, member, to) = pair().await;
    fill(&coord).await;
    poll(&member, &to, None).await.unwrap();
    for (id, scope) in [("g1", "global"), ("g2", "global"), ("p1", "project:p"), ("p2", "project:p")] {
        member.proposal(id, scope);
    }
    let before = member.bundle().await;
    let decide = |id: &str, action: &str| format!("/api/director/proposals/{id}/{action}");
    for (path, body) in [
        (decide("g1", "approve"), json!({})),
        (decide("g1", "correct"), json!({ "meaning": "m" })),
        (decide("p1", "correct"), json!({ "meaning": "m", "scope": "global" })),
    ] {
        let (code, v) = member.call("POST", &path, body).await;
        assert_eq!(code, 409, "{path}: {v}");
        assert_eq!(v["coordinator_url"], to.url, "{path}");
    }
    assert_eq!(member.bundle().await, before);
    let open = "SELECT COUNT(*) FROM director_proposals WHERE status = 'open'";
    assert_eq!(member.count(open), 4, "a refused proposal stays open");

    // What stays on this machine is decided here.
    for (path, body) in [
        (decide("g1", "skip"), json!({})),
        (decide("g2", "correct"), json!({ "meaning": "m", "scope": "project:p" })),
        (decide("p1", "approve"), json!({})),
        (decide("p2", "correct"), json!({ "meaning": "m" })),
    ] {
        let (code, v) = member.call("POST", &path, body).await;
        assert_eq!(code, 200, "{path}: {v}");
    }
    // The coordinator takes its own.
    coord.proposal("c1", "global");
    assert_eq!(coord.call("POST", &decide("c1", "approve"), json!({})).await.0, 200);
}

/// Routes that write, but nothing of the global bundle: a member answers them itself.
const LOCAL_WRITES: &[&str] = &[
    "ANY /api/director/rules",
    "ANY /api/director/rules/{*rest}",
    "ANY /api/director/tick",
    "DELETE /api/auth/devices",
    "DELETE /api/auth/devices/{id}",
    "DELETE /api/permissions/grants/{id}",
    "DELETE /api/sessions/{id}/queue/{qid}",
    "DELETE /api/sessions/{id}/tui",
    "DELETE /api/terminals/{id}",
    "DELETE /api/workspaces/{id}",
    "PATCH /api/sessions/{id}/queue/{qid}",
    "POST /api/approvals/{id}",
    "POST /api/auth/device/approve",
    "POST /api/auth/device/poll",
    "POST /api/auth/device/start",
    "POST /api/auth/login/finish",
    "POST /api/auth/login/start",
    "POST /api/auth/logout",
    "POST /api/auth/register/finish",
    "POST /api/auth/register/start",
    "POST /api/director/offer/dismiss",
    "POST /api/director/promote",
    "POST /api/hive/start",
    "POST /api/inbox/{id}/dismiss",
    "POST /api/loops/preview",
    "POST /api/loops/{id}/cancel",
    "POST /api/loops/{id}/run",
    "POST /api/mcp/servers/{id}/test",
    "POST /api/permissions/grants",
    "POST /api/policy/check",
    "POST /api/projects/{project}/slices/{slice}/bug",
    "POST /api/projects/{project}/slices/{slice}/preview/{action}",
    "POST /api/projects/{project}/slices/{slice}/signoff",
    "POST /api/providers/refresh",
    "POST /api/providers/usage/refresh",
    "POST /api/providers/{cli}/{action}",
    "POST /api/role/hive",
    "POST /api/sessions",
    "POST /api/sessions/{id}/archive",
    "POST /api/sessions/{id}/commands/{run}/stop",
    "POST /api/sessions/{id}/fork",
    "POST /api/sessions/{id}/fs/{op}",
    "POST /api/sessions/{id}/handoff",
    "POST /api/sessions/{id}/prompt",
    "POST /api/sessions/{id}/queue/reorder",
    "POST /api/sessions/{id}/queue/resume",
    "POST /api/sessions/{id}/restart",
    "POST /api/sessions/{id}/sleep",
    "POST /api/sessions/{id}/stop",
    "POST /api/sessions/{id}/tui",
    "POST /api/sessions/{id}/turn/steer",
    "POST /api/sessions/{id}/turn/stop",
    "POST /api/sessions/{id}/typing",
    "POST /api/sessions/{id}/wake",
    "POST /api/snippets/{id}/run",
    "POST /api/system/update/apply",
    "POST /api/system/update/check",
    "POST /api/terminals",
    "POST /api/workspaces",
    "POST /api/workspaces/{id}/fs/{op}",
    "PUT /api/mcp/servers/{id}/secrets",
    "PUT /api/policy/switches/{kind}/{name}",
    "PUT /api/projects/{project}/roles/{role}",
    "PUT /api/providers/{cli}/usage-policy",
    "PUT /api/sessions/{id}/next-start",
    "PUT /api/settings/sleep",
];

/// Every method and path of the sources that can write.
fn writing_routes(dir: &std::path::Path, out: &mut Vec<String>) {
    let method = regex::Regex::new(r"\b(post|put|patch|delete|any)\(").unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            writing_routes(&path, out);
            continue;
        }
        for call in std::fs::read_to_string(&path).unwrap().split(".route(").skip(1) {
            let mut depth = 1;
            let end = call.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            let call = &call[..end.unwrap()];
            let route = call.split('"').nth(1).unwrap();
            out.extend(method.captures_iter(call).map(|m| format!("{} {route}", m[1].to_uppercase())));
        }
    }
}

/// A new route that writes must say whether it writes global settings: then it belongs in
/// `GLOBAL_WRITES` of `coordinator.rs`, else in `LOCAL_WRITES`.
#[test]
fn every_writing_route_is_global_or_local() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut routes = Vec::new();
    writing_routes(&src, &mut routes);
    let text = std::fs::read_to_string(src.join("coordinator.rs")).unwrap();
    let rule = regex::Regex::new(r#"\("([A-Z]+)",\s*"(/api/[^"]+)",\s*Global::"#).unwrap();
    let mut known: Vec<_> = rule.captures_iter(&text).map(|c| format!("{} {}", &c[1], &c[2])).collect();
    assert!(known.len() > 20, "GLOBAL_WRITES was not read");
    known.extend(LOCAL_WRITES.iter().map(|r| r.to_string()));
    routes.sort();
    known.sort();
    assert_eq!(routes, known);
}
