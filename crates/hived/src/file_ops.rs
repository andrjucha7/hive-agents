//! File operations for the editor, kept inside a root folder (M6-R5).

use crate::server::AppState;
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use cap_std::fs::{Dir, Metadata, OpenOptions, PermissionsExt as _};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The largest file `read` returns.
pub const MAX_READ: u64 = 5 * 1024 * 1024;

/// The largest request body: a file `read` returns must fit even when JSON
/// escaping blows it up (`\u0000` is six bytes for one).
pub const MAX_BODY: usize = 6 * MAX_READ as usize + 64 * 1024;

#[derive(Debug, PartialEq)]
pub enum FsError {
    BadPath(String),
    Outside,
    NotFound(String),
    Conflict(String),
    TooLarge,
    Unsupported,
    Io(String),
}

impl IntoResponse for FsError {
    fn into_response(self) -> Response {
        let (code, msg) = match self {
            FsError::BadPath(m) => (StatusCode::BAD_REQUEST, m),
            FsError::Outside => (StatusCode::FORBIDDEN, "path leaves the root".into()),
            FsError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            FsError::Conflict(m) => (StatusCode::CONFLICT, m),
            FsError::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "file is larger than 5 MiB".into(),
            ),
            FsError::Unsupported => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary file".into()),
            FsError::Io(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (code, Json(json!({ "error": msg }))).into_response()
    }
}

fn io(e: std::io::Error) -> FsError {
    match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(e.to_string()),
        std::io::ErrorKind::AlreadyExists => FsError::Conflict(e.to_string()),
        std::io::ErrorKind::DirectoryNotEmpty => FsError::Conflict(e.to_string()),
        // cap-std's answer to a path that a swapped symlink led out of the root.
        std::io::ErrorKind::PermissionDenied => FsError::Outside,
        _ => FsError::Io(e.to_string()),
    }
}

/// Resolve a client path under `root`. The result is canonical and inside the
/// canonical root; for a path that does not exist yet, its parent must exist.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, FsError> {
    if rel.contains('\0') {
        return Err(FsError::BadPath("path contains a NUL byte".into()));
    }
    let rel_path = Path::new(rel);
    for c in rel_path.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err(FsError::BadPath("path contains ..".into())),
            _ => return Err(FsError::BadPath("path must be relative".into())),
        }
    }
    let croot = root
        .canonicalize()
        .map_err(|e| FsError::NotFound(format!("root: {e}")))?;
    let joined = croot.join(rel_path);
    let resolved = if joined.symlink_metadata().is_ok() {
        // A dangling symlink cannot be canonicalized: refuse it, it may point outside.
        joined.canonicalize().map_err(|_| FsError::Outside)?
    } else {
        let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) else {
            return Err(FsError::BadPath("bad path".into()));
        };
        let cparent = parent
            .canonicalize()
            .map_err(|_| FsError::NotFound(format!("parent of {rel} does not exist")))?;
        cparent.join(name)
    };
    if resolved.starts_with(&croot) {
        Ok(resolved)
    } else {
        Err(FsError::Outside)
    }
}

/// A root folder held open. Every operation goes through `dir` with a path
/// `check` made relative and symlink-free, so a symlink swapped in after the
/// check cannot lead outside: cap-std resolves beneath `dir` (M6-R7).
pub struct Root {
    dir: Dir,
    croot: PathBuf,
}

impl Root {
    pub fn open(root: &Path) -> Result<Root, FsError> {
        let croot = root
            .canonicalize()
            .map_err(|e| FsError::NotFound(format!("root: {e}")))?;
        let dir = Dir::open_ambient_dir(&croot, cap_std::ambient_authority()).map_err(io)?;
        Ok(Root { dir, croot })
    }

    fn relative(&self, p: &Path) -> PathBuf {
        match p.strip_prefix(&self.croot) {
            Ok(r) if !r.as_os_str().is_empty() => r.to_path_buf(),
            _ => PathBuf::from("."),
        }
    }

    /// `rel` resolved by `resolve`, relative to the root.
    pub fn check(&self, rel: &str) -> Result<PathBuf, FsError> {
        Ok(self.relative(&resolve(&self.croot, rel)?))
    }

