//! Turns typed in a TUI, read from the CLI's own session file into the chat.
//! The samples are short hand-written lines in each CLI's format.

use hived::chat::ChatMessage;
use hived::incus::FakeRuntime;
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use hived::tui::tui_sync::{self, Follower};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
mod common;

struct Fx {
    sup: Arc<Supervisor>,
    sid: String,
    home: PathBuf,
    cwd: PathBuf,
}

impl Fx {
    fn new(cli: &str) -> Self {
        Self::on(cli, common::supervisor(None))
    }

    fn on(cli: &str, sup: Arc<Supervisor>) -> Self {
        let root = std::env::temp_dir().join(format!("hived-tui-sync-{}", uuid::Uuid::new_v4()));
        let (home, cwd) = (root.join("home"), root.join("work.tree"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let req = StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: cwd.display().to_string(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some(cli.into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        let sid = sup.start_session(req).unwrap().id;
        Self {
            sup,
            sid,
            home,
            cwd,
        }
    }

    fn follow(&self, cli: &str, id: &str) -> Follower {
        self.follow_in(cli, id, &self.cwd)
    }

    fn follow_in(&self, cli: &str, id: &str, cwd: &Path) -> Follower {
        Follower::new(
            self.sup.store.clone(),
            self.sup.events.clone(),
            self.home.clone(),
            &self.sid,
            cli,
            id,
            cwd,
        )
        .begin()
    }

    /// Other ways to write the session's folder: a slash at the end, a `.` part, a symlink.
    fn other_names(&self) -> [PathBuf; 3] {
        let (raw, link) = (self.cwd.display(), self.home.join("link"));
        std::os::unix::fs::symlink(&self.cwd, &link).unwrap();
        [format!("{raw}/").into(), format!("{raw}/./").into(), link]
    }

    fn claude_file(&self, id: &str) -> PathBuf {
        let dir: String = self
            .cwd
            .display()
            .to_string()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.home
            .join(".claude/projects")
            .join(dir)
            .join(format!("{id}.jsonl"))
    }

    fn pi_file(&self, name: &str) -> PathBuf {
        let s = self.cwd.display().to_string();
        let dir = format!("--{}--", s.trim_start_matches('/').replace('/', "-"));
        self.home.join(".pi/agent/sessions").join(dir).join(name)
    }

    fn messages(&self) -> Vec<ChatMessage> {
        self.sup.store.list_chat_messages(&self.sid).unwrap()
    }

    fn said(&self) -> Vec<(i64, String, String)> {
        let all = self.messages();
        all.into_iter()
            .map(|m| (m.turn, m.kind, m.content))
            .collect()
    }
}

fn append(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn s(v: &[(i64, &str, &str)]) -> Vec<(i64, String, String)> {
    v.iter()
        .map(|(t, k, c)| (*t, k.to_string(), c.to_string()))
        .collect()
}

fn c_user(uuid: &str, parent: &str, text: &str) -> Value {
    json!({"type":"user","uuid":uuid,"parentUuid":parent,"entrypoint":"cli",
           "permissionMode":"acceptEdits","message":{"role":"user","content":text}})
}

fn c_text(uuid: &str, parent: &str, text: &str) -> Value {
    json!({"type":"assistant","uuid":uuid,"parentUuid":parent,"entrypoint":"cli",
           "message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":text}],
           "usage":{"input_tokens":10,"cache_read_input_tokens":100,
                    "cache_creation_input_tokens":5,"output_tokens":3}}})
}

const CID: &str = "0c9e5bde-1111-4222-8333-944455556666";

#[tokio::test]
async fn claude_tui_turns_become_chat_messages_after_the_headless_ones() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    fx.sup
        .store
        .append_chat_message(&fx.sid, 1, "user", "user", "old headless", None)
        .unwrap();
    append(
        &file,
        &[
            json!({"type":"user","uuid":"u1","parentUuid":null,"entrypoint":"sdk-cli",
                 "message":{"role":"user","content":"old headless"}}),
        ],
    );
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            c_user("u2", "u1", "list files"),
            json!({"type":"assistant","uuid":"a2","parentUuid":"u2","entrypoint":"cli",
                   "message":{"model":"claude-haiku-4-5","content":[
                     {"type":"thinking","thinking":"hm"},
                     {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}),
            json!({"type":"user","uuid":"u3","parentUuid":"a2","entrypoint":"cli",
                   "message":{"role":"user","content":[
                     {"type":"tool_result","tool_use_id":"t1","content":"a.txt","is_error":false}]}}),
            json!({"type":"system","uuid":"x1","parentUuid":"u3","subtype":"turn_duration"}),
            c_text("a3", "x1", "One file."),
        ],
    );
    let before = fx.sup.events.last_seq();
    f.read();
    f.read();
    assert_eq!(
        fx.said(),
        s(&[
            (1, "user", "old headless"),
            (2, "user", "list files"),
            (2, "tool_use", "Bash"),
            (2, "tool_result", "a.txt"),
            (2, "assistant", "One file."),
        ])
    );
    let tool = &fx.messages()[2];
    assert_eq!(tool.meta.as_ref().unwrap()["command"], "ls");
    // One event per stored message plus the context meter, and none for the second read.
    assert_eq!(fx.sup.events.last_seq(), before + 5);
}

#[tokio::test]
async fn a_restart_in_the_middle_stores_nothing_twice() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    append(&file, &[c_user("u0", "", "before the tui")]);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[c_user("u1", "u0", "one"), c_text("a1", "u1", "first")],
    );
    f.read();
    // The daemon dies: no end(); the next start reads the rest once.
    drop(f);
    append(&file, &[c_user("u2", "a1", "two")]);
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    assert_eq!(
        fx.said(),
        s(&[
            (1, "user", "one"),
            (1, "assistant", "first"),
            (2, "user", "two")
        ])
    );
}

#[tokio::test]
async fn a_second_tui_start_reads_only_what_comes_after_it() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let f = fx.follow("claude", CID);
    append(&file, &[c_user("u1", "", "one")]);
    f.end();
    append(
        &file,
        &[c_user("h1", "u1", "headless")
            .as_object()
            .cloned()
            .map(|mut o| {
                o.insert("entrypoint".into(), json!("sdk-cli"));
                Value::Object(o)
            })
            .unwrap()],
    );
    let mut f = fx.follow("claude", CID);
    append(&file, &[c_user("u2", "h1", "two")]);
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "one"), (2, "user", "two")]));
}

