//! The approval hub: decides a tool call at once from mode, rules and grants,
//! or stores a pending approval and blocks the turn thread until it is
//! answered, cancelled by Stop or expired (M6-R12, M6-R15, M6-R20).

use super::{CreateGrant, PermError, body, error};
use crate::events::EventHub;
use crate::server::AppState;
use crate::store::{Session, Store, StoreResult, unix_now};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The answer to the CLI, in the shape of its `can_use_tool` reply.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
pub enum Decision {
    Allow {
        #[serde(rename = "updatedInput")]
        updated_input: Value,
    },
    Deny {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Approval {
    pub id: String,
    pub session_id: String,
    pub turn: i64,
    pub tool: String,
    pub category: String,
    pub input: Value,
    /// The grant pattern an "always" answer creates; derived, not stored (M6-R45).
    pub pattern: String,
    pub status: String,
    pub decided_by: Option<String>,
    pub created_at: i64,
    pub decided_at: Option<i64>,
}

/// `{decision: allow|deny|always|answer, message?, scope?, answers?}`; scope is
/// for `always`, answers for `answer` (see `answered_input`).
#[derive(Debug, Clone, Deserialize)]
pub struct Answer {
    pub decision: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub answers: Value,
}

impl Answer {
    pub fn new(decision: &str, message: Option<&str>) -> Self {
        Self {
            decision: decision.into(),
            message: message.map(Into::into),
            scope: None,
            answers: Value::Null,
        }
    }
}

#[derive(Debug)]
pub enum ApprovalError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Store(String),
}

impl From<rusqlite::Error> for ApprovalError {
    fn from(e: rusqlite::Error) -> Self {
        ApprovalError::Store(e.to_string())
    }
}

impl From<PermError> for ApprovalError {
    fn from(e: PermError) -> Self {
        match e {
            PermError::BadRequest(m) => ApprovalError::BadRequest(m),
            PermError::Store(e) => e.into(),
        }
    }
}

/// The category of a question: it has no rule, because only a person can answer.
const QUESTION: &str = "question";

/// The category of a tool (M6-R11); an unknown tool always asks.
pub fn category_of(tool: &str) -> &'static str {
    match tool {
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" => "read",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "edit",
        "Bash" | "BashOutput" | "KillShell" => "shell",
        "WebFetch" | "WebSearch" => "web",
        "AskUserQuestion" => QUESTION,
        t if t.starts_with("mcp__") => "mcp",
        _ => "other",
    }
}

/// The text a grant pattern is matched against.
fn summary(tool: &str, input: &Value) -> String {
    let key = match category_of(tool) {
        "shell" => &["command"][..],
        "read" | "edit" => &["file_path", "notebook_path", "path"][..],
        "web" => &["url", "query"][..],
        _ => &[][..],
    };
    key.iter()
        .find_map(|k| input[*k].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| input.to_string())
}

/// A path with a `..` part can leave the directory a grant names, so no
/// grant covers it: it asks.
fn climbs_out(category: &str, summary: &str) -> bool {
    matches!(category, "read" | "edit") && summary.split(['/', '\\']).any(|p| p == "..")
}

/// Commands that run whatever follows them: a prefix grant on one of these
/// would allow any code, so "always" grants only the exact command.
const WRAPPERS: [&str; 22] = [
    "bash", "sh", "zsh", "dash", "fish", "python", "python3", "node", "deno", "bun", "perl",
    "ruby", "php", "eval", "exec", "env", "xargs", "nohup", "timeout", "nice", "sudo", "doas",
];

/// True when a two-word prefix of `words` could run any code: the first word
/// is a wrapper, or the second is a flag (`-c`, `-e`, `-C dir`).
fn runs_any_code(words: &[&str]) -> bool {
    WRAPPERS.contains(&words[0]) || words[1].starts_with('-')
}

