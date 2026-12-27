//! The sync key (M6-R130): lets a member read `GET /api/config/global` and
//! nothing else. Only its hash is stored. `hived sync-token` manages the keys
//! from its own process, so every check reads the database.

use crate::inbox::activity;
use crate::passkey::hash_token;
use crate::store::{Store, StoreResult, unix_now};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use axum::Json;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

pub const PREFIX: &str = "hive_sync_";
pub const REFUSED_ERROR: &str = "sync key refused";
const LAST_USED_STEP: i64 = 60;
const MAX_NAME: usize = 64;
const USAGE: &str = "usage: hived sync-token create <name> | list | revoke <name>";

pub struct SyncToken {
    pub name: String,
    pub created_at: i64,
    pub last_used: Option<i64>,
}

fn has_table(c: &Connection) -> StoreResult<bool> {
    c.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_tokens'")?
        .exists([])
}

fn ensure(c: &Connection) -> StoreResult<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_tokens (
           name TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE,
           created_at INTEGER NOT NULL, last_used INTEGER);",
    )
}

/// The errors never repeat `name`: someone may paste a key there.
fn check_name(name: &str) -> Result<(), String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.is_empty() || name.len() > MAX_NAME || !name.chars().all(ok) {
        return Err(format!("a name has 1 to {MAX_NAME} letters, digits, '.', '_' or '-'"));
    }
    if name.starts_with(PREFIX) {
        return Err("that is a key, not a name".into());
    }
    Ok(())
}

fn log(store: &Store, kind: &str, name: &str) {
    activity::record_at(store, 0, &json!({ "type": kind, "name": name }), unix_now());
}

/// Makes a key for the machine `name` and returns it; it cannot be read again.
pub fn create(store: &Store, name: &str) -> Result<String, String> {
    check_name(name)?;
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| "no random bytes from the system")?;
    let key = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let added = store.with_conn(|c| {
        ensure(c)?;
        c.execute(
            "INSERT INTO sync_tokens (name, token_hash, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (name) DO NOTHING",
            params![name, hash_token(&key), unix_now()],
        )
    });
    if added.map_err(|e| e.to_string())? == 0 {
        return Err(format!("{name} already has a key; revoke it first"));
    }
    log(store, "sync_token_created", name);
    Ok(key)
}

fn list_conn(c: &Connection) -> StoreResult<Vec<SyncToken>> {
    if !has_table(c)? {
        return Ok(Vec::new());
    }
    c.prepare("SELECT name, created_at, last_used FROM sync_tokens ORDER BY name")?
        .query_map([], |r| {
            Ok(SyncToken { name: r.get(0)?, created_at: r.get(1)?, last_used: r.get(2)? })
        })?
        .collect()
}

pub fn list(store: &Store) -> StoreResult<Vec<SyncToken>> {
    store.with_conn(list_conn)
}

pub fn revoke(store: &Store, name: &str) -> Result<(), String> {
    check_name(name)?;
    let gone = store.with_conn(|c| {
        ensure(c)?;
        c.execute("DELETE FROM sync_tokens WHERE name = ?1", [name])
    });
    if gone.map_err(|e| e.to_string())? == 0 {
        return Err(format!("no sync key named {name}"));
    }
    log(store, "sync_token_revoked", name);
    Ok(())
}

/// Whether `key` is valid now; if so, notes the use at most once a minute.
fn verify(store: &Store, key: &str) -> StoreResult<bool> {
    let hash = hash_token(key);
    store.with_conn(|c| {
        if !has_table(c)? {
            return Ok(false);
        }
        let sql = "SELECT last_used FROM sync_tokens WHERE token_hash = ?1";
        let Some(last_used) = c
            .query_row(sql, [&hash], |r| r.get::<_, Option<i64>>(0))
            .optional()?
        else {
            return Ok(false);
        };
        let now = unix_now();
        if last_used.is_none_or(|t| now - t >= LAST_USED_STEP) {
            let sql = "UPDATE sync_tokens SET last_used = ?2 \
                       WHERE token_hash = ?1 AND (last_used IS NULL OR last_used <= ?3)";
            if let Err(e) = c.execute(sql, params![hash, now, now - LAST_USED_STEP]) {
                eprintln!("hived: sync key: cannot note its use: {e}");
            }
        }
        Ok(true)
    })
}

/// The sync key sent as `Authorization: Bearer`, valid or not.
fn presented(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    Some(value.strip_prefix("Bearer ")?.trim()).filter(|k| k.starts_with(PREFIX))
}

fn refused() -> Response {
    let body = Json(json!({ "error": REFUSED_ERROR }));
    (StatusCode::UNAUTHORIZED, body).into_response()
}

/// The outermost layer: a request with a sync key goes on only to the one
/// route the key is for. It compares the raw path and does not look the key
/// up, so a route added later is refused too.
pub async fn refuse_elsewhere(req: Request, next: Next) -> Response {
    let allowed = req.method() == Method::GET && req.uri().path() == "/api/config/global";
    if presented(req.headers()).is_some() && !allowed {
        return refused();
    }
    next.run(req).await
}

/// The login check for a request with a sync key, after Cloudflare Access;
/// None when it has none. `refuse_elsewhere` has checked the route.
pub async fn check(store: &Arc<Store>, headers: &HeaderMap) -> Option<Result<(), Response>> {
    let key = presented(headers)?.to_string();
    let store = store.clone();
    let checked = tokio::task::spawn_blocking(move || verify(&store, &key))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    Some(match checked {
        Ok(true) => Ok(()),
        Ok(false) => Err(refused()),
        Err(e) => {
            eprintln!("hived: sync key: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
    })
}

enum Cmd<'a> {
    Create(&'a str),
    Revoke(&'a str),
    List,
}

/// `hived sync-token <args>` on the database `db`.
pub fn run(args: &[String], db: &Path) -> Result<(), String> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let cmd = match args[..] {
        ["create", name] => Cmd::Create(name),
        ["revoke", name] => Cmd::Revoke(name),
        ["list"] => Cmd::List,
        _ => return Err(USAGE.into()),
    };
    // Opening would make an empty database that no daemon reads.
    if !db.exists() {
        return Err(format!("no database at {}; set HIVED_DB as the daemon has it", db.display()));
    }
    let open_err = |e: rusqlite::Error| format!("cannot open {}: {e}", db.display());
    match cmd {
        Cmd::List => {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(db, flags).map_err(open_err)?;
            let time = |t: i64| {
                let utc = chrono::DateTime::from_timestamp(t, 0).unwrap_or_default();
                utc.format("%Y-%m-%d %H:%M UTC").to_string()
            };
            println!("{:<24} {:<20} LAST USED", "NAME", "CREATED");
            for t in list_conn(&conn).map_err(|e| e.to_string())? {
                let used = t.last_used.map_or("never".into(), time);
                println!("{:<24} {:<20} {used}", t.name, time(t.created_at));
            }
        }
        Cmd::Create(name) => {
            let store = Store::open(db).map_err(open_err)?;
            println!("{}", create(&store, name)?);
            eprintln!("Copy the key now: it is not shown again.");
        }
        Cmd::Revoke(name) => {
            let store = Store::open(db).map_err(open_err)?;
            revoke(&store, name)?;
            println!("Revoked {name}.");
        }
    }
    Ok(())
}
