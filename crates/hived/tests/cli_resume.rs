//! codex, pi and agy chats continue their own CLI session, against stand-in CLIs on PATH.

mod common;

use hived::chat::{ChatDriver, CliChatDriver, ResumeAction, SendPromptRequest};
use hived::handoff::{self, Handoff};
use hived::store::SessionRole;
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// Logs its arguments to `calls` in the chat's folder. The files `locked`, `lost`,
/// `elsewhere`, `dies`, `fails`, `full` and `nodoc` there each break one run; new ids
/// are `<cli>-<call>`.
const FAKE: &str = r#"#!/bin/sh
[ "$1" = models ] && exit
cli=$(basename "$0")
echo "$cli $*" | tr '\n' ' ' >> calls; echo >> calls
old= new= prev=
for a; do
  case "$prev" in resume|--resume|--session|--conversation) old=$a;; --session-id) new=$a;; esac
  prev=$a
done
once() { [ -f "$1" ] && rm "$1"; }
missing() {
  case $cli in
    codex) echo "Error: thread/resume failed: no rollout found for thread id $old (code -32600)" >&2;;
    pi) echo "No session found matching '$old'" >&2;;
    agy) echo "{\"conversation_id\":\"$old\",\"status\":\"ERROR\",\"response\":\"\",\"error\":\"not found\"}"
         echo "error: conversation \"$old\" not found" >&2;;
  esac
  exit 1
}
case "$*" in *"handoff document"*) once nodoc && exit 1;; esac
once killed && kill -TERM $$
once full && { echo "context window exceeded" >&2; exit 1; }
once locked && { echo "Error: thread $old already has an active writer (code -32600)" >&2; exit 1; }
once elsewhere && { echo "Session found in different project: /x"; echo "Fork this session into current directory? [y/N]"; } >&2 && exit 0
if once dies; then
  echo '{"type":"item.started","item":{"type":"command_execution","command":"touch x"}}'
  missing
fi
[ -n "$old" ] && once lost && missing
once fails && { echo "no login" >&2; exit 1; }
id=${old:-${new:-$cli-$(wc -l < calls)}}
case $cli in
  codex) echo "{\"type\":\"thread.started\",\"thread_id\":\"$id\"}"
         echo '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}';;
  pi) echo ok;;
  agy) echo "{\"conversation_id\":\"$id\",\"response\":\"ok\"}";;
  claude) echo "{\"type\":\"result\",\"session_id\":\"$id\",\"result\":\"ok\"}";;
esac
"#;

struct Chat {
    sup: Arc<Supervisor>,
    driver: Arc<CliChatDriver>,
    id: String,
    dir: PathBuf,
}