/// True when the first two words of `cmd` do not say what it runs: it chains
/// commands, sets a variable first or holds a `*` (M6-R50).
fn exact_only(cmd: &str, words: &[&str]) -> bool {
    cmd.contains(super::CHAINING) || cmd.contains('*') || words[0].contains('=')
}

/// A narrow pattern for "always": the command's first two words for Bash,
/// the file's directory for edits, else the exact input.
fn narrow_pattern(tool: &str, input: &Value) -> String {
    let s = summary(tool, input);
    match category_of(tool) {
        "shell" => {
            let words: Vec<&str> = s.split_whitespace().collect();
            if words.len() > 2 && !runs_any_code(&words) && !exact_only(&s, &words) {
                format!("{} {} *", words[0], words[1])
            } else {
                super::exact_pattern(&s)
            }
        }
        "edit" => match s.rsplit_once('/') {
            Some((dir, _)) if !dir.is_empty() => format!("{dir}/*"),
            _ => super::exact_pattern(&s),
        },
        _ => super::exact_pattern(&s),
    }
}

/// A question's input with the user's `answers` in it, in the shape claude
/// takes: question text to one string, several picks joined with ", ". Each
/// question needs an answer: an option's label, `{"other": "<text>"}` for typed
/// text, or an array of these for a multi-select. A question without options
/// takes any text (M6-R61).
fn answered_input(input: &Value, answers: &Value) -> Result<Value, String> {
    let questions = input["questions"]
        .as_array()
        .ok_or("no questions to answer")?;
    let given = answers
        .as_object()
        .ok_or("answers must be an object of question to answer")?;
    let mut out = serde_json::Map::new();
    for q in questions {
        let text = q["question"].as_str().unwrap_or_default();
        let answer = given
            .get(text)
            .ok_or_else(|| format!("no answer to: {text}"))?;
        let picks = match answer {
            Value::Array(many) if q["multiSelect"] == true => many.iter().collect(),
            one => vec![one],
        };
        let picks: Option<Vec<&str>> = picks.into_iter().map(|p| pick(q, p)).collect();
        let picks = picks
            .filter(|p| !p.is_empty())
            .ok_or_else(|| format!("not an answer to: {text}"))?;
        out.insert(text.into(), picks.join(", ").into());
    }
    if let Some(k) = given.keys().find(|k| !out.contains_key(*k)) {
        return Err(format!("not a question here: {k}"));
    }
    let mut input = input.clone();
    input["answers"] = Value::Object(out);
    Ok(input)
}

/// The text of one pick for question `q`, None when it does not fit.
fn pick<'a>(q: &Value, pick: &'a Value) -> Option<&'a str> {
    let options = q["options"].as_array().filter(|o| !o.is_empty());
    match (pick, options) {
        (Value::String(s), Some(o)) => o.iter().any(|o| o["label"] == **s).then_some(s.as_str()),
        (Value::String(s), None) => Some(s.as_str()),
        (Value::Object(m), _) if m.len() == 1 => m.get("other")?.as_str(),
        _ => None,
    }
    .filter(|s| !s.trim().is_empty())
}

struct Waiter {
    session_id: String,
    decision: Option<Decision>,
}

pub struct ApprovalHub {
    store: Arc<Store>,
    events: Arc<EventHub>,
    host: String,
    timeout: Duration,
    waiters: Mutex<HashMap<String, Waiter>>,
    wake: Condvar,
}

const COLS: &str =
    "id, session_id, turn, tool, category, input_json, status, decided_by, created_at, decided_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Approval> {
    let tool: String = r.get(3)?;
    let input: String = r.get(5)?;
    let input = serde_json::from_str(&input).unwrap_or(Value::Null);
    Ok(Approval {
        id: r.get(0)?,
        session_id: r.get(1)?,
        turn: r.get(2)?,
        pattern: narrow_pattern(&tool, &input),
        tool,
        category: r.get(4)?,
        input,
        status: r.get(6)?,
        decided_by: r.get(7)?,
        created_at: r.get(8)?,
        decided_at: r.get(9)?,
    })
}