    /// The entry itself (not a symlink's target), after `resolve` checked it.
    /// Rename and delete act on this, and it is never the root.
    pub fn check_entry(&self, rel: &str) -> Result<PathBuf, FsError> {
        let target = resolve(&self.croot, rel)?;
        let joined = self.croot.join(rel);
        let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) else {
            return Err(FsError::BadPath("not allowed on the root".into()));
        };
        let entry = parent.canonicalize().map_err(io)?.join(name);
        if target == self.croot || entry == self.croot || !entry.starts_with(&self.croot) {
            return Err(FsError::BadPath("not allowed on the root".into()));
        }
        Ok(self.relative(&entry))
    }
}

fn mtime_ms(meta: &Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.into_std().duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn image_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

pub fn read(root: &Root, rel: &str) -> Result<Response, FsError> {
    let path = root.check(rel)?;
    let meta = root.dir.metadata(&path).map_err(io)?;
    if !meta.is_file() {
        return Err(FsError::BadPath("not a file".into()));
    }
    if meta.len() > MAX_READ {
        return Err(FsError::TooLarge);
    }
    let bytes = root.dir.read(&path).map_err(io)?;
    if let Some(ct) = image_type(&path) {
        return Ok(([(header::CONTENT_TYPE, ct)], bytes).into_response());
    }
    let digest = hash(&bytes);
    let content = String::from_utf8(bytes).map_err(|_| FsError::Unsupported)?;
    let body = json!({
        "path": rel, "content": content, "size": meta.len(), "mtime": mtime_ms(&meta), "hash": digest,
    });
    Ok(Json(body).into_response())
}

#[derive(Deserialize)]
pub struct WriteReq {
    pub path: String,
    pub content: String,
    pub expected_mtime: Option<u64>,
    pub expected_hash: Option<String>,
}

/// Write text atomically: a temp file in the same dir, renamed over the target.
/// Overwriting an existing file needs `expected_mtime` or `expected_hash`.
pub fn write(root: &Root, req: &WriteReq) -> Result<Value, FsError> {
    write_at(root, &root.check(&req.path)?, req)
}

/// `write` after the check; public so a test can swap a dir in between.
pub fn write_at(root: &Root, path: &Path, req: &WriteReq) -> Result<Value, FsError> {
    let expects = req.expected_mtime.is_some() || req.expected_hash.is_some();
    let mode = match root.dir.metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(FsError::BadPath("not a file".into()));
            }
            if !expects {
                return Err(FsError::Conflict(
                    "file exists: send expected_mtime or expected_hash".into(),
                ));
            }
            let stale = req.expected_mtime.is_some_and(|m| m != mtime_ms(&meta))
                || match &req.expected_hash {
                    Some(h) => *h != hash(&root.dir.read(path).map_err(io)?),
                    None => false,
                };
            if stale {
                return Err(FsError::Conflict("file changed on disk".into()));
            }
            Some(meta.permissions().mode())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
        Err(_) if expects => return Err(FsError::Conflict("file was deleted on disk".into())),
        Err(_) => None,
    };
    let name = path
        .file_name()
        .ok_or_else(|| FsError::BadPath("not a file".into()))?;
    let tmp = path.with_file_name(format!(
        ".{}.hive-{}",
        name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let result = (|| {
        let mut f = (root.dir)
            .open_with(&tmp, OpenOptions::new().write(true).create_new(true))?
            .into_std();
        f.write_all(req.content.as_bytes())?;
        if let Some(mode) = mode {
            f.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        f.sync_all()?;
        root.dir.rename(&tmp, &root.dir, path)
    })();
    if let Err(e) = result {
        let _ = root.dir.remove_file(&tmp);
        return Err(io(e));
    }
    let meta = root.dir.metadata(path).map_err(io)?;
    Ok(json!({ "path": req.path, "mtime": mtime_ms(&meta), "hash": hash(req.content.as_bytes()) }))
}

#[derive(Deserialize)]
pub struct CreateReq {
    pub path: String,
    pub kind: String,
}

pub fn create(root: &Root, req: &CreateReq) -> Result<Value, FsError> {
    let path = root.check(&req.path)?;
    match req.kind.as_str() {
        "file" => (root.dir)
            .open_with(&path, OpenOptions::new().write(true).create_new(true))
            .map(|_| ()),
        "dir" => root.dir.create_dir(&path),
        _ => return Err(FsError::BadPath("kind must be file or dir".into())),
    }
    .map_err(io)?;
    Ok(json!({ "path": req.path }))
}

#[derive(Deserialize)]
pub struct RenameReq {
    pub from: String,
    pub to: String,
}

pub fn rename(root: &Root, req: &RenameReq) -> Result<Value, FsError> {
    let from = root.check_entry(&req.from)?;
    let to = root.check_entry(&req.to)?;
    if root.dir.symlink_metadata(&to).is_ok() {
        return Err(FsError::Conflict(format!("{} exists", req.to)));
    }
    root.dir.rename(&from, &root.dir, &to).map_err(io)?;
    Ok(json!({ "path": req.to }))
}

#[derive(Deserialize)]
pub struct DeleteReq {
    pub path: String,
    #[serde(default)]
    pub recursive: bool,
}

pub fn delete(root: &Root, req: &DeleteReq) -> Result<Value, FsError> {
    delete_at(root, &root.check_entry(&req.path)?, req.recursive)?;
    Ok(json!({ "path": req.path }))
}

/// `delete` after the check; public so a test can swap a dir in between.
pub fn delete_at(root: &Root, entry: &Path, recursive: bool) -> Result<(), FsError> {
    let meta = root.dir.symlink_metadata(entry).map_err(io)?;
    if !meta.is_dir() {
        root.dir.remove_file(entry)
    } else if recursive {
        root.dir.remove_dir_all(entry)
    } else {
        root.dir.remove_dir(entry)
    }
    .map_err(io)
}

#[derive(Deserialize)]
pub struct PathQuery {
    pub path: String,
}

fn session_root(svc: &AppState, id: &str) -> Result<PathBuf, FsError> {
    // Container sessions mount the host worktree at /work: operate on the host path.
    let s = svc
        .store
        .get_session(id)
        .map_err(|e| FsError::Io(e.to_string()))?;
    let s = s.ok_or_else(|| FsError::NotFound(format!("session {id}")))?;
    if s.worktree.trim().is_empty() {
        return Err(FsError::NotFound("session has no worktree".into()));
    }
    Ok(hive_core::expand_user(&s.worktree))
}

fn workspace_root(svc: &AppState, id: &str) -> Result<PathBuf, FsError> {
    svc.store
        .workspace_path(id)
        .map_err(|e| FsError::Io(e.to_string()))?
        .ok_or_else(|| FsError::NotFound(format!("workspace {id}")))
}

async fn get_op(root: Result<PathBuf, FsError>, op: String, q: PathQuery) -> Response {
    if op != "read" {
        return FsError::NotFound(format!("GET {op}")).into_response();
    }
    let res = tokio::task::spawn_blocking(move || read(&Root::open(&root?)?, &q.path)).await;
    match res {
        Ok(r) => r.unwrap_or_else(IntoResponse::into_response),
        Err(e) => FsError::Io(e.to_string()).into_response(),
    }
}

async fn post_op(root: Result<PathBuf, FsError>, op: String, body: Value) -> Response {
    fn run<T: serde::de::DeserializeOwned>(
        body: Value,
        f: impl FnOnce(&T) -> Result<Value, FsError>,
    ) -> Result<Value, FsError> {
        let req = serde_json::from_value(body).map_err(|e| FsError::BadPath(e.to_string()))?;
        f(&req)
    }
    let res = tokio::task::spawn_blocking(move || {
        let root = Root::open(&root?)?;
        match op.as_str() {
            "write" => run(body, |r| write(&root, r)),
            "create" => run(body, |r| create(&root, r)),
            "rename" => run(body, |r| rename(&root, r)),
            "delete" => run(body, |r| delete(&root, r)),
            _ => Err(FsError::NotFound(format!("POST {op}"))),
        }
    })
    .await;
    match res {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => FsError::Io(e.to_string()).into_response(),
    }
}

pub async fn session_get(
    State(svc): State<AppState>,
    UrlPath((id, op)): UrlPath<(String, String)>,
    Query(q): Query<PathQuery>,
) -> Response {
    get_op(session_root(&svc, &id), op, q).await
}

pub async fn session_post(
    State(svc): State<AppState>,
    UrlPath((id, op)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    post_op(session_root(&svc, &id), op, body).await
}

pub async fn workspace_get(
    State(svc): State<AppState>,
    UrlPath((id, op)): UrlPath<(String, String)>,
    Query(q): Query<PathQuery>,
) -> Response {
    get_op(workspace_root(&svc, &id), op, q).await
}

pub async fn workspace_post(
    State(svc): State<AppState>,
    UrlPath((id, op)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    post_op(workspace_root(&svc, &id), op, body).await
}
