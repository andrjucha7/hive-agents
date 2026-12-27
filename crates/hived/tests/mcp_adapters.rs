//! M6 S6d: codex, pi and agy get the registry as entries marked "managed by hive" in
//! their own config file. The fixtures are real captures, see their README.

use hived::chat::{ChatDriver, CliChatDriver, SendPromptRequest};
use hived::events::EventHub;
use hived::incus::FakeRuntime;
use hived::mcp::adapters::{McpLaunch, TurnCtx, prepare_turn};
use hived::mcp::adapters_cfg::{self, CliFiles};
use hived::store::{SessionRole, Store};
use hived::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const KEY: &str = "ghp_VALUE_123";
const CLIS: [&str; 3] = ["codex", "pi", "agy"];

/// A temp HOME that the adapters write to while this value lives; one test at a time.
struct Home {
    dir: PathBuf,
    store: Arc<Store>,
    _one: MutexGuard<'static, ()>,
}

impl Drop for Home {
    fn drop(&mut self) {
        adapters_cfg::set_files(None);
    }
}

fn home(name: &str) -> Home {
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let base = std::env::temp_dir().join(format!("hived-mcp-adapters-{}", std::process::id()));
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    adapters_cfg::set_files(Some(CliFiles::under(&dir)));
    Home {
        store: Arc::new(Store::open(&dir.join("hived.db")).unwrap()),
        dir,
        _one: one,
    }
}

fn fixture(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_cfg");
    std::fs::read_to_string(dir.join(name)).unwrap()
}

/// The captured file of `cli`.
fn own(cli: &str) -> String {
    fixture(if cli == "codex" {
        "codex.toml"
    } else if cli == "pi" {
        "pi.json"
    } else {
        "agy.json"
    })
}

impl Home {
    fn path(&self, cli: &str) -> PathBuf {
        self.dir.join(match cli {
            "codex" => ".codex/config.toml",
            "pi" => ".pi/agent/mcp.json",
            _ => ".gemini/config/mcp_config.json",
        })
    }

    fn read(&self, cli: &str) -> String {
        std::fs::read_to_string(self.path(cli)).unwrap()
    }

    fn write(&self, cli: &str, body: &str) {
        std::fs::create_dir_all(self.path(cli).parent().unwrap()).unwrap();
        std::fs::write(self.path(cli), body).unwrap();
    }

    /// Registers a server and stores KEY for each of its env and header keys.
    fn server(&self, name: &str, extra: Value) -> String {
        let mut v = json!({"name": name, "command": "npx", "args": ["-y", name]});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let s = self
            .store
            .create_mcp_server(&serde_json::from_value(v).unwrap())
            .unwrap();
        let pairs: Vec<_> = s
            .def
            .keys()
            .map(|k| (k.clone(), Some(KEY.to_string())))
            .collect();
        self.store.set_mcp_secrets(&s.id, &pairs).unwrap();
        s.id
    }

    fn http(&self, name: &str) -> String {
        let def = json!({"transport": "http", "url": "https://x.dev/mcp", "command": null,
            "args": [], "header_keys": ["Authorization"], "auth": "bearer"});
        self.server(name, def)
    }

    fn rule(&self, id: &str, tool: &str, value: &str) {
        self.store.set_mcp_tool_rule(id, tool, Some(value)).unwrap();
    }

    fn turn_in(&self, cli: &str, mode: &str) -> Result<McpLaunch, String> {
        let ctx = TurnCtx {
            cli,
            session: "s1",
            machine: "kvm8",
            role: SessionRole::Chat,
            mode,
        };
        prepare_turn(&self.store, &ctx)
    }

    fn turn(&self, cli: &str) -> McpLaunch {
        self.turn_in(cli, "auto_edit").unwrap()
    }
}

// --- The section ------------------------------------------------------------------

