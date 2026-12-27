//! The Director's instructions. Each change is a new version; a version is
//! never edited or deleted. Version 0 is the built-in default. A version keeps
//! the ids of the learnings promoted into it, so a rollback also takes back
//! their promotion (M6-R125).

use super::learnings::{Learning, LearningError, read_learning};
use super::{JsonBody, changed, error};
use crate::server::AppState;
use crate::store::{Store, StoreResult, unix_now};
use crate::supervisor::Supervisor;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

const DEFAULT_TEXT: &str = "\
You are the Director of Hive. You watch the user's coding sessions and help them continue.

- Answer as the user would answer, from what the user taught you.
- When you are not sure what the user wants, ask the user. Do not guess.
- Leave merges, deletions, spending and secrets to the user.
- Keep answers short and concrete.
";

/// The section that promoted learnings go into.
const HEADING: &str = "## Learned from the user";

/// Unchanged lines around a diff hunk.
const CONTEXT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instructions {
    pub version: i64,
    pub text: String,
    /// All learnings promoted into this version.
    pub learning_ids: Vec<String>,
    /// None for the built-in default.
    pub created_at: Option<i64>,
}

impl Instructions {
    fn built_in() -> Self {
        Self {
            version: 0,
            text: DEFAULT_TEXT.into(),
            learning_ids: Vec::new(),
            created_at: None,
        }
    }
}

#[derive(Debug)]
pub enum InstructionsError {
    Learning(LearningError),
    /// The base is not the current version, which is given.
    Stale(i64),
    NoVersion,
}

impl<E: Into<LearningError>> From<E> for InstructionsError {
    fn from(e: E) -> Self {
        Self::Learning(e.into())
    }
}

impl IntoResponse for InstructionsError {
    fn into_response(self) -> Response {
        match self {
            Self::Learning(e) => e.into_response(),
            Self::Stale(now) => {
                let msg = format!("the instructions changed: the current version is {now}");
                let body = json!({ "error": msg, "current_version": now });
                (StatusCode::CONFLICT, Json(body)).into_response()
            }
            Self::NoVersion => error(StatusCode::NOT_FOUND, "no such version"),
        }
    }
}

type Res<T> = Result<T, InstructionsError>;

fn with_store<T>(store: &Store, f: impl FnOnce(&Connection) -> Res<T>) -> Res<T> {
    store.with_conn(|c| Ok(f(c)))?
}

pub(super) fn init(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS director_instructions (
           version INTEGER PRIMARY KEY,
           text TEXT NOT NULL,
           learning_ids TEXT NOT NULL,
           created_at INTEGER NOT NULL
         );",
    )
}

const SELECT: &str = "SELECT version, text, learning_ids, created_at FROM director_instructions";

fn from_row(r: &Row) -> StoreResult<Instructions> {
    Ok(Instructions {
        version: r.get(0)?,
        text: r.get(1)?,
        learning_ids: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        created_at: r.get(3)?,
    })
}

fn read_current(c: &Connection) -> StoreResult<Instructions> {
    let sql = format!("{SELECT} ORDER BY version DESC LIMIT 1");
    let saved = c.query_row(&sql, [], from_row).optional()?;
    Ok(saved.unwrap_or_else(Instructions::built_in))
}

/// Saves `text` as the version after `last`.
fn append(c: &Connection, last: i64, text: String, ids: Vec<String>) -> StoreResult<Instructions> {
    let new = Instructions {
        version: last + 1,
        text,
        learning_ids: ids,
        created_at: Some(unix_now()),
    };
    c.execute(
        "INSERT INTO director_instructions (version, text, learning_ids, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            new.version,
            new.text,
            json!(new.learning_ids).to_string(),
            new.created_at
        ],
    )?;
    Ok(new)
}

/// The instructions a Director turn uses: the newest version, or the built-in
/// default when there is none.
pub fn current(store: &Store) -> StoreResult<Instructions> {
    store.with_conn(read_current)
}

/// All versions, newest first; the built-in default is the last.
pub fn list_versions(store: &Store) -> StoreResult<Vec<Instructions>> {
    let mut all: Vec<Instructions> = store.with_conn(|c| {
        c.prepare(&format!("{SELECT} ORDER BY version DESC"))?
            .query_map([], from_row)?
            .collect()
    })?;
    all.push(Instructions::built_in());
    Ok(all)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub base_version: i64,
    pub text: String,
    /// Unified diff from the base version to `text`.
    pub diff: String,
}

/// The current instructions with the learnings added. Saves nothing.
pub fn propose(store: &Store, ids: &[String]) -> Res<Proposal> {
    if ids.is_empty() {
        return Err(LearningError::Invalid("learning_ids is required".into()).into());
    }
    let (base, items) = with_store(store, |c| {
        let base = read_current(c)?;
        let promoted: HashSet<&str> = base.learning_ids.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                continue;
            }
            let l = read_learning(c, id)?;
            if promoted.contains(id.as_str()) {
                return Err(
                    LearningError::Invalid(format!("learning {id} is already promoted")).into(),
                );
            }
            items.push(bullet(&l));
        }
        Ok((base, items))
    })?;
    let text = with_items(&base.text, items);
    Ok(Proposal {
        base_version: base.version,
        diff: unified_diff(&base.text, &text, base.version),
        text,
    })
}

fn single_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line for a learning, with its scope when it is not global.
fn bullet(l: &Learning) -> String {
    let meaning = single_line(&l.meaning);
    match l.scope.split_once(':') {
        Some(("project", p)) => format!("- In project {}: {meaning}", single_line(p)),
        Some(("role", r)) => format!("- For the {r} role: {meaning}"),
        _ => format!("- {meaning}"),
    }
}