#[tokio::test]
async fn a_cut_or_replaced_file_imports_nothing_wrong() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    append(&file, &[c_user("u0", "", "x".repeat(400).as_str())]);
    let mut f = fx.follow("claude", CID);
    std::fs::write(
        &file,
        format!("{}\n", c_user("old", "", "rewritten history")),
    )
    .unwrap();
    f.read();
    append(&file, &[c_user("u1", "old", "after the cut")]);
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "after the cut")]));
}

#[tokio::test]
async fn a_half_written_line_waits_for_the_next_read() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    let line = c_user("u1", "", "whole").to_string();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &line[..20]).unwrap();
    f.read();
    assert!(fx.said().is_empty());
    std::fs::write(&file, format!("{line}\n")).unwrap();
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "whole")]));
}

#[tokio::test]
async fn claude_imports_only_the_active_branch() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            c_user("u1", "", "start"),
            c_text("a1", "u1", "ok"),
            c_user("dead", "a1", "abandoned"),
            c_text("dead2", "dead", "lost"),
            c_user("u2", "a1", "rewound"),
        ],
    );
    f.read();
    let kinds: Vec<_> = fx.said().into_iter().map(|(_, _, c)| c).collect();
    assert_eq!(kinds, ["start", "ok", "rewound"]);
}

#[tokio::test]
async fn preambles_and_claude_commands_are_not_user_text() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            c_user(
                "u1",
                "",
                "This is the conversation to hand off:\n\n<transcript>",
            ),
            c_user("u2", "u1", "<command-name>/model</command-name>"),
            json!({"type":"user","uuid":"u3","parentUuid":"u2","entrypoint":"cli","isMeta":true,
                   "message":{"role":"user","content":"caveat"}}),
            c_user("u4", "u3", "real"),
        ],
    );
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "real")]));
}

fn mode_line(mode: &str) -> Value {
    json!({"type":"permission-mode","permissionMode":mode})
}

/// A user turn that claude wrote with `mode`.
fn turn_in(mode: &str, uuid: &str, parent: &str) -> Value {
    let mut v = c_user(uuid, parent, "hi");
    v["permissionMode"] = json!(mode);
    v
}

fn set_mode(fx: &Fx, mode: &str) {
    let store = &fx.sup.store;
    store
        .update_session_runtime_opts(&fx.sid, None, None, None, Some(mode), None)
        .unwrap();
}

fn mode_of(fx: &Fx) -> Option<String> {
    let s = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
    s.permission_mode
}

