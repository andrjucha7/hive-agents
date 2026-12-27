//! MCP server rows, write-only secret values and per-tool rules in SQLite.

use super::client::{Outcome, Status, Tool};
use super::{
    Availability, McpError, SecretState, Server, ServerInput, check_rule, tag, untag, validate,
};
use crate::store::{Store, unix_now};
use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, params};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

type Res<T> = Result<T, McpError>;

const COLUMNS: &str = "id, name, transport, command, args_json, url, env_keys_json, \
    header_keys_json, auth, enabled, availability_json, created_at, updated_at";

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "[]".into())
}

fn from_json<T: serde::de::DeserializeOwned + Default>(s: String) -> T {
    serde_json::from_str(&s).unwrap_or_default()
}

fn row_to_server(r: &Row) -> rusqlite::Result<Server> {
    let def = ServerInput {
        name: r.get(1)?,
        transport: untag(&r.get::<_, String>(2)?),
        command: r.get(3)?,
        args: from_json(r.get(4)?),
        url: r.get(5)?,
        env_keys: from_json(r.get(6)?),
        header_keys: from_json(r.get(7)?),
        auth: untag(&r.get::<_, String>(8)?),
        enabled: r.get(9)?,
        availability: from_json::<Availability>(r.get(10)?),
    };
    Ok(Server {
        id: r.get(0)?,
        def,
        secrets: Vec::new(),
        tools: BTreeMap::new(),
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

/// Adds which keys have a stored value (never the value) and the tool rules.
fn fill(conn: &Connection, mut s: Server) -> rusqlite::Result<Server> {
    let stored: BTreeSet<String> = conn
        .prepare("SELECT key FROM mcp_secrets WHERE server_id = ?1")?
        .query_map(params![s.id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let keys: BTreeSet<&String> = s.def.keys().chain(&stored).collect();
    s.secrets = keys
        .into_iter()
        .map(|k| SecretState {
            key: k.clone(),
            set: stored.contains(k),
        })
        .collect();
    s.tools = conn
        .prepare("SELECT tool, value FROM mcp_tool_rules WHERE server_id = ?1")?
        .query_map(params![s.id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(s)
}

fn load(conn: &Connection, id: &str) -> rusqlite::Result<Option<Server>> {
    let s = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM mcp_servers WHERE id = ?1"),
            params![id],
            row_to_server,
        )
        .optional()?;
    s.map(|s| fill(conn, s)).transpose()
}

pub(crate) fn all(conn: &Connection) -> rusqlite::Result<Vec<Server>> {
    let rows: Vec<Server> = conn
        .prepare(&format!("SELECT {COLUMNS} FROM mcp_servers ORDER BY name"))?
        .query_map([], row_to_server)?
        .collect::<Result<_, _>>()?;
    rows.into_iter().map(|s| fill(conn, s)).collect()
}

/// Creates or replaces a valid server and drops the stored values of undeclared keys.
/// A server that now runs something else (transport, url, command or args) loses
/// every stored value (M6-R39, M6-R77, M6-R80). Call it in a transaction: a refused write
/// must drop nothing.
pub(crate) fn write(conn: &Connection, id: &str, s: &ServerInput) -> rusqlite::Result<usize> {
    let keep = to_json(&s.keys().collect::<Vec<_>>());
    conn.execute(
        "DELETE FROM mcp_secrets WHERE server_id = ?1 AND EXISTS (
           SELECT 1 FROM mcp_servers WHERE id = ?1
             AND (transport IS NOT ?2 OR url IS NOT ?3 OR command IS NOT ?4
               OR args_json IS NOT ?5))",
        params![id, tag(&s.transport), s.url, s.command, to_json(&s.args)],
    )?;
    conn.execute(
        &format!(
            "INSERT INTO mcp_servers ({COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
             ON CONFLICT (id) DO UPDATE SET name = ?2, transport = ?3, command = ?4,
               args_json = ?5, url = ?6, env_keys_json = ?7, header_keys_json = ?8,
               auth = ?9, enabled = ?10, availability_json = ?11, updated_at = ?12"
        ),
        params![
            id,
            s.name,
            tag(&s.transport),
            s.command,
            to_json(&s.args),
            s.url,
            to_json(&s.env_keys),
            to_json(&s.header_keys),
            tag(&s.auth),
            s.enabled,
            to_json(&s.availability),
            unix_now()
        ],
    )?;
    conn.execute(
        "DELETE FROM mcp_secrets WHERE server_id = ?1
           AND key NOT IN (SELECT value FROM json_each(?2))",
        params![id, keep],
    )
}

/// A UNIQUE violation is a name clash (409); anything else is a store error.
fn write_err(name: &str, e: rusqlite::Error) -> McpError {
    match e.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => {
            McpError::Conflict(format!("an MCP server named {name:?} exists"))
        }
        _ => e.into(),
    }
}

impl Store {
    pub(crate) fn ensure_mcp_tables(&self) -> rusqlite::Result<()> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS mcp_servers (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL UNIQUE,
                   transport TEXT NOT NULL,
                   command TEXT,
                   args_json TEXT NOT NULL,
                   url TEXT,
                   env_keys_json TEXT NOT NULL,
                   header_keys_json TEXT NOT NULL,
                   auth TEXT NOT NULL,
                   enabled INTEGER NOT NULL,
                   availability_json TEXT NOT NULL,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS mcp_secrets (
                   server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                   key TEXT NOT NULL,
                   value TEXT NOT NULL,
                   PRIMARY KEY (server_id, key)
                 );
                 CREATE TABLE IF NOT EXISTS mcp_tool_rules (
                   server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                   tool TEXT NOT NULL,
                   value TEXT NOT NULL,
                   PRIMARY KEY (server_id, tool)
                 );
                 CREATE TABLE IF NOT EXISTS mcp_tools (
                   server_id TEXT NOT NULL REFERENCES mcp_servers(id) ON DELETE CASCADE,
                   name TEXT NOT NULL,
                   description TEXT,
                   PRIMARY KEY (server_id, name)
                 );
                 CREATE TABLE IF NOT EXISTS mcp_status (
                   server_id TEXT PRIMARY KEY REFERENCES mcp_servers(id) ON DELETE CASCADE,
                   status TEXT NOT NULL,
                   checked_at INTEGER NOT NULL,
                   error TEXT
                 );",
            )
        })
    }

    pub fn list_mcp_servers(&self) -> Res<Vec<Server>> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(all)?)
    }

    pub fn get_mcp_server(&self, id: &str) -> Res<Option<Server>> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(|conn| load(conn, id))?)
    }

    pub fn find_mcp_server(&self, name: &str) -> Res<Option<Server>> {
        self.ensure_mcp_tables()?;
        let id: Option<String> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT id FROM mcp_servers WHERE name = ?1",
                params![name],
                |r| r.get(0),
            )
            .optional()
        })?;
        match id {
            Some(id) => self.get_mcp_server(&id),
            None => Ok(None),
        }
    }

    pub fn create_mcp_server(&self, s: &ServerInput) -> Res<Server> {
        self.save_mcp_server(&Uuid::new_v4().to_string(), s)
    }

    /// Replaces the definition; `write` says which stored values are dropped.
    pub fn update_mcp_server(&self, id: &str, s: &ServerInput) -> Res<Server> {
        self.must_mcp_server(id)?;
        self.save_mcp_server(id, s)
    }

    fn save_mcp_server(&self, id: &str, s: &ServerInput) -> Res<Server> {
        validate(s)?;
        self.ensure_mcp_tables()?;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            write(&tx, id, s)?;
            tx.commit()
        })
        .map_err(|e| write_err(&s.name, e))?;
        self.must_mcp_server(id)
    }

    fn must_mcp_server(&self, id: &str) -> Res<Server> {
        self.get_mcp_server(id)?
            .ok_or_else(|| McpError::NotFound(id.into()))
    }

    /// Deletes a server; its stored values and tool rules cascade.
    pub fn delete_mcp_server(&self, id: &str) -> Res<bool> {
        self.ensure_mcp_tables()?;
        let n = self
            .with_conn(|conn| conn.execute("DELETE FROM mcp_servers WHERE id = ?1", params![id]))?;
        Ok(n > 0)
    }

    /// Stores (Some) or removes (None) a value for each key. Every key must be declared.
    pub fn set_mcp_secrets(&self, id: &str, pairs: &[(String, Option<String>)]) -> Res<Server> {
        let server = self.must_mcp_server(id)?;
        let declared: BTreeSet<&String> = server.def.keys().collect();
        if let Some((k, _)) = pairs.iter().find(|(k, _)| !declared.contains(k)) {
            return Err(McpError::Invalid(format!(
                "{k} is not an env or header key of this server"
            )));
        }
        self.with_conn(|conn| {
            for (key, value) in pairs {
                match value {
                    Some(v) => conn.execute(
                        "INSERT INTO mcp_secrets (server_id, key, value) VALUES (?1, ?2, ?3)
                         ON CONFLICT (server_id, key) DO UPDATE SET value = ?3",
                        params![id, key, v],
                    )?,
                    None => conn.execute(
                        "DELETE FROM mcp_secrets WHERE server_id = ?1 AND key = ?2",
                        params![id, key],
                    )?,
                };
            }
            Ok(())
        })?;
        self.must_mcp_server(id)
    }

    /// Sets a tool to allow, ask or deny, or clears its rule when `value` is None.
    pub fn set_mcp_tool_rule(&self, id: &str, tool: &str, value: Option<&str>) -> Res<Server> {
        check_rule(tool, value.unwrap_or("allow"))?;
        self.must_mcp_server(id)?;
        self.with_conn(|conn| match value {
            Some(v) => conn.execute(
                "INSERT INTO mcp_tool_rules (server_id, tool, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT (server_id, tool) DO UPDATE SET value = ?3",
                params![id, tool, v],
            ),
            None => conn.execute(
                "DELETE FROM mcp_tool_rules WHERE server_id = ?1 AND tool = ?2",
                params![id, tool],
            ),
        })?;
        self.must_mcp_server(id)
    }

    /// The stored secret values of a server, for a test connection only.
    pub(crate) fn mcp_secret_values(&self, id: &str) -> Res<BTreeMap<String, String>> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(|conn| {
            conn.prepare("SELECT key, value FROM mcp_secrets WHERE server_id = ?1")?
                .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })?)
    }

    /// Stores a test result. Only a successful test replaces the tool list.
    pub fn save_mcp_check(&self, id: &str, out: &Outcome, checked_at: i64) -> Res<()> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO mcp_status (server_id, status, checked_at, error)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, out.status.as_str(), checked_at, out.error],
            )?;
            if out.status == Status::Ok {
                conn.execute("DELETE FROM mcp_tools WHERE server_id = ?1", params![id])?;
                for t in &out.tools {
                    conn.execute(
                        "INSERT OR REPLACE INTO mcp_tools (server_id, name, description)
                         VALUES (?1, ?2, ?3)",
                        params![id, t.name, t.description],
                    )?;
                }
            }
            Ok(())
        })?)
    }

    /// The listed tools and the last test result, if any.
    pub fn mcp_check(&self, id: &str) -> Res<(Vec<Tool>, Option<Check>)> {
        self.ensure_mcp_tables()?;
        Ok(self.with_conn(|conn| {
            let tools = conn
                .prepare(
                    "SELECT name, description FROM mcp_tools WHERE server_id = ?1 ORDER BY rowid",
                )?
                .query_map(params![id], |r| {
                    Ok(Tool {
                        name: r.get(0)?,
                        description: r.get(1)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            let check = conn
                .query_row(
                    "SELECT status, checked_at, error FROM mcp_status WHERE server_id = ?1",
                    params![id],
                    |r| {
                        Ok(Check {
                            status: r.get(0)?,
                            checked_at: r.get(1)?,
                            error: r.get(2)?,
                        })
                    },
                )
                .optional()?;
            Ok((tools, check))
        })?)
    }
}

/// The last test result of a server.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Check {
    pub status: String,
    pub checked_at: i64,
    pub error: Option<String>,
}
