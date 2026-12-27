//! M6 S3b: the hive permission mode becomes each CLI's native flags on the launch line.

use hived::chat::{ChatDriver, CliChatDriver, CliSession, FakeChatDriver, SendPromptRequest, TurnOpts};
use hived::cli_perms::{LaunchPerms, launch_args, turn_categories};
use hived::permissions::Effective;
use hived::store::{Session, SessionRole, Store};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
mod common;
use common::serve;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn cats(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(c, v)| (c.to_string(), v.to_string()))
        .collect()
}

fn defaults() -> BTreeMap<String, String> {
    cats(&[
        ("read", "allow"),
        ("edit", "allow"),
        ("shell", "ask"),
        ("web", "ask"),
        ("mcp", "ask"),
    ])
}

fn args(p: &LaunchPerms) -> Vec<&str> {
    p.args.iter().map(String::as_str).collect()
}

#[test]
fn claude_modes_map_to_permission_mode() {
    let none = cats(&[]);
    for (mode, native) in [
        ("plan", "plan"),
        ("ask", "manual"),
        ("auto_edit", "acceptEdits"),
        ("full", "acceptEdits"),
    ] {
        let p = launch_args("claude", mode, &none);
        assert_eq!(args(&p), ["--permission-mode", native], "{mode}");
        assert_eq!(p.enforced, [mode]);
        assert!(p.unsupported.is_empty(), "{mode}: {:?}", p.unsupported);
    }
    // Never the bypass mode: hived runs as root (M6-R13).
    for mode in ["plan", "ask", "auto_edit", "full"] {
        let p = launch_args("claude", mode, &defaults());
        assert!(
            !p.args
                .iter()
                .any(|a| a.contains("bypass") || a.contains("dangerously"))
        );
    }
}

#[test]
fn claude_categories_map_to_tool_lists() {
    let p = launch_args(
        "claude",
        "auto_edit",
        &cats(&[
            ("edit", "deny"),
            ("shell", "deny"),
            ("web", "allow"),
            ("mcp", "deny"),
        ]),
    );
    assert_eq!(
        args(&p),
        [
            "--permission-mode",
            "acceptEdits",
            "--disallowedTools=Edit,Write,MultiEdit,NotebookEdit,mcp__*,Bash",
            "--allowedTools=WebFetch,WebSearch",
        ]
    );
    assert_eq!(p.enforced, ["auto_edit", "edit", "mcp", "shell", "web"]);
    assert!(p.unsupported.is_empty());

    // Read has no tool list: a deny on it is not enforced.
    let p = launch_args("claude", "auto_edit", &cats(&[("read", "deny")]));
    assert_eq!(p.unsupported, ["read"]);
}

#[test]
fn claude_plan_mode_allows_no_extra_tools() {
    let p = launch_args(
        "claude",
        "plan",
        &cats(&[("edit", "allow"), ("shell", "allow")]),
    );
    assert_eq!(args(&p), ["--permission-mode", "plan"]);
}

fn effective(pairs: &[(&str, &str, &str)]) -> BTreeMap<String, Effective> {
    pairs
        .iter()
        .map(|(c, v, scope)| {
            let e = Effective {
                value: v.to_string(),
                source_scope: scope.to_string(),
            };
            (c.to_string(), e)
        })
        .collect()
}

#[test]
fn ask_mode_ignores_an_allow_that_only_comes_from_the_defaults() {
    // M6-R21: the built-in edit=allow does not stop Ask from asking.
    let resolved = effective(&[("edit", "allow", "default"), ("shell", "ask", "default")]);
    let p = launch_args("claude", "ask", &turn_categories("ask", resolved.clone()));
    assert_eq!(
        args(&p),
        [
            "--permission-mode",
            "manual",
            r#"--settings={"permissions":{"ask":["Edit","Write","MultiEdit","NotebookEdit","Bash"]},"sandbox":{"autoAllowBashIfSandboxed":false}}"#,
        ]
    );
    // Other modes keep the default allow.
    let p = launch_args(
        "claude",
        "auto_edit",
        &turn_categories("auto_edit", resolved),
    );
    assert!(args(&p).contains(&"--allowedTools=Edit,Write,MultiEdit,NotebookEdit"));
}

