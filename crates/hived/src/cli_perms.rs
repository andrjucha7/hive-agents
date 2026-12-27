//! The hive permission mode and categories as each CLI's own launch flags (M6 S3b).
//! What a CLI cannot enforce is listed, never silently dropped.

use crate::permissions::Effective;
use axum::Json;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Plan, Ask, Auto-edit, Full access.
pub const MODES: [&str; 4] = ["plan", "ask", "auto_edit", "full"];
pub const DEFAULT_MODE: &str = "auto_edit";
const CLIS: [&str; 4] = ["claude", "codex", "pi", "agy"];

/// The flags for one turn, and which mode and categories they do and do not enforce.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LaunchPerms {
    pub args: Vec<String>,
    pub enforced: Vec<String>,
    pub unsupported: Vec<String>,
}

impl LaunchPerms {
    /// Adds the turn's MCP flags. claude and agy read only their last `--settings`, so the
    /// rules of both sides go in one flag.
    pub fn add_mcp_args(&mut self, extra: &[String]) {
        for a in extra {
            let ours = self.args.iter_mut().find(|o| o.starts_with(SETTINGS));
            match (ours, settings_of(a)) {
                (Some(o), Some(more)) => {
                    let mut all = settings_of(o).unwrap_or_default();
                    merge(&mut all, more);
                    *o = format!("{SETTINGS}{all}");
                }
                _ => self.args.push(a.clone()),
            }
        }
    }

    /// Puts the user's saved agy deny rules first in the deny list of the turn: its
    /// `--settings` replace them.
    pub fn keep_agy_denies(&mut self) -> Result<(), String> {
        for a in &mut self.args {
            let Some(ours) = settings_of(a).filter(|v| v["permissions"].is_object()) else {
                continue;
            };
            let saved = crate::mcp::adapters_cfg::saved_agy_denies()?;
            if !saved.is_empty() {
                let mut all = json!({"permissions": {"deny": saved}});
                merge(&mut all, ours);
                *a = format!("{SETTINGS}{all}");
            }
        }
        Ok(())
    }
}

const SETTINGS: &str = "--settings=";

fn settings_of(flag: &str) -> Option<Value> {
    serde_json::from_str(flag.strip_prefix(SETTINGS)?).ok()
}

/// Adds `more` to `to`: objects by key, and lists without doubles.
fn merge(to: &mut Value, more: Value) {
    match (to, more) {
        (Value::Object(to), Value::Object(more)) => {
            for (k, v) in more {
                merge(to.entry(k).or_insert(Value::Null), v);
            }
        }
        (Value::Array(to), Value::Array(more)) => {
            for v in more {
                if !to.contains(&v) {
                    to.push(v);
                }
            }
        }
        (to, more) => *to = more,
    }
}

/// The claude flag that asks for `tools`. An ask rule outranks every allow, also one
/// in the user's own claude settings (M6-R58). Only claude's sandbox may still run
/// Bash without asking, so that is turned off with it.
fn ask_flag(tools: &[&str]) -> String {
    let mut settings = json!({"permissions": {"ask": tools}});
    if tools.contains(&"Bash") {
        settings["sandbox"] = json!({"autoAllowBashIfSandboxed": false});
    }
    format!("{SETTINGS}{settings}")
}

/// What `cli` enforces: its modes and the categories whose deny holds. Outside claude
/// and agy the turn's MCP flags hold an `mcp` deny, not the ones made here (M6-R63;
/// M6-R199 gives agy `mcp(*)` here so every server is blocked).
fn caps(cli: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match cli {
        "claude" => (&MODES, &["edit", "shell", "web", "mcp"]),
        "codex" => (&["plan", "auto_edit", "full"], &["mcp"]),
        "pi" => (&["plan", "auto_edit", "full"], &["edit", "shell", "mcp"]),
        // agy cannot ask in a chat, and it searches the web whatever its rules say.
        _ => (&["plan", "auto_edit", "full"], &["edit", "shell", "mcp"]),
    }
}

