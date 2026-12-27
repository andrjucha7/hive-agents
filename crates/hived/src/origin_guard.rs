//! Which web pages and host names may talk to hived. Browsers let any page open a
//! WebSocket or send a simple request to a local port, so the Origin and Host headers
//! are checked on every route, with login on or off (M6-R159).

use crate::passkey::AuthConfig;
use crate::server::AppState;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// The desktop app's own pages: the built app, and `devUrl` in `tauri.conf.json`.
/// Its calls to a daemon go through native code, which sends no Origin.
const APP_ORIGINS: [&str; 2] = ["tauri://localhost", "http://localhost:1420"];

#[derive(Clone, Copy)]
struct HostPort<'a> {
    host: &'a str,
    port: Option<u16>,
}

/// Strict `host[:port]` parser: refuses trailing text after `]`, non-numeric or
/// out-of-range ports, userinfo (`@`), paths and delimiter characters.
fn parse_host_port(raw: &str) -> Option<HostPort<'_>> {
    let (host, port_str) = if let Some(rest) = raw.strip_prefix('[') {
        let close = rest.find(']')?;
        if close == 0 || !rest[..close].bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return None;
        }
        let host = &raw[..close + 2];
        let port = match &rest[close + 1..] {
            "" => None,
            after => Some(after.strip_prefix(':')?),
        };
        (host, port)
    } else {
        let (host, port) = match raw.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (raw, None),
        };
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        (host, port)
    };
    let port = match port_str {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok().filter(|&n| n > 0)?)
        }
        Some(_) => return None,
    };
    Some(HostPort { host, port })
}

pub async fn refuse_foreign(State(svc): State<AppState>, req: Request, next: Next) -> Response {
    let mut resp = match check(req.headers(), req.method(), req.uri().path(), &svc.auth) {
        Ok(()) => next.run(req).await,
        Err(why) => (StatusCode::FORBIDDEN, Json(json!({ "error": why }))).into_response(),
    };
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp
}

fn check(
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    auth: &AuthConfig,
) -> Result<(), &'static str> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(h), None) => h.to_str().ok().and_then(parse_host_port),
        _ => None,
    };
    let host = host
        .filter(|&h| host_allowed(h, auth))
        .ok_or("this host name is not allowed")?;
    // Without an Origin it is no web page, or a browser GET/iframe that sends Sec-Fetch-Site.
    let mut origins = headers.get_all(header::ORIGIN).iter().peekable();
    if origins.peek().is_some() {
        let known = |o: &str| origin_allowed(o, host, auth);
        if !origins.all(|o| o.to_str().is_ok_and(known)) {
            return Err("requests from other websites are not allowed");
        }
    } else if !sec_fetch_allowed(headers, method, path) {
        return Err("requests from other websites are not allowed");
    }
    Ok(())
}

fn single_header_eq(headers: &HeaderMap, name: &str, expected: &str) -> bool {
    let mut vals = headers.get_all(name).iter();
    match (vals.next(), vals.next()) {
        (Some(v), None) => v.to_str().is_ok_and(|s| s.eq_ignore_ascii_case(expected)),
        _ => false,
    }
}

/// Refuses `Sec-Fetch-Site: cross-site` or `same-site` without an `Origin`, except a
/// top-level GET load of `/` (links, device sign-in `/?approve=...`, CF Access return).
fn sec_fetch_allowed(headers: &HeaderMap, method: &Method, path: &str) -> bool {
    let mut foreign_site = false;
    for v in headers.get_all("sec-fetch-site") {
        let Ok(s) = v.to_str() else {
            return false;
        };
        if s.eq_ignore_ascii_case("cross-site") || s.eq_ignore_ascii_case("same-site") {
            foreign_site = true;
        }
    }
    if !foreign_site {
        return true;
    }
    method == Method::GET
        && path == "/"
        && single_header_eq(headers, "sec-fetch-mode", "navigate")
        && single_header_eq(headers, "sec-fetch-dest", "document")
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
}

/// This machine; with login on also the host of `HIVED_ORIGIN`, or without it the
/// RP ID's domain, as at a passkey login.
fn host_allowed(host: HostPort<'_>, auth: &AuthConfig) -> bool {
    if is_loopback(host.host) {
        return true;
    }
    if !auth.require_auth {
        return false;
    }
    let name = host.host.to_ascii_lowercase();
    match &auth.origin {
        Some(origin) => origin
            .parse::<Uri>()
            .is_ok_and(|o| o.host().is_some_and(|h| h.eq_ignore_ascii_case(&name))),
        None => name == auth.rp_id || name.ends_with(&format!(".{}", auth.rp_id)),
    }
}

/// The app's origins, `HIVED_ORIGIN`, or the origin of the host the request names.
fn origin_allowed(origin: &str, host: HostPort<'_>, auth: &AuthConfig) -> bool {
    let set = auth.origin.as_deref().map(|o| o.trim_end_matches('/'));
    if APP_ORIGINS.contains(&origin) || set == Some(origin) {
        return true;
    }
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let default_port = match scheme {
        "https" => 443,
        // Plain http only on this machine.
        "http" if is_loopback(host.host) => 80,
        _ => return false,
    };
    parse_host_port(authority).is_some_and(|a| {
        a.host.eq_ignore_ascii_case(host.host)
            && a.port.unwrap_or(default_port) == host.port.unwrap_or(default_port)
    })
}
