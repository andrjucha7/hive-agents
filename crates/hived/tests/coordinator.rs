//! M6 S12d: the global config bundle a coordinator serves, and its version.

use hived::incus::FakeRuntime;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
mod common;
use common::serve;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "ghp_SECRET_TOKEN_123";

struct Daemon {
    store: Arc<Store>,
    sup: Arc<Supervisor>,
    /// A second connection to the same file, for tables other modules own.
    db: Connection,
    addr: SocketAddr,
    _dir: Dir,
}

struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn daemon() -> Daemon {
    let dir = std::env::temp_dir().join(format!("hived-gcfg-{}", uuid::Uuid::new_v4()));
    let path = dir.join("hived.db");
    let store = Arc::new(Store::open(&path).unwrap());
    let sup = Arc::new(Supervisor::new(
        store.clone(),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    ));
    Daemon {
        store,
        addr: serve(sup.clone()).await,
        sup,
        db: Connection::open(&path).unwrap(),
        _dir: Dir(dir),
    }
}

impl Daemon {
    async fn bundle(&self) -> Value {
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        s.write_all(
            b"GET /api/config/global HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        assert!(head.contains(" 200 "), "{head}");
        serde_json::from_str(body).unwrap()
    }

    async fn version(&self) -> i64 {
        self.bundle().await["version"].as_i64().unwrap()
    }

    fn add_loop(&self, spec: Value) -> String {
        let spec = serde_json::from_value(spec).unwrap();
        self.store.create_loop_spec(&spec).unwrap().id
    }

    fn sql(&self, sql: &str) {
        self.db.execute_batch(sql).unwrap();
    }

    /// A learning from message 7 of session `sess-1`.
    fn learning(&self, id: &str, meaning: &str, scope: &str) {
        self.sql(&format!(
            "INSERT INTO learnings (id, source, session_id, message_id, wording, meaning, scope,
               created_at, updated_at)
             VALUES ('{id}', 'chat', 'sess-1', 7, 'pls short', '{meaning}', '{scope}', 1, 1)"
        ));
    }
}

fn shell(name: &str) -> Value {
    json!({ "name": name, "target": { "kind": "shell", "cmd": "echo hi" },
        "trigger": { "kind": "manual" } })
}

fn github() -> hived::mcp::ServerInput {
    serde_json::from_value(json!({
        "name": "github", "command": "npx", "env_keys": ["GITHUB_TOKEN"], "auth": "env"
    }))
    .unwrap()
}

fn snippet() -> hived::snippets::CreateSnippetRequest {
    serde_json::from_value(json!({ "name": "fix", "content": "fix it" })).unwrap()
}

#[tokio::test]
async fn bundle_has_global_entities_without_stored_values() {
    let d = daemon().await;
    d.store.create_snippet(&snippet()).unwrap();
    d.add_loop(shell("nightly"));
    d.store
        .set_permission("global", "", "shell", Some("deny"))
        .unwrap();
    let mcp = d.store.create_mcp_server(&github()).unwrap();
    d.store
        .set_mcp_secrets(&mcp.id, &[("GITHUB_TOKEN".into(), Some(TOKEN.into()))])
        .unwrap();
    d.store
        .set_mcp_tool_rule(&mcp.id, "create_issue", Some("deny"))
        .unwrap();
    d.sql("INSERT INTO daemon_settings VALUES ('context', '{\"notify_pct\":60}')");
    d.sql("UPDATE director_state SET config_json = '{\"mode\":\"learning\"}'");
    d.learning("l1", "Keep it short", "global");

    let b = d.bundle().await;
    assert!(b["version"].is_i64());
    assert_eq!(b["snippets"][0]["name"], "fix");
    assert_eq!(b["loops"][0]["name"], "nightly");
    assert_eq!(b["loops"][0]["target"]["cmd"], "echo hi");
    assert_eq!(b["permission_rules"], json!({ "shell": "deny" }));
    let server = &b["mcp_servers"][0];
    assert_eq!(server["name"], "github");
    assert_eq!(server["env_keys"], json!(["GITHUB_TOKEN"]));
    assert_eq!(server["tools"], json!({ "create_issue": "deny" }));
    assert_eq!(server.get("secrets"), None);
    assert_eq!(b["role_policies"].as_array().unwrap().len(), 4);
    assert_eq!(b["notify_prefs"]["kinds"]["approval"], true);
    assert_eq!(b["context_settings"]["notify_pct"], 60);
    assert_eq!(b["director"]["config"]["mode"], "learning");
    assert_eq!(
        b["director"]["learnings"],
        json!([{ "id": "l1", "wording": "pls short", "meaning": "Keep it short", "auto": false }])
    );
    assert!(!b.to_string().contains(TOKEN), "a stored value leaked");
}