/// Claude's tool names per category.
fn claude_tools(category: &str) -> &'static [&'static str] {
    match category {
        "edit" => &["Edit", "Write", "MultiEdit", "NotebookEdit"],
        "shell" => &["Bash"],
        "web" => &["WebFetch", "WebSearch"],
        "mcp" => &["mcp__*"],
        _ => &[],
    }
}

/// Pi's tool names per category.
fn pi_tools(category: &str) -> &'static [&'static str] {
    match category {
        "edit" => &["edit", "write"],
        "shell" => &["bash"],
        _ => &[],
    }
}

/// agy's permission rules per category. `write_file` holds for every tool that writes a
/// file, `command` for the shell, its background tasks and workflow scripts, and `mcp`
/// for every MCP server (M6-R199).
fn agy_rules(category: &str) -> &'static [&'static str] {
    match category {
        "edit" => &["write_file(*)"],
        "shell" => &["command(*)"],
        "mcp" => &["mcp(*)"],
        _ => &[],
    }
}

/// The launch flags of `cli` for `mode` and the resolved category values.
/// An unknown mode counts as the default.
pub fn launch_args(cli: &str, mode: &str, resolved: &BTreeMap<String, String>) -> LaunchPerms {
    let mode = if MODES.contains(&mode) {
        mode
    } else {
        DEFAULT_MODE
    };
    let (modes, categories) = caps(cli);
    let mut p = LaunchPerms::default();
    let mut add = |a: &[&str]| p.args.extend(a.iter().map(|s| s.to_string()));
    match (cli, mode) {
        ("claude", "plan") => add(&["--permission-mode", "plan"]),
        ("claude", "ask") => add(&["--permission-mode", "manual"]),
        // Full access: hived allows every ask; claude refuses bypass as root (M6-R13).
        ("claude", _) => add(&["--permission-mode", "acceptEdits"]),
        ("codex", "auto_edit") => add(&["--sandbox", "workspace-write"]),
        ("codex", "full") => add(&["--dangerously-bypass-approvals-and-sandbox"]),
        // codex exec never asks: Ask falls back to read-only.
        ("codex", _) => add(&["--sandbox", "read-only"]),
        // `--tools` keeps MCP tools; Plan must not act through them.
        ("pi", "plan") => add(&["--tools", "read,grep,find,ls", "--no-mcp"]),
        // agy's own plan mode writes a file when the prompt insists: deny rules hold it.
        // Ask falls back to it (M6-R198).
        ("agy", "plan" | "ask") => add(&["--mode", "plan"]),
        ("agy", "auto_edit") => add(&["--mode", "accept-edits"]),
        ("agy", "full") => add(&["--dangerously-skip-permissions"]),
        _ => {}
    }
    let list = if modes.contains(&mode) {
        &mut p.enforced
    } else {
        &mut p.unsupported
    };
    list.push(mode.to_string());

    let (mut deny, mut allow, mut ask) = (Vec::<&str>::new(), Vec::new(), Vec::new());
    if cli == "agy" && matches!(mode, "plan" | "ask") {
        deny.extend(["write_file(*)", "command(*)", "mcp(*)"]);
    }
    for (category, value) in resolved {
        let tools = match cli {
            "claude" => claude_tools(category),
            "pi" => pi_tools(category),
            "agy" => agy_rules(category),
            _ => &[],
        };
        // Plan stays read-only: no category widens it.
        if value == "allow" && cli == "claude" && mode != "plan" && !tools.is_empty() {
            allow.extend_from_slice(tools);
            p.enforced.push(category.clone());
        } else if value == "deny" && categories.contains(&category.as_str()) {
            deny.extend_from_slice(tools);
            p.enforced.push(category.clone());
        } else if value == "deny" {
            p.unsupported.push(category.clone());
        } else if value == "ask" && cli == "claude" {
            ask.extend_from_slice(tools);
        }
    }
    if !deny.is_empty() {
        match cli {
            "claude" => p.args.push(format!("--disallowedTools={}", deny.join(","))),
            "agy" => {
                let mut list = json!([]);
                merge(&mut list, json!(deny));
                let settings = json!({"permissions": {"deny": list}});
                p.args.push(format!("{SETTINGS}{settings}"));
            }
            _ => p.args.extend(["--exclude-tools".into(), deny.join(",")]),
        }
    }
    if !allow.is_empty() {
        p.args.push(format!("--allowedTools={}", allow.join(",")));
    }
    if !ask.is_empty() {
        p.args.push(ask_flag(&ask));
    }
    p
}