#[tokio::test]
async fn claude_mode_changes_are_taken_over_but_never_full_access() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(&file, &[mode_line("acceptEdits"), mode_line("plan")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("plan"));
    append(&file, &[mode_line("bypassPermissions")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("plan"));
}

#[tokio::test]
async fn the_first_claude_mode_of_a_terminal_view_is_only_the_start() {
    let fx = Fx::new("claude");
    set_mode(&fx, "auto_edit");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(&file, &[turn_in("default", "u1", "")]);
    f.read();
    append(&file, &[mode_line("default"), c_text("a1", "u1", "ok")]);
    f.end();
    assert_eq!(mode_of(&fx).as_deref(), Some("auto_edit"));

    // The next terminal view has a start of its own.
    let mut f = fx.follow("claude", CID);
    append(&file, &[turn_in("plan", "u2", "a1")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("auto_edit"));
    // Shift+Tab: a later turn has another mode.
    append(&file, &[turn_in("default", "u3", "u2")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("ask"));
}

#[tokio::test]
async fn a_claude_view_that_starts_in_a_mode_hive_does_not_take_over_still_has_a_start() {
    let fx = Fx::new("claude");
    set_mode(&fx, "auto_edit");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(&file, &[mode_line("bypassPermissions")]);
    f.read();
    append(&file, &[mode_line("plan")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("plan"));
}

#[tokio::test]
async fn a_claude_mode_change_after_a_daemon_restart_still_counts() {
    let fx = Fx::new("claude");
    set_mode(&fx, "auto_edit");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(&file, &[turn_in("default", "u1", "")]);
    f.read();
    drop(f);
    append(&file, &[turn_in("plan", "u2", "u1")]);
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    assert_eq!(mode_of(&fx).as_deref(), Some("plan"));
}

#[tokio::test]
async fn empty_or_non_claude_modes_do_not_poison_or_bypass_claude_mode_tracking() {
    let fx = Fx::new("claude");
    set_mode(&fx, "auto_edit");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(&file, &[turn_in("default", "u1", "")]);
    f.read();
    append(&file, &[mode_line(""), turn_in("default", "u2", "u1")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("auto_edit"));

    append(&file, &[mode_line("full"), mode_line("ask")]);
    f.read();
    assert_eq!(mode_of(&fx).as_deref(), Some("auto_edit"));
}

#[tokio::test]
async fn a_daemon_restart_does_not_replay_an_earlier_claude_permission_mode_line() {
    let setup = || {
        let fx = Fx::new("claude");
        set_mode(&fx, "auto_edit");
        let file = fx.claude_file(CID);
        let mut f = fx.follow("claude", CID);
        append(
            &file,
            &[
                turn_in("default", "u1", ""),
                mode_line("plan"),
                turn_in("default", "u2", "u1"),
            ],
        );
        f.read();
        assert_eq!(mode_of(&fx).as_deref(), Some("ask"));
        drop(f);
        (fx, file)
    };

    let (fx, _) = setup();
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    assert_eq!(mode_of(&fx).as_deref(), Some("ask"));

    let (fx, file) = setup();
    append(&file, &[turn_in("plan", "u3", "u2")]);
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    assert_eq!(mode_of(&fx).as_deref(), Some("plan"));
}

#[tokio::test]
async fn a_file_that_goes_missing_gives_one_notice() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    append(&file, &[c_user("u0", "", "old")]);
    let mut f = fx.follow("claude", CID);
    std::fs::rename(&file, file.with_extension("gone")).unwrap();
    f.read();
    f.read();
    f.end();
    let notices = fx.said().into_iter().filter(|m| m.1 == "notice").count();
    assert_eq!(notices, 1);
}

#[test]
fn a_symlink_out_of_the_cli_folder_is_refused() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let outside = fx.cwd.join("secret.jsonl");
    std::fs::write(&outside, "x\n").unwrap();
    std::os::unix::fs::symlink(&outside, &file).unwrap();
    assert_eq!(
        tui_sync::session_file(&fx.home, "claude", CID, &fx.cwd),
        None
    );
    assert_eq!(
        tui_sync::session_file(&fx.home, "claude", "../x", &fx.cwd),
        None
    );
}

fn pi_msg(id: &str, parent: &str, message: Value) -> Value {
    json!({"type":"message","id":id,"parentId":parent,"timestamp":"t","message":message})
}

#[tokio::test]
async fn pi_turns_follow_the_active_branch_and_take_over_the_model() {
    let fx = Fx::new("pi");
    let file = fx.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl");
    append(
        &file,
        &[json!({"type":"session","version":3,"id":"pi1","cwd":fx.cwd})],
    );
    let mut f = fx.follow("pi", "pi1");
    append(
        &file,
        &[
            json!({"type":"model_change","id":"m1","parentId":null,"provider":"openai-codex","modelId":"gpt-x"}),
            json!({"type":"thinking_level_change","id":"t1","parentId":"m1","thinkingLevel":"high"}),
            pi_msg(
                "u1",
                "t1",
                json!({"role":"user","content":[{"type":"text","text":"read it"}]}),
            ),
            pi_msg(
                "a1",
                "u1",
                json!({"role":"assistant","model":"gpt-x","content":[
                {"type":"thinking","thinking":"hm"},
                {"type":"toolCall","id":"c1","name":"read","arguments":{"path":"a.txt"}}],
                "usage":{"input":100,"output":5,"cacheRead":20,"cacheWrite":0,"totalTokens":125}}),
            ),
            pi_msg(
                "r1",
                "a1",
                json!({"role":"toolResult","toolCallId":"c1","toolName":"read",
                "content":[{"type":"text","text":"hello"}],"isError":false}),
            ),
            pi_msg(
                "a2",
                "r1",
                json!({"role":"assistant","model":"gpt-x","content":[{"type":"text","text":"It says hello."}]}),
            ),
            pi_msg(
                "dead",
                "a2",
                json!({"role":"user","content":[{"type":"text","text":"abandoned"}]}),
            ),
            pi_msg(
                "s1",
                "a2",
                json!({"role":"system","content":"system prompt"}),
            ),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[
            (1, "user", "read it"),
            (1, "tool_use", "read"),
            (1, "tool_result", "hello"),
            (1, "assistant", "It says hello."),
        ])
    );
    let session = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
    assert_eq!(session.model.as_deref(), Some("openai-codex/gpt-x"));
    assert_eq!(session.effort.as_deref(), Some("high"));
}

#[tokio::test]
async fn codex_items_usage_and_settings_become_chat() {
    let fx = Fx::new("codex");
    let id = "019b0000-0000-7000-8000-00000000c0de";
    let file = fx.home.join(format!(
        ".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{id}.jsonl"
    ));
    let ev = |payload: Value| json!({"timestamp":"t","type":"event_msg","payload":payload});
    let item = |item: Value| ev(json!({"type":"item_completed","item":item}));
    append(
        &file,
        &[
            json!({"timestamp":"t","type":"session_meta","payload":{"id":id,"cwd":fx.cwd,"source":"exec"}}),
        ],
    );
    let mut f = fx.follow("codex", id);
    append(
        &file,
        &[
            ev(
                json!({"type":"thread_settings_applied","thread_settings":{"model":"gpt-y","reasoning_effort":"low","approval_policy":"never"}}),
            ),
            item(
                json!({"type":"UserMessage","id":"i1","content":[{"type":"text","text":"run ls"}]}),
            ),
            item(json!({"type":"Reasoning","id":"i2","summary":[]})),
            item(
                json!({"type":"CommandExecution","id":"i3","command":["/bin/bash","-lc","ls"],
                "aggregated_output":"a.txt\n","exit_code":0}),
            ),
            item(
                json!({"type":"AgentMessage","id":"i4","content":[{"type":"Text","text":"One file."}],"phase":"final_answer"}),
            ),
            ev(
                json!({"type":"token_count","info":{"last_token_usage":{"input_tokens":900,"cached_input_tokens":800,"output_tokens":7}}}),
            ),
            item(
                json!({"type":"AgentMessage","id":"i4","content":[{"type":"Text","text":"One file."}]}),
            ),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[
            (1, "user", "run ls"),
            (1, "tool_use", "Bash"),
            (1, "tool_result", "a.txt\n"),
            (1, "assistant", "One file."),
        ])
    );
    let tool = &fx.messages()[1];
    assert_eq!(tool.meta.as_ref().unwrap()["command"], "ls");
    let session = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
    assert_eq!(
        (session.model.as_deref(), session.effort.as_deref()),
        (Some("gpt-y"), Some("low"))
    );
}

#[tokio::test]
async fn agy_steps_become_chat_and_a_step_written_twice_counts_once() {
    let fx = Fx::new("agy");
    let id = "0aa1b2c3-0000-4000-8000-00000000a9a9";
    let file = fx.home.join(format!(
        ".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"
    ));
    let step = |i: i64, kind: &str, status: &str, more: Value| {
        let mut v =
            json!({"step_index":i,"source":"MODEL","type":kind,"status":status,"created_at":"t"});
        v.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        v
    };
    append(
        &file,
        &[step(
            0,
            "USER_INPUT",
            "DONE",
            json!({"content":"<USER_REQUEST>\nold\n</USER_REQUEST>"}),
        )],
    );
    let mut f = fx.follow("agy", id);
    append(
        &file,
        &[
            step(1, "SYSTEM_MESSAGE", "DONE", json!({"content":"rules"})),
            step(
                2,
                "USER_INPUT",
                "DONE",
                json!({"content":"<USER_REQUEST>\nlist files\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"}),
            ),
            step(
                3,
                "PLANNER_RESPONSE",
                "DONE",
                json!({"model":"gem","input_tokens":50,"cache_read_tokens":10,"output_tokens":3,
                "thinking":"hm","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}),
            ),
            step(4, "GENERIC", "RUNNING", json!({"content":"partial"})),
            step(
                4,
                "GENERIC",
                "DONE",
                json!({"content":"a.txt","exit_code":0}),
            ),
            step(
                5,
                "PLANNER_RESPONSE",
                "DONE",
                json!({"model":"gem","input_tokens":70,"cache_read_tokens":0,"output_tokens":3,"content":"One file."}),
            ),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[
            (1, "user", "list files"),
            (1, "tool_use", "run_command"),
            (1, "tool_result", "a.txt"),
            (1, "assistant", "One file."),
        ])
    );
}

fn context_tokens(fx: &Fx) -> Option<i64> {
    let (_, hived::events::Start::Replay(ev), _) = fx
        .sup
        .events
        .subscribe(Some(0), Some(fx.sup.events.boot_id()))
    else {
        return None;
    };
    ev.into_iter()
        .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v["type"] == "context_usage" && v["session_id"] == fx.sid)
        .filter_map(|v| v["tokens"].as_i64())
        .next_back()
}

#[tokio::test]
async fn symlink_parent_and_fifo_are_refused() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let outside = fx.cwd.join("outside-dir");
    std::fs::create_dir_all(&outside).unwrap();
    let projects = fx.home.join(".claude/projects");
    std::fs::create_dir_all(&projects).unwrap();
    // Parent directory is a symlink out of ~/.claude/projects, target file does not exist yet.
    std::os::unix::fs::symlink(&outside, file.parent().unwrap()).unwrap();
    assert_eq!(
        tui_sync::session_file(&fx.home, "claude", CID, &fx.cwd),
        None
    );

    // A FIFO at the session file path must never block open/read and emits one notice.
    let fx2 = Fx::new("claude");
    let fifo = fx2.claude_file(CID);
    std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let mut f = fx2.follow("claude", CID);
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            f.read();
            f.end();
        }),
    )
    .await;
    assert!(done.is_ok(), "reading a FIFO must not block");
    let notices = fx2.said().into_iter().filter(|m| m.1 == "notice").count();
    assert_eq!(notices, 1);
}