#[test]
fn the_section_matches_the_golden_file_and_goes_without_a_trace() {
    for (cli, golden) in [
        ("codex", "codex.hive.toml"),
        ("pi", "pi.hive.json"),
        ("agy", "agy.hive.json"),
    ] {
        let h = home(&format!("golden-{cli}"));
        h.write(cli, &own(cli));
        let github = h.server("github", json!({"env_keys": ["GH_KEY"]}));
        h.rule(&github, "push", "deny");
        let web = h.http("web");

        let launch = h.turn(cli);
        let got = h.read(cli);
        let ids = |s: &str| {
            s.replace(&github.replace('-', ""), "GITHUB")
                .replace(&web.replace('-', ""), "WEB")
        };
        assert_eq!(ids(&got), fixture(golden), "{cli}");
        assert!(
            launch.unsupported.is_empty(),
            "{cli}: {:?}",
            launch.unsupported
        );
        assert_eq!(launch.enforced, ["mcp"], "{cli}");
        // A second turn changes nothing.
        h.turn(cli);
        assert_eq!(h.read(cli), got, "{cli}");

        // One goes away by a delete, one because it is no longer available here.
        h.store.delete_mcp_server(&github).unwrap();
        h.turn(cli);
        let left = h.read(cli);
        assert!(
            !left.contains("github") && left.contains("x.dev"),
            "{cli}: {left}"
        );
        let mut def = h.store.get_mcp_server(&web).unwrap().unwrap().def;
        def.availability.machines = vec!["laptop".into()];
        h.store.update_mcp_server(&web, &def).unwrap();
        h.turn(cli);
        assert_eq!(h.read(cli), own(cli), "{cli}");
    }
}

#[test]
fn a_missing_file_is_made_private_and_only_when_a_server_needs_it() {
    let h = home("missing");
    for cli in CLIS {
        h.turn(cli);
        assert!(!h.path(cli).exists(), "{cli}");
    }
    h.server("github", json!({}));
    for cli in CLIS {
        h.turn(cli);
        assert!(h.read(cli).contains("github"), "{cli}");
        let mode = std::fs::metadata(h.path(cli)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{cli}");
    }
}

#[test]
fn a_rewrite_keeps_the_mode_and_a_symlink_and_leaves_no_temp_file() {
    let h = home("mode");
    h.server("github", json!({}));
    for (cli, mode) in [("codex", 0o644), ("pi", 0o640), ("agy", 0o600)] {
        let real = h.dir.join(format!("dotfiles-{cli}/file"));
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, own(cli)).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::create_dir_all(h.path(cli).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, h.path(cli)).unwrap();
        h.turn(cli);
        assert!(h.path(cli).is_symlink(), "{cli}");
        assert!(
            std::fs::read_to_string(&real).unwrap().contains("github"),
            "{cli}"
        );
        let now = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(now & 0o777, mode, "{cli}");
        assert_eq!(
            std::fs::read_dir(real.parent().unwrap()).unwrap().count(),
            1,
            "{cli}"
        );
    }
}

#[test]
fn a_server_name_the_user_took_stays_theirs_and_is_reported() {
    let h = home("taken");
    h.server("files", json!({}));
    for cli in CLIS {
        h.write(cli, &own(cli));
        let launch = h.turn(cli);
        assert_eq!(h.read(cli), own(cli), "{cli}");
        assert_eq!(launch.unsupported, ["mcp__files"], "{cli}");
    }
}

#[test]
fn a_file_that_does_not_parse_fails_the_turn_and_is_kept() {
    let h = home("broken");
    h.server("github", json!({}));
    for cli in CLIS {
        h.write(cli, "{ oops = ");
        let err = h.turn_in(cli, "auto_edit").unwrap_err();
        assert!(
            err.contains(&h.path(cli).display().to_string()),
            "{cli}: {err}"
        );
        assert_eq!(h.read(cli), "{ oops = ", "{cli}");
    }
}

#[test]
fn tables_that_codex_adds_next_to_the_section_are_kept() {
    let h = home("codex-writes");
    let id = h.server("github", json!({}));
    h.turn("codex");
    // codex appends a trusted project, and a subtable to Hive's own server.
    let more = "\n[projects.\"/srv/new\"]\ntrust_level = \"trusted\"\n";
    let sub = "[mcp_servers.github.tools.list]\napproval_mode = \"approve\"\n";
    h.write("codex", &format!("{}{sub}{more}", h.read("codex")));
    h.store.delete_mcp_server(&id).unwrap();
    h.turn("codex");
    assert_eq!(h.read("codex"), more);
}

/// TOML lets the user indent a header and put blank lines and comments in a table.
#[test]
fn edits_by_hand_in_and_after_the_codex_section_lose_nothing_and_leave_nothing() {
    let h = home("codex-by-hand");
    let before = "[tui]\ntheme = \"dark\"\n";
    let after = "  [projects.\"/srv/new\"]\n  trust_level = \"trusted\"\n";
    for gap in ["", "\n", "# a note\n", "\n  # a note\n\n"] {
        h.write("codex", before);
        let id = h.server("github", json!({"env_keys": ["GH_KEY"]}));
        h.turn("codex");
        let ours = h.read("codex").replace("args =", &format!("{gap}args ="));
        h.write("codex", &format!("{ours}{after}"));
        h.store.delete_mcp_server(&id).unwrap();
        h.turn("codex");
        assert_eq!(h.read("codex"), format!("{before}{gap}{after}"), "{gap:?}");
    }
}

