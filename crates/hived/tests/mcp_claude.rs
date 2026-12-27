//! M6 S6c: claude gets a per-turn MCP config file and per-tool rules, and the
//! approval hub checks a tool's own rule before its category.

use hived::chat::{ChatDriver, CliChatDriver, FakeChatDriver, SendPromptRequest};
use hived::events::EventHub;
use hived::incus::FakeRuntime;
use hived::mcp::adapters::{TurnCtx, prepare_turn};
use hived::permissions::approvals::{Answer, ApprovalHub, Decision};
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const TOKEN: &str = "ghp_SECRET_TOKEN_123";

/// An empty directory for one test, with a fake `claude` first on PATH. The fake
/// writes its argv and a copy of its config file (with the file's mode) to its cwd.
fn dir(name: &str) -> PathBuf {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("hived-mcp-claude-{}", std::process::id()));
        std::fs::create_dir_all(base.join("bin")).unwrap();
        let fake = base.join("bin/claude");
        let body = r#"#!/bin/sh
printf '%s\n' "$@" > args
while [ $# -gt 0 ]; do
  [ "$1" = --mcp-config ] && { cp "$2" config.json; stat -c %a "$2" > mode; }
  shift
done
echo '{"type":"result","subtype":"success","result":"ok"}'
cat > /dev/null
[ ! -e fail ]
"#;
        std::fs::write(&fake, body).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::env::var("PATH").unwrap();
        // SAFETY: set once, before any test here launches a process.
        unsafe { std::env::set_var("PATH", format!("{}/bin:{old}", base.display())) };
        base
    });
    let d = base.join(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn store(dir: &Path) -> Arc<Store> {
    Arc::new(Store::open(&dir.join("hived.db")).unwrap())
}

/// Registers a stdio server `name` with `extra` fields and returns its id.
fn server(store: &Store, name: &str, extra: Value) -> String {
    let mut v = json!({"name": name, "transport": "stdio", "command": "npx", "args": ["-y", name]});
    let extra = extra.as_object().unwrap().clone();
    v.as_object_mut().unwrap().extend(extra);
    let input = serde_json::from_value(v).unwrap();
    store.create_mcp_server(&input).unwrap().id
}

fn ctx<'a>(cli: &'a str, role: SessionRole) -> TurnCtx<'a> {
    TurnCtx {
        cli,
        session: "s1",
        machine: "kvm8",
        role,
        mode: "auto_edit",
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The names of the servers in the config a claude chat turn on kvm8 gets.
fn included(store: &Store, dir: &Path) -> Vec<String> {
    let _launch = prepare_turn(store, &ctx("claude", SessionRole::Chat)).unwrap();
    let cfg = read_json(&dir.join("mcp/claude-s1.json"));
    cfg["mcpServers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

// --- Which servers a turn gets --------------------------------------------------

#[test]
fn a_disabled_server_is_left_out() {
    let d = dir("enabled");
    let store = store(&d);
    server(&store, "on", json!({}));
    server(&store, "off", json!({"enabled": false}));
    assert_eq!(included(&store, &d), ["on"]);
}

#[test]
fn a_server_for_another_machine_cli_or_role_is_left_out() {
    for (field, here, other) in [
        ("machines", "kvm8", "laptop"),
        ("clis", "claude", "codex"),
        ("roles", "chat", "queen"),
    ] {
        let d = dir(field);
        let store = store(&d);
        server(&store, "all", json!({}));
        server(&store, "here", json!({"availability": {field: [here]}}));
        server(&store, "other", json!({"availability": {field: [other]}}));
        assert_eq!(included(&store, &d), ["all", "here"], "{field}");
    }
}

// --- The config file ------------------------------------------------------------

#[test]
fn the_file_holds_the_secrets_is_private_and_goes_with_the_launch() {
    let d = dir("file");
    let store = store(&d);
    let id = server(&store, "github", json!({"env_keys": ["TOKEN", "UNSET"]}));
    let set = |id: &str, k: &str| {
        let pair = [(k.to_string(), Some(TOKEN.to_string()))];
        store.set_mcp_secrets(id, &pair).unwrap();
    };
    set(&id, "TOKEN");
    let id = server(
        &store,
        "web",
        json!({"transport": "http", "url": "https://x.dev/mcp",
            "header_keys": ["Authorization"], "auth": "bearer"}),
    );
    set(&id, "Authorization");
    // A file that a crash left behind, readable by all, does not keep its mode.
    let path = d.join("mcp/claude-s1.json");
    std::fs::create_dir_all(d.join("mcp")).unwrap();
    std::fs::write(&path, "old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let launch = prepare_turn(&store, &ctx("claude", SessionRole::Chat)).unwrap();
    assert_eq!(
        read_json(&path),
        json!({"mcpServers": {
            "github": {"type": "stdio", "command": "npx", "args": ["-y", "github"],
                "env": {"TOKEN": TOKEN}},
            "web": {"type": "http", "url": "https://x.dev/mcp",
                "headers": {"Authorization": format!("Bearer {TOKEN}")}},
        }})
    );
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!launch.args.iter().any(|a| a.contains(TOKEN)));
    drop(launch);
    assert!(!path.exists());
}

#[test]
fn a_session_id_cannot_leave_the_directory() {
    let d = dir("traversal");
    let store = store(&d);
    let c = TurnCtx {
        session: "../../x",
        ..ctx("claude", SessionRole::Chat)
    };
    let launch = prepare_turn(&store, &c).unwrap();
    let path = Path::new(&launch.args[1]);
    assert_eq!(path.parent(), Some(d.join("mcp").as_path()));
}

#[test]
fn other_clis_and_role_sessions_report_mcp_as_unsupported() {
    let d = dir("unsupported");
    let store = store(&d);
    let cases = [
        ("codex", SessionRole::Chat),
        ("pi", SessionRole::Chat),
        ("agy", SessionRole::Chat),
        ("claude", SessionRole::Worker),
    ];
    for (cli, role) in cases {
        let l = prepare_turn(&store, &ctx(cli, role)).unwrap();
        assert!(l.unsupported.is_empty(), "{cli}: nothing to support");
    }
    server(&store, "github", json!({}));
    for (cli, role) in cases {
        let l = prepare_turn(&store, &ctx(cli, role)).unwrap();
        assert_eq!(l.unsupported, ["mcp"], "{cli}");
        assert!(l.args.is_empty() && l.enforced.is_empty(), "{cli}");
    }
}

// --- A whole turn with the fake claude ------------------------------------------

/// Runs one prompt through the queue; returns the session id.
fn drain(d: &Path, store: &Arc<Store>, cli: &str, driver: Arc<dyn ChatDriver>) -> String {
    let sup = Supervisor::new(
        store.clone(),
        Arc::new(FakeRuntime::default()),
        RestartPolicy::default(),
    )
    .with_chat_driver(driver);
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: d.to_str().unwrap().into(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some(cli.into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let sid = sup.start_session(req).unwrap().id;
    let prompt = SendPromptRequest {
        prompt: "list your MCP tools".into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.submit_prompt(&sid, &prompt).unwrap();
    sup.drain_session_queue(&sid).unwrap();
    sid
}

/// Runs one turn; returns the argv the fake claude got.
fn turn(d: &Path, store: &Arc<Store>) -> Vec<String> {
    drain(d, store, "claude", Arc::new(CliChatDriver::default()));
    let args = std::fs::read_to_string(d.join("args")).unwrap();
    args.lines().map(String::from).collect()
}

fn files_left(d: &Path) -> usize {
    std::fs::read_dir(d.join("mcp")).unwrap().count()
}

#[test]
fn a_turn_without_servers_gets_an_empty_strict_config() {
    let d = dir("empty");
    let args = turn(&d, &store(&d));
    let at = args.iter().position(|a| a == "--mcp-config").unwrap();
    let path = Path::new(&args[at + 1]);
    assert_eq!(path.parent(), Some(d.join("mcp").as_path()));
    assert_eq!(args[at + 2], "--strict-mcp-config");
    assert_eq!(read_json(&d.join("config.json")), json!({"mcpServers": {}}));
    assert_eq!(files_left(&d), 0);
}

#[test]
fn a_turn_gets_the_servers_and_tool_rules_and_leaves_no_file() {
    let d = dir("turn");
    let store = store(&d);
    let id = server(&store, "github", json!({}));
    for (tool, v) in [
        ("list", "allow"),
        ("read", "allow"),
        ("push", "deny"),
        ("merge", "ask"),
    ] {
        store.set_mcp_tool_rule(&id, tool, Some(v)).unwrap();
    }
    // The file also goes when the turn fails.
    std::fs::write(d.join("fail"), "").unwrap();
    let args = turn(&d, &store);
    let cfg = read_json(&d.join("config.json"));
    assert_eq!(cfg["mcpServers"]["github"]["command"], "npx");
    assert_eq!(std::fs::read_to_string(d.join("mode")).unwrap(), "600\n");
    let has = |a: &str| args.iter().any(|x| x == a);
    assert!(
        has("--allowedTools=mcp__github__list,mcp__github__read"),
        "{args:?}"
    );
    assert!(has("--disallowedTools=mcp__github__push"), "{args:?}");
    let merge: Vec<_> = args.iter().filter(|a| a.contains("merge")).collect();
    assert_eq!(
        merge,
        [
            // One flag with the category asks: claude reads only its last --settings.
            r#"--settings={"permissions":{"ask":["mcp__*","Bash","WebFetch","WebSearch","mcp__github__merge"]},"sandbox":{"autoAllowBashIfSandboxed":false}}"#
        ]
    );
    assert_eq!(files_left(&d), 0);
}

#[test]
fn a_category_deny_stays_in_the_argv_next_to_a_tool_allow() {
    let d = dir("category-deny");
    let store = store(&d);
    let id = server(&store, "github", json!({}));
    store.set_mcp_tool_rule(&id, "list", Some("allow")).unwrap();
    store
        .set_permission("global", "", "mcp", Some("deny"))
        .unwrap();
    // claude lets a deny win over an allow.
    let args = turn(&d, &store);
    assert!(
        args.iter().any(|a| a == "--disallowedTools=mcp__*"),
        "{args:?}"
    );
    assert!(
        args.iter().any(|a| a == "--allowedTools=mcp__github__list"),
        "{args:?}"
    );
}

#[test]
fn a_codex_turn_notes_mcp_once_when_a_server_applies() {
    let d = dir("codex-note");
    let store = store(&d);
    let note = |store: &Arc<Store>| {
        let sid = drain(&d, store, "codex", Arc::new(FakeChatDriver::default()));
        let user = store.list_chat_messages(&sid).unwrap().remove(0);
        user.meta.unwrap()["unsupported"].clone()
    };
    assert_eq!(note(&store), json!([]));
    server(&store, "github", json!({}));
    assert_eq!(note(&store), json!(["mcp"]));
    store
        .set_permission("global", "", "mcp", Some("deny"))
        .unwrap();
    assert_eq!(note(&store), json!(["mcp"]));
}

// --- The approval hub -----------------------------------------------------------

const TOOL: &str = "mcp__github__push";

fn hub(category: &str, rule: &str) -> (Arc<Store>, Arc<ApprovalHub>, Session) {
    let store = Arc::new(Store::memory().unwrap());
    let id = server(&store, "github", json!({}));
    store.set_mcp_tool_rule(&id, "push", Some(rule)).unwrap();
    store
        .set_permission("global", "", "mcp", Some(category))
        .unwrap();
    // Short, so an ask nobody expects fails the test instead of blocking it.
    let hub = ApprovalHub::new(store.clone(), Arc::new(EventHub::new()))
        .with_timeout(Duration::from_secs(3));
    let s = json!({
        "id": "s1", "project": "demo", "slice": null, "role": "chat", "container": "",
        "worktree": "", "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    });
    (store, Arc::new(hub), serde_json::from_value(s).unwrap())
}

fn allowed(d: &Decision) -> bool {
    matches!(d, Decision::Allow { .. })
}

/// Runs `TOOL` in `mode`; the pending card must show, and allowing it runs the tool.
fn asks(hub: &Arc<ApprovalHub>, s: &Session, mode: &'static str) {
    let (h, s2) = (hub.clone(), s.clone());
    let waiting = std::thread::spawn(move || h.decide(&s2, TOOL, json!({}), mode));
    let deadline = Instant::now() + Duration::from_secs(2);
    let id = loop {
        if let Some(a) = hub.list(Some("pending"), Some("s1")).unwrap().first() {
            break a.id.clone();
        }
        assert!(Instant::now() < deadline, "no pending approval in {mode}");
        std::thread::sleep(Duration::from_millis(10));
    };
    hub.answer(&id, &Answer::new("allow", None)).unwrap();
    assert!(allowed(&waiting.join().unwrap()));
}

#[test]
fn a_tool_ask_shows_a_card_over_a_category_allow() {
    let (_, hub, s) = hub("allow", "ask");
    // Another tool of the same server follows the category.
    assert!(allowed(&hub.decide(
        &s,
        "mcp__github__list",
        json!({}),
        "auto_edit"
    )));
    asks(&hub, &s, "auto_edit");
}

/// M6-R56: Plan stays read-only, so no MCP allow skips the card there.
#[test]
fn a_tool_allow_asks_in_plan() {
    let (_, hub, s) = hub("ask", "allow");
    asks(&hub, &s, "plan");
}

#[test]
fn a_category_allow_asks_in_plan() {
    let (store, hub, s) = hub("allow", "allow");
    let id = store.list_mcp_servers().unwrap()[0].id.clone();
    store.set_mcp_tool_rule(&id, "push", None).unwrap();
    asks(&hub, &s, "plan");
}

#[test]
fn a_tool_deny_denies_in_every_mode() {
    let (_, hub, s) = hub("allow", "deny");
    for mode in ["plan", "ask", "auto_edit", "full"] {
        assert!(!allowed(&hub.decide(&s, TOOL, json!({}), mode)), "{mode}");
    }
}

#[test]
fn a_tool_allow_skips_a_category_ask_but_not_a_category_deny() {
    let (store, hub, s) = hub("ask", "allow");
    assert!(allowed(&hub.decide(&s, TOOL, json!({}), "ask")));
    store
        .set_permission("global", "", "mcp", Some("deny"))
        .unwrap();
    for mode in ["ask", "full"] {
        assert!(!allowed(&hub.decide(&s, TOOL, json!({}), mode)), "{mode}");
    }
}

/// `mcp__a___x` is tool `_x` of server `a` and tool `x` of server `a_`.
#[test]
fn an_ambiguous_tool_id_takes_the_strictest_rule() {
    let (store, hub, s) = hub("allow", "allow");
    for (name, tool, v) in [("a", "_x", "allow"), ("a_", "x", "deny")] {
        let id = server(&store, name, json!({}));
        store.set_mcp_tool_rule(&id, tool, Some(v)).unwrap();
    }
    assert!(!allowed(&hub.decide(
        &s,
        "mcp__a___x",
        json!({}),
        "auto_edit"
    )));
}

/// claude never asks the hub about a tool in `--allowedTools`, so an ambiguous
/// id must not be listed there while the other server's rule is stricter.
#[test]
fn an_ambiguous_tool_id_is_not_allowed_in_the_argv() {
    let d = dir("ambiguous");
    let store = store(&d);
    for (name, tool, v) in [("a", "_x", "ask"), ("a_", "x", "allow")] {
        let id = server(&store, name, json!({}));
        store.set_mcp_tool_rule(&id, tool, Some(v)).unwrap();
    }
    let launch = prepare_turn(&store, &ctx("claude", SessionRole::Chat)).unwrap();
    let rules = launch.args[3..].concat();
    assert!(!rules.contains("--allowedTools"), "{rules}");
    assert!(rules.contains(r#"{"ask":["mcp__a___x""#), "{rules}");
}

/// An allow in claude's own settings would skip the hub; an ask rule beats it. In
/// Plan claude also runs what a server calls read-only, so every tool gets one.
#[test]
fn a_tool_ask_is_an_ask_rule_and_plan_asks_for_every_tool() {
    let d = dir("ask-rule");
    let store = store(&d);
    let id = server(&store, "github", json!({}));
    for (tool, v) in [("list", "allow"), ("merge", "ask"), ("push", "deny")] {
        store.set_mcp_tool_rule(&id, tool, Some(v)).unwrap();
    }
    let rules = |mode| {
        let c = TurnCtx {
            mode,
            ..ctx("claude", SessionRole::Chat)
        };
        prepare_turn(&store, &c).unwrap().args[3..].to_vec()
    };
    let deny = "--disallowedTools=mcp__github__push";
    assert_eq!(
        rules("auto_edit"),
        [
            deny,
            "--allowedTools=mcp__github__list",
            r#"--settings={"permissions":{"ask":["mcp__github__merge"]}}"#,
        ]
    );
    assert_eq!(
        rules("plan"),
        [
            deny,
            r#"--settings={"permissions":{"ask":["mcp__github__*"]}}"#,
        ]
    );
}