#[test]
fn days_ignores_symlinked_codex_directories() {
    let fx = Fx::new("codex");
    let id = "019b0000-0000-7000-8000-00000000cafe";
    let real = fx.home.join(format!(
        ".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{id}.jsonl"
    ));
    append(&real, &[json!({"type":"session_meta"})]);
    // A symlinked directory sorting after 2026 must be ignored, not traversed or hijack lookup.
    let outside = fx.cwd.join("fake-codex/12/31");
    let decoy = outside.join(format!("rollout-9999-12-31T23-59-59-{id}.jsonl"));
    append(&decoy, &[json!({"type":"session_meta"})]);
    std::os::unix::fs::symlink(
        fx.cwd.join("fake-codex"),
        fx.home.join(".codex/sessions/9999"),
    )
    .unwrap();
    assert_eq!(
        tui_sync::session_file(&fx.home, "codex", id, &fx.cwd),
        Some(real)
    );
}

#[tokio::test]
async fn codex_new_is_noticed_on_exit_even_off_poll_cadence() {
    // Codex session from an earlier day detects /new in a later day's folder on exit.
    let fx2 = Fx::new("codex");
    let id = "019b0000-0000-7000-8000-00000000c0d1";
    let old_file = fx2.home.join(format!(
        ".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{id}.jsonl"
    ));
    append(
        &old_file,
        &[json!({"type":"session_meta","payload":{"id":id,"cwd":fx2.cwd,"source":"cli"}})],
    );
    let mut f2 = fx2.follow("codex", id);
    f2.read(); // reads == 1
    let new_file = fx2.home.join(
        ".codex/sessions/2026/12/23/rollout-2026-12-23T10-00-00-019b0000-0000-7000-8000-00000000c0d2.jsonl",
    );
    append(
        &new_file,
        &[
            json!({"type":"session_meta","payload":{"id":"other","cwd":fx2.cwd,"source":"cli"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","id":"x1","content":[{"type":"text","text":"wrong session"}]}}}),
        ],
    );
    f2.end(); // reads == 2: must detect new file across date folders and emit one moved notice.
    let said = fx2.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].1, "notice");
    assert!(said[0].2.contains("moved to another session"));
}

#[tokio::test]
async fn claude_skips_sidechain_and_trailing_detached_entries() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            c_user("u1", "", "hello"),
            c_text("a1", "u1", "world"),
            // Sidechain (subagent) turn must not be imported or hijack the active branch.
            json!({"type":"user","uuid":"sc1","parentUuid":null,"isSidechain":true,"entrypoint":"cli",
                   "message":{"role":"user","content":"subagent prompt"}}),
            // Detached itemless system record at EOF must not drop the real branch.
            json!({"type":"system","uuid":"sys1","parentUuid":null,"subtype":"snapshot"}),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[(1, "user", "hello"), (1, "assistant", "world")])
    );
}

#[tokio::test]
async fn token_overflow_negative_usage_and_context_storage() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            c_user("u1", "", "hi"),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","entrypoint":"cli",
                   "message":{"model":"claude-haiku-4-5","content":[{"type":"text","text":"ok"}],
                   "usage":{"input_tokens":i64::MAX,"cache_read_input_tokens":100,"cache_creation_input_tokens":5}}}),
        ],
    );
    f.read();
    assert_eq!(context_tokens(&fx), Some(i64::MAX));

    // Codex valid usage is stored, negative usage is ignored.
    let fx2 = Fx::new("codex");
    let id = "019b0000-0000-7000-8000-00000000c0d3";
    let file2 = fx2.home.join(format!(
        ".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{id}.jsonl"
    ));
    append(&file2, &[json!({"type":"session_meta"})]);
    let mut f2 = fx2.follow("codex", id);
    append(
        &file2,
        &[
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":450}}}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":-5}}}}),
        ],
    );
    f2.read();
    assert_eq!(context_tokens(&fx2), Some(450));
}

#[tokio::test]
async fn unreadable_file_emits_only_one_notice_across_read_and_end() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    append(&file, &[c_user("u0", "", "old")]);
    let mut f = fx.follow("claude", CID);
    // Replace with a dangling symlink out of root: non-NotFound error AND !exists().
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(fx.cwd.join("nonexistent-secret"), &file).unwrap();
    f.read();
    f.end();
    let notices = fx.said().into_iter().filter(|m| m.1 == "notice").count();
    assert_eq!(notices, 1);
}