#[test]
fn ask_mode_keeps_an_allow_rule_the_user_set() {
    let resolved = effective(&[("edit", "allow", "project"), ("shell", "ask", "default")]);
    let p = launch_args("claude", "ask", &turn_categories("ask", resolved));
    assert_eq!(
        args(&p),
        [
            "--permission-mode",
            "manual",
            "--allowedTools=Edit,Write,MultiEdit,NotebookEdit",
            r#"--settings={"permissions":{"ask":["Bash"]},"sandbox":{"autoAllowBashIfSandboxed":false}}"#,
        ]
    );
}

#[test]
fn each_claude_category_on_ask_becomes_an_ask_rule_in_every_mode() {
    // M6-R58: an ask rule outranks an allow in claude's own settings.
    let asks = [
        ("edit", r#""Edit","Write","MultiEdit","NotebookEdit""#),
        ("shell", r#""Bash""#),
        ("web", r#""WebFetch","WebSearch""#),
        ("mcp", r#""mcp__*""#),
    ];
    for mode in ["plan", "ask", "auto_edit", "full"] {
        for (category, tools) in asks {
            let p = launch_args("claude", mode, &cats(&[(category, "ask")]));
            // claude's sandbox would run Bash without asking, also under an ask rule.
            let sandbox = match category {
                "shell" => r#","sandbox":{"autoAllowBashIfSandboxed":false}"#,
                _ => "",
            };
            let want = format!(r#"--settings={{"permissions":{{"ask":[{tools}]}}{sandbox}}}"#);
            assert_eq!(args(&p)[2..], [want.as_str()], "{mode} {category}");
        }
    }
    // Claude has no tool list for read; the other CLIs cannot ask.
    let read = cats(&[("read", "ask")]);
    assert_eq!(launch_args("claude", "ask", &read).args.len(), 2);
    for cli in ["codex", "pi", "agy"] {
        let with = launch_args(cli, "auto_edit", &defaults());
        assert_eq!(with, launch_args(cli, "auto_edit", &cats(&[])), "{cli}");
    }
}

#[test]
fn an_mcp_deny_counts_as_enforced_and_adds_no_flag_outside_claude_and_agy() {
    // M6-R63: the turn's MCP flags hold it for codex and pi; M6-R199 gives agy mcp(*).
    for cli in ["codex", "pi"] {
        let p = launch_args(cli, "full", &cats(&[("mcp", "deny")]));
        assert_eq!(p.args, launch_args(cli, "full", &cats(&[])).args, "{cli}");
        assert_eq!(p.enforced, ["full", "mcp"], "{cli}");
        assert!(p.unsupported.is_empty(), "{cli}");
    }
    let p = launch_args("agy", "full", &cats(&[("mcp", "deny")]));
    assert_eq!(
        args(&p),
        [
            "--dangerously-skip-permissions",
            r#"--settings={"permissions":{"deny":["mcp(*)"]}}"#,
        ]
    );
    assert_eq!(p.enforced, ["full", "mcp"]);
    assert!(p.unsupported.is_empty());
}

#[test]
fn codex_modes_map_to_sandbox_and_ask_is_unsupported() {
    let none = cats(&[]);
    let cases: [(&str, &[&str]); 4] = [
        ("plan", &["--sandbox", "read-only"]),
        ("auto_edit", &["--sandbox", "workspace-write"]),
        ("full", &["--dangerously-bypass-approvals-and-sandbox"]),
        ("ask", &["--sandbox", "read-only"]),
    ];
    for (mode, want) in cases {
        let p = launch_args("codex", mode, &none);
        assert_eq!(args(&p), want, "{mode}");
    }
    assert_eq!(launch_args("codex", "ask", &none).unsupported, ["ask"]);
    assert!(launch_args("codex", "plan", &none).unsupported.is_empty());
    // codex exec has no per-tool switch: a deny is listed, not enforced.
    let p = launch_args(
        "codex",
        "auto_edit",
        &cats(&[("shell", "deny"), ("web", "ask")]),
    );
    assert_eq!(p.unsupported, ["shell"]);
}

#[test]
fn pi_maps_plan_and_denies_to_tool_lists() {
    let none = cats(&[]);
    assert_eq!(
        args(&launch_args("pi", "plan", &none)),
        ["--tools", "read,grep,find,ls", "--no-mcp"]
    );
    assert!(launch_args("pi", "auto_edit", &none).args.is_empty());
    assert!(launch_args("pi", "full", &none).args.is_empty());
    let ask = launch_args("pi", "ask", &none);
    assert!(ask.args.is_empty());
    assert_eq!(ask.unsupported, ["ask"]);

    let p = launch_args("pi", "auto_edit", &cats(&[("shell", "deny")]));
    assert_eq!(args(&p), ["--exclude-tools", "bash"]);
    let p = launch_args("pi", "auto_edit", &cats(&[("edit", "deny")]));
    assert_eq!(args(&p), ["--exclude-tools", "edit,write"]);
    let p = launch_args(
        "pi",
        "full",
        &cats(&[("edit", "deny"), ("shell", "deny"), ("web", "deny")]),
    );
    assert_eq!(args(&p), ["--exclude-tools", "edit,write,bash"]);
    assert_eq!(p.enforced, ["full", "edit", "shell"]);
    assert_eq!(p.unsupported, ["web"]);
}

#[test]
fn agy_enforces_every_mode_but_ask() {
    // The flags are in tests/agy_modes.rs.
    for mode in ["plan", "auto_edit", "full"] {
        let p = launch_args("agy", mode, &cats(&[("shell", "deny")]));
        assert_eq!(p.enforced, [mode, "shell"]);
        assert!(p.unsupported.is_empty(), "{mode}");
    }
    let ask = launch_args("agy", "ask", &cats(&[]));
    assert_eq!(ask.unsupported, ["ask"]);
    assert_eq!(ask.args, launch_args("agy", "plan", &cats(&[])).args);
}

#[test]
fn an_unknown_mode_falls_back_to_auto_edit() {
    let p = launch_args("codex", "yolo", &cats(&[]));
    assert_eq!(args(&p), ["--sandbox", "workspace-write"]);
    assert_eq!(p.enforced, ["auto_edit"]);
}

// --- The driver puts the args on the launch line ---------------------------------

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Stand-in CLIs and `incus` that print their argv, one per line, as the reply.
fn fake_bin() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("hived-perms-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["codex", "pi", "incus"] {
            script(
                &dir.join(name),
                "for a in \"$@\"; do printf '%s\\n' \"$a\"; done",
            );
        }
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
        // SAFETY: set once, before any test here launches a process.
        unsafe { std::env::set_var("PATH", path) };
        dir
    })
}

fn session(role: SessionRole, container: &str) -> Session {
    serde_json::from_value(json!({
        "id": "s", "project": "acme", "slice": "s7", "role": role.as_str(),
        "container": container, "worktree": "", "command": [], "status": "idle",
        "stop_reason": null, "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

fn plan_opts() -> TurnOpts {
    TurnOpts {
        permission_mode: Some("plan".into()),
        permissions: cats(&[("shell", "deny")]),
        ..TurnOpts::default()
    }
}

#[test]
fn a_host_turn_launches_with_the_mode_flags_before_the_prompt() {
    fake_bin();
    let out = CliChatDriver::default().run_turn(
        &session(SessionRole::Chat, ""),
        "write a file",
        "pi",
        &plan_opts(),
        &mut |_| {},
    );
    let argv: Vec<&str> = out.assistant_text.lines().collect();
    assert_eq!(
        argv,
        [
            "-p",
            "--tools",
            "read,grep,find,ls",
            "--no-mcp",
            "--exclude-tools",
            "bash",
            "write a file"
        ]
    );
}

#[test]
fn a_container_turn_launches_with_the_mode_flags_before_the_prompt() {
    let dir = fake_bin();
    let store = Arc::new(Store::open(&dir.join("hived.db")).unwrap());
    let driver = CliChatDriver::new("hive").with_policy(store);
    let out = driver.run_turn(
        &session(SessionRole::Worker, "acme-worker-s7"),
        "write a file",
        "codex",
        &plan_opts(),
        &mut |_| {},
    );
    let argv: Vec<&str> = out.assistant_text.lines().collect();
    assert_eq!(argv[..3], ["--project", "hive", "exec"]);
    let cli = argv.iter().position(|a| *a == "codex").unwrap();
    assert_eq!(
        argv[cli..],
        [
            "codex",
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "write a file"
        ]
    );
}

#[test]
fn a_codex_turn_runs_in_a_plain_folder_with_the_flags_of_its_mode() {
    // M6-R172: the flag stands before `resume`, and the sandbox stays as it is.
    fake_bin();
    for (mode, sandbox) in [
        ("plan", &["--sandbox", "read-only"][..]),
        ("ask", &["--sandbox", "read-only"]),
        ("auto_edit", &["--sandbox", "workspace-write"]),
        ("full", &["--dangerously-bypass-approvals-and-sandbox"]),
    ] {
        for target in [CliSession::Unnamed, CliSession::Resume("id-1".into())] {
            let resume = matches!(target, CliSession::Resume(_));
            let opts = TurnOpts {
                permission_mode: Some(mode.into()),
                cli_session: target,
                ..TurnOpts::default()
            };
            let chat = session(SessionRole::Chat, "");
            let out = CliChatDriver::default().run_turn(&chat, "hi", "codex", &opts, &mut |_| {});
            let mut want = vec!["exec", "--json", "--skip-git-repo-check"];
            want.extend(sandbox);
            want.extend(if resume { &["resume", "id-1", "hi"][..] } else { &["hi"] });
            assert_eq!(out.assistant_text.lines().collect::<Vec<_>>(), want, "{mode}");
        }
    }
}

// --- The mode sticks on the session and lands in the turn's meta ------------------

fn chat_session(sup: &Supervisor) -> String {
    sup.start_session(StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: String::new(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some("codex".into()),
        model: None,
        effort: None,
        permission_mode: None,
    })
    .unwrap()
    .id
}

fn prompt(text: &str, mode: Option<&str>) -> SendPromptRequest {
    SendPromptRequest {
        prompt: text.into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: mode.map(str::to_string),
    }
}

#[test]
fn the_mode_sticks_on_the_session_and_is_recorded_per_turn() {
    let fake = Arc::new(FakeChatDriver::default());
    let sup = common::supervisor(Some(fake.clone()));
    let sid = chat_session(&sup);

    sup.submit_prompt(&sid, &prompt("look around", Some("ask")))
        .unwrap();
    sup.drain_session_queue(&sid).unwrap();
    let s = sup.store.get_session(&sid).unwrap().unwrap();
    assert_eq!(s.permission_mode.as_deref(), Some("ask"));

    // The next prompt without a mode keeps the session's.
    sup.submit_prompt(&sid, &prompt("and again", None)).unwrap();
    sup.drain_session_queue(&sid).unwrap();
    let modes: Vec<Option<String>> = fake.calls_snapshot().into_iter().map(|c| c.4).collect();
    assert_eq!(modes, [Some("ask".to_string()), Some("ask".to_string())]);

    let users: Vec<Value> = sup
        .store
        .list_chat_messages(&sid)
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == "user")
        .map(|m| m.meta.unwrap())
        .collect();
    assert_eq!(users[0]["permission_mode"], "ask");
    assert_eq!(users[0]["unsupported"], json!(["ask"]));
    assert_eq!(users[1]["permission_mode"], "ask");
}

#[test]
fn a_new_session_defaults_to_auto_edit_and_a_bad_mode_is_refused() {
    let fake = Arc::new(FakeChatDriver::default());
    let sup = common::supervisor(Some(fake.clone()));
    let sid = chat_session(&sup);
    assert!(sup.submit_prompt(&sid, &prompt("x", Some("yolo"))).is_err());

    sup.submit_prompt(&sid, &prompt("x", None)).unwrap();
    sup.drain_session_queue(&sid).unwrap();
    let user = sup.store.list_chat_messages(&sid).unwrap()[0].clone();
    assert_eq!(user.meta.unwrap()["permission_mode"], "auto_edit");
    assert_eq!(fake.calls_snapshot()[0].4.as_deref(), Some("auto_edit"));
}

#[test]
fn a_session_mode_survives_a_reopened_store() {
    let path = std::env::temp_dir().join(format!("hived-perms-db-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Store::open(&path).unwrap();
    let s = session(SessionRole::Chat, "");
    store.insert_session(&s).unwrap();
    store
        .update_session_runtime_opts("s", None, None, None, Some("plan"), None)
        .unwrap();
    drop(store);
    let store = Store::open(&path).unwrap();
    let got = store.get_session("s").unwrap().unwrap();
    assert_eq!(got.permission_mode.as_deref(), Some("plan"));
}

#[test]
fn a_database_from_before_the_mode_columns_gains_them() {
    let path = std::env::temp_dir().join(format!("hived-perms-old-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Store::open(&path).unwrap();
    store
        .insert_session(&session(SessionRole::Chat, ""))
        .unwrap();
    store.list_queued_prompts("s").unwrap();
    drop(store);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "ALTER TABLE sessions DROP COLUMN permission_mode;
             ALTER TABLE prompt_queue DROP COLUMN permission_mode;",
        )
        .unwrap();

    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.get_session("s").unwrap().unwrap().permission_mode,
        None
    );
    let q = store
        .enqueue_prompt("s", &prompt("x", Some("plan")))
        .unwrap();
    assert_eq!(q.permission_mode.as_deref(), Some("plan"));
}

#[test]
fn a_turn_does_not_run_when_its_permissions_cannot_be_read() {
    let path = std::env::temp_dir().join(format!("hived-perms-fail-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Arc::new(Store::open(&path).unwrap());
    store.list_permissions("global", "").unwrap();
    let fake = Arc::new(FakeChatDriver::default());
    let sup = Supervisor::new(
        store,
        Arc::new(hived::incus::FakeRuntime::default()),
        hived::supervisor::RestartPolicy::default(),
    )
    .with_chat_driver(fake.clone());
    let sid = chat_session(&sup);
    sup.submit_prompt(&sid, &prompt("rm -rf it", None)).unwrap();
    // The rules table becomes unreadable: a deny rule could hide in it.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE permission_rules; CREATE TABLE permission_rules (x TEXT);")
        .unwrap();

    assert!(sup.drain_session_queue(&sid).is_err());
    assert!(
        fake.calls_snapshot().is_empty(),
        "the CLI ran without its deny rules"
    );
}

// --- GET /api/clis/permissions ------------------------------------------------------

async fn get(addr: std::net::SocketAddr, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_api_lists_what_each_cli_enforces() {
    let addr = serve(common::supervisor(None)).await;
    let (code, body) = get(addr, "/api/clis/permissions").await;
    assert_eq!(code, 200, "{body}");
    let clis = &body["clis"];
    assert_eq!(body["default_mode"], "auto_edit");
    assert_eq!(clis["claude"]["modes"]["unsupported"], json!([]));
    assert_eq!(
        clis["claude"]["categories"]["enforced"],
        json!(["edit", "shell", "web", "mcp"])
    );
    for cli in ["codex", "pi", "agy"] {
        assert_eq!(clis[cli]["modes"]["unsupported"], json!(["ask"]), "{cli}");
    }
    for cli in ["pi", "agy"] {
        let enforced = &clis[cli]["categories"]["enforced"];
        assert_eq!(*enforced, json!(["edit", "shell", "mcp"]), "{cli}");
    }
    assert_eq!(clis["codex"]["categories"]["enforced"], json!(["mcp"]));
}
