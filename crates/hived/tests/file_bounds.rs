//! File operations stay inside the session worktree or workspace folder (M6-R5).

mod common;

use common::{serve, supervisor};
use hived::file_ops::{FsError, Root, WriteReq, delete_at, resolve, write_at};
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::workspaces::CreateWorkspaceRequest;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Resp {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

async fn http(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> Resp {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let split = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&out[..split]).to_string();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Resp {
        status,
        head,
        body: out[split + 4..].to_vec(),
    }
}

/// base/root is the worktree; base/outside holds a file that must never change.
fn fixture() -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("hive-fsb-{}", uuid::Uuid::new_v4()));
    let root = base.join("root");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(base.join("outside/secret"), "secret").unwrap();
    symlink(base.join("outside/secret"), root.join("leak")).unwrap();
    symlink(base.join("outside"), root.join("outdir")).unwrap();
    (base, root)
}

/// A worker session runs in a container that mounts `root` at /work; the file
/// routes must work on the host path.
fn session(sup: &Supervisor, root: &Path) -> String {
    let s = sup
        .start_session(StartSessionRequest {
            project: "demo".into(),
            slice: Some("s1".into()),
            role: SessionRole::Worker,
            worktree: root.to_string_lossy().into_owned(),
            command: Vec::new(),
            env: HashMap::new(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        })
        .unwrap();
    assert!(!s.container.is_empty(), "a container session");
    s.id
}

fn q(s: &str) -> String {
    s.replace('%', "%25")
        .replace('/', "%2F")
        .replace('.', "%2E")
        .replace(' ', "%20")
}

fn listing(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        out.push(p.to_string_lossy().into_owned());
        if e.file_type().unwrap().is_dir() {
            out.extend(listing(&p));
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn read_write_create_rename_delete_in_a_session_worktree() {
    let (base, root) = fixture();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let fs = format!("/api/sessions/{id}/fs");

    let r = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("src/main.rs")),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.head);
    let file = r.json();
    assert_eq!(file["content"], "fn main() {}\n");

    let r = http(addr, "POST", &format!("{fs}/write"), Some(json!({
        "path": "src/main.rs", "content": "fn main() { run() }\n", "expected_hash": file["hash"],
    }))).await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "fn main() { run() }\n"
    );

    let r = http(
        addr,
        "POST",
        &format!("{fs}/create"),
        Some(json!({"path": "docs", "kind": "dir"})),
    )
    .await;
    assert_eq!(r.status, 200);
    let r = http(
        addr,
        "POST",
        &format!("{fs}/create"),
        Some(json!({"path": "docs/a.md", "kind": "file"})),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(root.join("docs/a.md").is_file());
    let r = http(
        addr,
        "POST",
        &format!("{fs}/create"),
        Some(json!({"path": "docs/a.md", "kind": "file"})),
    )
    .await;
    assert_eq!(r.status, 409, "create refuses an existing path");

    let r = http(
        addr,
        "POST",
        &format!("{fs}/rename"),
        Some(json!({"from": "docs/a.md", "to": "docs/b.md"})),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(root.join("docs/b.md").is_file() && !root.join("docs/a.md").exists());

    let r = http(
        addr,
        "POST",
        &format!("{fs}/delete"),
        Some(json!({"path": "docs"})),
    )
    .await;
    assert_eq!(r.status, 409, "a non-empty dir needs recursive=true");
    assert!(root.join("docs/b.md").exists());
    let r = http(
        addr,
        "POST",
        &format!("{fs}/delete"),
        Some(json!({"path": "docs", "recursive": true})),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(!root.join("docs").exists());

    for path in ["", ".", "./"] {
        let r = http(
            addr,
            "POST",
            &format!("{fs}/delete"),
            Some(json!({"path": path, "recursive": true})),
        )
        .await;
        assert_eq!(r.status, 400, "never the root: {path:?}");
    }
    assert!(root.join("src/main.rs").exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_workspace_folder_is_a_root_too() {
    let (base, root) = fixture();
    let sup = supervisor(None);
    let ws = sup
        .store
        .create_workspace(&CreateWorkspaceRequest {
            name: "w".into(),
            path: root.to_string_lossy().into_owned(),
            create_dir: false,
        })
        .unwrap();
    let addr = serve(sup).await;
    let r = http(
        addr,
        "GET",
        &format!(
            "/api/workspaces/{}/fs/read?path={}",
            ws.id,
            q("src/main.rs")
        ),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["content"], "fn main() {}\n");
    let r = http(
        addr,
        "GET",
        &format!(
            "/api/workspaces/{}/fs/read?path={}",
            ws.id,
            q("../outside/secret")
        ),
        None,
    )
    .await;
    assert_eq!(r.status, 400);
    let r = http(addr, "GET", "/api/workspaces/nope/fs/read?path=x", None).await;
    assert_eq!(r.status, 404);
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_stale_write_gets_409_and_leaves_the_file() {
    let (base, root) = fixture();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let fs = format!("/api/sessions/{id}/fs");
    let file = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("src/main.rs")),
        None,
    )
    .await
    .json();
    std::fs::write(root.join("src/main.rs"), "changed elsewhere\n").unwrap();

    for pre in [
        json!({"expected_hash": file["hash"]}),
        json!({"expected_mtime": 1}),
    ] {
        let mut body = json!({"path": "src/main.rs", "content": "mine\n"});
        body.as_object_mut()
            .unwrap()
            .extend(pre.as_object().unwrap().clone());
        let r = http(addr, "POST", &format!("{fs}/write"), Some(body)).await;
        assert_eq!(r.status, 409);
    }
    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({"path": "src/main.rs", "content": "mine\n"})),
    )
    .await;
    assert_eq!(
        r.status, 409,
        "overwriting an existing file needs a precondition"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "changed elsewhere\n"
    );

    let fresh = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("src/main.rs")),
        None,
    )
    .await
    .json();
    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({
            "path": "src/main.rs", "content": "mine\n", "expected_mtime": fresh["mtime"],
        })),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "mine\n"
    );

    // Deleted elsewhere since the editor read it: a save must not bring it back.
    std::fs::remove_file(root.join("src/main.rs")).unwrap();
    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({"path": "src/main.rs", "content": "mine\n", "expected_hash": file["hash"]})),
    )
    .await;
    assert_eq!(r.status, 409, "the file is gone");
    assert!(!root.join("src/main.rs").exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_write_is_atomic_and_keeps_the_mode() {
    let (base, root) = fixture();
    let script = root.join("run.sh");
    std::fs::write(&script, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let fs = format!("/api/sessions/{id}/fs");
    let file = http(addr, "GET", &format!("{fs}/read?path=run.sh"), None)
        .await
        .json();
    let ino_before = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&script).unwrap());
    let names_before = listing(&root);
    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({
            "path": "run.sh", "content": "#!/bin/sh\necho hi\n", "expected_hash": file["hash"],
        })),
    )
    .await;
    assert_eq!(r.status, 200);
    let meta = std::fs::metadata(&script).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o750);
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "#!/bin/sh\necho hi\n"
    );
    use std::os::unix::fs::MetadataExt;
    assert_ne!(
        meta.ino(),
        ino_before,
        "renamed into place, not written in place"
    );
    let after_first = listing(&root);

    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({"path": "new.txt", "content": "n"})),
    )
    .await;
    assert_eq!(r.status, 200, "a new file needs no precondition");
    assert_eq!(std::fs::read_to_string(root.join("new.txt")).unwrap(), "n");
    assert_eq!(after_first, names_before, "no temp file left");
    let mut after = listing(&root);
    after.retain(|p| !p.ends_with("/new.txt"));
    assert_eq!(after, names_before, "no temp file left");
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn a_file_that_read_returns_can_be_written_back() {
    let (base, root) = fixture();
    // Under the 5 MiB read limit, but over axum's default 2 MiB body limit,
    // and JSON-escaping makes the request body larger than the file.
    let text = "\"\n".repeat(2 * 1024 * 1024);
    std::fs::write(root.join("big.txt"), &text).unwrap();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let fs = format!("/api/sessions/{id}/fs");
    let file = http(addr, "GET", &format!("{fs}/read?path=big.txt"), None).await;
    assert_eq!(file.status, 200);
    let edited = format!("{text}x");
    let r = http(
        addr,
        "POST",
        &format!("{fs}/write"),
        Some(json!({"path": "big.txt", "content": edited, "expected_hash": file.json()["hash"]})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.head);
    assert_eq!(
        std::fs::read_to_string(root.join("big.txt")).unwrap(),
        edited
    );
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn images_come_back_raw_and_big_or_binary_files_are_refused() {
    let (base, root) = fixture();
    let png = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0xff];
    std::fs::write(root.join("logo.png"), png).unwrap();
    std::fs::write(root.join("blob.bin"), [0u8, 0xff, 0xfe]).unwrap();
    std::fs::write(root.join("big.txt"), vec![b'a'; 5 * 1024 * 1024 + 1]).unwrap();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let fs = format!("/api/sessions/{id}/fs");

    let r = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("logo.png")),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(
        r.head.to_lowercase().contains("content-type: image/png"),
        "{}",
        r.head
    );
    assert_eq!(r.body, png);
    let r = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("blob.bin")),
        None,
    )
    .await;
    assert_eq!(r.status, 415);
    let r = http(
        addr,
        "GET",
        &format!("{fs}/read?path={}", q("big.txt")),
        None,
    )
    .await;
    assert_eq!(r.status, 413);
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn every_endpoint_refuses_escapes_and_changes_nothing() {
    let (base, root) = fixture();
    let sup = supervisor(None);
    let id = session(&sup, &root);
    let ws = sup
        .store
        .create_workspace(&CreateWorkspaceRequest {
            name: "w".into(),
            path: root.to_string_lossy().into_owned(),
            create_dir: false,
        })
        .unwrap();
    let addr = serve(sup).await;
    let before = listing(&base);
    for fs in [
        format!("/api/sessions/{id}/fs"),
        format!("/api/workspaces/{}/fs", ws.id),
    ] {
        let bad = [
            "../etc/passwd",
            "/etc/passwd",
            "../outside/secret",
            "leak",
            "outdir/secret",
            "outdir/new.txt",
        ];

        for p in bad {
            let mut calls = vec![
                ("GET", format!("{fs}/read?path={}", q(p)), None),
                (
                    "POST",
                    format!("{fs}/write"),
                    Some(json!({"path": p, "content": "x", "expected_mtime": 0})),
                ),
                (
                    "POST",
                    format!("{fs}/write"),
                    Some(json!({"path": p, "content": "x"})),
                ),
                (
                    "POST",
                    format!("{fs}/create"),
                    Some(json!({"path": p, "kind": "file"})),
                ),
                (
                    "POST",
                    format!("{fs}/create"),
                    Some(json!({"path": p, "kind": "dir"})),
                ),
                (
                    "POST",
                    format!("{fs}/rename"),
                    Some(json!({"from": p, "to": "moved"})),
                ),
                (
                    "POST",
                    format!("{fs}/rename"),
                    Some(json!({"from": "src/main.rs", "to": p})),
                ),
                ("POST", format!("{fs}/delete"), Some(json!({"path": p}))),
                (
                    "POST",
                    format!("{fs}/delete"),
                    Some(json!({"path": p, "recursive": true})),
                ),
            ];
            for (method, path, body) in calls.drain(..) {
                let r = http(addr, method, &path, body.clone()).await;
                assert!(
                    r.status == 400 || r.status == 403,
                    "{method} {path} {body:?} -> {}",
                    r.status
                );
            }
        }
    }
    assert_eq!(listing(&base), before, "nothing changed on disk");
    assert_eq!(
        std::fs::read_to_string(base.join("outside/secret")).unwrap(),
        "secret"
    );
    assert!(Path::new("/etc/passwd").exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn file_routes_require_auth() {
    let (base, root) = fixture();
    let store = Arc::new(Store::memory().unwrap());
    let cfg = AuthConfig {
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    };
    let sup = Arc::new(
        Supervisor::new(
            store,
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_auth_config(cfg),
    );
    let id = session(&sup, &root);
    let addr = serve(sup).await;
    let r = http(
        addr,
        "GET",
        &format!("/api/sessions/{id}/fs/read?path=src%2Fmain.rs"),
        None,
    )
    .await;
    assert_eq!(r.status, 401);
    let r = http(
        addr,
        "POST",
        &format!("/api/sessions/{id}/fs/write"),
        Some(json!({"path": "src/main.rs", "content": "x"})),
    )
    .await;
    assert_eq!(r.status, 401);
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    std::fs::remove_dir_all(base).unwrap();
}

// Unit cases for the resolver (M6-R5).

fn resolve_fixture() -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("hive-fsops-{}", uuid::Uuid::new_v4()));
    let root = base.join("root");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(root.join("src/a.txt"), "a").unwrap();
    std::fs::write(base.join("outside/secret"), "s").unwrap();
    (base.canonicalize().unwrap(), root.canonicalize().unwrap())
}

#[test]
fn resolves_existing_and_new_paths_inside_the_root() {
    let (base, root) = resolve_fixture();
    assert_eq!(resolve(&root, "src/a.txt").unwrap(), root.join("src/a.txt"));
    assert_eq!(
        resolve(&root, "src/new.txt").unwrap(),
        root.join("src/new.txt")
    );
    assert_eq!(resolve(&root, "./src").unwrap(), root.join("src"));
    assert_eq!(resolve(&root, "").unwrap(), root);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn rejects_absolute_parent_and_nul_paths() {
    let (base, root) = resolve_fixture();
    for bad in [
        "/etc/passwd",
        "../outside/secret",
        "src/../../outside",
        "src/a\0.txt",
        "..",
    ] {
        assert!(
            matches!(resolve(&root, bad), Err(FsError::BadPath(_))),
            "{bad:?}"
        );
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn rejects_symlinks_that_leave_the_root() {
    let (base, root) = resolve_fixture();
    symlink(base.join("outside/secret"), root.join("link")).unwrap();
    symlink(base.join("outside"), root.join("dirlink")).unwrap();
    symlink(base.join("outside/missing"), root.join("dangling")).unwrap();
    symlink(root.join("src/a.txt"), root.join("inner")).unwrap();
    assert_eq!(resolve(&root, "link"), Err(FsError::Outside));
    assert_eq!(resolve(&root, "dirlink/secret"), Err(FsError::Outside));
    assert_eq!(resolve(&root, "dirlink/new.txt"), Err(FsError::Outside));
    assert_eq!(resolve(&root, "dangling"), Err(FsError::Outside));
    assert_eq!(resolve(&root, "inner").unwrap(), root.join("src/a.txt"));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_new_path_needs_an_existing_parent() {
    let (base, root) = resolve_fixture();
    assert!(matches!(
        resolve(&root, "nope/new.txt"),
        Err(FsError::NotFound(_))
    ));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_dir_swapped_for_a_symlink_after_the_check_does_not_lead_outside() {
    // An agent swaps `a` for a symlink to outside between the check and the act.
    let (base, root) = resolve_fixture();
    for dir in [root.join("a/sub"), base.join("outside/sub")] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x"), "keep").unwrap();
        std::fs::write(dir.join("../f.txt"), "keep").unwrap();
    }
    let r = Root::open(&root).unwrap();
    let file = r.check("a/f.txt").unwrap();
    let new = r.check("a/new.txt").unwrap();
    let sub = r.check_entry("a/sub").unwrap();
    std::fs::rename(root.join("a"), base.join("a-moved")).unwrap();
    symlink("../outside", root.join("a")).unwrap();

    let req = |path: &str, hash: Option<String>| WriteReq {
        path: path.into(),
        content: "pwned".into(),
        expected_mtime: None,
        expected_hash: hash,
    };
    let out = base.join("outside");
    let before = listing(&out);
    let old = Some(format!(
        "{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(b"keep")
    ));
    assert_eq!(
        write_at(&r, &file, &req("a/f.txt", old)),
        Err(FsError::Outside)
    );
    assert_eq!(
        write_at(&r, &new, &req("a/new.txt", None)),
        Err(FsError::Outside)
    );
    assert_eq!(delete_at(&r, &sub, true), Err(FsError::Outside));

    assert_eq!(
        listing(&out),
        before,
        "nothing outside was added or removed"
    );
    assert_eq!(std::fs::read_to_string(out.join("f.txt")).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(out.join("sub/x")).unwrap(), "keep");
    std::fs::remove_dir_all(base).unwrap();
}