#[tokio::test]
async fn settings_reject_empty_values_and_claude_ignores_oversized_model() {
    let fx = Fx::new("codex");
    fx.sup
        .store
        .update_session_runtime_opts(&fx.sid, None, Some("gpt-5.6-luna"), Some("low"), None, None)
        .unwrap();
    let id = "019b0000-0000-7000-8000-00000000c0d4";
    let file = fx.home.join(format!(
        ".codex/sessions/2026/12/01/rollout-2026-12-01T10-00-00-{id}.jsonl"
    ));
    append(&file, &[json!({"type":"session_meta"})]);
    let mut f = fx.follow("codex", id);
    append(
        &file,
        &[
            json!({"type":"event_msg","payload":{"type":"thread_settings_applied",
                 "thread_settings":{"model":"","reasoning_effort":""}}}),
        ],
    );
    f.read();
    let s = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
    assert_eq!(
        (s.model.as_deref(), s.effort.as_deref()),
        (Some("gpt-5.6-luna"), Some("low"))
    );

    // Oversized model name in claude assistant entry is not copied into message meta.
    let fx2 = Fx::new("claude");
    let file2 = fx2.claude_file(CID);
    let mut f2 = fx2.follow("claude", CID);
    let huge_model = "m".repeat(500);
    append(
        &file2,
        &[
            json!({"type":"assistant","uuid":"a1","parentUuid":null,"entrypoint":"cli",
                 "message":{"model":huge_model,"content":[{"type":"text","text":"hi"}]}}),
        ],
    );
    f2.read();
    assert!(fx2.messages()[0].meta.as_ref().unwrap()["model"].is_null());
}

#[tokio::test]
async fn claude_array_user_content_joins_text_and_filters_commands() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    append(
        &file,
        &[
            json!({"type":"user","uuid":"u1","parentUuid":null,"entrypoint":"cli",
            "message":{"role":"user","content":[
              {"type":"text","text":"<command-name>/status</command-name>"},
              {"type":"text","text":"<system-reminder>internal</system-reminder>"},
              {"type":"text","text":"part one"},
              {"type":"text","text":"part two"}
            ]}}),
        ],
    );
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "part one\npart two")]));
}

#[tokio::test]
async fn replaced_inode_size_limits_and_director_visibility() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    append(&file, &[c_user("u0", "", "before")]);
    let mut f = fx.follow("claude", CID);
    // Replace file with a DIFFERENT inode that is LARGER than old pos.
    let tmp = file.with_extension("new");
    append(&tmp, &[c_user("old1", "", &"a".repeat(500))]);
    std::fs::rename(&tmp, &file).unwrap();
    f.read();
    // Oversized line (> 1 MiB) is skipped; oversized message and tool input are truncated.
    let huge_line = c_user("big", "old1", &"x".repeat(1_100_000));
    let long_text = "y".repeat(70_000);
    let long_input = "z".repeat(70_000);
    append(
        &file,
        &[
            huge_line,
            c_user("u1", "old1", "real prompt"),
            json!({"type":"assistant","uuid":"a1","parentUuid":"u1","entrypoint":"cli",
            "message":{"model":"claude-haiku-4-5","content":[
              {"type":"tool_use","id":"t1","name":"Bash","input":{"command":long_input}},
              {"type":"text","text":long_text}
            ]}}),
        ],
    );
    f.read();
    let msgs = fx.messages();
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    assert_eq!(
        (
            msgs[0].role.as_str(),
            msgs[0].kind.as_str(),
            msgs[0].content.as_str()
        ),
        ("user", "user", "real prompt")
    );
    assert_eq!(msgs[1].meta.as_ref().unwrap()["truncated"], true);
    assert!(msgs[2].content.contains("[truncated "));
    assert!(msgs[2].content.len() < 66_000);
    // Director scan query selects role='user' AND kind='user' with forked_from IS NULL.
    let visible = msgs
        .iter()
        .filter(|m| {
            m.role == "user"
                && m.kind == "user"
                && m.meta
                    .as_ref()
                    .is_none_or(|v| v.get("forked_from").is_none_or(Value::is_null))
        })
        .count();
    assert_eq!(visible, 1);
}

#[tokio::test]
async fn skip_line_resets_on_cut_and_same_batch_duplicate_key_keeps_last() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let mut f = fx.follow("claude", CID);
    // Write > MAX_READ (16 MiB) with no newline to set skip_line = true.
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, vec![b'a'; (16 << 20) + 16]).unwrap();
    f.read();
    // Cut the file: skip_line must reset so the very first line after cut is NOT dropped.
    std::fs::write(&file, format!("{}\n", c_user("old", "", "cut"))).unwrap();
    f.read();
    append(
        &file,
        &[
            c_user("first", "old", "not dropped"),
            c_user("dup", "first", "first version"),
            c_user("dup", "first", "second version"),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[(1, "user", "not dropped"), (2, "user", "second version")])
    );
}

