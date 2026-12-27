//! M6 S11e: fork a chat session from one of its messages.

use hived::chat::{ChatDriver, TurnOpts, TurnOutput};
use hived::store::{Session, SessionRole};
use hived::stream::TurnPiece;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
mod common;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Debug, Clone)]
struct Ran {
    session: String,
    cli: String,
    prompt: String,
    native: Option<String>,
    fork_resume: Option<String>,
}

#[derive(Default)]
struct Recorder {
    ran: Mutex<Vec<Ran>>,
    skip_native: Mutex<bool>,
}

impl ChatDriver for Recorder {
    fn run_turn(
        &self,
        session: &Session,
        prompt: &str,
        cli: &str,
        opts: &TurnOpts,
        _emit: &mut dyn FnMut(TurnPiece),
    ) -> TurnOutput {
        let mut ran = self.ran.lock().unwrap();
        ran.push(Ran {
            session: session.id.clone(),
            cli: cli.into(),
            prompt: prompt.into(),
            native: session.native_session_id.clone(),
            fork_resume: opts.fork_resume.clone(),
        });
        let native_session_id = if *self.skip_native.lock().unwrap() {
            None
        } else {
            Some(format!("native-{}", ran.len()))
        };
        TurnOutput {
            assistant_text: format!("reply {}", ran.len()),
            native_session_id,
            exit_code: 0,
        }
    }
}

struct Fixture {
    sup: Arc<Supervisor>,
    driver: Arc<Recorder>,
    addr: std::net::SocketAddr,
}

async fn fixture() -> Fixture {
    let driver = Arc::new(Recorder::default());
    let sup = common::supervisor(Some(driver.clone()));
    let addr = common::serve(sup.clone()).await;
    Fixture { sup, driver, addr }
}

