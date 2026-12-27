//! Follows the event hub and mirrors what needs the user into the inbox
//! (M6-R34 failures, M6-R35 questions). It keeps its last seq: when it falls
//! behind the live buffer it subscribes again with `since`; when the hub
//! cannot replay that far it rebuilds the open approvals from their table.

use super::{Inbox, NewItem};
use crate::events::{EventHub, Start};
use crate::store::{SessionRole, Store, StoreResult};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

pub struct Recorder {
    inbox: Inbox,
    events: Arc<EventHub>,
    rx: Receiver<(u64, String)>,
    last: u64,
}

impl Recorder {
    /// Subscribes live from now and records the approvals already pending.
    pub fn new(store: Arc<Store>, events: Arc<EventHub>) -> Self {
        let (last, _, rx) = events.subscribe(None, None);
        let rec = Self {
            inbox: Inbox::new(store, events.clone()),
            events,
            rx,
            last,
        };
        rec.rebuild();
        rec
    }

    pub fn inbox(&self) -> &Inbox {
        &self.inbox
    }

    /// The seq of the last event handled.
    pub fn last_seq(&self) -> u64 {
        self.last
    }

    /// Handles every event available now, without blocking.
    pub fn pump(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok((seq, text)) => self.handle(seq, &text),
                Err(TryRecvError::Lagged(_)) => self.catch_up(),
                Err(TryRecvError::Empty | TryRecvError::Closed) => return,
            }
        }
    }

    /// Follows the hub until it closes.
    pub fn run(mut self) {
        loop {
            match self.rx.blocking_recv() {
                Ok((seq, text)) => self.handle(seq, &text),
                Err(RecvError::Lagged(_)) => self.catch_up(),
                Err(RecvError::Closed) => return,
            }
        }
    }

    /// Fell behind the live buffer: subscribe again from the last seq seen.
    fn catch_up(&mut self) {
        let boot = self.events.boot_id().to_string();
        let (last, start, rx) = self.events.subscribe(Some(self.last), Some(&boot));
        self.rx = rx;
        match start {
            Start::Replay(events) => {
                for text in events {
                    let seq = seq_of(&text);
                    self.handle(seq, &text);
                }
            }
            Start::Resync => {
                self.rebuild();
                self.last = last;
            }
        }
    }

    /// Mirrors the approvals table: every pending approval has an open item,
    /// and an open approval item whose approval was answered is resolved.
    /// An open turn failure whose queue is no longer paused is resolved too.
    fn rebuild(&self) {
        let rows = self.inbox.store().with_conn(|c| {
            let mut stmt = c.prepare("SELECT id, session_id, tool, input_json, status FROM approvals")?;
            stmt.query_map([], |r| {
                let input: String = r.get(3)?;
                let a = json!({"id": r.get::<_, String>(0)?, "session_id": r.get::<_, String>(1)?,
                               "tool": r.get::<_, String>(2)?,
                               "input": serde_json::from_str::<Value>(&input).unwrap_or(Value::Null)});
                Ok((a, r.get::<_, String>(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        });
        let rows = match rows {
            Ok(r) => r,
            Err(e) => return eprintln!("hived: inbox cannot read approvals: {e}"),
        };
        let pending: HashSet<&str> = rows
            .iter()
            .filter(|(_, st)| st == "pending")
            .filter_map(|(a, _)| a["id"].as_str())
            .collect();
        for (a, _) in rows.iter().filter(|(_, st)| st == "pending") {
            let _ = self.approval_requested(a);
        }
        let open = self.inbox.list(Some("open"), None).unwrap_or_default();
        for i in open.iter().filter(|i| i.source == "approval") {
            if !pending.contains(i.source_id.as_str()) {
                let _ = self.inbox.resolve_source("approval", &i.source_id);
            }
        }
        // A turn failure whose queue is no longer paused was resumed or cancelled.
        let store = self.inbox.store();
        for sid in open
            .iter()
            .filter(|i| i.source == "turn")
            .filter_map(|i| i.session_id.as_deref())
        {
            if matches!(store.paused_prompt(sid), Ok(None)) {
                let _ = self.inbox.resolve_session_failures(sid);
            }
        }
    }

    fn handle(&mut self, seq: u64, text: &str) {
        if seq <= self.last {
            return;
        }
        self.last = seq;
        let Ok(ev) = serde_json::from_str::<Value>(text) else {
            return;
        };
        super::activity::record(self.inbox.store(), seq, &ev);
        let res = match ev["type"].as_str().unwrap_or_default() {
            "approval_requested" => self.approval_requested(&ev["approval"]),
            "approval_resolved" => {
                let id = ev["approval"]["id"].as_str().unwrap_or_default();
                self.inbox.resolve_source("approval", id).map(|_| ())
            }
            "chat_message" if ev["message"]["kind"] == "error" => self.turn_failed(&ev["message"]),
            "queue_changed" if ev["paused"].is_null() => {
                let sid = ev["session_id"].as_str().unwrap_or_default();
                self.inbox.resolve_session_failures(sid).map(|_| ())
            }
            "loop_paused" => self.record(NewItem {
                kind: "failure".into(),
                source: "loop".into(),
                source_id: text_of(&ev["loop_id"]),
                title: format!("Loop {} paused", text_of(&ev["loop_id"])),
                body: text_of(&ev["reason"]),
                ..Default::default()
            }),
            "usage_alert" => self.record(NewItem {
                kind: "failure".into(),
                source: "usage".into(),
                source_id: first(&ev, &["id", "cli"]),
                title: Some(first(&ev, &["message", "title"]))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "Usage alert".into()),
                body: first(&ev, &["detail", "body"]),
                ..Default::default()
            }),
            _ => Ok(()),
        };
        if let Err(e) = res {
            eprintln!("hived: inbox cannot record event {seq}: {e}");
        }
    }

    fn approval_requested(&self, a: &Value) -> StoreResult<()> {
        let tool = a["tool"].as_str().unwrap_or_default();
        let sid = a["session_id"].as_str().unwrap_or_default();
        let (kind, title, body) = if tool == "AskUserQuestion" {
            let q = text_of(&a["input"]["questions"][0]["question"]);
            let title = if q.is_empty() {
                format!("Question in {}", self.label(sid))
            } else {
                q
            };
            ("question", title, String::new())
        } else {
            let input = &a["input"];
            let body = [
                "command",
                "file_path",
                "notebook_path",
                "path",
                "url",
                "query",
            ]
            .iter()
            .find_map(|k| input[*k].as_str().map(str::to_string))
            .unwrap_or_else(|| input.to_string());
            (
                "approval",
                format!("Allow {tool} in {}?", self.label(sid)),
                body,
            )
        };
        self.record(NewItem {
            kind: kind.into(),
            source: "approval".into(),
            source_id: text_of(&a["id"]),
            session_id: Some(sid.to_string()),
            title,
            body,
            once: true,
            ..Default::default()
        })
    }

    fn turn_failed(&self, m: &Value) -> StoreResult<()> {
        let sid = m["session_id"].as_str().unwrap_or_default();
        self.record(NewItem {
            kind: "failure".into(),
            source: "turn".into(),
            source_id: text_of(&m["id"]),
            session_id: Some(sid.to_string()),
            title: format!("Turn failed in {}", self.label(sid)),
            body: text_of(&m["content"]),
            once: true,
            ..Default::default()
        })
    }

    /// Records `n`, with the project of its session and a bounded body.
    fn record(&self, mut n: NewItem) -> StoreResult<()> {
        if let Some(sid) = n.session_id.as_deref() {
            n.project = self
                .inbox
                .store()
                .get_session(sid)
                .ok()
                .flatten()
                .map(|s| s.project);
        }
        if n.project.as_deref() == Some(crate::director::runner::PROJECT) {
            return Ok(());
        }
        n.body = if n.kind == "failure" {
            tail(n.body)
        } else {
            n.body.chars().take(MAX_BODY).collect()
        };
        self.inbox.record(n).map(|_| ())
    }

    /// The name of the session in the sidebar, else a short form of its id.
    fn label(&self, sid: &str) -> String {
        let name = self.inbox.store().with_conn(|c| Ok(session_name(c, sid)));
        name.unwrap_or_else(|_| short_id(sid))
    }
}

pub(super) fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The rule of `sessionName` in the app's SessionTree.tsx; keep the two the same. The
/// name can be text of the user: it becomes one line of at most `MAX_NAME` characters.
/// Without a name: a short form of the id.
pub(super) fn session_name(c: &Connection, sid: &str) -> String {
    let row = c.query_row(
        "SELECT coalesce(slice, ''), project, role FROM sessions WHERE id = ?1",
        [sid],
        |r| Ok(([r.get::<_, String>(0)?, r.get(1)?], r.get::<_, String>(2)?)),
    );
    let Ok((names, role)) = row else {
        return short_id(sid);
    };
    let Some(name) = names.iter().map(|n| one_line(n)).find(|n| !n.is_empty()) else {
        return short_id(sid);
    };
    match SessionRole::parse(&role).unwrap_or(SessionRole::Worker) {
        SessionRole::Chat => name,
        role => {
            let role = role.as_str();
            format!("{}{} · {name}", role[..1].to_uppercase(), &role[1..])
        }
    }
}

const MAX_NAME: usize = 60;

pub(super) fn one_line(s: &str) -> String {
    // Marks that turn the direction of the text would also turn the words after the name.
    let hidden = |c: char| {
        c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let words: Vec<String> = s
        .split_whitespace()
        .map(|w| w.replace(hidden, ""))
        .filter(|w| !w.is_empty())
        .collect();
    let line = words.join(" ");
    if line.chars().count() <= MAX_NAME {
        return line;
    }
    let cut: String = line.chars().take(MAX_NAME - 1).collect();
    format!("{}…", cut.trim_end())
}

const MAX_BODY: usize = 2000;

/// The last `MAX_BODY` characters of `s`, after a "…" when it is cut: the
/// end of an error names its cause (M6-R84).
fn tail(s: String) -> String {
    match s.char_indices().rev().nth(MAX_BODY - 1) {
        Some((at, _)) if at > 0 => format!("…{}", &s[at..]),
        _ => s,
    }
}

fn seq_of(text: &str) -> u64 {
    serde_json::from_str::<Value>(text).map_or(0, |v| v["seq"].as_u64().unwrap_or(0))
}

/// A string or number field as text; empty when missing.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// The first of `keys` that `ev` has, as text.
fn first(ev: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| text_of(&ev[*k]))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// Starts the recorder on its own thread.
pub fn spawn(store: Arc<Store>, events: Arc<EventHub>) -> std::thread::JoinHandle<()> {
    let rec = Recorder::new(store, events);
    std::thread::spawn(move || rec.run())
}