/// codex reads both, so a server of Hive must not leave a table without a command behind.
#[test]
fn an_indented_or_spaced_table_of_a_hive_server_goes_with_it() {
    let h = home("codex-indent");
    for sub in [
        "  [mcp_servers.github.tools.list]",
        "[ mcp_servers.github.tools.list ]",
    ] {
        let id = h.server("github", json!({}));
        h.turn("codex");
        let text = h.read("codex").replace("] # managed", "]  # managed");
        h.write(
            "codex",
            &format!("{text}{sub}\n  approval_mode = \"approve\"\n"),
        );
        assert!(h.turn("codex").unsupported.is_empty(), "{sub}");
        h.store.delete_mcp_server(&id).unwrap();
        h.turn("codex");
        assert_eq!(h.read("codex"), "", "{sub}");
    }
}

/// codex reads TOML 1.1, and an inline `mcp_servers` allows no table after it.
#[test]
fn a_valid_codex_file_never_fails_the_turn() {
    let h = home("codex-toml");
    h.server("github", json!({"env_keys": ["GH_KEY"]}));
    let new = "[mcp_servers]\nfiles = {\n  command = \"x\",\n}\n[tui]\ns = \"\\e[0m\"\n";
    h.write("codex", new);
    assert!(h.turn("codex").unsupported.is_empty());
    assert!(h.read("codex").starts_with(new));
    let inline = "mcp_servers = { files = { command = \"x\" } }\n";
    h.write("codex", inline);
    let launch = h.turn("codex");
    assert_eq!(launch.unsupported, ["mcp__github"]);
    assert!(launch.env.is_empty() && launch.enforced.is_empty());
    assert_eq!(h.read("codex"), inline);
}

// --- Stored values ----------------------------------------------------------------

#[test]
fn values_go_through_the_env_and_only_agy_headers_go_in_the_file() {
    let h = home("values");
    let github = h.server("github", json!({"env_keys": ["GH_KEY"]}));
    let web = h.http("web");
    let var = |id: &str| format!("HIVE_MCP_{}_0", id.replace('-', ""));
    let bearer = format!("Bearer {KEY}");
    for (cli, want) in [
        (
            "codex",
            vec![("GH_KEY".to_string(), KEY), (var(&web), &bearer)],
        ),
        ("pi", vec![(var(&github), KEY), (var(&web), &bearer)]),
        ("agy", vec![("GH_KEY".to_string(), KEY)]),
    ] {
        let launch = h.turn(cli);
        let want = want.into_iter().map(|(k, v)| (k, v.to_string())).collect();
        assert_eq!(launch.env, want, "{cli}");
        assert!(!launch.args.iter().any(|a| a.contains(KEY)), "{cli}");
        let in_file = h.read(cli).matches(KEY).count();
        assert_eq!(in_file, usize::from(cli == "agy"), "{cli}");
    }
}

#[test]
fn two_servers_with_other_values_for_one_env_name_are_not_mixed_up() {
    let h = home("same-key");
    h.server("one", json!({"env_keys": ["TOKEN"]}));
    let two = h.server("two", json!({"env_keys": ["TOKEN"]}));
    let other = [("TOKEN".to_string(), Some("other".to_string()))];
    h.store.set_mcp_secrets(&two, &other).unwrap();
    // pi can rename the variable; codex and agy cannot, so the second server is left out.
    assert!(h.turn("pi").unsupported.is_empty());
    for cli in ["codex", "agy"] {
        let launch = h.turn(cli);
        assert_eq!(launch.unsupported, ["mcp__two"], "{cli}");
        assert_eq!(launch.env["TOKEN"], KEY, "{cli}");
        assert!(!h.read(cli).contains("two"), "{cli}");
    }
}

