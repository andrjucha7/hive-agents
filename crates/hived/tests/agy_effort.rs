//! agy model ids that contain their effort: `--model x-low --effort medium` is refused.

mod common;

use hived::chat::{CliChatDriver, SendPromptRequest};
use hived::providers::detect::{Model, parse_agy_models, split_effort};
use hived::store::SessionRole;
use hived::supervisor::{StartSessionRequest, Supervisor};
use hived::tui::tui_sync::Follower;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// `gemini-4-trap-high` only looks like it ends with an effort.
const FAKE: &str = r#"#!/bin/bash
if [ "$1" = models ]; then
  echo "Fetching available models..."
  for e in Low Medium High; do printf 'gemini-4-carbon-%s\tGemini Carbon (%s)\n' ${e,,} $e; done
  printf 'gemini-4-neon-high\tGemini Neon (High)\ngemini-4-trap-high\tGemini Trap High\ngemini-plain\tPlain\n'
  exit
fi
echo "$(basename "$0") $*" >> calls
case $(basename "$0") in
  codex) echo '{"type":"thread.started","thread_id":"c1"}'
         echo '{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}';;
  agy) echo '{"conversation_id":"a1","response":"ok"}';;
  claude) echo '{"type":"result","session_id":"s1","result":"ok"}';;
  *) echo ok;;
esac
"#;

const LOW: &str = "gemini-4-carbon-low";
const HIGH: &str = "gemini-4-carbon-high";

struct Chat {
    sup: Arc<Supervisor>,
    id: String,
    dir: PathBuf,
}

impl Chat {
    fn new(cli: &str, model: Option<&str>, effort: Option<&str>) -> Self {
        static PATH: Once = Once::new();
        PATH.call_once(|| {
            let bin = std::env::temp_dir().join(format!("hived-agy-effort-{}", std::process::id()));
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
                std::env::set_var("HOME", bin.join("home"));
            }
        });
        let dir = std::env::temp_dir().join(format!("hived-agy-effort-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sup = common::supervisor(Some(Arc::new(CliChatDriver::default())));
        let req = StartSessionRequest {
            project: "p".into(),
            slice: None,
            role: SessionRole::Chat,
            worktree: dir.display().to_string(),
            command: Vec::new(),
            env: Default::default(),
            cli: Some(cli.into()),
            model: model.map(Into::into),
            effort: effort.map(Into::into),
            permission_mode: None,
        };
        let id = sup.start_session(req).unwrap().id;
        Self { sup, id, dir }
    }

    /// Runs a prompt; returns its command line.
    fn send(&self, cli: &str, model: Option<&str>, effort: Option<&str>) -> String {
        let req = SendPromptRequest {
            prompt: "hi".into(),
            cli: Some(cli.into()),
            model: model.map(Into::into),
            effort: effort.map(Into::into),
            permission_mode: None,
        };
        self.sup.submit_prompt(&self.id, &req).unwrap();
        self.sup.drain_session_queue(&self.id).unwrap();
        self.last_call().unwrap()
    }

    fn last_call(&self) -> Option<String> {
        let log = std::fs::read_to_string(self.dir.join("calls")).ok()?;
        log.lines().last().map(str::to_string)
    }

    fn stored(&self) -> (Option<String>, Option<String>) {
        let s = self.sup.store.get_session(&self.id).unwrap().unwrap();
        (s.model, s.effort)
    }

    /// Reads one answer of `model` from an agy transcript.
    fn import(&self, model: &str) {
        let (home, id) = (self.dir.join("home"), "a1");
        let file = home.join(format!(
            ".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"
        ));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "").unwrap();
        let (store, events) = (self.sup.store.clone(), self.sup.events.clone());
        let f = Follower::new(store, events, home, &self.id, "agy", id, &self.dir).begin();
        let step = json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE",
            "created_at":"t","model":model,"content":"ok"});
        std::fs::write(&file, format!("{step}\n")).unwrap();
        f.end();
    }
}

fn pair(m: &str, e: &str) -> (Option<String>, Option<String>) {
    (Some(m.into()), Some(e.into()))
}

#[test]
fn only_an_effort_that_the_model_list_names_is_split_off() {
    let list: Vec<Model> = parse_agy_models(
        "x-low\tX (Low)\nx-xhigh\tX (XHigh)\ntrap-high\tTrap High\norch-neon\tOrch (Neon)\nplain\tPlain\n-low\tBad (Low)\n--x-low\tFlag (Low)\n",
    );
    assert_eq!(split_effort("x-low", &list), Some(("x", "low")));
    assert_eq!(split_effort("x-xhigh", &list), Some(("x", "xhigh")));
    for id in ["trap-high", "orch-neon", "plain", "unlisted-high", "x-tiered-low", "-low", "--x-low"] {
        assert_eq!(split_effort(id, &list), None, "{id}");
    }
}

