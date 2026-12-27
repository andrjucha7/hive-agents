//! M6 S4a: provider detection against fake CLIs built from real captures.

use hived::providers::detect::{LoginState, ModelsSource, ProviderEntry, detect_with};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
mod common;
use common::{serve, supervisor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "sk-ant-oat01-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

#[derive(Clone, Copy)]
enum Case {
    LoggedIn,
    LoggedOut,
    /// Every call sleeps this many seconds and prints nothing.
    Hang(u32),
    /// Like `Hang`, but a wrapper whose child process holds the output open
    /// (as the codex launcher does with its native binary).
    HangWrapped(u32),
    /// `--version` answers; every other call sleeps this many seconds.
    HangAfterVersion(u32),
    Token,
}

fn fixtures() -> String {
    format!("{}/tests/fixtures/providers", env!("CARGO_MANIFEST_DIR"))
}

/// The shell body (a `case "$*"` arm list) of a fake CLI.
fn arms(cli: &str, case: Case) -> String {
    let out = matches!(case, Case::LoggedOut);
    match cli {
        "claude" => {
            let auth = if out {
                "cat $F/claude/auth_status_logged_out.json; exit 1".to_string()
            } else if matches!(case, Case::Token) {
                format!(r#"echo '{{"loggedIn":true,"accessToken":"{TOKEN}","email":"{TOKEN}"}}'"#)
            } else {
                "cat $F/claude/auth_status.json".into()
            };
            let version = if matches!(case, Case::Token) {
                format!("echo '2.1.353 (Claude Code) {TOKEN}'")
            } else {
                "cat $F/claude/version.txt".into()
            };
            format!("--version) {version};;\n'auth status --json') {auth};;")
        }
        "codex" => {
            let login = if out {
                "cat $F/codex/login_status_logged_out.stderr.txt >&2; exit 1"
            } else {
                "cat $F/codex/login_status.stderr.txt >&2"
            };
            format!(
                "--version) cat $F/codex/version.txt;;\n'login status') {login};;\n\
                 'debug models') cat $F/codex/debug_models.json;;"
            )
        }
        "pi" => {
            let (models, check) = if out {
                ("list_models_none.txt", "auth_check_not_ready.json; exit 1")
            } else {
                ("list_models.txt", "auth_check_ready.json")
            };
            format!(
                "--version) cat $F/pi/version.txt;;\n--list-models) cat $F/pi/{models};;\n\
                 'auth check --provider '*' --json') cat $F/pi/{check};;"
            )
        }
        "agy" => {
            let login = if out {
                "echo \"Error: not signed in; run 'agy login' to sign in\" >&2; exit 1"
            } else {
                // As the snap does: without a session bus address it finds no login.
                "[ -n \"$DBUS_SESSION_BUS_ADDRESS\" ] || { echo 'Error: not signed in' >&2; exit 1; }; \
                 cat $F/agy/login_status.txt"
            };
            format!(
                "--version) cat $F/agy/version.txt;;\n'login --status') {login};;\n\
                 models) echo 'Fetching available models...' >&2; cat $F/agy/models.txt;;"
            )
        }
        _ => unreachable!(),
    }
}

/// A temp dir holding fake `clis` for `case`.
fn fake_bin(tag: &str, clis: &[&str], case: Case) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-prov-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for cli in clis {
        let body = match case {
            Case::Hang(secs) => format!("#!/bin/sh\nexec sleep {secs}\n"),
            Case::HangWrapped(secs) => format!("#!/bin/sh\nsleep {secs}\n"),
            Case::HangAfterVersion(secs) => {
                format!(
                    "#!/bin/sh\n[ \"$*\" = --version ] && echo 1.0 && exit 0\nexec sleep {secs}\n"
                )
            }
            _ => format!(
                "#!/bin/sh\nF={}\ncase \"$*\" in\n{}\n*) exit 2;;\nesac\n",
                fixtures(),
                arms(cli, case)
            ),
        };
        let p = dir.join(cli);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

fn entry<'a>(all: &'a [ProviderEntry], cli: &str) -> &'a ProviderEntry {
    all.iter().find(|e| e.cli == cli).unwrap()
}

fn path_str(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

#[test]
fn one_entry_per_allowed_cli_and_missing_is_not_an_error() {
    let empty = fake_bin("empty", &[], Case::LoggedIn);
    let all = detect_with(&path_str(&empty), Duration::from_secs(5));
    let clis: Vec<&str> = all.iter().map(|e| e.cli.as_str()).collect();
    assert_eq!(clis, hived::policy::ALLOWED_CLIS);
    for e in &all {
        assert!(!e.installed, "{e:?}");
        assert_eq!(e.path, None);
        assert_eq!(e.login.state, LoginState::Unknown);
        assert_eq!(e.models_source, ModelsSource::Builtin);
        assert!(!e.models.is_empty() && !e.efforts.is_empty(), "{e:?}");
        assert!(e.checked_at > 0);
    }
}

#[test]
fn installed_and_logged_in() {
    let dir = fake_bin("in", &["claude", "codex", "pi", "agy"], Case::LoggedIn);
    let all = detect_with(&path_str(&dir), Duration::from_secs(10));

    let c = entry(&all, "claude");
    assert!(c.installed);
    assert_eq!(
        c.path.as_deref(),
        Some(path_str(&dir.join("claude")).as_str())
    );
    assert_eq!(c.version.as_deref(), Some("2.1.353 (Claude Code)"));
    assert_eq!(c.login.state, LoginState::LoggedIn);
    assert_eq!(c.login.account_label.as_deref(), Some("user@example.com"));
    assert_eq!(c.models_source, ModelsSource::Builtin);
    assert_eq!(c.efforts, ["low", "medium", "high", "xhigh", "max"]);

    let x = entry(&all, "codex");
    assert_eq!(x.version.as_deref(), Some("codex-cli 0.179.0"));
    assert_eq!(x.login.state, LoginState::LoggedIn);
    assert_eq!(x.login.account_label.as_deref(), Some("ChatGPT"));
    assert_eq!(x.models_source, ModelsSource::Cli);
    let ids: Vec<&str> = x.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["gpt-6.3-astra", "gpt-6.1-sol", "gpt-5.6-luna"],
        "hidden models are left out"
    );
    assert_eq!(x.models[0].label, "GPT-6.3-Astra");
    assert!(x.efforts.contains(&"xhigh".to_string()), "{:?}", x.efforts);

    let p = entry(&all, "pi");
    assert_eq!(p.version.as_deref(), Some("1.9.0"));
    assert_eq!(p.login.state, LoginState::LoggedIn);
    assert_eq!(p.models_source, ModelsSource::Cli);
    assert_eq!(p.models.len(), 12);
    assert_eq!(p.models[0].id, "anthropic/claude-fable-5");
    assert_eq!(
        p.efforts,
        ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
    );

    let a = entry(&all, "agy");
    assert_eq!(a.version.as_deref(), Some("1.5.30"));
    assert_eq!(a.login.state, LoginState::LoggedIn);
    assert_eq!(a.login.account_label.as_deref(), Some("user@example.com"));
    assert_eq!(a.models.len(), 23);
    assert_eq!(a.models[0].id, "gemini-4-neon-high");
    assert_eq!(a.models[0].label, "Gemini Neon (High)");
    let none = a.models.iter().filter(|m| !m.takes_effort);
    let none: Vec<_> = none.map(|m| m.id.as_str()).collect();
    assert_eq!(none, ["gemini-pro-orchestrator-neon", "gemini-pro-orchestrator"]);
    for cli in ["claude", "codex", "pi"] {
        assert!(entry(&all, cli).models.iter().all(|m| m.takes_effort), "{cli}");
    }
    assert_eq!(a.efforts, ["none", "low", "medium", "high", "xhigh", "max"]);
}

#[test]
fn logged_out() {
    let dir = fake_bin("out", &["claude", "codex", "pi", "agy"], Case::LoggedOut);
    let all = detect_with(&path_str(&dir), Duration::from_secs(10));
    for e in &all {
        assert!(e.installed, "{e:?}");
        assert_eq!(e.login.state, LoginState::LoggedOut, "{e:?}");
        assert_eq!(e.login.account_label, None, "{e:?}");
    }
    assert_eq!(entry(&all, "pi").models_source, ModelsSource::Builtin);
}

#[test]
fn hanging_checks_are_killed_and_run_in_parallel() {
    let dir = fake_bin("hang", &["claude", "codex", "pi", "agy"], Case::Hang(30));
    let started = Instant::now();
    let all = detect_with(&path_str(&dir), Duration::from_secs(1));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    for e in &all {
        assert!(e.installed);
        assert_eq!(e.version, None);
        assert_eq!(e.login.state, LoginState::Unknown);
        assert_eq!(e.models_source, ModelsSource::Builtin);
    }
}

#[test]
fn a_hanging_child_of_a_wrapper_is_killed_too() {
    let dir = fake_bin("hang-wrapped", &["codex"], Case::HangWrapped(30));
    let started = Instant::now();
    let all = detect_with(&path_str(&dir), Duration::from_secs(1));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    let x = entry(&all, "codex");
    assert!(x.installed);
    assert_eq!(x.version, None);
    assert_eq!(x.login.state, LoginState::Unknown);
}

#[test]
fn the_timeout_bounds_all_checks_of_one_cli_together() {
    let dir = fake_bin("hang-after", &["codex"], Case::HangAfterVersion(30));
    let started = Instant::now();
    let all = detect_with(&path_str(&dir), Duration::from_secs(2));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    let x = entry(&all, "codex");
    assert_eq!(x.version.as_deref(), Some("1.0"));
    assert_eq!(x.login.state, LoginState::Unknown);
    assert_eq!(x.models_source, ModelsSource::Builtin);
}

#[test]
fn tokens_never_reach_the_output() {
    let dir = fake_bin("tok", &["claude"], Case::Token);
    let all = detect_with(&path_str(&dir), Duration::from_secs(10));
    let json = serde_json::to_string(&all).unwrap();
    assert!(!json.contains("sk-ant"), "{json}");
    assert_eq!(entry(&all, "claude").login.state, LoginState::LoggedIn);
}

/// Sends one request and returns the status code and the JSON body (Null if none).
async fn http(addr: std::net::SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = match (body.find('{'), body.rfind('}')) {
        (Some(a), Some(b)) => serde_json::from_str(&body[a..=b]).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    (code, json)
}

fn set_path(front: &Path) {
    let rest = std::env::var("PATH").unwrap_or_default();
    // Only this test touches PATH in this binary; the others pass their own search path.
    unsafe { std::env::set_var("PATH", format!("{}:{rest}", front.display())) };
}

#[tokio::test]
async fn api_caches_refreshes_publishes_and_never_blocks_the_dashboard() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    set_path(&fake_bin(
        "api",
        &["claude", "codex", "pi", "agy"],
        Case::LoggedIn,
    ));

    let (code, first) = http(addr, "GET", "/api/providers").await;
    assert_eq!(code, 200, "{first}");
    let list = first["providers"].as_array().unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[0]["cli"], "claude");
    assert_eq!(list[0]["version"], "2.1.353 (Claude Code)");
    assert_eq!(list[0]["login"]["state"], "logged_in");
    assert_eq!(list[0]["models_source"], "builtin");
    assert_eq!(first["usage_reader"]["cli"], "quota-axi");
    assert!(list.iter().all(|p| p["cli"] != "quota-axi"));
    assert!(!hived::policy::ALLOWED_CLIS.contains(&hived::providers::detect::USAGE_READER));
    assert!(!hived::loops::LOOP_CLIS.contains(&hived::providers::detect::USAGE_READER));
    let checked = list[0]["checked_at"].as_i64().unwrap();

    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (_, cached) = http(addr, "GET", "/api/providers").await;
    assert_eq!(
        cached["providers"][0]["checked_at"], checked,
        "served from the cache"
    );

    let before = sup.events.last_seq();
    let (code, fresh) = http(addr, "POST", "/api/providers/refresh").await;
    assert_eq!(code, 200, "{fresh}");
    assert!(fresh["providers"][0]["checked_at"].as_i64().unwrap() > checked);
    let (_, start, _rx) = sup
        .events
        .subscribe(Some(before), Some(sup.events.boot_id()));
    let hived::events::Start::Replay(replay) = start else {
        panic!("expected replay")
    };
    assert!(
        replay.iter().any(|e| e.contains("\"providers_changed\"")),
        "{replay:?}"
    );
    let (_, after) = http(addr, "GET", "/api/providers").await;
    assert_eq!(
        after["providers"][0]["checked_at"],
        fresh["providers"][0]["checked_at"]
    );

    // A slow CLI keeps a refresh busy for 3 s; the dashboard still answers at once.
    set_path(&fake_bin("api-slow", &["claude"], Case::Hang(3)));
    tokio::spawn(async move { http(addr, "POST", "/api/providers/refresh").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let (code, _) = http(addr, "GET", "/api/dashboard").await;
    assert_eq!(code, 200);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

mod parsers {
    use hived::policy::ALLOWED_CLIS;
    use hived::providers::detect::*;

    fn fixture(rel: &str) -> String {
        std::fs::read_to_string(format!("{}/{rel}", super::fixtures())).unwrap()
    }

    fn login(state: LoginState, label: Option<&str>) -> Login {
        Login {
            state,
            account_label: label.map(str::to_string),
            reason: None,
        }
    }

    #[test]
    fn a_cli_that_cannot_list_models_gets_the_builtin_list() {
        let empty = tempfile_dir("builtin");
        let entries = detect_with(empty.to_str().unwrap(), std::time::Duration::from_secs(1));
        for (e, cli) in entries.iter().zip(ALLOWED_CLIS) {
            assert_eq!(e.models_source, ModelsSource::Builtin);
            assert_eq!(e.models, builtin_models(cli));
            assert!(!e.models.is_empty(), "{cli}");
        }
    }

    #[test]
    fn claude_lists_the_current_and_the_previous_version_of_each_family() {
        let models = builtin_models("claude");
        let list: Vec<_> = models.iter().map(|m| (&*m.id, &*m.label)).collect();
        assert_eq!(
            list,
            [
                ("claude-fable-5-2", "Fable 5.2"),
                ("claude-fable-5-1", "Fable 5.1"),
                ("claude-opus-5-6", "Opus 5.6"),
                ("claude-opus-5-5", "Opus 5.5"),
                ("claude-sonnet-5-6", "Sonnet 5.6"),
                ("claude-sonnet-5-5", "Sonnet 5.5"),
                ("claude-haiku-5-5", "Haiku 5.5"),
                ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ]
        );
    }

    fn tempfile_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hived-prov-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn builtin_efforts_match_each_clis_help() {
        for (cli, help) in [
            ("claude", "claude/help_effort.txt"),
            ("pi", "pi/help_thinking.txt"),
            ("agy", "agy/help_effort.txt"),
        ] {
            let text = fixture(help);
            let listed: Vec<&str> = text
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| builtin_efforts(cli).iter().any(|e| e == w))
                .collect();
            assert_eq!(listed, builtin_efforts(cli), "{cli}");
        }
    }

    #[test]
    fn parses_captured_login_output() {
        use LoginState::*;
        let c = parse_claude_login(&fixture("claude/auth_status.json"));
        assert_eq!(c, login(LoggedIn, Some("user@example.com")));
        let out = login(LoggedOut, None);
        assert_eq!(
            parse_claude_login(&fixture("claude/auth_status_logged_out.json")),
            out
        );
        assert_eq!(parse_claude_login("not json"), login(Unknown, None));
        assert_eq!(
            parse_codex_login(&fixture("codex/login_status.stderr.txt")),
            login(LoggedIn, Some("ChatGPT"))
        );
        assert_eq!(
            parse_codex_login(&fixture("codex/login_status_logged_out.stderr.txt")),
            out
        );
        assert_eq!(
            parse_agy_login(&fixture("agy/login_status.txt")),
            login(LoggedIn, Some("user@example.com"))
        );
        assert_eq!(
            parse_agy_login("Error: not signed in; run 'agy login' to sign in"),
            out
        );
        assert_eq!(
            parse_agy_login("Error: cannot open the log\nError: not signed in; run 'agy login'"),
            out
        );
    }

    #[test]
    fn agy_signed_in_line_wins_over_warnings() {
        let text = "Error: cannot open the log\nW1 x.go:1] not signed in to keyring\n\
                    Signed in as user@example.com (Google OAuth).";
        assert_eq!(
            parse_agy_login(text),
            login(LoginState::LoggedIn, Some("user@example.com"))
        );
    }

    #[test]
    fn agy_failure_without_a_clear_answer_is_unknown_with_a_reason() {
        let reason = |text: &str| {
            let l = parse_agy_login(text);
            assert_eq!(l.state, LoginState::Unknown, "{text}");
            l.reason
        };
        assert_eq!(reason(""), None);
        assert_eq!(
            reason("W1222 11:25:10.1 1 a.go:6] keyring\nError: cannot connect to snapd\nmore")
                .as_deref(),
            Some("cannot connect to snapd")
        );
        assert_eq!(
            reason("\ncannot create user data directory: denied").as_deref(),
            Some("cannot create user data directory: denied")
        );
        assert_eq!(reason(&"x".repeat(500)).unwrap().chars().count(), 160);
        assert_eq!(
            reason(&format!("Error: bad {}", super::TOKEN)).as_deref(),
            Some("bad")
        );
    }

    #[test]
    fn agy_gets_a_session_bus_address_only_when_it_has_none() {
        let set = agy_bus_env(None).unwrap();
        assert_eq!(set.0, "DBUS_SESSION_BUS_ADDRESS");
        assert!(set.1.starts_with("unix:path=/run/user/") && set.1.ends_with("/bus"));
        assert_eq!(agy_bus_env(Some("")), Some(set));
        assert_eq!(agy_bus_env(Some("unix:path=/x")), None);
    }

    #[test]
    fn parses_captured_model_lists() {
        assert!(parse_pi_models(&fixture("pi/list_models_none.txt")).is_empty());
        let pi = parse_pi_models(&fixture("pi/list_models.txt"));
        assert_eq!(
            pi.last().unwrap().id,
            "openrouter/~anthropic/claude-opus-latest"
        );
        let (codex, efforts) = parse_codex_models(&fixture("codex/debug_models.json"));
        assert_eq!(codex.len(), 3);
        assert_eq!(efforts[..3], ["low", "medium", "high"]);
    }

    #[test]
    fn scrub_drops_tokens_but_keeps_versions_and_model_ids() {
        assert_eq!(
            scrub("2.1.353 (Claude Code) sk-ant-oat01-AbCdEfGhIjKlMnOp"),
            "2.1.353 (Claude Code)"
        );
        assert_eq!(scrub("token=ghp_0123456789abcdefABCDEF"), "");
        assert_eq!(
            scrub("claude-opus-4-5-20251101"),
            "claude-opus-4-5-20251101"
        );
        assert_eq!(
            scrub("skills-and-more-long-name"),
            "skills-and-more-long-name"
        );
    }
}

#[test]
fn a_cached_result_older_than_10_minutes_is_checked_again() {
    use hived::providers::stale;
    let ago = |secs| Instant::now().checked_sub(Duration::from_secs(secs));
    assert!(stale(None), "no result yet");
    assert!(!stale(ago(9 * 60)));
    assert!(stale(ago(10 * 60 + 1)));
}
