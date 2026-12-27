//! M6-R131: a Director scan through the real CLI driver, against stand-in CLIs that
//! record their argv and their working folder.

use axum::{Json, extract::State};
use hived::chat::{ChatDriver, CliChatDriver, TurnOpts};
use hived::director::runner::{Outcome, PROJECT, Runner};
use hived::providers::usage::{UsageEntry, UsageStatus, UsageWindow};
use hived::providers::usage_policy::{apply, put_policy};
use hived::store::{Session, SessionRole, unix_now};
use hived::supervisor::StartSessionRequest;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
mod common;
use common::supervisor_with_config;

const TOOLS: [&str; 19] = [
    "shell_tool",
    "unified_exec",
    "view_image",
    "apps",
    "plugins",
    "multi_agent",
    "multi_agent_v2",
    "image_generation",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "computer_use",
    "hooks",
    "goals",
    "sleep_tool",
    "code_mode_host",
    "skill_mcp_dependency_install",
    "remote_plugin",
    "tool_suggest",
];

/// Records the turn in `<name>.args`, `.cwd`, `.ls` and `.stdin`. Like the real codex,
/// the stand-in refuses a folder outside a git repo unless a flag allows it.
fn stand_in(dir: &Path, name: &str) {
    let rec = dir.join(name);
    let body = format!(
        r#"#!/bin/sh
for a in "$@"; do printf '%s\n' "$a"; done > {rec}.args
pwd > {rec}.cwd
ls -A > {rec}.ls
readlink /proc/self/fd/0 > {rec}.stdin 2>/dev/null || true
if [ {name} = codex ]; then
  case " $* " in
    *" --skip-git-repo-check "*) ;;
    *) echo "Not inside a trusted directory" >&2; exit 1 ;;
  esac