/// codex and agy hand their own env on, so these keys would change the CLI itself.
#[test]
fn an_env_key_never_changes_the_process_of_the_cli() {
    let h = home("own-env");
    let keys = [
        "PATH",
        "HOME",
        "LD_PRELOAD",
        "CODEX_HOME",
        "NODE_OPTIONS",
        "https_proxy",
    ];
    for (i, key) in keys.iter().enumerate() {
        h.server(&format!("s{i}"), json!({"env_keys": [key]}));
    }
    let all: Vec<_> = (0..keys.len()).map(|i| format!("mcp__s{i}")).collect();
    for cli in ["codex", "agy"] {
        let launch = h.turn(cli);
        assert_eq!(launch.unsupported, all, "{cli}");
        assert!(launch.env.is_empty(), "{cli}: {:?}", launch.env);
    }
    // pi gives each value a variable of its own.
    let launch = h.turn("pi");
    assert!(launch.unsupported.is_empty());
    assert!(launch.env.keys().all(|k| k.starts_with("HIVE_MCP_")));
}

// --- Rules ------------------------------------------------------------------------

#[test]
fn what_a_cli_cannot_do_is_listed() {
    let h = home("rules");
    let id = h.server("github", json!({}));
    h.server(
        "old",
        json!({"transport": "sse", "url": "https://x.dev/sse", "command": null}),
    );
    for (tool, v) in [("list", "allow"), ("merge", "ask"), ("push", "deny")] {
        h.rule(&id, tool, v);
    }
    for cli in CLIS {
        let launch = h.turn(cli);
        assert_eq!(
            launch.unsupported,
            ["mcp__github__merge", "mcp__old"],
            "{cli}"
        );
        assert!(!h.read(cli).contains("sse"), "{cli}");
    }
    let approval = |t: &str, v: &str| format!("mcp_servers.github.tools.{t}.approval_mode=\"{v}\"");
    let (list, merge) = (approval("list", "approve"), approval("merge", "prompt"));
    assert_eq!(h.turn("codex").args, ["-c", &list, "-c", &merge]);
    assert!(h.turn("pi").args.is_empty());
    // Plan stays read-only: no allow holds there (M6-R56).
    assert_eq!(h.turn_in("codex", "plan").unwrap().args, ["-c", &merge]);
    let args = h.turn_in("agy", "plan").unwrap().args;
    assert!(!args[0].contains("allow"), "{args:?}");
}

#[test]
fn agy_rules_come_on_top_of_the_users_own_permissions() {
    let h = home("agy-perms");
    let id = h.server("github", json!({}));
    assert!(h.turn("agy").args.is_empty());
    let dir = h.dir.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&dir).unwrap();
    let mine = json!({"permissions": {"deny": ["command(rm)"], "allow": ["command(ls)"]}});
    std::fs::write(dir.join("settings.json"), mine.to_string()).unwrap();
    h.rule(&id, "push", "deny");
    h.rule(&id, "list", "allow");
    let args = h.turn("agy").args;
    let settings = args[0].strip_prefix("--settings=").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(settings).unwrap(),
        json!({"permissions": {"deny": ["command(rm)", "mcp(github/push)"],
            "allow": ["command(ls)", "mcp(github/list)"]}})
    );
    // Their denies would be lost without a word, so the turn does not run.
    std::fs::write(dir.join("settings.json"), "{").unwrap();
    assert!(h.turn_in("agy", "auto_edit").is_err());
}

// --- When it is written -----------------------------------------------------------