#[tokio::test]
async fn run_reads_final_turn_on_stop_signal() {
    let fx = Fx::new("claude");
    let file = fx.claude_file(CID);
    let f = fx.follow("claude", CID);
    append(&file, &[c_user("u1", "", "async stop")]);
    let (stop, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(tui_sync::run(f, rx));
    stop.send(()).unwrap();
    handle.await.unwrap();
    assert_eq!(fx.said(), s(&[(1, "user", "async stop")]));
}

const AID: &str = "0aa1b2c3-0000-4000-8000-00000000a9b0";

fn agy_file(fx: &Fx, id: &str) -> PathBuf {
    fx.home.join(format!(
        ".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"
    ))
}

fn agy_step(i: i64, at: &str, kind: &str, status: &str, content: &str) -> Value {
    json!({"step_index":i,"created_at":at,"type":kind,"status":status,"content":content})
}

fn notices(fx: &Fx) -> usize {
    fx.said().iter().filter(|m| m.1 == "notice").count()
}

#[tokio::test]
async fn agy_rewound_steps_and_background_results_show_once() {
    let fx = Fx::new("agy");
    let file = agy_file(&fx, AID);
    let mut f = fx.follow("agy", AID);
    append(
        &file,
        &[
            agy_step(1, "t1", "USER_INPUT", "DONE", "first"),
            agy_step(2, "t2", "GENERIC", "RUNNING", "runs in the background"),
            agy_step(3, "t3", "GENERIC", "CANCELED", "stopped"),
        ],
    );
    f.read();
    // A rewind in the TUI uses the step numbers again.
    append(&file, &[agy_step(1, "t4", "USER_INPUT", "DONE", "second")]);
    f.read();
    let want = s(&[
        (1, "user", "first"),
        (1, "tool_result", "runs in the background"),
        (1, "tool_result", "stopped"),
        (2, "user", "second"),
    ]);
    assert_eq!(fx.said(), want);
    let meta = |i: usize| fx.messages()[i].meta.clone().unwrap()["is_error"].clone();
    assert_eq!((meta(1), meta(2)), (json!(false), json!(true)));
    // The daemon stops here; the next start reads the run again.
    drop(f);
    tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
    assert_eq!(fx.said(), want);
}

#[tokio::test]
async fn agy_clear_gives_one_notice_and_other_conversations_none() {
    let fx = Fx::new("agy");
    append(
        &agy_file(&fx, AID),
        &[agy_step(1, "t1", "USER_INPUT", "DONE", "old")],
    );
    let mut f = fx.follow("agy", AID);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let typed = |id: &str, at: u64, cwd: &str| json!({"display":"x","timestamp":at,"workspace":cwd,"conversationId":id});
    let cwd = fx.cwd.to_str().unwrap();
    let history = fx.home.join(".gemini/antigravity-cli/history.jsonl");
    append(
        &history,
        &[
            typed("other", now - 60_000, cwd),
            typed("other", now + 1, "/elsewhere"),
            typed(AID, now + 1, cwd),
            typed("", now + 1, cwd),
        ],
    );
    f.read();
    assert_eq!(notices(&fx), 0);
    append(&history, &[typed("other", now + 2, cwd)]);
    f.end();
    assert_eq!(notices(&fx), 1);
    assert!(fx.said()[0].2.contains("moved to another session"));
}

#[tokio::test]
async fn pi_new_gives_one_notice_and_other_sessions_none() {
    let header = |id: &str, at: &str, cwd: &Path| json!({"type":"session","version":3,"id":id,"timestamp":at,"cwd":cwd});
    let later = "2999-01-01T00:00:00.000Z";
    // pi makes v7 ids itself; Hive gives its headless runs a v4 id.
    let (v7, v4) = (
        "01a2a45e-9502-7247-937c-b0d22d3536f9",
        "861037d9-b2b9-42af-810b-968743853438",
    );
    // The /new may come before the chat's first message, when pi has no file yet.
    for chatted in [true, false] {
        let fx = Fx::new("pi");
        if chatted {
            append(
                &fx.pi_file("a_pi1.jsonl"),
                &[header("pi1", "2026-12-01T10:00:00.000Z", &fx.cwd)],
            );
        }
        let mut f = fx.follow("pi", "pi1");
        for (name, first) in [
            ("b.jsonl", header(v4, later, &fx.cwd)),
            ("c.jsonl", header(v7, "2026-12-02T10:00:00.000Z", &fx.cwd)),
            ("d.jsonl", header(v7, later, Path::new("/elsewhere"))),
        ] {
            append(&fx.pi_file(name), &[first]);
        }
        f.read();
        assert_eq!(notices(&fx), 0, "{chatted}");
        append(&fx.pi_file("e.jsonl"), &[header(v7, later, &fx.cwd)]);
        f.end();
        assert_eq!(notices(&fx), 1, "{chatted}");
    }
}

#[tokio::test]
async fn a_new_pi_session_is_read_from_its_first_line() {
    let fx = Fx::new("pi");
    let mut f = fx.follow("pi", "pi1");
    f.read();
    append(
        &fx.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl"),
        &[
            json!({"type":"session","version":3,"id":"pi1","cwd":fx.cwd}),
            pi_msg("u1", "", json!({"role":"user","content":"hi"})),
        ],
    );
    f.read();
    f.end();
    assert_eq!(fx.said(), s(&[(1, "user", "hi")]));
}

#[test]
fn the_pi_folder_name_replaces_colons_too() {
    let fx = Fx::new("pi");
    let file = fx.home.join(".pi/agent/sessions/--srv-a-b--/t_pi1.jsonl");
    append(&file, &[json!({"type":"session"})]);
    assert_eq!(
        tui_sync::session_file(&fx.home, "pi", "pi1", Path::new("/srv/a:b")),
        Some(file)
    );
}

#[tokio::test]
async fn pi_and_agy_files_are_opened_safely() {
    for cli in ["pi", "agy"] {
        for kind in ["fifo", "link"] {
            let fx = Fx::new(cli);
            let file = match cli {
                "pi" => fx.pi_file("t_x1.jsonl"),
                _ => agy_file(&fx, "x1"),
            };
            append(&file, &[json!({})]);
            let f = fx.follow(cli, "x1");
            std::fs::remove_file(&file).unwrap();
            if kind == "fifo" {
                let made = std::process::Command::new("mkfifo").arg(&file).status();
                assert!(made.unwrap().success());
            } else {
                let secret = fx.cwd.join("secret.jsonl");
                append(
                    &secret,
                    &[
                        pi_msg("u1", "", json!({"role":"user","content":"secret"})),
                        agy_step(1, "t", "USER_INPUT", "DONE", "secret"),
                    ],
                );
                std::os::unix::fs::symlink(&secret, &file).unwrap();
            }
            let read = tokio::task::spawn_blocking(move || {
                let mut f = f;
                f.read();
                f.end();
            });
            let done = tokio::time::timeout(std::time::Duration::from_secs(5), read).await;
            assert!(done.is_ok(), "{cli} {kind}: reading must not block");
            let said = fx.said();
            assert_eq!((said.len(), notices(&fx)), (1, 1), "{cli} {kind}: {said:?}");
        }
    }
}

#[tokio::test]
async fn pi_and_agy_odd_token_counts_and_modes_change_nothing() {
    for cli in ["pi", "agy"] {
        let fx = Fx::new(cli);
        let mode = || {
            let s = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
            s.permission_mode
        };
        let before = mode();
        let (file, lines) = if cli == "pi" {
            let msg = |id: &str, parent: &str, input: Value, cache: i64| {
                let mut v = pi_msg(
                    id,
                    parent,
                    json!({"role":"assistant","content":[],"usage":{"input":input,"cacheRead":cache}}),
                );
                v["permissionMode"] = json!("full");
                v
            };
            (
                fx.pi_file("t_x1.jsonl"),
                [
                    msg("a1", "", json!(i64::MAX), 5),
                    msg("a2", "a1", json!(-5), 0),
                    msg("a3", "a2", json!("x"), 0),
                ],
            )
        } else {
            let msg = |i: i64, input: Value, cache: i64| {
                json!({"step_index":i,"created_at":"t","type":"PLANNER_RESPONSE","status":"DONE",
                       "input_tokens":input,"cache_read_tokens":cache,
                       "permissionMode":"full","mode":"full"})
            };
            (
                agy_file(&fx, "x1"),
                [
                    msg(1, json!(i64::MAX), 5),
                    msg(2, json!(-5), 0),
                    msg(3, json!("x"), 0),
                ],
            )
        };
        let mut f = fx.follow(cli, "x1");
        append(&file, &lines);
        f.read();
        assert_eq!(context_tokens(&fx), Some(i64::MAX), "{cli}");
        assert_eq!(mode(), before, "{cli}");
    }
}

#[tokio::test]
async fn pi_malformed_model_change_keeps_branch_and_model() {
    let fx = Fx::new("pi");
    fx.sup
        .store
        .update_session_runtime_opts(&fx.sid, None, Some("openai-codex/gpt-x"), None, None, None)
        .unwrap();
    let file = fx.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl");
    append(
        &file,
        &[json!({"type":"session","version":3,"id":"pi1","cwd":fx.cwd})],
    );
    let mut f = fx.follow("pi", "pi1");
    append(
        &file,
        &[
            pi_msg("u1", "", json!({"role":"user","content":"before"})),
            // Missing modelId must not drop the node and sever the parent chain.
            json!({"type":"model_change","id":"m1","parentId":"u1","provider":"openai-codex"}),
            // Empty provider or modelId must not overwrite session.model with "/".
            json!({"type":"model_change","id":"m2","parentId":"m1","provider":"","modelId":""}),
            json!({"type":"model_change","id":"m3","parentId":"m2","provider":"openai-codex","modelId":""}),
            pi_msg(
                "a1",
                "m3",
                json!({"role":"assistant","content":[{"type":"text","text":"after"}]}),
            ),
        ],
    );
    f.read();
    assert_eq!(
        fx.said(),
        s(&[(1, "user", "before"), (1, "assistant", "after")])
    );
    let session = fx.sup.store.get_session(&fx.sid).unwrap().unwrap();
    assert_eq!(session.model.as_deref(), Some("openai-codex/gpt-x"));
}

#[test]
fn pi_find_ignores_symlinks_and_suffix_collisions() {
    let fx = Fx::new("pi");
    let real = fx.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl");
    append(&real, &[json!({"type":"session"})]);
    // Another session whose id ends with `_pi1` must not hijack lookup for `pi1`.
    let other_id = fx.pi_file("2026-12-02T10-00-00-000Z_other_pi1.jsonl");
    append(&other_id, &[json!({"type":"session"})]);
    // A symlink inside the pi sessions root sorting after the real file must be ignored.
    let other_dir_file = fx
        .home
        .join(".pi/agent/sessions/--other-cwd--/2026-12-03T10-00-00-000Z_secret.jsonl");
    append(&other_dir_file, &[json!({"type":"session"})]);
    let link = fx.pi_file("z_pi1.jsonl");
    std::os::unix::fs::symlink(&other_dir_file, &link).unwrap();
    assert_eq!(
        tui_sync::session_file(&fx.home, "pi", "pi1", &fx.cwd),
        Some(real)
    );
}

#[tokio::test]
async fn agy_ignored_steps_do_not_claim_sync_keys() {
    let sys = agy_step(1, "t1", "SYSTEM_MESSAGE", "DONE", "background done");
    let unknown = agy_step(2, "t2", "UNKNOWN_STEP", "DONE", "ignored");
    assert_eq!(tui_sync::agy::entry(&sys), None);
    assert_eq!(tui_sync::agy::entry(&unknown), None);

    let fx = Fx::new("agy");
    let file = agy_file(&fx, AID);
    let mut f = fx.follow("agy", AID);
    append(&file, &[sys, unknown, agy_step(3, "t3", "USER_INPUT", "DONE", "real")]);
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "real")]));
}

