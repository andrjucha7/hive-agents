//! codex rollout files: completed items keyed by their id.

use super::{Entry, Item};
use serde_json::{Value, json};

pub fn entry(v: &Value) -> Option<Entry> {
    let p = &v["payload"];
    if v["type"] != "event_msg" {
        return None;
    }
    let mut e = Entry::default();
    match p["type"].as_str()? {
        "token_count" => e.items.push(Item::Usage(
            p["info"]["last_token_usage"]["input_tokens"]
                .as_i64()
                .filter(|&n| n > 0)?,
        )),
        "thread_settings_applied" => {
            let s = &p["thread_settings"];
            let get = |k: &str| s[k].as_str().map(str::to_string);
            e.items
                .push(Item::Settings(get("model"), get("reasoning_effort"), None));
        }
        "item_completed" => {
            let item = &p["item"];
            e.key = Some(item["id"].as_str()?.to_string());
            let text = || super::claude::text_of(&item["content"]);
            match item["type"].as_str()? {
                "UserMessage" => e.items.push(Item::User(text())),
                "AgentMessage" => e.items.push(Item::Text(text())),
                "CommandExecution" => {
                    let parts: Vec<&str> = item["command"]
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    let command = match parts.as_slice() {
                        [_, "-lc" | "-c", cmd] => cmd.to_string(),
                        all => all.join(" "),
                    };
                    e.items
                        .push(Item::ToolUse("Bash".into(), json!({ "command": command })));
                    let text = item["aggregated_output"].as_str().unwrap_or("").into();
                    let failed = item["exit_code"].as_i64().is_some_and(|c| c != 0);
                    e.items.push(Item::ToolResult(text, failed));
                }
                _ => {}
            }
        }
        _ => return None,
    }
    Some(e)
}

/// Whether a rollout file is an interactive session in `cwd`, not a headless run.
pub fn same_tui(first: &Value, cwd: &std::path::Path) -> bool {
    let p = &first["payload"];
    first["type"] == "session_meta"
        && cwd.to_str().is_some_and(|c| p["cwd"].as_str() == Some(c))
        && p["source"] != "exec"
}
