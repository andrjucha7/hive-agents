//! M6 S6e: a Queen, worker or guard turn gets its MCP config inside its container,
//! against a stand-in `incus` on PATH. Nothing goes to the host's CLI files.

use hived::chat::{ChatDriver, CliChatDriver, SendPromptRequest};
use hived::incus::FakeRuntime;
use hived::mcp::adapters::{McpLaunch, TurnCtx, prepare_turn};
use hived::mcp::adapters_cfg::{self, CliFiles};
use hived::mcp::containers;
use hived::policy::SwitchKind;
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const TOKEN: &str = "ghp_SECRET_TOKEN_123";

/// The stand-in `incus` logs each call to `calls` in the container's directory and keeps
/// a pushed file as `pushed`. A push to a `*broken*` container fails. A push to a
/// `heldp*` container and a removal in a `heldrm*` one wait for the file `go`. A
/// `claude` on the host's PATH leaves `host-ran`.
fn base() -> &'static Path {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("hived-mcp-roles-{}", std::process::id()));
        std::fs::create_dir_all(base.join("bin")).unwrap();
        let script = |name: &str, body: String| {
            let path = base.join("bin").join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let incus = r#"[ "$1 $2" = "--project hive" ] || exit 9
shift 2
case "$1" in
  file) c=${4%%/*} ;;
  *) c=$2 ;;
esac
d=BASE/$c; mkdir -p "$d"
echo "$*" >> "$d/calls"
case "$c $*" in
  *heldp*" file "* | *heldrm*" -- rm -f "*) until [ -e "$d/go" ]; do sleep 0.02; done ;;
esac
case "$c $1" in
  *broken*" file") echo "Error: Instance is not running" >&2; exit 1 ;;
  *" file") cat > "$d/pushed" ;;
  *) case "$*" in *" claude "*) echo '{"type":"result","subtype":"success","result":"ok"}' ;; esac ;;
esac
"#;
        script("incus", incus.replace("BASE", base.to_str().unwrap()));
        script("claude", format!("touch {}/host-ran\n", base.display()));
        let old = std::env::var("PATH").unwrap();
        // SAFETY: set once, before any test here launches a process.
        unsafe { std::env::set_var("PATH", format!("{}/bin:{old}", base.display())) };
        adapters_cfg::set_files(Some(CliFiles::under(&base.join("home"))));
        containers::enable("hive");
        base
    })
}

fn read(container: &str, file: &str) -> String {
    std::fs::read_to_string(base().join(container).join(file)).unwrap_or_default()
}

fn store(name: &str) -> Arc<Store> {
    let dir = base().join(format!("db-{name}"));
    Arc::new(Store::open(&dir.join("hived.db")).unwrap())
}

fn server(store: &Store, name: &str, roles: &[&str]) -> String {
    let v = json!({"name": name, "command": "npx", "args": ["-y", name],
        "availability": {"roles": roles}});
    let input = serde_json::from_value(v).unwrap();
    store.create_mcp_server(&input).unwrap().id
}

/// A session whose container is named after its id.
fn session(store: &Store, id: &str, role: SessionRole, container: &str) {
    let s = json!({
        "id": id, "project": "acme", "slice": "s7", "role": role, "container": container,
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    });
    let s: Session = serde_json::from_value(s).unwrap();
    store.insert_session(&s).unwrap();
}

fn turn(store: &Store, id: &str, role: SessionRole, cli: &str) -> Result<McpLaunch, String> {
    let ctx = TurnCtx {
        cli,
        session: id,
        machine: "kvm8",
        role,
        mode: "full",
    };
    prepare_turn(store, &ctx)
}

fn pushed(container: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(&read(container, "pushed")).unwrap();
    v["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[test]
fn a_role_turn_gets_its_config_in_the_container_and_none_on_the_host() {
    base();
    let store = store("push");
    let id = server(&store, "github", &[]);
    let mut def = store.get_mcp_server(&id).unwrap().unwrap().def;
    def.env_keys = vec!["TOKEN".into()];
    store.update_mcp_server(&id, &def).unwrap();
    let pair = [("TOKEN".to_string(), Some(TOKEN.to_string()))];
    store.set_mcp_secrets(&id, &pair).unwrap();
    store.set_mcp_tool_rule(&id, "push", Some("deny")).unwrap();

    for role in [SessionRole::Queen, SessionRole::Worker, SessionRole::Guard] {
        let c = format!("push-{}", role.as_str());
        session(&store, &c, role, &c);
        let launch = turn(&store, &c, role, "claude").unwrap();
        let path = format!("/root/.hive-mcp/claude-{c}.json");
        assert_eq!(
            launch.args[..3],
            ["--mcp-config", &path, "--strict-mcp-config"]
        );
        assert!(
            launch
                .args
                .contains(&"--disallowedTools=mcp__github__push".into())
        );
        assert_eq!(launch.enforced, ["mcp"]);
        assert!(launch.unsupported.is_empty());

        let cfg: Value = serde_json::from_str(&read(&c, "pushed")).unwrap();
        assert_eq!(cfg["mcpServers"]["github"]["env"]["TOKEN"], TOKEN);
        let calls = read(&c, "calls");
        assert!(calls.contains(&format!("file push - {c}{path}")), "{calls}");
        assert!(calls.contains("--mode 0600"), "{calls}");
        assert!(!calls.contains(TOKEN), "a secret is in an argv");
        assert!(!launch.args.iter().any(|a| a.contains(TOKEN)));

        assert!(!calls.contains("rm -f"));
        drop(launch);
        assert!(read(&c, "calls").contains(&format!("exec {c} -- rm -f {path}")));
    }
    assert!(!base().join("home").exists(), "a host CLI file was written");
    assert!(
        !base().join("db-push/mcp").exists(),
        "a host config was written"
    );
}

#[test]
fn a_worker_only_server_never_reaches_a_guard() {
    base();
    let store = store("roles");
    server(&store, "all", &[]);
    server(&store, "tools", &["worker"]);
    for (role, want) in [
        (SessionRole::Worker, vec!["all", "tools"]),
        (SessionRole::Guard, vec!["all"]),
    ] {
        let c = format!("roles-{}", role.as_str());
        session(&store, &c, role, &c);
        let _launch = turn(&store, &c, role, "claude").unwrap();
        assert_eq!(pushed(&c), want);
        let env = store.resolve_session_policy_env(role, "kvm8").unwrap();
        assert_eq!(env["HIVE_ENABLED_MCPS"], want.join(","));
    }
}

#[test]
fn a_role_turn_without_a_container_is_an_error() {
    base();
    let store = store("none");
    session(&store, "bare", SessionRole::Worker, "");
    let e = turn(&store, "bare", SessionRole::Worker, "claude").unwrap_err();
    assert!(e.contains("no container"), "{e}");
}

/// A worker session in a container named after `project`, with one server.
fn worker(project: &str) -> (Arc<Supervisor>, Session) {
    let store = store(project);
    server(&store, "github", &[]);
    let sup = Supervisor::new(
        store,
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_chat_driver(Arc::new(CliChatDriver::new("hive")) as Arc<dyn ChatDriver>);
    let req = StartSessionRequest {
        project: project.into(),
        slice: Some("s7".into()),
        role: SessionRole::Worker,
        worktree: String::new(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("claude".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let s = sup.start_session(req).unwrap();
    (Arc::new(sup), s)
}

/// Queues a prompt and returns its id.
fn submit(sup: &Supervisor, s: &Session) -> i64 {
    let prompt = SendPromptRequest {
        prompt: "list your MCP tools".into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.submit_prompt(&s.id, &prompt).unwrap().0.id
}

/// Runs one prompt of a worker through the queue. Returns the store and session.
fn run(project: &str) -> (Arc<Store>, Session, bool) {
    let (sup, s) = worker(project);
    submit(&sup, &s);
    let ok = sup.drain_session_queue(&s.id).is_ok();
    (sup.store.clone(), s, ok)
}

/// Drains the queue, calls `during` while the held `incus` call that contains `call`
/// waits, then lets it go on. Returns every call to the container.
fn drain_held(sup: &Arc<Supervisor>, s: &Session, call: &str, during: impl FnOnce()) -> String {
    let (bg, id) = (sup.clone(), s.id.clone());
    let drain = std::thread::spawn(move || {
        let _ = bg.drain_session_queue(&id);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !read(&s.container, "calls").contains(call) {
        assert!(Instant::now() < deadline, "no {call} in the container");
        std::thread::sleep(Duration::from_millis(5));
    }
    during();
    std::fs::write(base().join(&s.container).join("go"), "").unwrap();
    drain.join().unwrap();
    read(&s.container, "calls")
}

#[test]
fn a_stop_during_the_push_never_starts_the_cli() {
    base();
    let (sup, s) = worker("heldp");
    let id = submit(&sup, &s);
    let calls = drain_held(&sup, &s, "file push", || {
        let marked = sup.store.mark_interrupt(&s.id, "stopping", None).unwrap();
        assert_eq!(marked, Some(id));
    });
    assert!(!calls.contains(" claude "), "the CLI ran: {calls}");
    assert!(calls.contains("rm -f /root/.hive-mcp/"), "{calls}");
    assert_eq!(
        sup.store.queued_status(id).unwrap().as_deref(),
        Some("stopped")
    );
    let msgs = sup.store.list_chat_messages(&s.id).unwrap();
    let kinds: Vec<&str> = msgs.iter().map(|m| m.kind.as_str()).collect();
    assert_eq!(kinds, ["user", "assistant"]);
}

#[test]
fn a_steered_prompt_runs_after_a_push_that_fails() {
    base();
    let (sup, s) = worker("heldp-broken");
    let first = submit(&sup, &s);
    let mut steered = 0;
    let calls = drain_held(&sup, &s, "file push", || {
        steered = submit(&sup, &s);
        let mark = sup.store.mark_interrupt(&s.id, "steering", Some(first));
        assert_eq!(mark.unwrap(), Some(first));
    });
    // The steered prompt had its own turn, which fails on the same broken push.
    assert_eq!(calls.matches("file push").count(), 2, "{calls}");
    let status = |id| sup.store.queued_status(id).unwrap().unwrap();
    assert_eq!(
        (status(first), status(steered)),
        ("done".into(), "failed".into())
    );
}

#[test]
fn a_turn_ends_before_its_file_is_removed() {
    base();
    let (sup, s) = worker("heldrm");
    let id = submit(&sup, &s);
    drain_held(&sup, &s, "rm -f /root/.hive-mcp/", || {
        let status = sup.store.queued_status(id).unwrap();
        assert_eq!(status.as_deref(), Some("done"), "a Stop still fits in");
        let msgs = sup.store.list_chat_messages(&s.id).unwrap();
        assert_eq!(msgs.last().unwrap().content, "ok");
    });
}

#[test]
fn the_cli_in_the_container_gets_the_container_path() {
    base();
    let (_, s, ok) = run("whole");
    assert!(ok);
    let calls = read(&s.container, "calls");
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("file push"), "{calls:?}");
    let path = format!("--mcp-config /root/.hive-mcp/claude-{}.json", s.id);
    assert!(calls[1].contains(&path), "{calls:?}");
    assert!(calls[2].contains("rm -f"), "{calls:?}");
}

#[test]
fn a_failed_push_fails_the_turn_and_never_runs_the_cli() {
    base();
    let (store, s, ok) = run("broken");
    assert!(s.container.contains("broken-"), "{}", s.container);
    assert!(!ok);
    let calls = read(&s.container, "calls");
    assert_eq!(calls.lines().count(), 1, "the CLI ran: {calls}");
    assert!(!base().join("host-ran").exists());
    // The chat says why (M6-R66).
    let msgs = store.list_chat_messages(&s.id).unwrap();
    let last = msgs.last().expect("no message in the chat");
    assert_eq!(last.kind, "error");
    assert!(
        last.content.contains(&s.container) && last.content.contains("Instance is not running"),
        "{}",
        last.content
    );
}

// --- The old switches (M6-R65) ----------------------------------------------------

/// Writes the switches, reopens the database and returns the store.
fn migrated(name: &str, servers: &[(&str, &[&str])], rows: &[(&str, &str, bool)]) -> Store {
    let path = base().join(format!("db-{name}/hived.db"));
    let store = Store::open(&path).unwrap();
    for (server, machines) in servers {
        let v = json!({"name": server, "command": "npx", "availability": {"machines": machines}});
        let input = serde_json::from_value(v).unwrap();
        store.create_mcp_server(&input).unwrap();
    }
    for (machine, name, on) in rows {
        store
            .set_machine_switch(machine, SwitchKind::Mcp, name, *on)
            .unwrap();
    }
    drop(store);
    Store::open(&path).unwrap()
}

#[test]
fn old_switches_set_the_machines_of_a_registered_server() {
    let servers: &[(&str, &[&str])] = &[
        ("all-on", &[]),
        ("all-off", &[]),
        ("some-off", &[]),
        ("listed", &["a", "b"]),
        ("last-off", &["a"]),
    ];
    let rows = [
        ("a", "all-on", true),
        ("a", "all-off", false),
        ("a", "some-off", false),
        ("b", "some-off", true),
        ("a", "listed", false),
        ("c", "listed", true),
        ("a", "last-off", false),
    ];
    let store = migrated("known", servers, &rows);
    let got = |n: &str| {
        let s = store.find_mcp_server(n).unwrap().unwrap().def;
        (s.enabled, s.availability.machines.join(","))
    };
    assert_eq!(got("all-on"), (true, "".into()));
    assert_eq!(got("all-off"), (false, "".into()));
    assert_eq!(got("some-off"), (true, "b".into()));
    assert_eq!(got("listed"), (true, "b,c".into()));
    assert_eq!(got("last-off"), (false, "".into()));
}

#[test]
fn an_unknown_switch_becomes_a_draft_once_and_skills_stay() {
    let store = migrated(
        "draft",
        &[],
        &[
            ("a", "github", true),
            ("b", "github", false),
            ("a", "Bad Name", true),
        ],
    );
    store
        .set_machine_switch("a", SwitchKind::Skill, "tdd", true)
        .unwrap();
    let all = store.list_mcp_servers().unwrap();
    assert_eq!(all.len(), 1);
    let def = &all[0].def;
    assert_eq!((def.name.as_str(), def.enabled), ("github", false));
    assert_eq!(def.command.as_deref(), Some("github"));
    assert_eq!(def.availability.machines, ["a"]);
    assert!(store.delete_mcp_server(&all[0].id).unwrap());
    drop(store);

    let store = Store::open(&base().join("db-draft/hived.db")).unwrap();
    assert!(store.list_mcp_servers().unwrap().is_empty(), "ran twice");
    let left = store.list_machine_switches(None).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].kind, SwitchKind::Skill);
}