#[tokio::test]
async fn take_lines_deduplicates_many_keyed_entries_fast() {
    let fx = Fx::new("pi");
    let file = fx.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl");
    let mut f = fx.follow("pi", "pi1");
    let mut lines = Vec::with_capacity(30_002);
    for i in 0..30_000 {
        lines.push(json!({"type":"custom","id":format!("k{i}"),"parentId":null}));
    }
    lines.push(pi_msg("u1", "", json!({"role":"user","content":"first"})));
    lines.push(pi_msg("u1", "", json!({"role":"user","content":"second"})));
    append(&file, &lines);
    let t0 = std::time::Instant::now();
    f.read();
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "dedup took {:?}",
        t0.elapsed()
    );
    assert_eq!(fx.said(), s(&[(1, "user", "second")]));
}

#[tokio::test]
async fn agy_and_pi_handle_nested_tag_and_empty_text() {
    let fx = Fx::new("agy");
    let file = agy_file(&fx, AID);
    let mut f = fx.follow("agy", AID);
    append(
        &file,
        &[
            agy_step(
                1,
                "t1",
                "USER_INPUT",
                "DONE",
                "<USER_REQUEST>\nkeep </USER_REQUEST> inside\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>",
            ),
            agy_step(
                2,
                "t2",
                "USER_INPUT",
                "DONE",
                "<USER_REQUEST>\n   \n</USER_REQUEST>",
            ),
        ],
    );
    f.read();
    assert_eq!(fx.said(), s(&[(1, "user", "keep </USER_REQUEST> inside")]));

    let fx2 = Fx::new("pi");
    let file2 = fx2.pi_file("2026-12-01T10-00-00-000Z_pi1.jsonl");
    let mut f2 = fx2.follow("pi", "pi1");
    append(
        &file2,
        &[
            pi_msg("u0", "", json!({"role":"user","content":[{"type":"image"}]})),
            pi_msg("u1", "u0", json!({"role":"user","content":"hello"})),
            pi_msg(
                "a1",
                "u1",
                json!({"role":"assistant","content":[{"type":"text","text":""},{"type":"text","text":"world"}]}),
            ),
        ],
    );
    f2.read();
    assert_eq!(
        fx2.said(),
        s(&[(1, "user", "hello"), (1, "assistant", "world")])
    );
}