impl ApprovalHub {
    pub fn new(store: Arc<Store>, events: Arc<EventHub>) -> Self {
        let _ = store.with_conn(|c| {
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS approvals (
                   id TEXT PRIMARY KEY, session_id TEXT NOT NULL, turn INTEGER NOT NULL,
                   tool TEXT NOT NULL, category TEXT NOT NULL, input_json TEXT NOT NULL,
                   status TEXT NOT NULL, decided_by TEXT, created_at INTEGER NOT NULL,
                   decided_at INTEGER
                 );",
            )
        });
        Self {
            store,
            events,
            host: hive_core::hostname(),
            timeout: DEFAULT_TIMEOUT,
            waiters: Mutex::new(HashMap::new()),
            wake: Condvar::new(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Waiter>> {
        self.waiters.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Decides a tool call. Blocks the calling (turn) thread while it asks.
    pub fn decide(&self, session: &Session, tool: &str, input: Value, mode: &str) -> Decision {
        if session.project == crate::director::runner::PROJECT {
            return Decision::Deny {
                message: "the Director session may not run tools".into(),
            };
        }
        let category = category_of(tool);
        let question = category == QUESTION;
        let value = match self.store.resolve_permissions(session, &self.host) {
            // M6-R21: Ask mode asks over an allow that only the defaults set.
            Ok(map) => match map.get(category) {
                Some(e) if !(mode == "ask" && e.source_scope == "default") => e.value.clone(),
                _ => "ask".into(),
            },
            Err(_) => "deny".into(),
        };
        // A tool's own rule decides before its category, but a category deny wins.
        let tool_rule = match category {
            "mcp" if value != "deny" => {
                (self.store.mcp_tool_rule(tool)).unwrap_or_else(|_| Some("deny".into()))
            }
            _ => None,
        };
        let denied_by = if tool_rule.is_some() { tool } else { category };
        let value = tool_rule.unwrap_or(value);
        // Plan stays read-only: no rule and no grant skips the card of a tool that can
        // change something (M6-R56).
        let card_only = mode == "plan" && !matches!(category, "read" | "web");
        let grant = || {
            let s = summary(tool, &input);
            if climbs_out(category, &s) {
                return None;
            }
            let g = self.store.matching_grant(session, &self.host, tool, &s);
            g.ok().flatten().map(|g| format!("grant:{}", g.id))
        };
        let allowed_by = if value == "deny" || question || card_only {
            None
        } else if mode == "full" {
            Some("full_mode".to_string())
        } else {
            grant().or_else(|| (value == "allow").then(|| "rule".to_string()))
        };
        let decided = if value == "deny" {
            Some("rule")
        } else {
            allowed_by.as_deref()
        };
        let mut a = Approval {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: session.id.clone(),
            turn: self.running_turn(&session.id),
            tool: tool.into(),
            category: category.into(),
            pattern: narrow_pattern(tool, &input),
            input,
            status: "pending".into(),
            decided_by: decided.map(str::to_string),
            created_at: unix_now(),
            decided_at: None,
        };
        if decided.is_some() {
            a.status = if value == "deny" { "denied" } else { "allowed" }.into();
            a.decided_at = Some(a.created_at);
            let _ = self.insert(&a);
            return match allowed_by {
                Some(_) => Decision::Allow {
                    updated_input: a.input,
                },
                None => Decision::Deny {
                    message: format!("denied by the {denied_by} rule"),
                },
            };
        }
        self.ask(a)
    }

    /// Stores a pending approval and waits for its answer, Stop or the timeout.
    fn ask(&self, a: Approval) -> Decision {
        let deadline = Instant::now() + self.timeout;
        let mut waiters = self.lock();
        // Stop or steer already ran cancel_session: this ask comes too late.
        if self.interrupted(&a.session_id) {
            let a = Approval {
                status: "cancelled".into(),
                decided_by: Some("stop".into()),
                decided_at: Some(a.created_at),
                ..a
            };
            let _ = self.insert(&a);
            return stopped();
        }
        if self.insert(&a).is_err() {
            return Decision::Deny {
                message: "cannot store the approval".into(),
            };
        }
        let waiter = Waiter {
            session_id: a.session_id.clone(),
            decision: None,
        };
        waiters.insert(a.id.clone(), waiter);
        self.events
            .publish(json!({"type": "approval_requested", "approval": a}));
        loop {
            if let Some(d) = waiters.get(&a.id).and_then(|w| w.decision.clone()) {
                waiters.remove(&a.id);
                return d;
            }
            let now = Instant::now();
            if now >= deadline {
                waiters.remove(&a.id);
                let _ = self.finish(&a.id, "expired", "timeout");
                return Decision::Deny {
                    message: "the approval timed out".into(),
                };
            }
            waiters = self
                .wake
                .wait_timeout(waiters, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// True while Stop or steer is ending the session's turn.
    fn interrupted(&self, sid: &str) -> bool {
        let queue = self.store.list_queued_prompts(sid).unwrap_or_default();
        queue
            .iter()
            .any(|p| p.status == "stopping" || p.status == "steering")
    }

    fn running_turn(&self, sid: &str) -> i64 {
        let queue = self.store.list_queued_prompts(sid).unwrap_or_default();
        queue
            .iter()
            .find(|p| p.status == "running")
            .map_or(0, |p| p.id)
    }

    fn insert(&self, a: &Approval) -> StoreResult<usize> {
        self.store.with_conn(|c| {
            c.execute(
                &format!("INSERT INTO approvals ({COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"),
                params![
                    a.id,
                    a.session_id,
                    a.turn,
                    a.tool,
                    a.category,
                    a.input.to_string(),
                    a.status,
                    a.decided_by,
                    a.created_at,
                    a.decided_at
                ],
            )
        })
    }

    pub fn get(&self, id: &str) -> StoreResult<Option<Approval>> {
        let sql = format!("SELECT {COLS} FROM approvals WHERE id = ?1");
        self.store
            .with_conn(|c| c.query_row(&sql, [id], row).optional())
    }

    /// Approvals, oldest first, filtered by status and session when given.
    pub fn list(
        &self,
        status: Option<&str>,
        session_id: Option<&str>,
    ) -> StoreResult<Vec<Approval>> {
        let sql = format!(
            "SELECT {COLS} FROM approvals WHERE (?1 IS NULL OR status = ?1)
             AND (?2 IS NULL OR session_id = ?2) ORDER BY created_at, rowid"
        );
        self.store.with_conn(|c| {
            let mut stmt = c.prepare(&sql)?;
            stmt.query_map(params![status, session_id], row)?.collect()
        })
    }

    /// Ends a pending approval in `status` and publishes `approval_resolved`.
    /// None if it was no longer pending.
    fn finish(&self, id: &str, status: &str, by: &str) -> StoreResult<Option<Approval>> {
        let n = self.store.with_conn(|c| {
            c.execute(
                "UPDATE approvals SET status = ?2, decided_by = ?3, decided_at = ?4
                 WHERE id = ?1 AND status = 'pending'",
                params![id, status, by, unix_now()],
            )
        })?;
        if n == 0 {
            return Ok(None);
        }
        let a = self.get(id)?;
        self.events
            .publish(json!({"type": "approval_resolved", "approval": a}));
        Ok(a)
    }

    /// Answers a pending approval; `always` also grants the same call from now
    /// on. A question takes only `answer` or `deny`.
    pub fn answer(&self, id: &str, ans: &Answer) -> Result<Approval, ApprovalError> {
        if !["allow", "deny", "always", "answer"].contains(&ans.decision.as_str()) {
            return Err(ApprovalError::BadRequest(format!(
                "unknown decision: {}",
                ans.decision
            )));
        }
        let mut waiters = self.lock();
        let a = self
            .get(id)?
            .ok_or_else(|| ApprovalError::NotFound(id.into()))?;
        if a.status != "pending" {
            return Err(ApprovalError::Conflict(format!("already {}", a.status)));
        }
        let question = a.category == QUESTION;
        if ans.decision != "deny" && (ans.decision == "answer") != question {
            let takes = if question { "answer" } else { "allow, always" };
            return Err(ApprovalError::BadRequest(format!(
                "{} takes {takes} or deny",
                a.tool
            )));
        }
        let updated_input = if ans.decision == "answer" {
            answered_input(&a.input, &ans.answers).map_err(ApprovalError::BadRequest)?
        } else {
            a.input.clone()
        };
        if ans.decision == "always" {
            self.store
                .create_grant(&self.grant_for(&a, ans.scope.as_deref())?)?;
        }
        let (status, decision) = if ans.decision == "deny" {
            let message = ans
                .message
                .clone()
                .unwrap_or_else(|| "denied by user".into());
            ("denied", Decision::Deny { message })
        } else {
            ("allowed", Decision::Allow { updated_input })
        };
        let done = self.finish(id, status, "user")?;
        let done = done.ok_or_else(|| ApprovalError::Conflict("already answered".into()))?;
        if let Some(w) = waiters.get_mut(id) {
            w.decision = Some(decision);
        }
        self.wake.notify_all();
        Ok(done)
    }

    fn grant_for(&self, a: &Approval, scope: Option<&str>) -> Result<CreateGrant, ApprovalError> {
        let scope = scope.unwrap_or("session");
        let scope_id = match scope {
            "session" => a.session_id.clone(),
            "machine" => self.host.clone(),
            "project" => match self.store.get_session(&a.session_id)? {
                Some(s) => s.project,
                None => return Err(ApprovalError::BadRequest("the session is gone".into())),
            },
            _ => String::new(),
        };
        Ok(CreateGrant {
            scope: scope.into(),
            scope_id,
            tool: a.tool.clone(),
            pattern: a.pattern.clone(),
        })
    }

    /// Stop on the turn: every pending approval of `sid` denies (M6-R3).
    pub fn cancel_session(&self, sid: &str) -> usize {
        let mut waiters = self.lock();
        let mut n = 0;
        for (id, w) in waiters.iter_mut().filter(|(_, w)| w.session_id == sid) {
            if let Ok(Some(_)) = self.finish(id, "cancelled", "stop") {
                w.decision = Some(stopped());
                n += 1;
            }
        }
        self.wake.notify_all();
        n
    }

    /// At boot nobody waits on an old pending row: each one expires.
    pub fn expire_left_pending(&self) -> StoreResult<usize> {
        let _waiters = self.lock();
        let mut n = 0;
        for a in self.list(Some("pending"), None)? {
            n += self.finish(&a.id, "expired", "restart")?.is_some() as usize;
        }
        Ok(n)
    }
}

fn stopped() -> Decision {
    Decision::Deny {
        message: "stopped by user".into(),
    }
}

impl IntoResponse for ApprovalError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            ApprovalError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApprovalError::NotFound(m) => {
                (StatusCode::NOT_FOUND, format!("approval not found: {m}"))
            }
            ApprovalError::Conflict(m) => (StatusCode::CONFLICT, m),
            ApprovalError::Store(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        error(code, msg)
    }
}

#[derive(Deserialize)]
pub struct ListQuery {
    status: Option<String>,
    session_id: Option<String>,
}

pub async fn list_approvals(State(svc): State<AppState>, Query(q): Query<ListQuery>) -> Response {
    match svc
        .approvals
        .list(q.status.as_deref(), q.session_id.as_deref())
    {
        Ok(list) => Json(json!({ "approvals": list })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn answer_approval(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    req: Result<Json<Answer>, JsonRejection>,
) -> Response {
    let ans = match body(req) {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let res = tokio::task::spawn_blocking(move || svc.approvals.answer(&id, &ans)).await;
    match res {
        Ok(Ok(a)) => Json(json!({ "approval": a })).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