impl Chat {
    fn new() -> Self {
        static PATH: Once = Once::new();
        PATH.call_once(|| {
            let bin = std::env::temp_dir().join(format!("hived-resume-{}", std::process::id()));
            std::fs::create_dir_all(&bin).unwrap();
            for cli in ["claude", "codex", "pi", "agy"] {
                std::fs::write(bin.join(cli), FAKE).unwrap();
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(bin.join(cli), mode).unwrap();
            }
            let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
            // SAFETY: every test waits here before it uses the environment.
            unsafe {
                std::env::set_var("PATH", path);
                std::env::set_var("HIVE_HOME", bin.join("home"));
            }
        });
        let dir = std::env::temp_dir().join(format!("hived-resume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let driver = Arc::new(CliChatDriver::default());
        let sup = common::supervisor(Some(driver.clone()));
        let req = StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("codex".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        let id = sup.start_session(req).unwrap().id;
        Self {
            sup,
            driver,
            id,
            dir,
        }
    }

    fn queue(&self, cli: &str, prompt: &str) {
        let req = SendPromptRequest {
            prompt: prompt.into(),
            cli: Some(cli.into()),
            model: Some("m".into()),
            effort: Some("low".into()),
            permission_mode: None,
        };
        self.sup.submit_prompt(&self.id, &req).unwrap();
    }

    /// Runs one prompt and returns the command lines it caused.
    fn send(&self, cli: &str, prompt: &str) -> Vec<String> {
        let before = self.calls().len();
        self.queue(cli, prompt);
        self.sup.drain_session_queue(&self.id).unwrap();
        self.calls().split_off(before)
    }

    fn calls(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    /// Ends a pause and runs what it left in the queue.
    fn resume(&self, action: ResumeAction) -> Vec<String> {
        let before = self.calls().len();
        self.sup.store.resume_queue(&self.id, &action).unwrap();
        self.sup.drain_session_queue(&self.id).unwrap();
        self.calls().split_off(before)
    }

    fn arm(&self, file: &str) {
        std::fs::write(self.dir.join(file), "").unwrap();
    }

    fn texts(&self, kind: &str) -> Vec<String> {
        let all = self.sup.store.list_chat_messages(&self.id).unwrap();
        let of_kind = all.into_iter().filter(|m| m.kind == kind);
        of_kind.map(|m| m.content).collect()
    }
}

/// The id after `flag` in a command line.
fn after<'a>(line: &'a str, flag: &str) -> Option<&'a str> {
    let mut words = line.split(' ').skip_while(|w| *w != flag);
    words.nth(1)
}

const FLAGS: [(&str, &str); 3] = [
    ("codex", "resume"),
    ("pi", "--session"),
    ("agy", "--conversation"),
];

#[test]
fn the_next_turn_resumes_the_session_of_its_cli_with_the_same_flags() {
    for (cli, flag) in FLAGS {
        let chat = Chat::new();
        let first = chat.send(cli, "hi").remove(0);
        assert_eq!(after(&first, flag), None, "{first}");
        let id = match cli {
            "pi" => after(&first, "--session-id").unwrap().to_string(),
            _ => format!("{cli}-1"),
        };
        for _ in 0..2 {
            let next = chat.send(cli, "hi").remove(0);
            assert_eq!(after(&next, flag), Some(id.as_str()), "{next}");
            // Without the session flags both lines are the same.
            let bare = next.replace(&format!("{flag} {id} "), "");
            assert_eq!(bare, first.replace(&format!("--session-id {id} "), ""));
        }
        assert!(chat.texts("notice").is_empty());
    }
}

#[test]
fn an_id_never_reaches_another_cli_and_a_switch_back_starts_fresh() {
    let chat = Chat::new();
    for cli in ["codex", "pi", "agy", "codex", "claude", "codex"] {
        // Off claude, a handoff runs on claude first.
        let line = chat.send(cli, "hi").pop().unwrap();
        assert!(line.starts_with(cli), "{line}");
        for flag in ["resume", "--session", "--conversation", "--resume"] {
            assert_eq!(after(&line, flag), None, "{line}");
        }
    }
}

#[test]
fn claude_still_resumes_its_own_id_after_another_cli() {
    let chat = Chat::new();
    chat.send("claude", "hi");
    // The user cancels the handoff of the switch, so claude keeps its session.
    chat.arm("fails");
    chat.send("codex", "hi");
    chat.resume(ResumeAction::Cancel);
    let line = chat.send("claude", "hi").remove(0);
    assert_eq!(after(&line, "--resume"), Some("claude-1"), "{line}");
}

#[test]
fn a_handoff_and_the_turn_after_it_start_fresh() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    chat.arm("fails");
    chat.send("codex", "go on");
    let lines = chat.resume(ResumeAction::Handoff { cli: None });
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("<transcript>"), "{lines:?}");
    assert!(lines[1].contains("<handoff>"), "{lines:?}");
    for line in &lines {
        assert!(!line.contains("resume codex-"), "{line}");
    }
    let next = chat.send("codex", "hi").remove(0);
    assert_eq!(after(&next, "resume"), Some("codex-4"), "{next}");
}

#[test]
fn a_session_that_hit_its_context_limit_is_not_resumed() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    chat.arm("full");
    chat.arm("nodoc");
    // The turn fails, and so does the handoff that follows by itself.
    assert_eq!(chat.send("codex", "hi").len(), 2);
    let lines = chat.resume(ResumeAction::Cancel);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(after(&lines[0], "resume"), None, "{lines:?}");
}

