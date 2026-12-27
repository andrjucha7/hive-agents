//! Per-server MCP logs: stderr lines and request/answer summaries of the test
//! connection, at most 500 rows per server. Lines are redacted before they get here.

use super::McpError;
use super::client::LogLine;
use crate::server::AppState;
use crate::store::{Store, unix_now};
use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const KEEP: i64 = 500;

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub ts: i64,
    pub level: String,
    pub line: String,
}

impl Store {
    fn ensure_mcp_logs(&self) -> rusqlite::Result<()> {
        self.ensure_mcp_tables()?;
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS mcp_logs (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                   ts INTEGER NOT NULL,
                   level TEXT NOT NULL,
                   line TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS mcp_logs_server ON mcp_logs (server_id, id);",
            )
        })
    }

    /// Appends lines and drops all but the newest 500 of the server.
    pub fn append_mcp_logs(&self, id: &str, lines: &[LogLine]) -> Result<(), McpError> {
        self.ensure_mcp_logs()?;
        let ts = unix_now();
        Ok(self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            for l in lines {
                conn.execute(
                    "INSERT INTO mcp_logs (server_id, ts, level, line) VALUES (?1, ?2, ?3, ?4)",
                    params![id, ts, l.level, l.line],
                )?;
            }
            conn.execute(
                "DELETE FROM mcp_logs WHERE server_id = ?1 AND id NOT IN
                   (SELECT id FROM mcp_logs WHERE server_id = ?1 ORDER BY id DESC LIMIT ?2)",
                params![id, KEEP],
            )?;
            tx.commit()
        })?)
    }

    /// The newest `limit` rows of a server, oldest first.
    pub fn mcp_logs(&self, id: &str, limit: i64) -> Result<Vec<LogEntry>, McpError> {
        self.ensure_mcp_logs()?;
        Ok(self.with_conn(|conn| {
            let mut rows = conn
                .prepare(
                    "SELECT ts, level, line FROM mcp_logs WHERE server_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )?
                .query_map(params![id, limit], |r| {
                    Ok(LogEntry {
                        ts: r.get(0)?,
                        level: r.get(1)?,
                        line: r.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows.reverse();
            Ok(rows)
        })?)
    }
}

#[derive(Deserialize)]
pub struct LogQuery {
    limit: Option<i64>,
}

/// `GET /api/mcp/servers/{id}/logs?limit=` (default and maximum 500).
pub async fn logs(
    State(svc): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LogQuery>,
) -> Result<Json<Value>, McpError> {
    if svc.store.get_mcp_server(&id)?.is_none() {
        return Err(McpError::NotFound(id));
    }
    let limit = q.limit.unwrap_or(KEEP).clamp(1, KEEP);
    Ok(Json(json!({ "logs": svc.store.mcp_logs(&id, limit)? })))
}