#[test]
fn an_imported_agy_answer_gives_the_next_turn_its_model_and_effort() {
    let chat = Chat::new("agy", None, None);
    chat.import(LOW);
    assert_eq!(chat.stored(), pair(LOW, "low"));
    // The chat sends what the pickers show.
    let line = chat.send("agy", Some(LOW), Some("low"));
    assert!(line.contains(&format!("--model {LOW} --effort low")), "{line}");

    for id in ["gemini-4-trap-high", "gemini-plain"] {
        let chat = Chat::new("agy", None, Some("medium"));
        chat.import(id);
        assert_eq!(chat.stored(), pair(id, "medium"), "{id}");
    }

    // `entry_with` resolves effort from the caller-supplied model slice without spawning `agy models`.
    let list = parse_agy_models("x-low\tX (Low)\nplain\tPlain\n");
    let with_effort = hived::tui::tui_sync::agy::entry_with(
        &json!({"step_index":1,"type":"PLANNER_RESPONSE","created_at":"t","model":"x-low","content":"ok"}),
        &list,
    )
    .unwrap();
    assert_eq!(
        with_effort.items[0],
        hived::tui::tui_sync::Item::Settings(Some("x-low".into()), Some("low".into()), None)
    );
    let plain = hived::tui::tui_sync::agy::entry_with(
        &json!({"step_index":2,"type":"PLANNER_RESPONSE","created_at":"t","model":"plain","content":"ok"}),
        &list,
    )
    .unwrap();
    assert_eq!(
        plain.items[0],
        hived::tui::tui_sync::Item::Settings(Some("plain".into()), None, None)
    );
}

#[test]
fn a_filled_in_effort_gives_way_to_the_id_and_a_picked_one_wins() {
    let neon = "gemini-4-neon-high";
    for (stored, sent, want) in [
        // Nothing stored: the UI fills in medium.
        ((LOW, None), (LOW, "medium"), (LOW, "low")),
        ((LOW, Some("")), (LOW, "medium"), (LOW, "low")),
        // Left by a turn that agy refused.
        ((LOW, Some("medium")), (LOW, "medium"), (LOW, "low")),
        ((LOW, Some("high")), (LOW, "high"), (HIGH, "high")),
        // Picked.
        ((LOW, None), (LOW, "high"), (HIGH, "high")),
        ((LOW, Some("low")), (LOW, "medium"), ("gemini-4-carbon-medium", "medium")),
        // Another model with the effort of the one before.
        ((LOW, Some("low")), (neon, "low"), (neon, "high")),
        // The UI repeats a picked pair.
        ((HIGH, Some("high")), (LOW, "high"), (HIGH, "high")),
        // agy offers no such id: it gets the base model and says what it has.
        ((neon, Some("high")), (neon, "max"), ("gemini-4-neon", "max")),
        // An id that the list does not have goes out as it is.
        (("my-high", None), ("my-high", "low"), ("my-high", "low")),
    ] {
        let chat = Chat::new("agy", Some(stored.0), stored.1);
        let line = chat.send("agy", Some(sent.0), Some(sent.1));
        let flags = format!("--model {} --effort {} ", want.0, want.1);
        assert!(line.contains(&flags), "{stored:?} {sent:?}: {line}");
        assert_eq!(chat.stored(), pair(want.0, want.1));
        // The same message again runs the same way.
        let line = chat.send("agy", Some(want.0), Some(want.1));
        assert!(line.contains(&flags), "{line}");
    }
    // An unlisted picked effort keeps winning on turn 2 when the UI resends the listed model id.
    let chat = Chat::new("agy", Some(neon), Some("high"));
    let first = chat.send("agy", Some(neon), Some("max"));
    assert!(first.contains("--model gemini-4-neon --effort max "), "{first}");
    let second = chat.send("agy", Some(neon), Some("max"));
    assert!(second.contains("--model gemini-4-neon --effort max "), "{second}");
    assert_eq!(chat.stored(), pair("gemini-4-neon", "max"));
}

#[test]
fn a_listed_model_without_an_effort_gets_none() {
    for id in ["gemini-plain", "gemini-4-trap-high"] {
        let chat = Chat::new("agy", Some(id), None);
        let line = chat.send("agy", Some(id), Some("medium"));
        assert!(line.contains(&format!("--model {id} ")), "{line}");
        assert!(!line.contains("--effort"), "{line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_terminal_view_never_gets_a_conflicting_pair() {
    for (effort, want) in [("medium", (LOW, "low")), ("high", (HIGH, "high"))] {
        let chat = Chat::new("agy", Some(LOW), Some(effort));
        chat.sup.start_tui(&chat.id, Some(100), Some(30)).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        let line = loop {
            if let Some(line) = chat.last_call() {
                break line;
            }
            assert!(Instant::now() < end, "agy did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let flags = format!("--model {} --effort {} ", want.0, want.1);
        assert!(line.contains(&flags), "{line}");
    }
}

#[test]
fn the_other_clis_get_what_was_sent() {
    for (cli, flags) in [
        ("claude", format!("--model {LOW} --effort medium")),
        ("codex", format!("-m {LOW} -c model_reasoning_effort=\"medium\"")),
        ("pi", format!("--model {LOW}:medium")),
    ] {
        let chat = Chat::new(cli, Some(LOW), None);
        let line = chat.send(cli, Some(LOW), Some("medium"));
        assert!(line.contains(&flags), "{line}");
        assert_eq!(chat.stored(), pair(LOW, "medium"));
    }
}