#[test]
fn a_lost_session_runs_once_as_a_new_one_and_the_chat_says_so() {
    for (cli, flag) in FLAGS {
        for broken in ["lost", "elsewhere"] {
            if broken == "elsewhere" && cli != "pi" {
                continue;
            }
            let chat = Chat::new();
            chat.send(cli, "hi");
            chat.arm(broken);
            let lines = chat.send(cli, "hi");
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert_eq!(after(&lines[1], flag), None, "{lines:?}");
            let notice = chat.texts("notice");
            assert_eq!(notice.len(), 1);
            assert!(notice[0].contains("new session"), "{notice:?}");
            assert_eq!(chat.texts("assistant"), ["ok", "ok"]);
            assert!(chat.texts("error").is_empty());
            // The new session is the one that goes on.
            let id = match cli {
                "pi" => after(&lines[1], "--session-id").unwrap().to_string(),
                _ => format!("{cli}-3"),
            };
            let next = chat.send(cli, "hi").remove(0);
            assert_eq!(after(&next, flag), Some(id.as_str()), "{next}");
        }
    }
}

#[test]
fn a_turn_that_did_work_never_runs_twice() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    chat.arm("dies");
    assert_eq!(chat.send("codex", "hi").len(), 1);
    assert_eq!(chat.texts("error").len(), 1);
    assert!(chat.texts("notice").is_empty());
}

#[test]
fn another_failure_does_not_run_again_and_keeps_the_session() {
    for (cli, flag) in FLAGS {
        let chat = Chat::new();
        chat.send(cli, "hi");
        chat.arm("fails");
        assert_eq!(chat.send(cli, "hi").len(), 1);
        chat.resume(ResumeAction::Cancel);
        let next = chat.send(cli, "hi").remove(0);
        assert!(after(&next, flag).is_some(), "{next}");
    }
}

#[test]
fn a_locked_codex_session_is_tried_once_more() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    chat.arm("locked");
    let lines = chat.send("codex", "hi");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], lines[1]);
    assert_eq!(chat.texts("assistant"), ["ok", "ok"]);
    assert!(chat.texts("notice").is_empty());
}

#[test]
fn a_director_scan_never_resumes() {
    for cli in ["codex", "pi"] {
        let mut chat = Chat::new();
        let mut scan = chat.sup.store.get_session(&chat.id).unwrap().unwrap();
        (scan.id, scan.project) = ("scan".into(), "__director".into());
        chat.sup.store.insert_session(&scan).unwrap();
        chat.id = scan.id;
        for _ in 0..2 {
            let line = chat.send(cli, "scan").remove(0);
            for flag in ["resume", "--session", "--session-id"] {
                assert_eq!(after(&line, flag), None, "{line}");
            }
        }
    }
}

#[test]
fn a_stopped_pi_first_turn_keeps_its_handoff_and_stores_no_id() {
    let chat = Chat::new();
    let session = chat.sup.store.get_session(&chat.id).unwrap().unwrap();
    let h = Handoff {
        to_cli: Some("pi".into()),
        model: None,
        effort: None,
        reason: "test".into(),
    };
    handoff::finish(
        &chat.sup.store,
        &session,
        &h,
        "keep this doc",
        "/tmp/doc.md",
    )
    .unwrap();
    chat.arm("killed");
    let first = chat.send("pi", "hi").remove(0);
    assert!(first.contains("<handoff>"), "{first}");
    assert_eq!(chat.sup.store.cli_resume_id(&chat.id, "pi").unwrap(), None);
    let next = chat.resume(ResumeAction::Retry).remove(0);
    assert!(next.contains("<handoff>"), "{next}");
    assert_eq!(after(&next, "--session"), None, "{next}");
}