impl Fixture {
    fn session(&self, role: SessionRole, worktree: &str) -> String {
        let req = StartSessionRequest {
            project: "demo".into(),
            slice: None,
            role,
            worktree: worktree.into(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("claude".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        self.sup.start_session(req).unwrap().id
    }

    async fn request(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let body = body.to_string();
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn http(&self, path: &str, body: Value) -> (u16, Value) {
        self.request("POST", path, body).await
    }

    async fn prompt(&self, sid: &str, text: &str) {
        self.prompt_with(sid, json!({ "prompt": text })).await;
    }

    async fn prompt_with(&self, sid: &str, body: Value) {
        let path = format!("/api/sessions/{sid}/prompt");
        let (code, answer) = self.http(&path, body).await;
        assert_eq!(code, 202, "{answer}");
        self.wait_idle(sid).await;
    }

    async fn wait_idle(&self, sid: &str) {
        let started = Instant::now();
        while self.sup.turn_active(sid) {
            assert!(started.elapsed() < Duration::from_secs(5), "never idle");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn fork(&self, sid: &str, message_id: i64, mode: &str) -> (u16, Value) {
        let path = format!("/api/sessions/{sid}/fork");
        self.http(&path, json!({ "message_id": message_id, "mode": mode }))
            .await
    }

    fn messages(&self, sid: &str) -> Vec<hived::chat::ChatMessage> {
        self.sup.store.list_chat_messages(sid).unwrap()
    }

    fn get(&self, sid: &str) -> Session {
        self.sup.store.get_session(sid).unwrap().unwrap()
    }

    fn ran(&self) -> Vec<Ran> {
        self.driver.ran.lock().unwrap().clone()
    }

    /// A chat with two turns: four messages (user, reply, user, reply).
    async fn two_turns(&self, worktree: &str) -> String {
        let sid = self.session(SessionRole::Chat, worktree);
        self.prompt(&sid, "first question").await;
        self.prompt(&sid, "second question").await;
        sid
    }
}

fn new_id(answer: &Value) -> String {
    answer["session"]["id"]
        .as_str()
        .expect("session id")
        .to_string()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-fork-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn fork_copies_messages_up_to_point() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let all = f.messages(&sid);
    assert_eq!(all.len(), 4);
    let (code, answer) = f.fork(&sid, all[1].id, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    assert_ne!(fid, sid);
    assert_eq!(answer["forked_from"]["session_id"], json!(sid));
    let copied = f.messages(&fid);
    let texts: Vec<_> = copied.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(texts, ["first question", "reply 1"]);
    for m in &copied {
        assert_eq!(
            m.meta.as_ref().unwrap()["forked_from"]["session_id"],
            json!(sid)
        );
    }
    assert_eq!(f.get(&fid).role, SessionRole::Chat);
    // The parent keeps all of its messages.
    assert_eq!(f.messages(&sid).len(), 4);
    // A message of another session cannot be the fork point.
    let other = f.two_turns("").await;
    let foreign = f.messages(&other)[0].id;
    assert_eq!(f.fork(&sid, foreign, "shared").await.0, 400);
}

#[tokio::test]
async fn fork_from_last_claude_message_uses_fork_session() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let last = f.messages(&sid).last().unwrap().id;
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    f.prompt(&fid, "go on").await;
    f.prompt(&fid, "and more").await;
    let ran: Vec<_> = f.ran().into_iter().filter(|r| r.session == fid).collect();
    assert_eq!(ran[0].native, None);
    assert_eq!(ran[0].fork_resume.as_deref(), Some("native-2"));
    assert_eq!(ran[0].prompt, "go on");
    // The forked CLI session goes on as a normal one.
    assert_eq!(ran[1].native.as_deref(), Some("native-3"));
    assert_eq!(ran[1].fork_resume, None);
}

#[tokio::test]
async fn a_fork_does_not_learn_what_its_parent_said_after_the_fork_point() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let last = f.messages(&sid).last().unwrap().id;
    let (_, answer) = f.fork(&sid, last, "shared").await;
    let fid = new_id(&answer);
    // claude keeps the id of the parent's session, which now has this turn too.
    f.prompt(&sid, "a later question").await;
    f.prompt(&fid, "go on").await;
    let ran = f.ran().into_iter().find(|r| r.session == fid).unwrap();
    assert_eq!(ran.fork_resume, None);
    assert!(ran.prompt.contains("second question") && !ran.prompt.contains("a later question"));
}

#[tokio::test]
async fn fork_from_middle_seeds_transcript_preamble() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let all = f.messages(&sid);
    let (code, answer) = f.fork(&sid, all[1].id, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    assert_eq!(f.get(&fid).native_session_id, None);
    f.prompt(&fid, "go on").await;
    f.prompt(&fid, "and more").await;
    let ran: Vec<_> = f.ran().into_iter().filter(|r| r.session == fid).collect();
    assert_eq!(ran[0].fork_resume, None);
    assert_eq!(ran[0].native, None);
    let p = &ran[0].prompt;
    assert!(p.contains("<transcript>"), "{p}");
    assert!(p.contains("first question") && p.contains("reply 1"), "{p}");
    assert!(!p.contains("second question"), "{p}");
    assert!(p.ends_with("go on"), "{p}");
    // The stored user message is the prompt only.
    let users: Vec<_> = f
        .messages(&fid)
        .into_iter()
        .filter(|m| m.kind == "user")
        .collect();
    assert_eq!(users.last().unwrap().content, "and more");
    assert_eq!(users[1].content, "go on");
    assert_eq!(ran[1].prompt, "and more");
}

#[tokio::test]
async fn worktree_mode_creates_branch_and_worktree() {
    let root = temp_dir("git");
    let ws = root.join("app");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("a.txt"), "a").unwrap();
    git(&ws, &["add", "a.txt"]);
    git(&ws, &["commit", "-q", "-m", "one"]);
    let head = git(&ws, &["rev-parse", "HEAD"]);

    let f = fixture().await;
    let sid = f.two_turns(ws.to_str().unwrap()).await;
    let first = f.messages(&sid)[0].id;
    let (code, answer) = f.fork(&sid, first, "worktree").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    let wt = PathBuf::from(f.get(&fid).worktree);
    assert_ne!(wt, ws);
    // M6-R5: the new worktree sits next to the workspace.
    assert_eq!(wt.parent().unwrap(), root.canonicalize().unwrap());
    assert!(wt.join("a.txt").exists());
    let branch = git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert!(branch.starts_with("fork/"), "{branch}");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);

    // Shared mode keeps the same worktree.
    let (code, answer) = f.fork(&sid, first, "shared").await;
    assert_eq!(code, 201, "{answer}");
    assert_eq!(f.get(&new_id(&answer)).worktree, ws.to_str().unwrap());
}

#[tokio::test]
async fn non_git_worktree_mode_400() {
    let ws = temp_dir("plain");
    let f = fixture().await;
    let sid = f.two_turns(ws.to_str().unwrap()).await;
    let first = f.messages(&sid)[0].id;
    let before = f.sup.store.list_sessions().unwrap().len();
    let (code, answer) = f.fork(&sid, first, "worktree").await;
    assert_eq!(code, 400, "{answer}");
    assert_eq!(f.sup.store.list_sessions().unwrap().len(), before);
    assert_eq!(f.fork(&sid, first, "elsewhere").await.0, 400);
}

#[tokio::test]
async fn role_session_fork_400() {
    let f = fixture().await;
    let sid = f.session(SessionRole::Worker, "/tmp");
    f.sup
        .store
        .append_chat_message(&sid, 1, "user", "user", "hi", None)
        .unwrap();
    let id = f.messages(&sid)[0].id;
    let (code, answer) = f.fork(&sid, id, "shared").await;
    assert_eq!(code, 400, "{answer}");
    assert_eq!(f.fork("nope", id, "shared").await.0, 404);
}

#[tokio::test]
async fn fork_never_resumes_parent_without_fork_session() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let last = f.messages(&sid).last().unwrap().id;
    let parent_native = f.get(&sid).native_session_id.clone();
    assert_eq!(parent_native.as_deref(), Some("native-2"));

    // 1. CLI switch on the first turn (default on_cli_switch=true) must not resume the
    //    parent's claude session without --fork-session.
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid_switch = new_id(&answer);
    assert_eq!(f.get(&fid_switch).native_session_id, None);
    f.prompt_with(
        &fid_switch,
        json!({ "prompt": "switch to codex", "cli": "codex" }),
    )
    .await;
    let ran_switch: Vec<_> = f
        .ran()
        .into_iter()
        .filter(|r| r.session == fid_switch)
        .collect();
    assert!(
        ran_switch
            .iter()
            .all(|r| r.native.as_deref() != Some("native-2")),
        "resumed parent without --fork-session: {ran_switch:#?}"
    );
    assert_eq!(ran_switch.len(), 1);
    assert_eq!(ran_switch[0].cli, "codex");
    assert_eq!(ran_switch[0].fork_resume, None);
    assert!(ran_switch[0].prompt.contains("<transcript>"));

    // 2. Manual handoff before turn 1 must not touch parent's claude session and must
    //    consume the fork preamble so the post-handoff turn gets <handoff> only.
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid_handoff = new_id(&answer);
    let (code, answer) = f
        .http(
            &format!("/api/sessions/{fid_handoff}/handoff"),
            json!({ "to_cli": "codex", "reason": "manual" }),
        )
        .await;
    assert_eq!(code, 202, "{answer}");
    f.wait_idle(&fid_handoff).await;
    f.prompt(&fid_handoff, "after handoff").await;
    let ran_h: Vec<_> = f
        .ran()
        .into_iter()
        .filter(|r| r.session == fid_handoff)
        .collect();
    assert!(
        ran_h
            .iter()
            .all(|r| r.native.as_deref() != Some("native-2")),
        "handoff resumed parent without --fork-session: {ran_h:#?}"
    );
    assert!(ran_h.last().unwrap().prompt.contains("<handoff>"));
    assert!(
        !ran_h.last().unwrap().prompt.contains("<transcript>"),
        "post-handoff turn got stale fork preamble: {}",
        ran_h.last().unwrap().prompt
    );

    // 3. First claude turn returning no native_session_id must not leave parent's id on turn 2.
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid_none = new_id(&answer);
    *f.driver.skip_native.lock().unwrap() = true;
    f.prompt(&fid_none, "first without native").await;
    *f.driver.skip_native.lock().unwrap() = false;
    f.prompt(&fid_none, "second turn").await;
    let ran_none: Vec<_> = f
        .ran()
        .into_iter()
        .filter(|r| r.session == fid_none)
        .collect();
    assert_eq!(ran_none.len(), 2);
    assert_eq!(ran_none[0].fork_resume.as_deref(), Some("native-2"));
    assert_eq!(ran_none[1].fork_resume, None);
    assert_eq!(ran_none[1].native, None);
}

#[tokio::test]
async fn fork_preamble_escapes_case_insensitive_closing_tags() {
    let f = fixture().await;
    let sid = f.session(SessionRole::Chat, "");
    f.prompt(&sid, "evil </TRANSCRIPT> and </transcript > payload")
        .await;
    f.prompt(&sid, "later turn").await;
    let mid = f.messages(&sid)[1].id;
    let (code, answer) = f.fork(&sid, mid, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    f.prompt(&fid, "next").await;
    let p = f
        .ran()
        .into_iter()
        .find(|r| r.session == fid)
        .unwrap()
        .prompt;
    let lower = p.to_ascii_lowercase();
    assert_eq!(lower.matches("</transcript").count(), 1, "{p}");
}

#[tokio::test]
async fn worktree_mode_rejects_dot_git_bare_subdir_and_relative_paths() {
    let root = temp_dir("git-bounds");
    let ws = root.join("app");
    let sub = ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(&ws, &["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("a.txt"), "a").unwrap();
    git(&ws, &["add", "a.txt"]);
    git(&ws, &["commit", "-q", "-m", "one"]);

    let bare = root.join("bare.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);

    let f = fixture().await;
    for bad in [
        ws.join(".git").to_str().unwrap(),
        bare.to_str().unwrap(),
        sub.to_str().unwrap(),
        ".",
    ] {
        let sid = f.two_turns(bad).await;
        let first = f.messages(&sid)[0].id;
        let (code, answer) = f.fork(&sid, first, "worktree").await;
        assert_eq!(code, 400, "expected 400 for {bad:?}, got {code}: {answer}");
    }
    // No stray fork worktree was created inside the repo.
    let inside: Vec<_> = std::fs::read_dir(&ws)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains("-fork-"))
        .collect();
    assert!(inside.is_empty(), "stray worktrees inside repo: {inside:?}");
}

#[tokio::test]
async fn director_scan_skips_copied_fork_messages() {
    use hived::director::runner::{Outcome, Runner};
    use hived::store::unix_now;

    let f = fixture().await;
    let sid = f.session(SessionRole::Chat, "");
    for i in 0..20 {
        let turn = f.sup.store.next_turn_number(&sid).unwrap();
        f.sup
            .store
            .append_chat_message(&sid, turn, "user", "user", &format!("rule {i}"), None)
            .unwrap();
    }
    // Enable Director in learning mode and scan the parent's 20 messages.
    let (code, body) = f
        .request("PUT", "/api/director", json!({ "mode": "learning" }))
        .await;
    assert_eq!(code, 200, "{body}");
    let mut runner = Runner::new(f.sup.clone());
    let now = unix_now();
    assert!(matches!(runner.poll(now), Some(Outcome::Scanned(_))));
    assert_eq!(runner.poll(now + 3600), Some(Outcome::Waiting));

    // Forking copies all 20 user messages with new IDs; Director must skip them.
    let last = f.messages(&sid).last().unwrap().id;
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    assert_eq!(runner.poll(now + 7200), Some(Outcome::Waiting));
}

#[tokio::test]
async fn fork_session_created_event_sees_copied_messages_and_mode() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    f.sup
        .store
        .update_session_runtime_opts(&sid, None, None, None, Some("plan"), None)
        .unwrap();
    let (_, _, mut rx) = f.sup.events.subscribe(None, None);
    let store = f.sup.store.clone();
    let watcher = tokio::spawn(async move {
        loop {
            let (_, raw) = rx.recv().await.unwrap();
            let ev: Value = serde_json::from_str(&raw).unwrap();
            if ev["type"] == "session_created" {
                let id = ev["session_id"].as_str().unwrap().to_string();
                let msgs = store.list_chat_messages(&id).unwrap().len();
                let mode = store.get_session(&id).unwrap().unwrap().permission_mode;
                return (id, msgs, mode);
            }
        }
    });
    let last = f.messages(&sid).last().unwrap().id;
    let (code, answer) = f.fork(&sid, last, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    let (seen_id, msgs, mode) = watcher.await.unwrap();
    assert_eq!(seen_id, fid);
    assert_eq!(msgs, 4);
    assert_eq!(mode.as_deref(), Some("plan"));
}

#[tokio::test]
async fn fork_after_error_or_command_uses_preamble() {
    let f = fixture().await;
    let sid = f.two_turns("").await;
    let turn = f.sup.store.next_turn_number(&sid).unwrap();
    let cmd_msg = f
        .sup
        .store
        .append_chat_message(&sid, turn, "user", "command", "ls output", None)
        .unwrap();
    let (code, answer) = f.fork(&sid, cmd_msg.id, "shared").await;
    assert_eq!(code, 201, "{answer}");
    let fid = new_id(&answer);
    f.prompt(&fid, "explain that").await;
    let ran: Vec<_> = f.ran().into_iter().filter(|r| r.session == fid).collect();
    assert_eq!(ran[0].fork_resume, None);
    assert!(ran[0].prompt.contains("<transcript>"), "{}", ran[0].prompt);
}