/// codex features that give the model a tool or run code of the user's setup.
const CODEX_FEATURES: [&str; 19] = [
    "shell_tool", "unified_exec", "view_image", "apps", "plugins", "multi_agent",
    "multi_agent_v2", "image_generation", "browser_use", "browser_use_external",
    "browser_use_full_cdp_access", "computer_use", "hooks", "goals", "sleep_tool",
    "code_mode_host", "skill_mcp_dependency_install", "remote_plugin", "tool_suggest",
];

/// The launch flags of a Director scan, which has no tools (M6-R131), instead of
/// `launch_args`: Plan mode can still read files. `mcp` is the turn's own MCP flags.
/// `None` for a CLI that cannot run without tools.
pub fn scan_args(cli: &str, mcp: &[String]) -> Option<Vec<String>> {
    let mut args: Vec<String> = Vec::new();
    let mut add = |a: &[&str]| args.extend(a.iter().map(|s| s.to_string()));
    match cli {
        "claude" => {
            add(&[
                "--permission-mode", "plan", "--tools=",
                "--safe-mode", "--no-chrome", "--no-session-persistence",
            ]);
            args.extend_from_slice(mcp);
            if !args.iter().any(|a| a == "--strict-mcp-config") {
                args.push("--strict-mcp-config".into());
            }
        }
        // An allowlist in `--tools` would win over `--no-tools`.
        "pi" => add(&[
            "--no-tools", "--no-mcp", "--no-extensions", "--no-skills",
            "--no-prompt-templates", "--no-context-files", "--no-session", "--offline",
        ]),
        "codex" => {
            // The user's config may hold MCP servers. Without it codex stops on a `-c` flag
            // for one of them, so `mcp` stays out.
            add(&[
                "--skip-git-repo-check", "--ignore-user-config", "--ignore-rules",
                "--ephemeral", "--no-subagents",
            ]);
            CODEX_FEATURES.iter().for_each(|f| add(&["--disable", f]));
            add(&["-c", "web_search=\"disabled\""]);
            // codex has no switch for `apply_patch`: it stays, without access to any file
            // (M6-R140). `--sandbox` would replace this profile.
            add(&["-c", "permissions.scan.filesystem={\":root\"=\"none\"}"]);
            add(&["-c", "default_permissions=\"scan\""]);
        }
        _ => return None,
    }
    Some(args)
}

/// The category values one turn launches with. M6-R21: Ask ignores an allow that
/// comes only from the built-in defaults; an allow rule the user set still widens it.
pub fn turn_categories(
    mode: &str,
    resolved: BTreeMap<String, Effective>,
) -> BTreeMap<String, String> {
    resolved
        .into_iter()
        .map(
            |(c, e)| match (mode, e.value.as_str(), e.source_scope.as_str()) {
                ("ask", "allow", "default") => (c, "ask".to_string()),
                _ => (c, e.value),
            },
        )
        .collect()
}

/// GET /api/clis/permissions: per CLI, the modes and categories it enforces and not.
pub async fn list_cli_permissions() -> Json<Value> {
    let all_categories = ["read", "edit", "shell", "web", "mcp"];
    let split = |all: &[&'static str], ok: &[&str]| {
        let (yes, no): (Vec<&str>, Vec<&str>) = all.iter().partition(|x| ok.contains(x));
        json!({"enforced": yes, "unsupported": no})
    };
    let clis: serde_json::Map<String, Value> = CLIS
        .iter()
        .map(|cli| {
            let (modes, categories) = caps(cli);
            let v = json!({
                "modes": split(&MODES, modes),
                "categories": split(&all_categories, categories),
            });
            (cli.to_string(), v)
        })
        .collect();
    Json(json!({"modes": MODES, "default_mode": DEFAULT_MODE, "clis": clis}))
}