#[tokio::test]
async fn defaults_load_when_settings_not_yet_saved() {
    let b = daemon().await.bundle().await;
    assert_eq!(b["context_settings"]["mode"], "percent");
    assert_eq!(b["context_settings"]["notify_pct"], 70);
    assert_eq!(b["context_settings"]["compact_pct"], 85);
    assert_eq!(b["director"]["config"]["mode"], "off");
    assert_eq!(b["director"]["config"]["cli"], "claude");
    assert_eq!(b["director"]["config"]["budget"], 48);
    assert_eq!(b["director"]["learnings"], json!([]));
}

#[tokio::test]
async fn version_bumps_on_any_global_write() {
    let d = daemon().await;
    let mut last = d.version().await;
    assert_eq!(d.version().await, last, "a read changes nothing");

    let s = d.store.create_snippet(&snippet()).unwrap();
    let id = d.add_loop(shell("nightly"));
    let mcp = d.store.create_mcp_server(&github()).unwrap();
    let after = d.version().await;
    assert!(after > last);
    last = after;

    let role = serde_json::from_value(json!({ "cli": "codex", "gates":
        { "allow_write": true, "allow_send": false, "allow_spend": false } }))
    .unwrap();
    let mut prefs = hived::inbox::notify_prefs::NotifyPrefs::default();
    prefs.kinds.loops = true;
    let mut renamed = snippet();
    renamed.name = "fix 2".into();
    let mut off = github();
    off.enabled = false;
    type Write<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let writes: Vec<Write> = vec![
        (
            "snippet edit",
            Box::new(|| {
                d.store.update_snippet(&s.id, &renamed).unwrap();
            }),
        ),
        (
            "snippet delete",
            Box::new(|| {
                d.store.delete_snippet(&s.id).unwrap();
            }),
        ),
        (
            "loop edit",
            Box::new(|| {
                let spec = serde_json::from_value(json!({ "daily_cap": 3 })).unwrap();
                d.store.update_loop(&id, &spec).unwrap();
            }),
        ),
        (
            "loop delete",
            Box::new(|| {
                d.store.delete_loop(&id).unwrap();
            }),
        ),
        (
            "rule set",
            Box::new(|| {
                d.store
                    .set_permission("global", "", "shell", Some("deny"))
                    .unwrap();
            }),
        ),
        (
            "rule change",
            Box::new(|| {
                d.store
                    .set_permission("global", "", "shell", Some("ask"))
                    .unwrap();
            }),
        ),
        (
            "rule clear",
            Box::new(|| {
                d.store.set_permission("global", "", "shell", None).unwrap();
            }),
        ),
        (
            "mcp edit",
            Box::new(|| {
                d.store.update_mcp_server(&mcp.id, &off).unwrap();
            }),
        ),
        (
            "mcp tool rule",
            Box::new(|| {
                d.store
                    .set_mcp_tool_rule(&mcp.id, "t", Some("deny"))
                    .unwrap();
            }),
        ),
        (
            "mcp delete",
            Box::new(|| {
                d.store.delete_mcp_server(&mcp.id).unwrap();
            }),
        ),
        (
            "role policy",
            Box::new(|| {
                d.store.upsert_role_policy("guard", &role).unwrap();
            }),
        ),
        (
            "notify prefs",
            Box::new(|| {
                hived::inbox::notify_prefs::save(&d.store, &prefs).unwrap();
            }),
        ),
        (
            "context settings",
            Box::new(|| {
                d.sql("INSERT OR REPLACE INTO daemon_settings VALUES ('context', '{}')");
            }),
        ),
        (
            "learning",
            Box::new(|| d.learning("l1", "Keep it short", "global")),
        ),
        (
            "learning edit",
            Box::new(|| {
                d.sql("UPDATE learnings SET meaning = 'Be brief'");
            }),
        ),
        (
            "learning made local",
            Box::new(|| {
                d.sql("UPDATE learnings SET scope = 'project:p'");
            }),
        ),
        (
            "director config",
            Box::new(|| {
                d.sql("UPDATE director_state SET config_json = '{\"mode\":\"learning\"}'");
            }),
        ),
    ];
    for (what, write) in writes {
        write();
        let now = d.version().await;
        assert!(now > last, "{what} did not bump the version");
        last = now;
    }
}

