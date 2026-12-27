//! M6 S11b: the Round section reads Hive's slice state, and hears when it changes.

mod common;

use common::{Ws, next_json, serve, supervisor};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Once;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The state folder of `project` in a home of this test run.
fn slices_dir(project: &str) -> PathBuf {
    static HOME: Once = Once::new();
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("hived-round-{}", std::process::id()));
        // SAFETY: every test calls this before it starts a thread that reads the environment.
        unsafe { std::env::set_var("HIVE_HOME", dir) };
    });
    let state = hive_core::hive_home().join("state");
    state.join(project).join("slices")
}

fn write_state(project: &str, slice: &str, state: Value) {
    let dir = slices_dir(project).join(slice);
    std::fs::create_dir_all(&dir).unwrap();
    // Hive replaces the file in one step.
    std::fs::write(dir.join("state.tmp"), state.to_string()).unwrap();
    std::fs::rename(dir.join("state.tmp"), dir.join("state.json")).unwrap();
}

async fn get(addr: std::net::SocketAddr, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split(' ').nth(1).unwrap().parse().unwrap();
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn round_reads_slice_state() {
    let size = json!({"counted": 410, "soft": 400, "hard": 800, "level": "soft"});
    write_state(
        "round-demo",
        "s1",
        json!({
            "status": "pr-open", "role": "guard", "lane": "contracts", "fast": false,
            "after": ["s0"], "pr": 12, "bugs_open": true, "size": size,
            "founder_approved_at": "2026-12-22T10:00:00Z", "founder_approved_sha": "a1", "pushed_sha": "a1",
            "preview": {"url": "https://p1.example.com", "slot": "p1"},
        }),
    );
    write_state(
        "round-demo",
        "s2",
        json!({
            "status": "queued", "fast": true, "founder_approved_at": "2026-12-22T10:00:00Z",
            "founder_approved_sha": "a1", "pushed_sha": "a1",
        }),
    );
    write_state(
        "round-demo",
        "s3",
        json!({
            "status": "pr-open", "founder_approved_at": "2026-12-22T10:00:00Z",
            "founder_approved_sha": "a1", "pushed_sha": "b2",
        }),
    );
    std::fs::create_dir_all(slices_dir("round-demo").join("no-state")).unwrap();
    let addr = serve(supervisor(None)).await;

    // The name of a project may differ from its state folder in case.
    let (code, round) = get(addr, "/api/hive/Round-Demo/round").await;
    assert_eq!(code, 200, "{round}");
    assert_eq!(
        round["slices"],
        json!([
            {
                "slice": "s1", "status": "pr-open", "role": "guard", "lane": "contracts",
                "merge": "full", "after": ["s0"], "pr": 12, "pr_url": null,
                "preview": {"url": "https://p1.example.com", "slot": "p1"},
                "founder_signed_off": false, "founder_signed_off_old": false, "bugs_open": true, "size": size,
            },
            {
                "slice": "s2", "status": "queued", "role": null, "lane": null,
                "merge": "fast", "after": [], "pr": null, "pr_url": null, "preview": null,
                "founder_signed_off": true, "founder_signed_off_old": false, "bugs_open": false, "size": null,
            },
            {
                "slice": "s3", "status": "pr-open", "role": null, "lane": null,
                "merge": null, "after": [], "pr": null, "pr_url": null, "preview": null,
                "founder_signed_off": false, "founder_signed_off_old": true, "bugs_open": false, "size": null,
            },
        ])
    );
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// A project with PR 7, whose slice has a worktree with this origin.
fn with_origin(project: &str, origin: Option<&str>) -> PathBuf {
    let tree = slices_dir(project).join("../tree");
    std::fs::create_dir_all(&tree).unwrap();
    git(&tree, &["init", "-q"]);
    if let Some(url) = origin {
        git(&tree, &["remote", "add", "origin", url]);
    }
    // The worktree of a cleaned slice is gone.
    write_state(
        project,
        "a-gone",
        json!({"status": "cleaned", "pr": 6, "worktree": "/nope"}),
    );
    write_state(
        project,
        "b",
        json!({"status": "pr-open", "pr": 7, "worktree": tree}),
    );
    write_state(
        project,
        "c",
        json!({"status": "building", "worktree": tree}),
    );
    tree
}

#[tokio::test]
async fn round_links_prs_on_github_without_the_remote() {
    let link = Some("https://github.com/o/r.x/pull/7");
    let cases = [
        ("git@github.com:o/r.x.git", link),
        ("ssh://git@github.com/o/r.x.git", link),
        ("ssh://git@github.com:22/o/r.x", link),
        ("https://github.com/o/r.x/", link),
        ("https://user:s3cret@github.com/o/r.x.git", link),
        ("https://s3cret@github.com/o/r.x", link),
        ("https://s3cret@gitlab.com/o/r", None),
        ("https://github.com:s3cret@evil.com/o/r", None),
        ("https://github.com.evil.com/o/r", None),
        ("https://github.com/o/r?token=s3cret", None),
        ("https://github.com/o/r/s3cret", None),
        ("https://github.com/../r", None),
        ("/srv/github.com/o/r", None),
        ("/srv/user@github.com:o/r", None),
        ("dir/git@github.com:o/r", None),
    ];
    slices_dir("none");
    let addr = serve(supervisor(None)).await;
    for (i, (origin, want)) in cases.into_iter().enumerate() {
        let project = format!("origin-{i}");
        with_origin(&project, Some(origin));
        let (_, round) = get(addr, &format!("/api/hive/{project}/round")).await;
        assert_eq!(round["slices"][1]["pr_url"], json!(want), "{origin}");
        assert_eq!(round["slices"][1]["pr"], 7);
        assert_eq!(round["slices"][2]["pr_url"], Value::Null, "no PR yet");
        assert!(!round.to_string().contains("s3cret"), "{round}");
    }
    with_origin("origin-none", None);
    let (_, round) = get(addr, "/api/hive/origin-none/round").await;
    assert_eq!(round["slices"][1]["pr_url"], Value::Null);
}

#[tokio::test]
async fn round_reads_the_origin_once() {
    slices_dir("none");
    let addr = serve(supervisor(None)).await;
    let tree = with_origin("origin-once", Some("git@github.com:o/first.git"));
    for _ in 0..2 {
        let (_, round) = get(addr, "/api/hive/origin-once/round").await;
        assert_eq!(
            round["slices"][1]["pr_url"],
            "https://github.com/o/first/pull/7"
        );
        git(
            &tree,
            &["remote", "set-url", "origin", "git@github.com:o/second.git"],
        );
    }
}

#[tokio::test]
async fn unknown_project_empty_round() {
    slices_dir("none");
    let addr = serve(supervisor(None)).await;
    for name in ["nope", "%2E%2E"] {
        let (code, round) = get(addr, &format!("/api/hive/{name}/round")).await;
        assert_eq!((code, &round["slices"]), (200, &json!([])), "{name}");
    }
}

/// The project of the next `round_changed` event.
async fn next_change(ws: &mut Ws) -> String {
    loop {
        let e = next_json(ws).await;
        if e["type"] == "round_changed" {
            return e["project"].as_str().unwrap().to_string();
        }
    }
}

#[tokio::test]
async fn round_changed_on_state_file_change() {
    write_state("poll-a", "s1", json!({"status": "building"}));
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let url = format!("ws://{addr}/api/ws/events");
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    hived::hive_round::spawn(sup, Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(200)).await;

    write_state("poll-a", "s1", json!({"status": "done"}));
    // The first look at the files is no change; other tests write other projects.
    while next_change(&mut ws).await != "poll-a" {}
    // A new slice in a new project counts too.
    write_state("poll-b", "s1", json!({"status": "queued"}));
    while next_change(&mut ws).await != "poll-b" {}
    std::fs::remove_file(slices_dir("poll-a").join("s1/state.json")).unwrap();
    while next_change(&mut ws).await != "poll-a" {}
}

#[tokio::test]
async fn scan_slices_rejects_traversal() {
    slices_dir("none");
    let outside = hive_core::hive_home()
        .join("outside-proj")
        .join("slices")
        .join("s1");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("state.json"), r#"{"status":"building"}"#).unwrap();

    assert!(hived::dashboard::scan_slices("../outside-proj").is_empty());
    assert!(
        hived::dashboard::scan_slices(
            &hive_core::hive_home()
                .join("outside-proj")
                .to_string_lossy()
        )
        .is_empty()
    );
}
