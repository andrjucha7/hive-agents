//! The watcher of container rounds: hived runs one pass of `hive rpc --watch` for each project with
//! a live Queen, about every minute. What a pass does is in `bin/hive` (`box_watch`).

use crate::hive_round::{agents, is_live};
use crate::role_api::{Caller, hive_on_host};
use crate::role_preview;
use crate::store::{SessionRole, SessionStatus, Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

pub const EVERY: Duration = Duration::from_secs(60);
/// The end of one pass. It can hold a few calls of `gh` that hang and the start of a guard.
pub const LIMIT: Duration = Duration::from_secs(600);
/// A worker or guard that has had no turn for so many seconds is silent.
const SILENT_AFTER: i64 = 300;

/// Never two passes at once for one project; a slow one holds up no other project.
pub fn spawn(svc: Arc<Supervisor>, every: Duration, limit: Duration) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sweep: Option<tokio::task::JoinHandle<()>> = None;
        let mut passes: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        loop {
            tick.tick().await;
            passes.retain(|_, p| !p.is_finished());
            // Also without a live Queen; a slow one holds up no pass.
            if sweep.as_ref().is_none_or(|s| s.is_finished()) {
                let sup = svc.clone();
                sweep = Some(tokio::task::spawn_blocking(move || {
                    if let Err(e) = role_preview::sweep(&sup) {
                        eprintln!("hived: cannot look after the previews: {e}");
                    }
                }));
            }
            let sup = svc.clone();
            let queens = match tokio::task::spawn_blocking(move || live_queens(&sup)).await {
                Ok(Ok(queens)) => queens,
                Ok(Err(e)) => {
                    eprintln!("hived: the watcher cannot list the Queens: {e}");
                    continue;
                }
                Err(_) => continue,
            };
            for (project, queen) in queens {
                let svc = svc.clone();
                passes.entry(project).or_insert_with_key(|project| {
                    let project = project.clone();
                    tokio::spawn(async move {
                        if let Err(e) = pass(&svc, queen, limit).await {
                            eprintln!("hived: the watcher of {project}: {e}");
                        }
                    })
                });
            }
        }
    });
}

/// The live Queens by project.
fn live_queens(svc: &Supervisor) -> StoreResult<HashMap<String, Caller>> {
    let all = svc.store.list_sessions()?.into_iter();
    let queens = all.filter(|s| s.role == SessionRole::Queen && is_live(s));
    Ok(queens.map(|s| {
        let project = hive_core::slug(&s.project);
        (project, Caller { session: s.id, project: s.project, role: s.role, slice: None, worktree: s.worktree })
    }).collect())
}

async fn pass(svc: &Arc<Supervisor>, queen: Caller, limit: Duration) -> Result<(), String> {
    let none = json!({});
    let run = hive_on_host(svc, Arc::new(queen), &["--watch"], &none);
    let answer = tokio::time::timeout(limit, run).await.map_err(|_| "took too long and was stopped")??;
    let err = answer["err"].as_str().unwrap_or_default().trim();
    if err.is_empty() { Ok(()) } else { Err(err.into()) }
}

/// The answer to a line of `hive rpc` that is about this part; `None` for every other line.
pub(crate) fn reply(svc: &Supervisor, who: &Caller, msg: &Value) -> Option<Value> {
    let answer = if let Some(slice) = msg["end_slice"].as_str() {
        if who.role != SessionRole::Queen {
            Err("only the Queen ends a slice's sessions".into())
        } else {
            end_slice(svc, &who.project, slice).map(|()| json!({ "ended": true }))
        }
    } else if msg["silent"] == true {
        if who.role != SessionRole::Queen {
            Err("only the Queen lists silent sessions".into())
        } else {
            silent(svc, &who.project).map(|s| json!({ "sessions": s }))
        }
    } else {
        return None;
    };
    Some(answer.unwrap_or_else(|e| json!({ "error": e })))
}

/// Ends all sessions of a slice, with their tokens and containers. They stay as read-only chats.
fn end_slice(svc: &Supervisor, project: &str, slice: &str) -> Result<(), String> {
    let all = agents(svc, project).map_err(|e| e.to_string())?;
    for s in all.iter().filter(|s| s.role != SessionRole::Queen && s.slice.as_deref() == Some(slice)) {
        if s.status != SessionStatus::Archived {
            svc.archive_session(&s.id).map_err(|e| e.to_string())?;
        }
        // `archive_session` does not say whether the container is gone.
        svc.runtime.stop_and_delete(&s.container)?;
    }
    crate::founder_notes::drop_slice(&svc.store, project, slice).map_err(|e| e.to_string())?;
    Ok(())
}