/// A module that arrives with an upgrade brings its table: its config is new
/// to every member, so the version moves.
#[tokio::test]
async fn a_new_table_joins_the_version() {
    let d = daemon().await;
    d.sql("DROP TABLE learnings;");
    let v1 = d.version().await;
    d.store.init_director_tables().unwrap();
    let v2 = d.version().await;
    assert!(v2 > v1);
    d.learning("l1", "Keep it short", "global");
    assert!(d.version().await > v2);
}

#[tokio::test]
async fn session_bound_loop_writes_do_not_bump_version() {
    let d = daemon().await;
    d.sql(
        "INSERT INTO sessions (id, project, role, container, worktree, command_json, status,
           created_at, updated_at)
         VALUES ('sess-1', 'demo', 'chat', '', '', '[]', 'idle', 1, 1);",
    );
    let v = d.version().await;

    let existing_id = d.add_loop(json!({
        "name": "tied", "trigger": { "kind": "manual" },
        "target": { "kind": "existing", "session_id": "sess-1", "prompt": "go" }
    }));
    let cap: hived::loops::LoopSpec = serde_json::from_value(json!({ "daily_cap": 3 })).unwrap();
    d.store.update_loop(&existing_id, &cap).unwrap();
    d.store.set_loop_enabled(&existing_id, false).unwrap();
    d.store.delete_loop(&existing_id).unwrap();

    let ev_id = d.add_loop(json!({
        "name": "after", "target": { "kind": "shell", "cmd": "echo hi" },
        "trigger": { "kind": "event", "event": "turn_finished", "session_id": "sess-1" }
    }));
    d.store.update_loop(&ev_id, &cap).unwrap();
    d.store.delete_loop(&ev_id).unwrap();
    assert_eq!(d.version().await, v, "session-bound loop writes moved version");

    // Transitioning a loop out of or into the global bundle must bump the version.
    let global_id = d.add_loop(shell("nightly"));
    let v1 = d.version().await;
    assert!(v1 > v);
    let bind: hived::loops::LoopSpec = serde_json::from_value(json!({
        "trigger": { "kind": "event", "event": "turn_finished", "session_id": "sess-1" }
    }))
    .unwrap();
    d.store.update_loop(&global_id, &bind).unwrap();
    let v2 = d.version().await;
    assert!(v2 > v1, "hiding a global loop did not bump version");
    d.store.update_loop(&global_id, &cap).unwrap();
    assert_eq!(d.version().await, v2, "editing a hidden loop moved version");
    let unbind: hived::loops::LoopSpec =
        serde_json::from_value(json!({ "trigger": { "kind": "manual" } })).unwrap();
    d.store.update_loop(&global_id, &unbind).unwrap();
    assert!(
        d.version().await > v2,
        "making a hidden loop global did not bump version"
    );
}