#[test]
fn a_registry_change_rewrites_every_file() {
    let h = home("event");
    let events = Arc::new(EventHub::default());
    let files = CliFiles::under(&h.dir);
    adapters_cfg::spawn(h.store.clone(), events.clone(), files);
    let settle = |want: bool| {
        events.publish(json!({"type": "mcp_changed"}));
        let end = Instant::now() + Duration::from_secs(10);
        let has =
            |cli: &str| std::fs::read_to_string(h.path(cli)).is_ok_and(|s| s.contains("github"));
        while CLIS.iter().any(|c| has(c) != want) {
            assert!(Instant::now() < end, "not rewritten to {want}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let id = h.server("github", json!({}));
    settle(true);
    h.store.delete_mcp_server(&id).unwrap();
    settle(false);
}

#[test]
fn nothing_is_written_until_the_daemon_sets_the_files() {
    let h = home("unset");
    h.server("github", json!({}));
    adapters_cfg::set_files(None);
    for cli in CLIS {
        assert_eq!(h.turn(cli).unsupported, ["mcp"], "{cli}");
        assert!(!h.path(cli).exists(), "{cli}");
    }
}

// --- A whole turn with fake CLIs --------------------------------------------------

/// Puts fakes of the CLIs first on PATH; each writes its argv and GH_KEY to its cwd.
fn fake_clis() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let bin =
            std::env::temp_dir().join(format!("hived-mcp-adapters-bin-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        for cli in CLIS {
            let body = "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\nprintf %s \"$GH_KEY\" > value\n";
            std::fs::write(bin.join(cli), body).unwrap();
            std::fs::set_permissions(bin.join(cli), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let old = std::env::var("PATH").unwrap();
        // SAFETY: set once, while the caller holds the only `Home`.
        unsafe { std::env::set_var("PATH", format!("{}:{old}", bin.display())) };
    });
}

fn run(h: &Home, cli: &str) -> Vec<String> {
    let driver: Arc<dyn ChatDriver> = Arc::new(CliChatDriver::default());
    let runtime = Arc::new(FakeRuntime::default());
    let sup = Supervisor::new(h.store.clone(), runtime, RestartPolicy::default())
        .with_chat_driver(driver);
    let req = StartSessionRequest {
        project: "demo".into(),
        slice: None,
        role: SessionRole::Chat,
        worktree: h.dir.to_str().unwrap().into(),
        command: Vec::new(),
        env: HashMap::new(),
        cli: Some(cli.into()),
        model: None,
        effort: None,
        permission_mode: None,
    };
    let sid = sup.start_session(req).unwrap().id;
    let prompt = SendPromptRequest {
        prompt: "list your MCP tools".into(),
        cli: None,
        model: None,
        effort: None,
        permission_mode: None,
    };
    sup.submit_prompt(&sid, &prompt).unwrap();
    sup.drain_session_queue(&sid).unwrap();
    let args = std::fs::read_to_string(h.dir.join("args")).unwrap();
    args.lines().map(String::from).collect()
}

#[test]
fn a_turn_passes_the_values_in_the_process_env() {
    let h = home("turn-env");
    fake_clis();
    h.server("github", json!({"env_keys": ["GH_KEY"]}));
    for cli in ["codex", "agy"] {
        run(&h, cli);
        assert_eq!(
            std::fs::read_to_string(h.dir.join("value")).unwrap(),
            KEY,
            "{cli}"
        );
    }
}

/// A deny of the whole category keeps Hive's servers and their values out (M6-R63).
#[test]
fn a_category_deny_keeps_every_hive_server_out_of_the_turn() {
    let h = home("category-deny");
    fake_clis();
    let id = h.server("github", json!({"env_keys": ["GH_KEY"]}));
    h.rule(&id, "list", "allow");
    let category = |v| h.store.set_permission("global", "", "mcp", v).unwrap();
    let agy = r#"--settings={"permissions":{"deny":["mcp(*)"]}}"#;
    for (cli, flag) in [
        ("codex", "mcp_servers.github.enabled=false"),
        ("pi", "--no-mcp"),
        ("agy", agy),
    ] {
        category(Some("deny"));
        let args = run(&h, cli);
        assert!(args.iter().any(|a| a == flag), "{cli}: {args:?}");
        let allow = |a: &String| a.contains("tools.list") || a.contains("github/list");
        assert!(!args.iter().any(allow), "{cli}: {args:?}");
        let value = std::fs::read_to_string(h.dir.join("value")).unwrap();
        assert_eq!(value, "", "{cli}");
        // The file serves every session, so the server stays in it.
        assert!(h.read(cli).contains("github"), "{cli}");
        category(None);
        let args = run(&h, cli);
        assert!(!args.iter().any(|a| a == flag), "{cli}: {args:?}");
    }
}

/// pi keeps only its last `--exclude-tools`, so the tool deny must not add one (M6-R62).
#[test]
fn a_shell_deny_and_an_mcp_tool_deny_both_hold_in_pi() {
    let h = home("pi-deny");
    fake_clis();
    let id = h.server("github", json!({}));
    h.rule(&id, "push", "deny");
    h.store
        .set_permission("global", "", "shell", Some("deny"))
        .unwrap();
    let args = run(&h, "pi");
    let at: Vec<_> = (0..args.len())
        .filter(|&i| args[i] == "--exclude-tools")
        .collect();
    assert_eq!(at.len(), 1, "{args:?}");
    assert_eq!(args[at[0] + 1], "bash");
    let cfg: Value = serde_json::from_str(&h.read("pi")).unwrap();
    assert_eq!(
        cfg["mcpServers"]["github"]["toolExposure"],
        json!({"push": "hidden"})
    );
}