/// The newest session of each slice, if it has had no turn for a while. Whether its slice is at
/// work is in the state that `hive` reads.
fn silent(svc: &Supervisor, project: &str) -> Result<Vec<Value>, String> {
    use SessionStatus::*;
    let all = agents(svc, project).map_err(|e| e.to_string())?;
    let slices = all.iter().filter(|s| s.role != SessionRole::Queen && s.status != Archived);
    let newest: BTreeMap<_, _> = slices.filter_map(|s| Some((s.slice.as_deref()?, s))).collect();
    let mut out = Vec::new();
    for (slice, s) in newest {
        let quiet = matches!(s.status, Running | Idle | Sleeping | Failed)
            && unix_now() - s.last_activity_at >= SILENT_AFTER
            && !svc.turn_active(&s.id)
            && svc.store.list_queued_prompts(&s.id).map_err(|e| e.to_string())?.is_empty()
            && !svc.store.paused_prompt(&s.id).map_err(|e| e.to_string())?.is_some_and(|p| p.status.starts_with("usage"));
        if !quiet {
            continue;
        }
        let (last_id, text) = svc.store.last_chat_tail(&s.id).map_err(|e| e.to_string())?;
        let kind = if s.status == Failed { "failed" } else { "quiet" };
        out.push(json!({
            "slice": slice, "role": s.role.as_str(), "status": s.status.as_str(), "since": s.last_activity_at,
            "key": format!("{}:{last_id}:{kind}", s.id), "text": tail(&text),
        }));
    }
    Ok(out)
}

fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) { break; }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' || (n == '\x1b' && chars.next_if_eq(&'\\').is_some()) { break; }
                    }
                }
                _ => {}
            }
        } else if matches!(c, '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}') {
            if c == '\r' { let _ = chars.next_if_eq(&'\n'); }
            out.push('\n');
        } else if matches!(c, '\n' | '\t')
            || (!c.is_control()
                && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E007F}'))
        {
            out.push(c);
        }
    }
    out
}

/// The last 15 lines, of 1500 characters or fewer, with control and bidi characters removed.
fn tail(text: &str) -> String {
    let clean = sanitize(text);
    let text = clean.trim();
    let from = text.char_indices().rev().nth(1499).map_or(0, |(i, _)| i);
    let lines: Vec<&str> = text[from..].lines().collect();
    lines[lines.len().saturating_sub(15)..].join("\n")
}

impl Store {
    /// Whether the session ever got this prompt.
    pub(crate) fn had_prompt(&self, session: &str, text: &str) -> StoreResult<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM prompt_queue WHERE session_id = ?1 AND prompt = ?2)";
        self.with_conn(|c| c.query_row(sql, [session, text.trim()], |r| r.get(0)))
    }

    /// The last message id and the latest assistant/error text of a session, without loading the whole chat.
    pub(crate) fn last_chat_tail(&self, session: &str) -> StoreResult<(i64, String)> {
        self.with_conn(|c| {
            let key: i64 = c.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM chat_messages WHERE session_id = ?1",
                [session],
                |r| r.get(0),
            )?;
            let mut stmt = c.prepare(
                "SELECT content FROM chat_messages WHERE session_id = ?1 AND kind IN ('assistant', 'error') \
                 ORDER BY id DESC LIMIT 1",
            )?;
            let mut rows = stmt.query([session])?;
            let text = rows.next()?.map(|r| r.get::<_, String>(0)).transpose()?.unwrap_or_default();
            Ok((key, text))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incus::FakeRuntime;
    use crate::supervisor::RestartPolicy;

    #[test]
    fn non_queen_end_slice_and_silent_return_error_not_fallthrough() {
        let store = Arc::new(Store::memory().unwrap());
        let sup = Arc::new(Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default()));
        for role in [SessionRole::Worker, SessionRole::Guard] {
            let who = Caller { session: "s".into(), project: "p".into(), role, slice: Some("s1".into()), worktree: "/w".into() };
            for req in [json!({"end_slice": "s1"}), json!({"silent": true})] {
                let got = reply(&sup, &who, &req).expect("must handle without fallthrough");
                assert!(got["error"].is_string(), "{role:?} {req}: {got}");
            }
            assert!(reply(&sup, &who, &json!({"sessions": true})).is_none());
        }
    }
}
