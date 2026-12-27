//! agy transcripts: steps keyed by number and time, because a rewind uses the numbers again.

use super::{Entry, Item};
use crate::providers::detect::{Model, agy_models, split_effort};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// How much of the end of `history.jsonl` is read.
const HISTORY_TAIL: u64 = 64 << 10;

/// The user's own text, without the wrapper and the tags agy adds after it.
fn request(content: &str) -> String {
    let inner = content
        .split_once("<USER_REQUEST>")
        .and_then(|(_, rest)| rest.rsplit_once("</USER_REQUEST>"));
    inner.map_or(content, |(text, _)| text).trim().to_string()
}

pub fn entry(v: &Value) -> Option<Entry> {
    entry_with(v, &agy_models())
}

pub fn entry_with(v: &Value, models: &[Model]) -> Option<Entry> {
    let mut e = Entry {
        key: Some(format!(
            "step:{}:{}",
            v["step_index"].as_i64()?,
            v["created_at"].as_str().unwrap_or("")
        )),
        ..Entry::default()
    };
    let content = v["content"].as_str();
    match v["type"].as_str()? {
        "USER_INPUT" => {
            let text = request(content?);
            if !text.is_empty() {
                e.items.push(Item::User(text));
            }
        }
        "PLANNER_RESPONSE" => {
            e.model = v["model"]
                .as_str()
                .filter(|m| !m.is_empty() && super::super::valid_model(m))
                .map(str::to_string);
            if let Some(text) = content.filter(|t| !t.is_empty()) {
                e.items.push(Item::Text(text.into()));
            }
            for call in v["tool_calls"].as_array().into_iter().flatten() {
                let name = call["name"].as_str().unwrap_or("tool").into();
                e.items.push(Item::ToolUse(name, call["args"].clone()));
            }
            let tokens = ["input_tokens", "cache_read_tokens"]
                .iter()
                .filter_map(|k| v[k].as_i64().filter(|&n| n > 0))
                .fold(0i64, i64::saturating_add);
            if tokens > 0 {
                e.items.push(Item::Usage(tokens));
            }
            if let Some(m) = e.model.clone().filter(|_| !e.items.is_empty()) {
                let effort = split_effort(&m, models).map(|(_, effort)| effort.to_string());
                // Store the model, and its effort only when the model list names it.
                let settings = Item::Settings(Some(m), effort, None);
                e.items.insert(0, settings);
            }
        }
        "GENERIC" => {
            // RUNNING is the last word on a command that went to the background.
            let is_error = matches!(v["status"].as_str(), Some("ERROR" | "CANCELED"))
                || v["error"].is_string()
                || v["exit_code"].as_i64().is_some_and(|c| c != 0);
            let text = content.or(v["error"].as_str()).unwrap_or("");
            e.items.push(Item::ToolResult(text.into(), is_error));
        }
        _ => return None,
    }
    (!e.items.is_empty()).then_some(e)
}

/// Whether a prompt typed in a TUI in `cwd` since `since` went to a conversation other than
/// `id` (`/clear`, `/resume`). Headless turns are not in agy's `history.jsonl`.
pub fn moved(root: &Path, id: &str, cwd: &Path, since: SystemTime) -> bool {
    let Ok(mut file) = super::open_safe(root, &root.join("history.jsonl")) else {
        return false;
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let mut buf = Vec::new();
    let from = SeekFrom::Start(len.saturating_sub(HISTORY_TAIL));
    if file.seek(from).is_err() || file.take(HISTORY_TAIL).read_to_end(&mut buf).is_err() {
        return false;
    }
    let since = since
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    buf.split(|b| *b == b'\n')
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .any(|v| {
            v["timestamp"]
                .as_u64()
                .is_some_and(|t| u128::from(t) >= since)
                && cwd.to_str().is_some_and(|c| v["workspace"] == c)
                && v["conversationId"]
                    .as_str()
                    .is_some_and(|c| !c.is_empty() && c != id)
        })
}
