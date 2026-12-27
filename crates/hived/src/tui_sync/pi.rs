//! pi session files: entries linked by `parentId`.

use super::{Entry, Item};
use serde_json::Value;
use std::path::Path;
use std::time::SystemTime;

fn settings(model: Option<String>, effort: Option<String>) -> Item {
    Item::Settings(model, effort, None)
}

pub fn entry(v: &Value) -> Option<Entry> {
    let mut e = Entry {
        key: Some(v["id"].as_str()?.to_string()),
        parent: v["parentId"].as_str().map(str::to_string),
        ..Entry::default()
    };
    let m = &v["message"];
    match (v["type"].as_str()?, m["role"].as_str()) {
        ("model_change", _) => {
            if let (Some(p), Some(id)) = (
                v["provider"].as_str().filter(|s| !s.is_empty()),
                v["modelId"].as_str().filter(|s| !s.is_empty()),
            ) {
                e.items.push(settings(Some(format!("{p}/{id}")), None));
            }
        }
        ("thinking_level_change", _) => {
            e.items.push(settings(
                None,
                v["thinkingLevel"].as_str().map(str::to_string),
            ));
        }
        ("message", Some("user")) => {
            let text = super::claude::text_of(&m["content"]);
            if !text.is_empty() {
                e.items.push(Item::User(text));
            }
        }
        ("message", Some("assistant")) => {
            e.model = m["model"]
                .as_str()
                .filter(|s| !s.is_empty() && super::super::valid_model(s))
                .map(str::to_string);
            for part in m["content"].as_array().into_iter().flatten() {
                match part["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = part["text"].as_str().filter(|t| !t.is_empty()) {
                            e.items.push(Item::Text(text.into()));
                        }
                    }
                    Some("toolCall") => e.items.push(Item::ToolUse(
                        part["name"].as_str().unwrap_or("tool").into(),
                        part["arguments"].clone(),
                    )),
                    _ => {}
                }
            }
            let u = &m["usage"];
            let tokens = ["input", "cacheRead", "cacheWrite"]
                .iter()
                .filter_map(|k| u[k].as_i64().filter(|&n| n > 0))
                .fold(0i64, i64::saturating_add);
            if tokens > 0 {
                e.items.push(Item::Usage(tokens));
            }
        }
        ("message", Some("toolResult")) => e.items.push(Item::ToolResult(
            super::claude::text_of(&m["content"]),
            m["isError"].as_bool().unwrap_or(false),
        )),
        _ => {}
    }
    Some(e)
}

/// Whether a file's first line is a session that pi itself started in `cwd` since `since`, as
/// `/new` and `/fork` do. Hive gives its headless runs a v4 id; pi makes v7 ids.
pub fn started_here(first: &Value, cwd: &Path, since: SystemTime) -> bool {
    let id = first["id"]
        .as_str()
        .and_then(|i| uuid::Uuid::parse_str(i).ok());
    let started = first["timestamp"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    first["type"] == "session"
        && cwd.to_str().is_some_and(|c| first["cwd"] == c)
        && id.is_some_and(|i| i.get_version_num() != 4)
        && started.is_some_and(|t| SystemTime::from(t) >= since)
}
