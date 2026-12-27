//! M6-R198: agy follows the permission mode of a chat, and a refused tool shows a clear message.

mod common;

use hived::chat::{ChatDriver, CliChatDriver, CliSession, SendPromptRequest, TurnOpts};
use hived::cli_perms::launch_args;
use hived::mcp::adapters_cfg::{CliFiles, set_files};
use hived::store::{Session, SessionRole};
use hived::supervisor::{StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Notes its flags and answers with the text in `reply`; the raw refusal goes to stderr.
const FAKE: &str = r#"#!/bin/bash
[ "$1" = models ] && exit
printf '%s\n' "$@" > args
cat reply
echo 'agy: no output produced — a tool required the "command" permission that headless mode cannot prompt for, so it was auto-denied.' >&2
"#;

const READ_ONLY: [&str; 3] = ["write_file(*)", "command(*)", "mcp(*)"];

/// One test at a time: the fake agy and the settings file are shared by the process.
static LOCK: Mutex<()> = Mutex::new(());

struct Chat {
    sup: Arc<Supervisor>,
    session: Session,
    dir: PathBuf,
    _lock: MutexGuard<'static, ()>,
}

impl Chat {
    fn new() -> Self {
        let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("hived-agy-modes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".gemini/antigravity-cli")).unwrap();
        std::fs::write(dir.join("agy"), FAKE).unwrap();
        std::fs::set_permissions(dir.join("agy"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: every test holds the lock while it uses the environment.
        unsafe {
            let old = std::env::var("PATH").unwrap();
            std::env::set_var("PATH", format!("{}:{old}", dir.display()));
            std::env::set_var("HIVE_HOME", dir.join("home"));
        }
        set_files(Some(CliFiles::under(&dir)));
        let sup = common::supervisor(Some(Arc::new(CliChatDriver::default())));
        let req = StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some("agy".into()),
            model: None,
            effort: None,
            permission_mode: None,
        };
        let session = sup.start_session(req).unwrap();
        let chat = Self { sup, session, dir, _lock: lock };
        chat.reply(json!({"response": "ok"}));
        chat
    }

    fn reply(&self, v: Value) {
        std::fs::write(self.dir.join("reply"), format!("{v}\n")).unwrap();
    }

    fn save(&self, text: &str) {
        let file = self.dir.join(".gemini/antigravity-cli/settings.json");
        std::fs::write(file, text).unwrap();
    }

    /// Runs one turn of the driver; returns its answer.
    fn turn(&self, opts: &TurnOpts) -> (String, i32) {
        let _ = std::fs::remove_file(self.dir.join("args"));
        let out = CliChatDriver::default().run_turn(&self.session, "hi", "agy", opts, &mut |_| {});
        (out.assistant_text, out.exit_code)
    }

    fn args(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("args")).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    /// Sends a message as the chat does; returns the kind and text of the answer.
    fn send(&self) -> (String, String) {
        self.send_in(Some("auto_edit"))
    }

    fn send_in(&self, mode: Option<&str>) -> (String, String) {
        let _ = std::fs::remove_file(self.dir.join("args"));
        let req = SendPromptRequest {
            prompt: "hi".into(),
            cli: Some("agy".into()),
            model: None,
            effort: None,
            permission_mode: mode.map(str::to_string),
        };
        self.sup.submit_prompt(&self.session.id, &req).unwrap();
        let _ = self.sup.drain_session_queue(&self.session.id);
        let all = self.sup.store.list_chat_messages(&self.session.id).unwrap();
        let last = all.last().unwrap();
        (last.kind.clone(), last.content.clone())
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        set_files(None);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn opts(mode: &str) -> TurnOpts {
    TurnOpts { permission_mode: Some(mode.into()), ..TurnOpts::default() }
}

/// The rules of the one `--settings` flag.
fn rules(args: &[String]) -> Option<Value> {
    let all: Vec<_> = args.iter().filter_map(|a| a.strip_prefix("--settings=")).collect();
    assert!(all.len() < 2, "agy reads only its last --settings: {args:?}");
    let v: Value = serde_json::from_str(all.first()?).unwrap();
    Some(v["permissions"].clone())
}

#[test]
fn each_mode_has_its_flags_in_a_new_and_a_resumed_conversation() {
    let chat = Chat::new();
    let deny = Some(json!({"deny": READ_ONLY}));
    for (mode, flags, want) in [
        ("plan", vec!["--mode", "plan"], deny.clone()),
        ("ask", vec!["--mode", "plan"], deny),
        ("auto_edit", vec!["--mode", "accept-edits"], None),
        ("full", vec!["--dangerously-skip-permissions"], None),
    ] {
        for resumed in [false, true] {
            let mut o = opts(mode);
            if resumed {
                o.cli_session = CliSession::Resume("c1".into());
            }
            assert_eq!(chat.turn(&o), ("ok".into(), 0));
            let args = chat.args();
            assert!(args.windows(flags.len()).any(|w| w == flags), "{mode}: {args:?}");
            assert_eq!(rules(&args), want, "{mode}");
            let full = args.iter().any(|a| a == "--dangerously-skip-permissions");
            assert_eq!(full, mode == "full", "{args:?}");
            assert_eq!(args.windows(2).any(|w| w == ["--conversation", "c1"]), resumed);
        }
    }
}

#[test]
fn a_category_deny_is_enforced_for_edit_shell_and_mcp_but_not_for_web() {
    for mode in ["auto_edit", "full"] {
        for (category, rule) in [
            ("edit", "write_file(*)"),
            ("shell", "command(*)"),
            ("mcp", "mcp(*)"),
        ] {
            let p = launch_args("agy", mode, &[(category.into(), "deny".into())].into());
            assert_eq!(rules(&p.args), Some(json!({"deny": [rule]})), "{mode}");
            assert_eq!(p.enforced, [mode, category]);
        }
        // agy still searches the web with its URL rules on deny.
        let p = launch_args("agy", mode, &[("web".into(), "deny".into())].into());
        assert_eq!((rules(&p.args), p.unsupported), (None, vec!["web".to_string()]));
    }
}

#[test]
fn the_saved_denies_and_the_mcp_rules_stay_next_to_the_deny_rules() {
    let chat = Chat::new();
    chat.save(r#"{"permissions": {"deny": ["read_file(.env)"], "allow": ["command(ls)"]}}"#);
    let mut o = opts("plan");
    chat.turn(&o);
    let mut want = vec!["read_file(.env)"];
    want.extend(READ_ONLY);
    assert_eq!(rules(&chat.args()), Some(json!({"deny": want})));

    let mcp = json!({"permissions": {"deny": ["read_file(.env)", "mcp(github/push)"]}});
    o.mcp.args = vec![format!("--settings={mcp}")];
    chat.turn(&o);
    let deny = rules(&chat.args()).unwrap()["deny"].clone();
    want.push("mcp(github/push)");
    assert_eq!(deny, json!(want));

    // Without them the turn would lose the user's rules, so it does not start.
    for bad in [
        "{",
        "[]",
        r#"{"permissions": []}"#,
        r#"{"permissions": {"deny": "read_file(.env)"}}"#,
    ] {
        chat.save(bad);
        for mode in ["plan", "ask"] {
            let (text, code) = chat.turn(&opts(mode));
            assert!(code != 0 && text.contains("cannot read your deny rules"), "{bad}: {text}");
            assert!(chat.args().is_empty(), "{bad}");
        }
    }
    // Through the queue, fail_unstarted prefixes once (not twice).
    let (kind, text) = chat.send_in(Some("plan"));
    assert_eq!(kind, "error", "{text}");
    assert_eq!(text.matches("The turn did not start").count(), 1, "{text}");
    assert!(text.contains("cannot read your deny rules"), "{text}");
    assert!(chat.args().is_empty());
}

#[test]
fn a_role_session_keeps_full_access_and_ignores_host_settings() {
    let chat = Chat::new();
    // Broken host settings must not break a containerized role turn, and valid host
    // denies must not leak into a container's argv.
    let fake_incus = format!(
        "#!/bin/bash\nprintf '%s\\n' \"$@\" > {:?}\ncat {:?}\n",
        chat.dir.join("args"),
        chat.dir.join("reply"),
    );
    std::fs::write(chat.dir.join("incus"), fake_incus).unwrap();
    std::fs::set_permissions(chat.dir.join("incus"), std::fs::Permissions::from_mode(0o755))
        .unwrap();
    let req = StartSessionRequest {
        project: "p".into(),
        slice: Some("s1".into()),
        role: SessionRole::Worker,
        worktree: chat.dir.display().to_string(),
        command: Vec::new(),
        env: Default::default(),
        cli: Some("agy".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let worker = chat.sup.start_session(req).unwrap();
    let mut cwd_worker = worker.clone();
    cwd_worker.container = "c-worker".into();

    // Unset mode on a role session defaults to Full access, not Auto-edit.
    chat.save("{");
    let send = SendPromptRequest {
        prompt: "hi".into(),
        cli: Some("agy".into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    chat.sup.submit_prompt(&worker.id, &send).unwrap();
    let _ = chat.sup.drain_session_queue(&worker.id);
    let user = chat
        .sup
        .store
        .list_chat_messages(&worker.id)
        .unwrap()
        .into_iter()
        .find(|m| m.kind == "user")
        .unwrap();
    assert_eq!(user.meta.unwrap()["permission_mode"], "full");
    let args = chat.args();
    assert!(args.iter().any(|a| a == "--dangerously-skip-permissions"), "{args:?}");

    // Even in Plan mode (e.g. a handoff), host agy denies never leak into a container.
    chat.save(r#"{"permissions": {"deny": ["read_file(/host/secret)"]}}"#);
    let _ = std::fs::remove_file(chat.dir.join("args"));
    let out = CliChatDriver::default().run_turn(
        &cwd_worker,
        "hi",
        "agy",
        &opts("plan"),
        &mut |_| {},
    );
    assert_eq!(out.exit_code, 0, "{}", out.assistant_text);
    let args = chat.args();
    assert!(!args.iter().any(|a| a.contains("/host/secret")), "{args:?}");
}

#[test]
fn ask_drops_mcp_allow_rules_like_plan() {
    let chat = Chat::new();
    chat.save(r#"{"permissions": {"allow": ["command(ls)"], "deny": ["read_file(.env)"]}}"#);
    let input = serde_json::from_value(json!({"name": "github", "command": "echo"})).unwrap();
    let server = chat.sup.store.create_mcp_server(&input).unwrap();
    chat.sup.store.set_mcp_tool_rule(&server.id, "list", Some("allow")).unwrap();

    chat.send_in(Some("plan"));
    let plan_rules = rules(&chat.args());
    chat.send_in(Some("ask"));
    let ask_rules = rules(&chat.args());
    assert_eq!(ask_rules, plan_rules);
    assert!(ask_rules.unwrap().get("allow").is_none());
}

#[test]
fn a_refused_tool_shows_a_clear_message() {
    let chat = Chat::new();
    let end = "agy cannot ask for permission in a chat. Choose Full access or use Terminal view.";
    for (action, response, want) in [
        ("command", "", format!("agy did not run a shell command: {end}")),
        ("mcp", "", format!("agy did not run an MCP tool: {end}")),
        ("read_url", "", format!("agy did not run a web request: {end}")),
        ("new_thing", "", format!("agy did not run a tool: {end}")),
        ("command", "First part.", format!("First part.\n\nagy did not run a shell command: {end}")),
    ] {
        let denied = json!([{"action": action, "display_name": "X"}, {"action": action}]);
        chat.reply(json!({"response": response, "denied_actions": denied}));
        assert_eq!(chat.send(), ("assistant".to_string(), want));
    }
    // Multiple JSON lines with denied_actions keep every refused kind.
    let two = format!(
        "{}\n{}\n",
        json!({"denied_actions": [{"action": "command"}]}),
        json!({"response": "", "denied_actions": [{"action": "read_url"}]}),
    );
    std::fs::write(chat.dir.join("reply"), two).unwrap();
    assert_eq!(
        chat.send(),
        ("assistant".to_string(), format!("agy did not run a shell command, a web request: {end}"))
    );
}

/// The message about the refused tool is no document to hand over.
#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_with_a_refused_tool_fails() {
    use axum::{Json, extract::{Path, State}};
    let chat = Chat::new();
    let denied = json!([{"action": "read_url"}]);
    chat.reply(json!({"response": "", "denied_actions": denied}));
    let (sup, id) = (chat.sup.clone(), chat.session.id.clone());
    let body = json!({"reason": "x"});
    let answer = hived::handoff::post_handoff(State(sup.clone()), Path(id.clone()), Json(body)).await;
    assert_eq!(answer.status(), 202);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while sup.turn_active(&id) {
        assert!(std::time::Instant::now() < end, "never idle");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let all = sup.store.list_chat_messages(&id).unwrap();
    let last = all.last().unwrap();
    assert_eq!(last.kind, "error", "{}", last.content);
    assert!(last.content.contains("a web request"), "{}", last.content);

    // Quoting the refusal sentence without any denied_actions does not fail a handoff.
    drop(chat);
    let chat = Chat::new();
    let quote = "Summary: earlier agy cannot ask for permission in a chat. Choose Full access or use Terminal view.";
    chat.reply(json!({"response": quote}));
    let (sup, id) = (chat.sup.clone(), chat.session.id.clone());
    let answer = hived::handoff::post_handoff(State(sup.clone()), Path(id.clone()), Json(json!({"reason": "x"}))).await;
    assert_eq!(answer.status(), 202);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while sup.turn_active(&id) {
        assert!(std::time::Instant::now() < end, "never idle");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let all = sup.store.list_chat_messages(&id).unwrap();
    let last = all.last().unwrap();
    assert_eq!(last.kind, "handoff", "{}", last.content);
}
