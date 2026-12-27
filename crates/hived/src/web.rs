//! Serves the web app: from `HIVED_WEB_DIR`, else from the copy embedded at build time
//! (feature `embed-web`), else from the repo's dist, else from /usr/local/share/hive-web.
use axum::body::Bytes;
use axum::extract::Path as UrlPath;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::path::{Path, PathBuf};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/web_files.rs"));
}

pub type Files = &'static [(&'static str, &'static [u8])];

pub enum Source {
    Dir(PathBuf),
    Embedded(Files),
}

pub fn pick_source(env_dir: Option<&str>, embedded: Files, repo_dist: &Path) -> Source {
    match env_dir {
        Some(dir) if !dir.is_empty() => Source::Dir(PathBuf::from(dir)),
        _ if !embedded.is_empty() => Source::Embedded(embedded),
        _ if repo_dist.is_dir() => Source::Dir(repo_dist.to_path_buf()),
        _ => Source::Dir(PathBuf::from("/usr/local/share/hive-web")),
    }
}

fn current_source() -> Source {
    let env_dir = std::env::var("HIVED_WEB_DIR").ok();
    let repo_dist = hive_core::hive_root().join("apps").join("desktop").join("dist");
    pick_source(env_dir.as_deref(), embedded::FILES, &repo_dist)
}

fn read(source: &Source, rel: &str) -> Option<Bytes> {
    match source {
        Source::Dir(dir) => std::fs::read(dir.join(rel)).ok().map(Bytes::from),
        Source::Embedded(files) => files
            .iter()
            .find(|(n, _)| *n == rel)
            .map(|(_, b)| Bytes::from_static(b)),
    }
}

pub fn respond_index(source: &Source) -> Response {
    match read(source, "index.html") {
        Some(bytes) => file_response(bytes, "index.html"),
        None => (
            StatusCode::NOT_FOUND,
            "hive web UI not installed (set HIVED_WEB_DIR or build apps/desktop)",
        )
            .into_response(),
    }
}

pub fn respond_asset(source: &Source, file: &str) -> Response {
    if file.contains('/') || file.contains('\\') || file.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match read(source, &format!("assets/{file}")) {
        Some(bytes) => file_response(bytes, file),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn file_response(bytes: Bytes, name: &str) -> Response {
    let cache = if is_hashed(name) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type(name)), (header::CACHE_CONTROL, cache)],
        bytes,
    )
        .into_response()
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// Vite names a built file `<name>-<8 chars of hash>.<ext>`; files from public/ keep their name.
fn is_hashed(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let bytes = stem.as_bytes();
    if bytes.len() <= 9 || bytes[bytes.len() - 9] != b'-' {
        return false;
    }
    let hash = &bytes[bytes.len() - 8..];
    hash.iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        && hash
            .iter()
            .any(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

async fn run_with_source(f: impl FnOnce(&Source) -> Response + Send + 'static) -> Response {
    let has_env = std::env::var("HIVED_WEB_DIR")
        .ok()
        .is_some_and(|dir| !dir.is_empty());
    if !has_env && !embedded::FILES.is_empty() {
        return f(&Source::Embedded(embedded::FILES));
    }
    tokio::task::spawn_blocking(move || f(&current_source()))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn index() -> Response {
    run_with_source(respond_index).await
}

pub async fn asset(UrlPath(file): UrlPath<String>) -> Response {
    run_with_source(move |source| respond_asset(source, &file)).await
}
