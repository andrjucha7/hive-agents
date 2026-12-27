//! The folder browser of Add Folder: names of subfolders, never contents (M6-R189).

mod common;

use common::{serve, supervisor};
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use hived::workspaces::{MAX_BROWSE, start_places};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn get(addr: SocketAddr, query: &str, headers: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET /api/folders{query} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn temp() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-browse-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn mkdir(path: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn names(body: &Value) -> Vec<&str> {
    body["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn lists_the_subfolders_and_marks_repositories() {
    let dir = temp();
    mkdir(dir.join("plain"));
    mkdir(dir.join("repo/.git"));
    mkdir(dir.join(".hidden"));
    std::fs::write(dir.join("notes.txt"), "text").unwrap();
    let addr = serve(supervisor(None)).await;

    let (status, body) = get(addr, &format!("?path={}/", dir.display()), "").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["path"], json!(dir));
    assert_eq!(body["parent"], json!(dir.parent().unwrap()));
    assert_eq!(body["truncated"], false);
    assert_eq!(names(&body), ["plain", "repo"]);
    assert_eq!(body["entries"][1], json!({
        "name": "repo", "path": dir.join("repo"), "directory": true, "repo": true, "link": false
    }));
    assert_eq!(body["entries"][0]["repo"], false);

    let (_, body) = get(addr, &format!("?path={}&hidden=true", dir.display()), "").await;
    assert_eq!(names(&body), [".hidden", "plain", "repo"]);
    // The Files drawer of a folder that is not added asks for the file names too.
    let (_, body) = get(addr, &format!("?path={}&files=true", dir.display()), "").await;
    assert_eq!(names(&body), ["plain", "repo", "notes.txt"]);
    assert_eq!(body["entries"][2]["directory"], false);

    let (_, body) = get(addr, "?path=/", "").await;
    assert_eq!(body["parent"], Value::Null);
}

#[tokio::test]
async fn refuses_paths_that_are_not_plain_absolute_folders() {
    let dir = temp();
    std::fs::write(dir.join("file"), "text").unwrap();
    let raw = dir.display();
    let addr = serve(supervisor(None)).await;
    for (path, why) in [
        ("some/folder".to_string(), "absolute"),
        ("./x".to_string(), "absolute"),
        ("/..".to_string(), ".."),
        ("/../etc".to_string(), ".."),
        (format!("{raw}/../x"), ".."),
        ("~/..".to_string(), ".."),
        (format!("{raw}/missing"), "does not exist"),
        (format!("{raw}/file"), "not a folder"),
    ] {
        let (status, body) = get(addr, &format!("?path={path}"), "").await;
        assert_eq!(status, 400, "{path}");
        assert!(body["error"].as_str().unwrap().contains(why), "{path}: {body}");
    }
    // Root reads everything, so this holds only for another user.
    let locked = mkdir(dir.join("locked"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_err() {
        let (status, body) = get(addr, &format!("?path={}", locked.display()), "").await;
        assert_eq!(status, 400);
        assert!(body["error"].as_str().unwrap().contains("may not read"), "{body}");
    }
}

#[tokio::test]
async fn shows_a_symlink_but_does_not_follow_it() {
    let dir = temp();
    mkdir(dir.join("real/inside/.git"));
    symlink(dir.join("real"), dir.join("link")).unwrap();
    symlink(dir.join("nowhere"), dir.join("broken")).unwrap();
    let addr = serve(supervisor(None)).await;
    let (_, body) = get(addr, &format!("?path={}", dir.display()), "").await;
    assert_eq!(names(&body), ["link", "real"]);
    assert_eq!(body["entries"][0]["link"], true);
    assert_eq!(body["entries"][0]["repo"], false);
    for path in ["link", "link/inside"] {
        let (status, body) = get(addr, &format!("?path={}/{path}", dir.display()), "").await;
        assert_eq!(status, 400, "{path}");
        assert!(body["error"].as_str().unwrap().contains("link"), "{body}");
    }
}

#[tokio::test]
async fn cuts_a_folder_with_very_many_entries() {
    let dir = temp();
    for i in 0..=MAX_BROWSE {
        mkdir(dir.join(format!("d{i:05}")));
    }
    let addr = serve(supervisor(None)).await;
    let (_, body) = get(addr, &format!("?path={}", dir.display()), "").await;
    assert_eq!(body["truncated"], true);
    assert_eq!(names(&body).len(), MAX_BROWSE);
    assert_eq!(names(&body)[0], "d00000");
    std::fs::remove_dir(dir.join("d00000")).unwrap();
    let (_, body) = get(addr, &format!("?path={}", dir.display()), "").await;
    assert_eq!(body["truncated"], false);
}

#[test]
fn starts_with_the_useful_places_that_exist() {
    let homes = temp();
    let ada = mkdir(homes.join("ada"));
    mkdir(ada.join("projects"));
    mkdir(ada.join("other"));
    mkdir(homes.join("bob/code/.git"));
    // A symlinked user dir must not leak its `projects` subfolder into start places.
    let linked_target = temp();
    mkdir(linked_target.join("projects"));
    symlink(&linked_target, homes.join("carol")).unwrap();
    // A symlinked `/home` itself resolves so its real user folders remain openable.
    let homes_link = temp().join("home-link");
    symlink(&homes, &homes_link).unwrap();
    let root = temp();
    mkdir(root.join("code"));
    let paths = |home: &Path, base: &Path| -> Vec<PathBuf> {
        start_places(home, base).into_iter().map(|e| PathBuf::from(e.path)).collect()
    };
    assert_eq!(paths(&root, &homes), [root.clone(), root.join("code"), ada.clone(), ada.join("projects"), homes.join("bob"), homes.join("bob/code")]);
    assert_eq!(paths(&root, &homes_link), paths(&root, &homes));
    // A home in /home shows once.
    assert_eq!(paths(&ada, &homes), [ada.clone(), ada.join("projects"), homes.join("bob"), homes.join("bob/code")]);
}

#[tokio::test]
async fn without_a_path_it_gives_the_start_places() {
    let addr = serve(supervisor(None)).await;
    let (status, body) = get(addr, "", "").await;
    assert_eq!(status, 200);
    assert_eq!(body["path"], Value::Null);
    let home = hive_core::home_dir().canonicalize().unwrap();
    assert_eq!(body["entries"][0]["path"], json!(home));
}

#[tokio::test]
async fn needs_a_sign_in_and_refuses_foreign_pages() {
    let auth = AuthConfig { require_auth: true, ..AuthConfig::disabled_for_tests() };
    let sup = Supervisor::new(Arc::new(Store::memory().unwrap()), Arc::new(FakeRuntime::default()), RestartPolicy::default())
        .with_auth_config(auth);
    let addr = serve(Arc::new(sup)).await;
    assert_eq!(get(addr, "?path=/", "").await.0, 401);
    assert_eq!(get(addr, "", "Authorization: Bearer nope\r\n").await.0, 401);
    let open = serve(supervisor(None)).await;
    assert_eq!(get(open, "?path=/", "Origin: https://evil.example\r\n").await.0, 403);
}