#[tokio::test]
async fn steady_state_bundle_reads_without_writing_db() {
    let d = daemon().await;
    let first = d.bundle().await;
    // Hold a SQLite write lock on a second connection; steady-state GET must not write.
    d.db.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let second = d.bundle().await;
    d.db.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(second["version"], first["version"]);
}

#[tokio::test]
async fn global_config_requires_auth_when_enabled() {
    let store = Arc::new(Store::memory().unwrap());
    let cfg = hived::passkey::AuthConfig {
        require_auth: true,
        ..hived::passkey::AuthConfig::disabled_for_tests()
    };
    let sup = Arc::new(
        Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default())
            .with_auth_config(cfg),
    );
    let addr = serve(sup).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /api/config/global HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 401") || out.starts_with("HTTP/1.0 401"), "{out}");
}

#[tokio::test]
async fn bundle_excludes_conversations_and_machine_rules() {
    let d = daemon().await;
    d.sql(
        "INSERT INTO sessions (id, project, role, container, worktree, command_json, status,
           created_at, updated_at)
         VALUES ('sess-1', 'secret-project', 'chat', '', '', '[]', 'idle', 1, 1);",
    );
    d.learning("l1", "Keep it short", "global");
    let nightly = d.add_loop(shell("nightly"));
    d.add_loop(json!({ "name": "tied", "trigger": { "kind": "manual" },
        "target": { "kind": "existing", "session_id": "sess-1", "prompt": "go" } }));
    d.add_loop(
        json!({ "name": "after", "target": { "kind": "shell", "cmd": "echo hi" },
        "trigger": { "kind": "event", "event": "turn_finished", "session_id": "sess-1" } }),
    );
    let v = d.version().await;

    d.store
        .set_permission("machine", "kvm9", "shell", Some("allow"))
        .unwrap();
    d.store
        .set_permission("project", "secret-project", "web", Some("deny"))
        .unwrap();
    d.store
        .create_grant(&hived::permissions::CreateGrant {
            scope: "global".into(),
            scope_id: String::new(),
            tool: "bash".into(),
            pattern: "git status".into(),
        })
        .unwrap();
    hived::director::config::add_reviewed_turns(&d.sup, 1).unwrap();
    d.learning("l2", "Local lesson", "project:secret-project");
    d.sql(&format!(
        "UPDATE learnings SET uses = uses + 1, updated_at = 9;
         INSERT INTO chat_messages (session_id, turn, role, kind, content, ts)
           VALUES ('sess-1', 1, 'user', 'text', 'private words', 1);
         INSERT OR REPLACE INTO daemon_settings VALUES ('sleep_mode', 'never');
         UPDATE director_state SET reviewed_turns = 11, offer_dismissed = 10;
         UPDATE loops SET status = 'running', last_output = 'private words', run_count = 4,
           enabled = enabled, next_run_at = 9, updated_at = 9, target_session_id = 'sess-1'
           WHERE id = '{nightly}';"
    ));

    let b = d.bundle().await;
    assert_eq!(b["version"], v, "a local write moved the version");
    assert_eq!(b["permission_rules"], json!({}));
    let loops = b["loops"].as_array().unwrap();
    assert_eq!(loops.len(), 1);
    assert_eq!(loops[0]["name"], "nightly");
    for word in [
        "private words",
        "sess-1",
        "secret-project",
        "kvm9",
        "last_output",
        "Local lesson",
        "git status",
    ] {
        assert!(!b.to_string().contains(word), "{word} is in the bundle");
    }
    let mut keys: Vec<_> = b.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    let want = "context_settings coordinator director loops mcp_servers notify_prefs \
                permission_rules role_policies snippets version";
    assert_eq!(keys.join(" "), want);
}

#[test]
fn only_self_marks_the_coordinator() {
    use hived::coordinator::is_self;
    assert!(is_self(Some("self")));
    assert!(!is_self(None));
    assert!(!is_self(Some("")));
    assert!(!is_self(Some("https://kvm8.example")));
}