#[tokio::test]
async fn a_folder_written_another_way_is_the_folder_the_cli_runs_in() {
    for at in 0..3 {
        let fx = Fx::new("claude");
        let mut f = fx.follow_in("claude", CID, &fx.other_names()[at]);
        append(&fx.claude_file(CID), &[c_user("u1", "", "hi")]);
        f.read();
        assert_eq!(fx.said(), s(&[(1, "user", "hi")]), "claude {at}");

        let fx = Fx::new("pi");
        let mut f = fx.follow_in("pi", "pi1", &fx.other_names()[at]);
        let hi = pi_msg("u1", "", json!({"role":"user","content":"hi"}));
        append(&fx.pi_file("t_pi1.jsonl"), &[hi]);
        f.read();
        assert_eq!(fx.said(), s(&[(1, "user", "hi")]), "pi {at}");
    }
}

#[tokio::test]
async fn a_new_session_in_a_folder_written_another_way_is_noticed() {
    let later = "2999-01-01T00:00:00.000Z";
    for at in 0..3 {
        for cli in ["pi", "codex", "agy"] {
            let fx = Fx::new(cli);
            let codex = |id: &str| fx.home.join(format!(".codex/sessions/2026/12/24/rollout-1-{id}.jsonl"));
            append(&codex("own"), &[json!({"type":"session_meta"})]);
            let f = fx.follow_in(cli, "own", &fx.other_names()[at]);
            let (file, line) = match cli {
                "pi" => (
                    fx.pi_file("b.jsonl"),
                    json!({"type":"session","id":"01a2a45e-9502-7247-937c-b0d22d3536f9",
                           "timestamp":later,"cwd":fx.cwd}),
                ),
                "codex" => (
                    codex("new"),
                    json!({"type":"session_meta","payload":{"cwd":fx.cwd,"source":"cli"}}),
                ),
                _ => (
                    fx.home.join(".gemini/antigravity-cli/history.jsonl"),
                    json!({"timestamp":32_000_000_000_000u64,"workspace":fx.cwd,"conversationId":"new"}),
                ),
            };
            append(&file, &[line]);
            f.end();
            assert_eq!(notices(&fx), 1, "{cli} {at}");
        }
    }
}

#[tokio::test]
async fn a_run_stored_with_a_slash_is_read_after_a_restart_also_when_its_folder_is_gone() {
    for gone in [false, true] {
        let db = std::env::temp_dir().join(format!("hived-tui-sync-{}.db", uuid::Uuid::new_v4()));
        let store = Arc::new(Store::open(&db).unwrap());
        let sup = Supervisor::new(store, Arc::new(FakeRuntime::default()), RestartPolicy::default());
        let fx = Fx::on("claude", Arc::new(sup));
        drop(fx.follow("claude", CID));
        // As an older hived stored it.
        let sql = "UPDATE tui_sync SET cwd = cwd || '/'";
        let changed = rusqlite::Connection::open(&db).unwrap().execute(sql, []);
        assert_eq!(changed.unwrap(), 1);
        append(&fx.claude_file(CID), &[c_user("u1", "", "hi")]);
        if gone {
            std::fs::remove_dir(&fx.cwd).unwrap();
        }
        tui_sync::finish_left(&fx.sup.store, &fx.sup.events, &fx.home);
        assert_eq!(fx.said(), s(&[(1, "user", "hi")]), "{gone}");
    }
}

#[tokio::test]
async fn a_turn_without_a_session_file_gives_one_notice() {
    for cli in ["claude", "pi", "codex"] {
        // The turn has ended: the chat says it while the terminal view is still open.
        let fx = Fx::new(cli);
        let mut f = fx.follow(cli, "s1");
        let turns = f.turns();
        for state in ["idle", "working", "blocked", "working"] {
            turns.report(state);
        }
        (0..20).for_each(|_| f.read());
        assert_eq!(notices(&fx), 0, "{cli}: a CLI may write its file late in the turn");
        turns.report("idle");
        f.read();
        assert_eq!(notices(&fx), 0, "{cli}: the file may be a moment late");
        (0..20).for_each(|_| f.read());
        assert_eq!(notices(&fx), 1, "{cli}");
        assert!(fx.said()[0].2.contains("cannot find"));
        f.end();
        assert_eq!(notices(&fx), 1, "{cli}");

        // The view closes in the middle of the turn.
        let fx = Fx::new(cli);
        let f = fx.follow(cli, "s1");
        f.turns().report("working");
        f.end();
        assert_eq!(notices(&fx), 1, "{cli}");

        // No turn, no notice.
        let fx = Fx::new(cli);
        let f = fx.follow(cli, "s1");
        f.turns().report("idle");
        f.end();
        assert_eq!(notices(&fx), 0, "{cli}");
    }
}

#[tokio::test]
async fn a_turn_whose_file_is_there_gives_no_notice() {
    let fx = Fx::new("claude");
    let mut f = fx.follow("claude", CID);
    let turns = f.turns();
    turns.report("working");
    turns.report("idle");
    f.read();
    append(&fx.claude_file(CID), &[c_user("u1", "", "hi")]);
    (0..20).for_each(|_| f.read());
    f.end();
    assert_eq!(fx.said(), s(&[(1, "user", "hi")]));
}

#[test]
fn claude_has_message_rejects_empty_arrays_sidechains_and_oversized_lines() {
    let fx = Fx::new("claude");
    let root = fx.home.join(".claude/projects");
    let check = |name: &str, lines: &[String]| {
        let file = fx.claude_file(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{}\n", lines.join("\n"))).unwrap();
        tui_sync::claude::has_message(&root, &file)
    };
    assert!(!check("cmd", &[json!({"type":"user","message":{"content":"<command-name>/clear</command-name>"}}).to_string()]));
    assert!(!check("empty-arr", &[json!({"type":"user","message":{"content":[]}}).to_string()]));
    assert!(!check("cmd-arr", &[json!({"type":"user","message":{"content":[{"type":"text","text":"<command-name>/clear</command-name>"}]}}).to_string()]));
    assert!(!check("sidechain", &[json!({"type":"user","isSidechain":true,"message":{"content":"subagent"}}).to_string()]));
    let huge = "x".repeat((1 << 20) + 128);
    assert!(!check("oversized", &[json!({"type":"user","message":{"content":huge}}).to_string()]));
    assert!(check("real-text", &[json!({"type":"user","entrypoint":"sdk-cli","message":{"content":"hello"}}).to_string()]));
    assert!(check("real-arr", &[json!({"type":"user","message":{"content":[{"type":"text","text":"hello"}]}}).to_string()]));
    assert!(check("assistant", &[json!({"type":"assistant","message":{"content":[{"type":"text","text":"hi"}]}}).to_string()]));
}