#[test]
fn a_failed_lost_session_fallback_clears_the_dead_id() {
    for (cli, flag) in FLAGS {
        let chat = Chat::new();
        chat.send(cli, "hi");
        chat.arm("lost");
        chat.arm("fails");
        let lines = chat.send(cli, "hi");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(chat.texts("notice").len(), 1);
        assert_eq!(chat.sup.store.cli_resume_id(&chat.id, cli).unwrap(), None);
        let retry = chat.resume(ResumeAction::Retry);
        assert_eq!(retry.len(), 1, "{retry:?}");
        assert_eq!(after(&retry[0], flag), None, "{retry:?}");
        assert_eq!(chat.texts("notice").len(), 1);
    }
}

#[test]
fn cancelling_during_codex_lock_wait_stops_without_retrying() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    chat.arm("locked");
    chat.queue("codex", "hi");
    let sup = chat.sup.clone();
    let sid = chat.id.clone();
    let session = sup.store.get_session(&sid).unwrap().unwrap();
    let handle = std::thread::spawn(move || sup.drain_session_queue(&sid).unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    while chat.calls().len() < 2 {
        assert!(Instant::now() < deadline, "first try never ran");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(80));
    let t = Instant::now();
    chat.driver.cancel(&session);
    handle.join().unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "wait was not cancelled"
    );
    assert_eq!(chat.calls().len(), 2, "cancelled lock wait must not retry");
}

#[test]
fn prompts_starting_with_a_dash_are_not_parsed_as_flags() {
    for cli in ["codex", "pi"] {
        let chat = Chat::new();
        let prompt = "--dangerously-bypass-approvals-and-sandbox";
        let first = chat.send(cli, prompt).remove(0);
        let second = chat.send(cli, prompt).remove(0);
        assert!(
            first.trim_end().ends_with(&format!(" -- {prompt}")),
            "{first}"
        );
        assert!(
            second.trim_end().ends_with(&format!(" -- {prompt}")),
            "{second}"
        );
    }
}

#[test]
fn handoff_finish_clears_resume_columns_atomically() {
    let chat = Chat::new();
    chat.send("codex", "hi");
    assert_eq!(
        chat.sup
            .store
            .cli_resume_id(&chat.id, "codex")
            .unwrap()
            .as_deref(),
        Some("codex-1")
    );
    let session = chat.sup.store.get_session(&chat.id).unwrap().unwrap();
    let h = Handoff {
        to_cli: Some("codex".into()),
        model: None,
        effort: None,
        reason: "test".into(),
    };
    handoff::finish(&chat.sup.store, &session, &h, "doc", "/tmp/doc.md").unwrap();
    assert_eq!(
        chat.sup.store.cli_resume_id(&chat.id, "codex").unwrap(),
        None
    );
}

#[tokio::test]
async fn a_fork_starts_fresh_with_its_preamble_and_never_resumes_the_parent_id() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    for (cli, flag) in FLAGS {
        let chat = Chat::new();
        chat.send(cli, "remember mango");
        let parent_id = chat
            .sup
            .store
            .cli_resume_id(&chat.id, cli)
            .unwrap()
            .unwrap();
        let last_msg = chat
            .sup
            .store
            .list_chat_messages(&chat.id)
            .unwrap()
            .pop()
            .unwrap()
            .id;
        let addr = common::serve(chat.sup.clone()).await;
        let body = json!({"message_id": last_msg, "mode": "shared"}).to_string();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST /api/sessions/{}/fork HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            chat.id,
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await.unwrap();
        let (_, json_body) = raw.split_once("\r\n\r\n").unwrap();
        let resp: Value = serde_json::from_str(json_body).unwrap();
        let fork_id = resp["session"]["id"].as_str().unwrap().to_string();

        let fork = Chat {
            sup: chat.sup.clone(),
            driver: chat.driver.clone(),
            id: fork_id,
            dir: chat.dir.clone(),
        };
        let first = fork.send(cli, "which word?").remove(0);
        assert_eq!(after(&first, flag), None, "{first}");
        assert!(first.contains("<transcript>"), "{first}");
        assert!(first.contains("remember mango"), "{first}");
        let second = fork.send(cli, "and again").remove(0);
        let child_id = after(&second, flag).unwrap();
        assert_ne!(child_id, parent_id, "{second}");
    }
}