fi
echo '{{"proposals": []}}'
"#,
        rec = rec.display()
    );
    std::fs::write(&rec, body).unwrap();
    std::fs::set_permissions(&rec, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Ran {
    args: Vec<String>,
    cwd: PathBuf,
    files: String,
    stdin: String,
}

fn ran(dir: &Path, name: &str) -> Ran {
    let read = |ext: &str| std::fs::read_to_string(dir.join(format!("{name}.{ext}"))).unwrap();
    Ran {
        args: read("args").lines().map(str::to_string).collect(),
        cwd: read("cwd").trim().into(),
        files: read("ls"),
        stdin: read("stdin").trim().into(),
    }
}

impl Ran {
    fn has(&self, want: &[&str]) -> bool {
        self.args.windows(want.len()).any(|w| w == want)
    }
}

/// A daemon with these Director settings. `low_cli` is a CLI whose usage is low.
/// The user writes 20 messages, then the Director wakes once.
fn scan(config: Value, low_cli: Option<&str>) -> Option<Outcome> {
    let sup = supervisor_with_config(Arc::new(CliChatDriver::default()), &config);
    // A registered MCP server exercises prepare_no_mcp on every CLI, including codex
    // dropping `-c mcp_servers.srv.enabled=false` when `--ignore-user-config` is set.
    let srv = serde_json::from_value(json!({
        "name": "srv", "transport": "stdio", "command": "echo", "args": [],
        "availability": {"roles": ["chat"], "clis": ["claude", "codex", "pi"]}
    }))
    .unwrap();
    sup.store.create_mcp_server(&srv).unwrap();
    if let Some(cli) = low_cli {
        let input = json!({"action": "pause", "threshold_pct": 10});
        let input = serde_json::from_value(input).unwrap();
        let put = put_policy(State(sup.clone()), axum::extract::Path(cli.into()), Json(input));
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert_eq!(rt.block_on(put).status(), 200);
        apply(&sup, &[low(cli)]);
    }
    let chat = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: String::new(),
        command: Vec::new(),
        env: Default::default(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    let sid = &sup.start_session(chat).unwrap().id;
    for i in 0..20 {
        let turn = sup.store.next_turn_number(sid).unwrap();
        let text = format!("always do {i}");
        sup.store.append_chat_message(sid, turn, "user", "user", &text, None).unwrap();
    }
    Runner::new(sup.clone()).poll(unix_now())
}

fn director(worktree: &str) -> Session {
    serde_json::from_value(json!({
        "id": "d", "project": PROJECT, "slice": null, "role": "chat", "container": "",
        "worktree": worktree, "command": [], "status": "idle", "stop_reason": null,
        "restart_count": 0, "created_at": 0, "updated_at": 0
    }))
    .unwrap()
}

// One test: it sets PATH, so no other thread may read the environment.
#[test]
fn scans_run_without_tools_in_an_empty_folder() {
    let dir = std::env::temp_dir().join(format!("hived-scan-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["claude", "codex", "pi", "agy"] {
        stand_in(&dir, name);
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // SAFETY: this binary runs a single test and no thread of it runs yet.
    unsafe { std::env::set_var("PATH", path) };

    // The CLI may not start in a folder of Hive or the user when its own is missing.
    for worktree in ["", "/nonexistent/scan"] {
        let out = CliChatDriver::default().run_turn(
            &director(worktree), "scan", "claude", &TurnOpts::default(), &mut |_| {},
        );
        assert_eq!(out.exit_code, 126, "{}", out.assistant_text);
    }
    assert!(!dir.join("claude.args").exists(), "nothing started");

    for cli in ["claude", "codex", "pi"] {
        assert_eq!(scan(json!({"mode": "learning", "cli": cli}), None), Some(Outcome::Scanned(0)), "{cli}");
        let r = ran(&dir, cli);
        assert_eq!(r.files, "", "{cli} starts in an empty folder");
        assert_ne!(r.cwd, std::env::current_dir().unwrap());
        assert!(!r.cwd.exists(), "{cli}: the folder is removed after");
    }

    let claude = ran(&dir, "claude");
    assert!(claude.has(&["--tools="]), "{:?}", claude.args);
    assert!(claude.has(&["--safe-mode"]), "{:?}", claude.args);
    assert!(claude.has(&["--no-chrome"]), "{:?}", claude.args);
    assert!(claude.has(&["--no-session-persistence"]), "{:?}", claude.args);
    assert!(claude.has(&["--strict-mcp-config"]), "{:?}", claude.args);
    // Even without prepare_no_mcp, scan_args must never let claude load user MCP servers.
    let claude_empty = hived::cli_perms::scan_args("claude", &[]).unwrap();
    assert!(claude_empty.iter().any(|a| a == "--strict-mcp-config"), "{claude_empty:?}");

    let pi = ran(&dir, "pi");
    assert!(pi.has(&["--no-tools", "--no-mcp"]), "{:?}", pi.args);
    for flag in [
        "--no-extensions",
        "--no-skills",
        "--no-prompt-templates",
        "--no-context-files",
        "--no-session",
        "--offline",
    ] {
        assert!(pi.has(&[flag]), "{flag}: {:?}", pi.args);
    }
    // An allowlist would win over --no-tools.
    assert!(!pi.has(&["--tools"]), "{:?}", pi.args);
    assert_eq!(pi.stdin, "/dev/null", "pi scan stdin must be null");

    check_codex(&ran(&dir, "codex"));

    // codex as the fallback of a paused claude gets the same flags.
    std::fs::write(dir.join("codex.args"), "").unwrap();
    let config = json!({"mode": "learning", "cli": "claude", "fallback_cli": "codex"});
    assert_eq!(scan(config, Some("claude")), Some(Outcome::Scanned(0)));
    check_codex(&ran(&dir, "codex"));

    // agy has no flag that takes its tools away: the driver itself refuses it.
    let here = dir.display().to_string();
    let out = CliChatDriver::default().run_turn(
        &director(&here), "scan", "agy", &TurnOpts::default(), &mut |_| {},
    );
    assert_eq!(out.exit_code, 126, "{}", out.assistant_text);
    assert!(!dir.join("agy.args").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn check_codex(r: &Ran) {
    assert_eq!(r.args[..2], ["exec", "--json"]);
    assert_eq!(r.stdin, "/dev/null", "codex scan stdin must be null");
    // Without it codex exits outside a git repo.
    assert!(r.has(&["--skip-git-repo-check"]), "{:?}", r.args);
    // The user's own config may start MCP servers.
    assert!(r.has(&["--ignore-user-config"]), "{:?}", r.args);
    assert!(r.has(&["--ignore-rules"]), "{:?}", r.args);
    assert!(r.has(&["--ephemeral"]), "{:?}", r.args);
    assert!(r.has(&["--no-subagents"]), "{:?}", r.args);
    for t in TOOLS {
        assert!(r.has(&["--disable", t]), "{t}: {:?}", r.args);
    }
    assert!(r.has(&["-c", "web_search=\"disabled\""]), "{:?}", r.args);
    // apply_patch has no switch: this profile lets it read and write nothing.
    assert!(r.has(&["-c", "permissions.scan.filesystem={\":root\"=\"none\"}"]), "{:?}", r.args);
    assert!(r.has(&["-c", "default_permissions=\"scan\""]), "{:?}", r.args);
    // --sandbox would replace the profile.
    assert!(!r.has(&["--sandbox"]), "{:?}", r.args);
    // codex stops on a server it does not know from its config.
    assert!(!r.args.iter().any(|a| a.starts_with("mcp_servers.")), "{:?}", r.args);
}

fn low(cli: &str) -> UsageEntry {
    UsageEntry {
        cli: cli.into(),
        status: UsageStatus::Ok,
        reason: None,
        windows: vec![UsageWindow {
            id: "five_hour".into(),
            name: "session".into(),
            used_pct: 99,
            remaining_pct: 1,
            resets_at: None,
            alert_only: false,
            group: None,
        }],
        refreshed_at: Some(unix_now()),
        stale: false,
        failed: false,
    }
}
