pub mod run;

use crate::store::{Store, unix_now};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnippetKind {
    #[default]
    Prompt,
    Command,
    Sequence,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub id: String,
    pub name: String,
    pub kind: SnippetKind,
    pub folder: String,
    pub favorite: bool,
    pub slash: Option<String>,
    pub shortcut: Option<String>,
    pub tags: Vec<String>,
    pub content: String,
    pub steps: Vec<String>,
    pub variables: Vec<Variable>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A snippet without id or timestamps: the body of create, update and an export entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSnippetRequest {
    pub name: String,
    #[serde(default)]
    pub kind: SnippetKind,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub slash: Option<String>,
    #[serde(default)]
    pub shortcut: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub variables: Vec<Variable>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SnippetFilter {
    pub q: Option<String>,
    /// "" or absent: every folder; else this folder and the folders under it.
    pub folder: Option<String>,
    pub favorite: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportMode {
    Merge,
    Replace,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Renamed {
    pub name: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    pub content: String,
    pub steps: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnippetError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Store(String),
}

impl From<rusqlite::Error> for SnippetError {
    fn from(e: rusqlite::Error) -> Self {
        SnippetError::Store(e.to_string())
    }
}

impl IntoResponse for SnippetError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            SnippetError::Invalid(m) => (StatusCode::BAD_REQUEST, m),
            SnippetError::Conflict(m) => (StatusCode::CONFLICT, m),
            SnippetError::NotFound(m) => (StatusCode::NOT_FOUND, format!("not found: {m}")),
            SnippetError::Store(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (code, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

/// The `{{name}}` placeholders in `text`, in order.
fn placeholders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        out.push(after[..end].trim().to_string());
        rest = &after[end + 2..];
    }
    out
}

fn texts(req: &CreateSnippetRequest) -> impl Iterator<Item = &String> {
    std::iter::once(&req.content).chain(req.steps.iter())
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Trim the request and check it on its own (not against other snippets).
pub fn normalize(mut req: CreateSnippetRequest) -> Result<CreateSnippetRequest, SnippetError> {
    let bad = |m: String| Err(SnippetError::Invalid(m));
    req.name = req.name.trim().to_string();
    if req.name.is_empty() {
        return bad("snippet name is required".into());
    }
    match req.kind {
        SnippetKind::Sequence
            if req.steps.is_empty() || req.steps.iter().any(|s| s.trim().is_empty()) =>
        {
            return bad("a sequence needs steps, none of them empty".into());
        }
        SnippetKind::Prompt | SnippetKind::Command if req.content.trim().is_empty() => {
            return bad("snippet content is required".into());
        }
        SnippetKind::Prompt | SnippetKind::Command if !req.steps.is_empty() => {
            return bad("only a sequence has steps".into());
        }
        _ => {}
    }
    req.folder = req.folder.trim().trim_matches('/').to_string();
    if !req.folder.is_empty() && req.folder.split('/').any(|p| p.trim().is_empty()) {
        return bad(format!("folder {:?} has an empty part", req.folder));
    }
    req.slash = req
        .slash
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(s) = &req.slash
        && !s
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return bad(format!("slash {s:?} may only use a-z, 0-9 and -"));
    }
    req.shortcut = req
        .shortcut
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut declared = HashSet::new();
    for v in &req.variables {
        if !valid_name(&v.name) || !declared.insert(v.name.as_str()) {
            return bad(format!(
                "variable {:?} is invalid or declared twice",
                v.name
            ));
        }
    }
    let used: HashSet<String> = texts(&req).flat_map(|t| placeholders(t)).collect();
    if let Some(u) = used.iter().find(|u| !declared.contains(u.as_str())) {
        return bad(format!("{{{{{u}}}}} is not a declared variable"));
    }
    if let Some(d) = declared.iter().find(|d| !used.contains(**d)) {
        return bad(format!("variable {d:?} is declared but not used"));
    }
    Ok(req)
}

fn fill(text: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        out.push_str(&rest[..start]);
        out.push_str(values.get(after[..end].trim()).map_or("", String::as_str));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Fill the snippet's placeholders from `values`, then from the defaults.
/// Err lists the variables that have neither.
pub fn render(
    snippet: &Snippet,
    values: &HashMap<String, String>,
) -> Result<Rendered, Vec<String>> {
    let mut all = HashMap::new();
    let mut missing = BTreeSet::new();
    for v in &snippet.variables {
        match values.get(&v.name).or(v.default.as_ref()) {
            Some(val) => {
                all.insert(v.name.clone(), val.clone());
            }
            None => {
                missing.insert(v.name.clone());
            }
        }
    }
    if !missing.is_empty() {
        return Err(missing.into_iter().collect());
    }
    Ok(Rendered {
        content: fill(&snippet.content, &all),
        steps: snippet.steps.iter().map(|s| fill(s, &all)).collect(),
    })
}

const COLUMNS: &str = "id, name, tags_json, content, created_at, updated_at,
    kind, folder, favorite, slash, shortcut, steps_json, variables_json";

fn row_to_snippet(r: &rusqlite::Row<'_>) -> rusqlite::Result<Snippet> {
    let json = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    let kind: String = r.get(6)?;
    Ok(Snippet {
        id: r.get(0)?,
        name: r.get(1)?,
        tags: serde_json::from_str(&json(2)?).unwrap_or_default(),
        content: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        kind: serde_json::from_value(serde_json::Value::String(kind)).unwrap_or_default(),
        folder: r.get(7)?,
        favorite: r.get(8)?,
        slash: r.get(9)?,
        shortcut: r.get(10)?,
        steps: serde_json::from_str(&json(11)?).unwrap_or_default(),
        variables: serde_json::from_str(&json(12)?).unwrap_or_default(),
    })
}

fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

fn kind_str(k: SnippetKind) -> String {
    to_json(&k).trim_matches('"').to_string()
}

/// Conflict if another snippet than `except` holds the request's slash or shortcut.
fn check_unique(
    tx: &Transaction<'_>,
    req: &CreateSnippetRequest,
    except: &str,
) -> Result<(), SnippetError> {
    for (col, val) in [("slash", &req.slash), ("shortcut", &req.shortcut)] {
        let Some(val) = val else { continue };
        let taken = tx
            .prepare(&format!(
                "SELECT 1 FROM snippets WHERE {col} = ?1 AND id != ?2"
            ))?
            .exists(params![val, except])?;
        if taken {
            return Err(SnippetError::Conflict(format!("{col} {val:?} is taken")));
        }
    }
    Ok(())
}

fn insert(tx: &Transaction<'_>, req: &CreateSnippetRequest) -> rusqlite::Result<String> {
    let id = Uuid::new_v4().to_string();
    tx.execute(
        &format!("INSERT INTO snippets ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"),
        params![
            id, req.name, to_json(&req.tags), req.content, unix_now(), kind_str(req.kind), req.folder,
            req.favorite, req.slash, req.shortcut, to_json(&req.steps), to_json(&req.variables)
        ],
    )?;
    Ok(id)
}

impl Store {
    pub fn init_snippet_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS snippets (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   tags_json TEXT NOT NULL,
                   content TEXT NOT NULL,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 -- The commands that run now; one left at the start of hived was interrupted.
                 CREATE TABLE IF NOT EXISTS snippet_runs (
                   id TEXT PRIMARY KEY,
                   session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   snippet_id TEXT NOT NULL,
                   command TEXT NOT NULL,
                   started_at INTEGER NOT NULL,
                   stop INTEGER NOT NULL DEFAULT 0
                 );",
            )?;
            // Snippets from before M6 S7 become prompts at the root. Each column is
            // checked on its own, so a migration cut short finishes on the next start.
            for (col, def) in [
                ("kind", "TEXT NOT NULL DEFAULT 'prompt'"),
                ("folder", "TEXT NOT NULL DEFAULT ''"),
                ("favorite", "INTEGER NOT NULL DEFAULT 0"),
                ("slash", "TEXT"),
                ("shortcut", "TEXT"),
                ("steps_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("variables_json", "TEXT NOT NULL DEFAULT '[]'"),
            ] {
                let has = conn
                    .prepare("SELECT 1 FROM pragma_table_info('snippets') WHERE name = ?1")?
                    .exists(params![col])?;
                if !has {
                    conn.execute_batch(&format!("ALTER TABLE snippets ADD COLUMN {col} {def};"))?;
                }
            }
            conn.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS snippets_slash ON snippets(slash) WHERE slash IS NOT NULL;
                 CREATE UNIQUE INDEX IF NOT EXISTS snippets_shortcut ON snippets(shortcut) WHERE shortcut IS NOT NULL;",
            )
        })
    }

    fn snippet_where(&self, column: &str, arg: &str) -> rusqlite::Result<Option<Snippet>> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {COLUMNS} FROM snippets WHERE {column} = ?1"),
                params![arg],
                row_to_snippet,
            )
            .optional()
        })
    }

    pub fn get_snippet(&self, id: &str) -> rusqlite::Result<Option<Snippet>> {
        self.snippet_where("id", id)
    }

    pub fn get_snippet_by_slash(&self, slash: &str) -> rusqlite::Result<Option<Snippet>> {
        self.snippet_where("slash", slash)
    }

    fn loaded(&self, id: &str) -> Result<Snippet, SnippetError> {
        self.get_snippet(id)?
            .ok_or_else(|| SnippetError::NotFound(id.to_string()))
    }

    pub fn create_snippet(&self, req: &CreateSnippetRequest) -> Result<Snippet, SnippetError> {
        let req = normalize(req.clone())?;
        let id = self.with_tx(|tx| {
            check_unique(tx, &req, "")?;
            Ok(insert(tx, &req)?)
        })?;
        self.loaded(&id)
    }

    pub fn update_snippet(
        &self,
        id: &str,
        req: &CreateSnippetRequest,
    ) -> Result<Snippet, SnippetError> {
        let req = normalize(req.clone())?;
        self.with_tx(|tx| {
            if !tx.prepare("SELECT 1 FROM snippets WHERE id = ?1")?.exists(params![id])? {
                return Err(SnippetError::NotFound(id.to_string()));
            }
            check_unique(tx, &req, id)?;
            tx.execute(
                "UPDATE snippets SET name = ?2, tags_json = ?3, content = ?4, updated_at = ?5, kind = ?6,
                   folder = ?7, favorite = ?8, slash = ?9, shortcut = ?10, steps_json = ?11, variables_json = ?12
                 WHERE id = ?1",
                params![
                    id, req.name, to_json(&req.tags), req.content, unix_now(), kind_str(req.kind), req.folder,
                    req.favorite, req.slash, req.shortcut, to_json(&req.steps), to_json(&req.variables)
                ],
            )?;
            Ok(())
        })?;
        self.loaded(id)
    }

    pub fn list_snippets(&self, filter: &SnippetFilter) -> rusqlite::Result<Vec<Snippet>> {
        let all = self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLUMNS} FROM snippets ORDER BY updated_at DESC, name"
            ))?;
            let rows = stmt.query_map([], row_to_snippet)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let q = filter
            .q
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        let folder = filter
            .folder
            .as_deref()
            .unwrap_or("")
            .trim()
            .trim_matches('/');
        Ok(all
            .into_iter()
            .filter(|s| filter.favorite.is_none_or(|f| s.favorite == f))
            .filter(|s| {
                folder.is_empty()
                    || s.folder == folder
                    || s.folder
                        .strip_prefix(folder)
                        .is_some_and(|r| r.starts_with('/'))
            })
            .filter(|s| {
                q.is_empty()
                    || s.name.to_lowercase().contains(&q)
                    || s.content.to_lowercase().contains(&q)
                    || s.steps.iter().any(|t| t.to_lowercase().contains(&q))
                    || s.tags.iter().any(|t| t.to_lowercase().contains(&q))
            })
            .collect())
    }

    pub fn delete_snippet(&self, id: &str) -> rusqlite::Result<bool> {
        let n =
            self.with_conn(|conn| conn.execute("DELETE FROM snippets WHERE id = ?1", params![id]))?;
        Ok(n > 0)
    }

    pub fn export_snippets(&self) -> rusqlite::Result<Vec<CreateSnippetRequest>> {
        let mut all = self.list_snippets(&SnippetFilter::default())?;
        all.sort_by(|a, b| (&a.folder, &a.name).cmp(&(&b.folder, &b.name)));
        Ok(all
            .into_iter()
            .map(|s| CreateSnippetRequest {
                name: s.name,
                kind: s.kind,
                folder: s.folder,
                favorite: s.favorite,
                slash: s.slash,
                shortcut: s.shortcut,
                tags: s.tags,
                content: s.content,
                steps: s.steps,
                variables: s.variables,
            })
            .collect())
    }

    /// Check every entry first, then write all of them in one transaction.
    /// A slash that is taken gets a `-2`, `-3` … suffix; a taken shortcut is a conflict.
    pub fn import_snippets(
        &self,
        mode: ImportMode,
        entries: Vec<CreateSnippetRequest>,
    ) -> Result<Vec<Renamed>, SnippetError> {
        let entries = entries
            .into_iter()
            .map(normalize)
            .collect::<Result<Vec<_>, _>>()?;
        self.with_tx(|tx| {
            if mode == ImportMode::Replace {
                tx.execute("DELETE FROM snippets", [])?;
            }
            let column = |col: &str| -> rusqlite::Result<HashSet<String>> {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {col} FROM snippets WHERE {col} IS NOT NULL"
                ))?;
                stmt.query_map([], |r| r.get(0))?.collect()
            };
            let (mut slashes, mut shortcuts) = (column("slash")?, column("shortcut")?);
            let mut renamed = Vec::new();
            for mut e in entries {
                if let Some(s) = &e.shortcut
                    && !shortcuts.insert(s.clone())
                {
                    return Err(SnippetError::Conflict(format!("shortcut {s:?} is taken")));
                }
                if let Some(s) = e.slash.clone() {
                    let free = std::iter::once(s.clone())
                        .chain((2..).map(|n| format!("{s}-{n}")))
                        .find(|c| !slashes.contains(c))
                        .unwrap_or_default();
                    if free != s {
                        renamed.push(Renamed {
                            name: e.name.clone(),
                            from: s,
                            to: free.clone(),
                        });
                    }
                    slashes.insert(free.clone());
                    e.slash = Some(free);
                }
                insert(tx, &e)?;
            }
            Ok(renamed)
        })
    }

    fn with_tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, SnippetError>,
    ) -> Result<T, SnippetError> {
        let mut out = None;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let res = f(&tx);
            if res.is_ok() {
                tx.commit()?;
            }
            out = Some(res);
            Ok(())
        })?;
        out.unwrap_or_else(|| Err(SnippetError::Store("transaction did not run".into())))
    }
}