/// Adds the items at the end of the learned section, or in a new section at
/// the end of the text.
fn with_items(text: &str, items: Vec<String>) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let at = match lines.iter().position(|l| l.trim_end() == HEADING) {
        Some(h) => {
            let section = lines[h + 1..].iter().take_while(|l| !l.starts_with('#'));
            let used = section.collect::<Vec<_>>();
            h + 1
                + used
                    .iter()
                    .rposition(|l| !l.trim().is_empty())
                    .map_or(0, |i| i + 1)
        }
        None => {
            lines.extend(["".into(), HEADING.into(), "".into()]);
            lines.len()
        }
    };
    lines.splice(at..at, items);
    lines.join("\n") + "\n"
}

/// A unified diff with one hunk from the first to the last changed line. Both
/// texts end with a newline and are not empty.
fn unified_diff(old: &str, new: &str, version: i64) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (rest_a, rest_b) = (&a[same..], &b[same..]);
    let tail = rest_a
        .iter()
        .rev()
        .zip(rest_b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let start = same.saturating_sub(CONTEXT);
    let after = tail.min(CONTEXT);
    let (end_a, end_b) = (a.len() - tail, b.len() - tail);
    let mut out = format!(
        "--- version {version}\n+++ proposed\n@@ -{0},{1} +{0},{2} @@\n",
        start + 1,
        end_a + after - start,
        end_b + after - start
    );
    let parts = [
        (' ', &a[start..same]),
        ('-', &a[same..end_a]),
        ('+', &b[same..end_b]),
        (' ', &a[end_a..end_a + after]),
    ];
    for (sign, lines) in parts {
        for line in lines {
            out.push(sign);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Saves the text the user confirmed as a new version and marks `ids` as
/// promoted. Refused when `base` is no longer the current version.
pub fn save(sup: &Supervisor, base: i64, text: &str, ids: &[String]) -> Res<Instructions> {
    if text.trim().is_empty() {
        return Err(LearningError::Invalid("text is required".into()).into());
    }
    let text = text.replace("\r\n", "\n").trim_end().to_string() + "\n";
    let saved = with_store(&sup.store, |c| {
        let now = read_current(c)?;
        if now.version != base {
            return Err(InstructionsError::Stale(now.version));
        }
        let mut all = now.learning_ids;
        let mut have: HashSet<String> = all.iter().cloned().collect();
        let mut checked = HashSet::new();
        for id in ids {
            if checked.insert(id.as_str()) {
                read_learning(c, id)?;
                if have.insert(id.clone()) {
                    all.push(id.clone());
                }
            }
        }
        Ok(append(c, base, text, all)?)
    })?;
    changed(sup);
    Ok(saved)
}

/// Saves the text and the promotions of version `v` as a new version.
pub fn roll_back(sup: &Supervisor, v: i64) -> Res<Instructions> {
    let saved = with_store(&sup.store, |c| {
        let old = if v == 0 {
            Some(Instructions::built_in())
        } else {
            c.query_row(&format!("{SELECT} WHERE version = ?1"), [v], from_row)
                .optional()?
        }
        .ok_or(InstructionsError::NoVersion)?;
        Ok(append(
            c,
            read_current(c)?.version,
            old.text,
            old.learning_ids,
        )?)
    })?;
    changed(sup);
    Ok(saved)
}

fn parsed<T>(body: JsonBody<T>) -> Res<T> {
    body.map(|Json(t)| t)
        .map_err(|e| LearningError::Invalid(e.body_text()).into())
}

fn created(new: Instructions) -> Response {
    (StatusCode::CREATED, Json(json!({ "instructions": new }))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Promote {
    learning_ids: Vec<String>,
}

/// `POST /api/director/promote`: the proposed text and its diff; saves nothing.
pub async fn promote(State(svc): State<AppState>, body: JsonBody<Promote>) -> Res<Json<Proposal>> {
    propose(&svc.store, &parsed(body)?.learning_ids).map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirm {
    base_version: i64,
    text: String,
    /// The learnings this text promotes; none for a plain edit.
    #[serde(default)]
    learning_ids: Vec<String>,
}

/// `POST /api/director/instructions`: the user's confirmation. 409 when the
/// base version is stale.
pub async fn confirm(State(svc): State<AppState>, body: JsonBody<Confirm>) -> Res<Response> {
    let c = parsed(body)?;
    save(&svc, c.base_version, &c.text, &c.learning_ids).map(created)
}

/// `GET /api/director/instructions/history`
pub async fn history(State(svc): State<AppState>) -> Res<Response> {
    let all = list_versions(&svc.store)?;
    Ok(Json(json!({ "versions": all })).into_response())
}

/// Blocks cross-origin simple POSTs on routes that take no JSON body.
fn same_origin(headers: &HeaderMap) -> Result<(), Response> {
    if let Some(site) = headers.get("sec-fetch-site")
        && !site
            .to_str()
            .ok()
            .is_some_and(|s| matches!(s.trim(), "same-origin" | "none"))
    {
        return Err(error(StatusCode::FORBIDDEN, "cross-origin request refused"));
    }
    if let Some(ct) = headers.get(header::CONTENT_TYPE)
        && !ct
            .to_str()
            .ok()
            .and_then(|s| s.split(';').next())
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "content-type must be application/json",
        ));
    }
    Ok(())
}

/// `POST /api/director/instructions/rollback/{v}`
pub async fn rollback(
    State(svc): State<AppState>,
    headers: HeaderMap,
    Path(v): Path<i64>,
) -> Res<Response> {
    if let Err(resp) = same_origin(&headers) {
        return Ok(resp);
    }
    roll_back(&svc, v).map(created)
}
