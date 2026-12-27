//! claude session files: `~/.claude/projects/<folder>/<id>.jsonl`, linked by `parentUuid`.

use super::{Entry, Item};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// Hive's mode for claude's `permissionMode`. One that Hive does not take over, such as
/// Full access (M6-R146), keeps claude's name prefixed so it never collides with Hive's
/// modes while still serving as the baseline for a later change.
fn mode(v: &Value) -> Option<Item> {
    let raw = v.as_str().filter(|s| !s.is_empty() && s.len() <= 64)?;
    let mode = match raw {
        "default" => "ask".to_string(),
        "acceptEdits" => "auto_edit".to_string(),
        "plan" => "plan".to_string(),
        other => format!("raw:{other}"),
    };
    Some(Item::Settings(None, None, Some(mode)))
}

pub(super) fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The conversation and the folder that an interactive claude names in its own pid file. The
/// start time tells it from an earlier process with the same pid.
pub(super) fn of_process(home: &Path, pid: u32, start: &str) -> Option<(String, PathBuf)> {
    let root = home.join(".claude/sessions");
    let v = super::small_json(&root, &root.join(format!("{pid}.json")))?;
    let own = v["pid"] == pid
        && v["procStart"] == start
        && v["kind"] == "interactive"
        && v["entrypoint"] == "cli";
    let id = v["sessionId"].as_str().filter(|id| own && super::super::valid_id(id))?;
    let cwd = Path::new(v["cwd"].as_str()?);
    cwd.is_absolute().then(|| (id.to_string(), cwd.to_path_buf()))
}

/// Whether the file has a message, and not only a command such as `/clear`.
pub fn has_message(root: &Path, file: &Path) -> bool {
    let Ok(f) = super::open_safe(root, file) else {
        return false;
    };
    let lines = BufReader::new(f.take(super::MAX_READ)).split(b'\n');
    lines
        .map_while(Result::ok)
        .filter(|l| l.len() <= super::MAX_LINE)
        .any(|l| {
            let Ok(v) = serde_json::from_slice::<Value>(&l) else {
                return false;
            };
            if v["isSidechain"] == true {
                return false;
            }
            let content = &v["message"]["content"];
            v["type"] == "assistant"
                || v["type"] == "user"
                    && v["isMeta"] != true
                    && match content {
                        Value::String(s) => is_user_text(s),
                        Value::Array(parts) => parts.iter().any(|p| match p["type"].as_str() {
                            Some("text") => p["text"].as_str().is_some_and(is_user_text),
                            Some(_) => true,
                            None => false,
                        }),
                        _ => false,
                    }
        })
}

fn is_user_text(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with("<command-")
        && !s.starts_with("<local-command")
        && !s.starts_with("<system-reminder>")
}

pub fn entry(v: &Value) -> Option<Entry> {
    if v["type"] == "permission-mode" {
        return Some(Entry {
            items: mode(&v["permissionMode"]).into_iter().collect(),
            ..Entry::default()
        });
    }
    if v["isSidechain"] == true {
        return None;
    }
    let mut e = Entry {
        key: Some(v["uuid"].as_str()?.to_string()),
        parent: v["parentUuid"].as_str().map(str::to_string),
        ..Entry::default()
    };
    // Headless turns (sdk-cli) are in the chat already; meta lines are claude's own.
    if v["entrypoint"] != "cli" || v["isMeta"] == true {
        return Some(e);
    }
    let content = &v["message"]["content"];
    match v["type"].as_str() {
        Some("user") => {
            e.items.extend(mode(&v["permissionMode"]));
            match content {
                Value::String(s) if is_user_text(s) => e.items.push(Item::User(s.clone())),
                Value::Array(parts) => {
                    let mut texts = Vec::new();
                    for p in parts {
                        match p["type"].as_str() {
                            Some("tool_result") => e.items.push(Item::ToolResult(
                                text_of(&p["content"]),
                                p["is_error"] == true,
                            )),
                            Some("text") => {
                                texts.extend(Some(text_of(&p["text"])).filter(|t| is_user_text(t)))
                            }
                            _ => {}
                        }
                    }
                    if !texts.is_empty() {
                        e.items.push(Item::User(texts.join("\n")));
                    }
                }
                _ => {}
            }
        }
        Some("assistant") => {
            let msg = &v["message"];
            e.model = msg["model"]
                .as_str()
                .filter(|m| !m.is_empty() && !m.starts_with('<') && super::super::valid_model(m))
                .map(str::to_string);
            for p in content.as_array().into_iter().flatten() {
                match p["type"].as_str() {
                    Some("text") => e.items.push(Item::Text(text_of(&p["text"]))),
                    Some("tool_use") => e
                        .items
                        .push(Item::ToolUse(text_of(&p["name"]), p["input"].clone())),
                    _ => {}
                }
            }
            let u = &msg["usage"];
            let keys = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ];
            let tokens = keys
                .iter()
                .filter_map(|k| u[*k].as_i64().filter(|&n| n > 0))
                .fold(0i64, i64::saturating_add);
            if tokens > 0 {
                e.items.push(Item::Usage(tokens));
            }
        }
        _ => {}
    }
    Some(e)
}
