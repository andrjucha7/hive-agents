mod auth_devices;
pub mod chat;
pub mod child_start;
pub mod cli_perms;
pub mod context;
pub mod coordinator;
pub mod dashboard;
pub mod director;
pub mod events;
pub mod file_ops;
pub mod fork;
pub mod founder_notes;
pub mod gitdiff;
pub mod handoff;
pub mod hive_roles;
pub mod hive_round;
pub mod inbox;
pub mod incus;
pub mod loop_targets;
pub mod loops;
pub mod mcp;
pub mod origin_guard;
pub mod passkey;
pub mod permissions;
pub mod policy;
pub mod providers;
pub mod role_api;
pub mod role_box;
pub mod role_preview;
pub mod round_watch;
pub mod server;
pub mod snippet_routes;
pub mod snippets;
pub mod stream;
pub mod store;
pub mod supervisor;
pub mod terminal;
pub mod tui;
pub mod turn_control;
pub mod turn_queue;
pub mod updates;
pub mod version;
pub mod web;
pub mod workspaces;

#[cfg(test)]
mod tests {
    use crate::incus::{ContainerRuntime, FakeRuntime};
    use crate::server::{parse_loopback_addr, router};
    use crate::store::{SessionRole, SessionStatus, Store};
    use crate::supervisor::{RestartPolicy, StartSessionRequest, Supervisor};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    fn make_req(role: SessionRole, slice: Option<&str>) -> StartSessionRequest {
        StartSessionRequest {
            project: "demo".into(),
            slice: slice.map(|s| s.into()),
            role,
            worktree: "/tmp/wt/demo".into(),
            command: vec!["sleep".into(), "60".into()],
            env: HashMap::new(),
            cli: None,
            model: None,
            effort: None,
            permission_mode: None,
        }
    }

    #[test]
    fn loopback_addr_rejects_non_loopback() {
        assert!(parse_loopback_addr(None).unwrap().ip().is_loopback());
        assert!(parse_loopback_addr(Some("127.0.0.1:8888")).is_ok());
        assert!(parse_loopback_addr(Some("[::1]:8888")).is_ok());
        assert!(parse_loopback_addr(Some("0.0.0.0:7879")).is_err());
        assert!(parse_loopback_addr(Some("10.0.0.1:7879")).is_err());
    }

    #[test]
    fn role_containers_get_dedicated_names_and_no_push_credentials() {
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());

        let w = sup
            .start_session(make_req(SessionRole::Worker, Some("s1")))
            .unwrap();
        let g = sup
            .start_session(make_req(SessionRole::Guard, Some("s1")))
            .unwrap();
        let q = sup
            .start_session(make_req(SessionRole::Queen, None))
            .unwrap();

        assert_ne!(w.container, g.container);
        assert_ne!(w.container, q.container);
        assert_eq!(w.status, SessionStatus::Running);

        let w_spec = rt.last_spec(&w.container).unwrap();
        let w_env = w_spec.role_env();
        assert_eq!(w_env.get("HIVE_ROLE").map(String::as_str), Some("worker"));
        assert_eq!(w_env.get("HIVE_SLICE").map(String::as_str), Some("s1"));
        assert_eq!(w_env.get("GH_TOKEN").map(String::as_str), Some(""));
        assert_eq!(
            w_env.get("GIT_ASKPASS").map(String::as_str),
            Some("/bin/false")
        );

        let g_env = rt.last_spec(&g.container).unwrap().role_env();
        assert_eq!(g_env.get("HIVE_ROLE").map(String::as_str), Some("guard"));
        assert_eq!(g_env.get("GH_TOKEN").map(String::as_str), Some(""));
    }

    #[test]
    fn dead_session_restarts_with_backoff_and_gives_up_at_cap() {
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let policy = RestartPolicy {
            max_restarts: 2,
            window_secs: 900,
            backoff_secs: vec![0, 60],
        };
        let sup = Supervisor::new(store, rt.clone(), policy);

        let s = sup
            .start_session(make_req(SessionRole::Queen, None))
            .unwrap();
        assert_eq!(rt.start_count(&s.container), 1);

        // Kill 1: immediate restart (backoff[0] == 0)
        rt.kill_container(&s.container);
        assert_eq!(sup.tick_at(1000).unwrap(), 1);
        assert_eq!(rt.start_count(&s.container), 2);
        assert!(rt.is_alive(&s.container).unwrap());

        // Kill 2 before backoff (60s): does NOT restart yet
        rt.kill_container(&s.container);
        assert_eq!(sup.tick_at(1030).unwrap(), 0);
        assert_eq!(rt.start_count(&s.container), 2);

        // After backoff (60s): restarts (2nd restart)
        assert_eq!(sup.tick_at(1065).unwrap(), 1);
        assert_eq!(rt.start_count(&s.container), 3);

        // Kill 3: hits cap (2 restarts in window) -> GaveUp
        rt.kill_container(&s.container);
        assert_eq!(sup.tick_at(1200).unwrap(), 0);
        let (cur, events) = sup.get_session(&s.id).unwrap();
        assert_eq!(cur.status, SessionStatus::GaveUp);
        assert!(events.iter().any(|e| e.kind == "gave_up"));
    }

    #[test]
    fn deliberate_stop_never_restarts() {
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());

        let s = sup
            .start_session(make_req(SessionRole::Worker, Some("s2")))
            .unwrap();
        let stopped = sup.stop_session(&s.id, "round ended").unwrap();
        assert_eq!(stopped.status, SessionStatus::Stopped);
        assert_eq!(rt.delete_count(&s.container), 1);
        assert!(!rt.is_alive(&s.container).unwrap());

        assert_eq!(sup.tick().unwrap(), 0);
        assert_eq!(rt.start_count(&s.container), 1);
    }

    #[test]
    fn daemon_restart_recovers_alive_and_restarts_dead_sessions() {
        let tmp = std::env::temp_dir().join(format!("hived-recover-{}.db", uuid::Uuid::new_v4()));
        let rt = Arc::new(FakeRuntime::default());

        let (alive_id, dead_id, dead_container) = {
            let store = Arc::new(Store::open(&tmp).unwrap());
            let sup = Supervisor::new(store, rt.clone(), RestartPolicy::default());
            let s1 = sup
                .start_session(make_req(SessionRole::Queen, None))
                .unwrap();
            let s2 = sup
                .start_session(make_req(SessionRole::Worker, Some("s3")))
                .unwrap();
            rt.kill_container(&s2.container);
            (s1.id, s2.id, s2.container)
        };

        // Simulate fresh hived process opening the same SQLite DB.
        let store2 = Arc::new(Store::open(&tmp).unwrap());
        let sup2 = Supervisor::new(store2, rt.clone(), RestartPolicy::default());
        let recovered = sup2.recover().unwrap();
        assert_eq!(recovered, 2);

        let (s1, ev1) = sup2.get_session(&alive_id).unwrap();
        assert_eq!(s1.status, SessionStatus::Running);
        assert!(ev1.iter().any(|e| e.kind == "recovered"));

        let (s2, ev2) = sup2.get_session(&dead_id).unwrap();
        assert_eq!(s2.status, SessionStatus::Running);
        assert!(rt.is_alive(&dead_container).unwrap());
        assert!(ev2.iter().any(|e| e.kind == "restarted"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test]
    async fn loopback_http_api_lifecycle() {
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Arc::new(Supervisor::new(store, rt, RestartPolicy::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback());

        let app = router(sup);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Use tokio TcpStream + hyper/axum directly via tower::ServiceExt isn't needed;
        // simple raw HTTP check over loopback verifies real TCP bind + response.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).await.unwrap();
        assert!(resp.contains("200 OK"), "{resp}");
        assert!(resp.contains("\"service\":\"hived\""), "{resp}");

        let _ = (
            Body::empty(),
            Request::builder().uri("/").body(()),
            StatusCode::OK,
            Value::Null,
        );
        server_handle.abort();
    }

    #[test]
    fn role_policy_gates_and_machine_switches_flow_into_container_env() {
        use crate::policy::{GateAction, RoleGates, SwitchKind, UpsertRolePolicy};

        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Supervisor::new(store.clone(), rt.clone(), RestartPolicy::default());

        // Defaults: worker can write, cannot send or spend; queen can send, cannot write or spend.
        assert!(store.check_role_gate("worker", GateAction::Write).unwrap().allowed);
        assert!(!store.check_role_gate("worker", GateAction::Send).unwrap().allowed);
        assert!(!store.check_role_gate("worker", GateAction::Spend).unwrap().allowed);
        assert!(!store.check_role_gate("queen", GateAction::Write).unwrap().allowed);
        assert!(store.check_role_gate("queen", GateAction::Send).unwrap().allowed);
        assert!(!store.check_role_gate("crosscheck", GateAction::Write).unwrap().allowed);

        // Invalid CLI rejected.
        assert!(
            store
                .upsert_role_policy(
                    "worker",
                    &UpsertRolePolicy {
                        cli: "bogus".into(),
                        model: None,
                        effort: None,
                        gates: RoleGates {
                            allow_write: true,
                            allow_send: false,
                            allow_spend: false,
                        },
                    }
                )
                .is_err()
        );

        // Update worker to codex + gpt-5 + high effort, enable MCP & skill on this machine.
        store
            .upsert_role_policy(
                "worker",
                &UpsertRolePolicy {
                    cli: "codex".into(),
                    model: Some("gpt-5".into()),
                    effort: Some("high".into()),
                    gates: RoleGates {
                        allow_write: true,
                        allow_send: false,
                        allow_spend: false,
                    },
                },
            )
            .unwrap();
        let host = hive_core::hostname();
        // MCPs come from the registry, by machine and role; an old MCP switch does nothing.
        let mcp = |name: &str, availability: serde_json::Value| {
            let v = serde_json::json!({"name": name, "command": "npx", "availability": availability});
            store
                .create_mcp_server(&serde_json::from_value(v).unwrap())
                .unwrap();
        };
        mcp("github", serde_json::json!({"machines": [&host], "roles": ["worker"]}));
        mcp("other-mcp", serde_json::json!({"machines": ["other-host"]}));
        mcp("queen-mcp", serde_json::json!({"roles": ["queen"]}));
        store
            .set_machine_switch(&host, SwitchKind::Skill, "tdd", true)
            .unwrap();
        store
            .set_machine_switch(&host, SwitchKind::Mcp, "stripe", true)
            .unwrap();

        let s = sup
            .start_session(make_req(SessionRole::Worker, Some("s5")))
            .unwrap();
        let env = rt.last_spec(&s.container).unwrap().role_env();
        assert_eq!(env.get("HIVE_CLI").map(String::as_str), Some("codex"));
        assert_eq!(env.get("HIVE_MODEL").map(String::as_str), Some("gpt-5"));
        assert_eq!(env.get("HIVE_EFFORT").map(String::as_str), Some("high"));
        assert_eq!(env.get("HIVE_ALLOW_WRITE").map(String::as_str), Some("1"));
        assert_eq!(env.get("HIVE_ALLOW_SEND").map(String::as_str), Some("0"));
        assert_eq!(env.get("HIVE_ALLOW_SPEND").map(String::as_str), Some("0"));
        assert_eq!(
            env.get("HIVE_ENABLED_MCPS").map(String::as_str),
            Some("github")
        );
        assert_eq!(
            env.get("HIVE_ENABLED_SKILLS").map(String::as_str),
            Some("tdd")
        );
    }

    #[test]
    fn global_loops_schedule_pause_resume_and_survive_daemon_restart() {
        use crate::loops::{CreateLoopRequest, FakeLoopRunner, LoopScheduler};

        let tmp = std::env::temp_dir().join(format!("hived-loops-{}.db", uuid::Uuid::new_v4()));
        let runner = Arc::new(FakeLoopRunner::default());
        runner.set_result(0, "all green");

        let loop_id = {
            let store = Arc::new(Store::open(&tmp).unwrap());
            let sched = LoopScheduler::new(store.clone(), runner.clone(), "kvm8");

            // Loop for kvm8 (codex) and loop for vps2 (claude).
            let l1 = store
                .create_loop(&CreateLoopRequest {
                    name: "nightly-check".into(),
                    machine: Some("kvm8".into()),
                    cli: "codex".into(),
                    prompt_or_cmd: "check repo status".into(),
                    interval_secs: 60,
                    timeout_secs: None,
                })
                .unwrap();
            let _l2 = store
                .create_loop(&CreateLoopRequest {
                    name: "vps2-watch".into(),
                    machine: Some("vps2".into()),
                    cli: "claude".into(),
                    prompt_or_cmd: "check previews".into(),
                    interval_secs: 60,
                    timeout_secs: None,
                })
                .unwrap();

            // Tick on kvm8 runs only kvm8's loop.
            let t0 = l1.next_run_at;
            assert_eq!(sched.tick_at(t0).unwrap(), 1);
            assert_eq!(runner.call_count(&l1.id), 1);

            // Too soon: does not run again before interval_secs.
            assert_eq!(sched.tick_at(t0 + 30).unwrap(), 0);
            assert_eq!(runner.call_count(&l1.id), 1);

            // Pause prevents execution even after interval.
            store.set_loop_enabled(&l1.id, false).unwrap();
            assert_eq!(sched.tick_at(t0 + 120).unwrap(), 0);

            // Resume for daemon restart test.
            store.set_loop_enabled(&l1.id, true).unwrap();
            l1.id
        };

        // Reopen SQLite DB simulating daemon restart: loop + history persisted and resumes running.
        let store2 = Arc::new(Store::open(&tmp).unwrap());
        let sched2 = LoopScheduler::new(store2.clone(), runner.clone(), "kvm8");
        let persisted = store2.get_loop(&loop_id).unwrap().unwrap();
        assert_eq!(persisted.run_count, 1);
        assert_eq!(persisted.last_output.as_deref(), Some("all green"));
        assert_eq!(sched2.tick_at(persisted.next_run_at + 5).unwrap(), 1);
        assert_eq!(runner.call_count(&loop_id), 2);
        assert_eq!(store2.loop_runs(&loop_id, 10).unwrap().len(), 2);

        let _ = std::fs::remove_file(&tmp);
    }

    /// A passkey row for tests that need a session, not a login.
    fn store_passkey(store: &Store, id: &str) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO webauthn_keys (credential_id, public_key, label, created_at)
                     VALUES (?1, '', 'test', 0)",
                    [id],
                )
            })
            .unwrap();
    }

    #[tokio::test]
    async fn passkey_middleware_enforces_401_and_host_only_cookie() {
        use crate::passkey::{build_session_cookie, AuthConfig};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Host-only cookie never includes Domain=
        let c = build_session_cookie("tok123", true, 3600);
        assert!(c.contains("HttpOnly"));
        assert!(c.contains("Secure"));
        assert!(c.contains("SameSite=Strict"));
        assert!(!c.contains("Domain="));

        // Start hived with auth required (tests/passkey_auth.rs covers Cloudflare Access)
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let auth_cfg = AuthConfig {
            rp_id: "hosts.example".into(),
            origin: Some("https://kvm8.hosts.example".into()),
            require_auth: true,
            ..AuthConfig::disabled_for_tests()
        };
        let sup = Arc::new(
            Supervisor::new(store.clone(), rt, RestartPolicy::default()).with_auth_config(auth_cfg),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(sup);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. Unauthenticated /api/status -> 401
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /api/status HTTP/1.1\r\nHost: kvm8.hosts.example\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 401"), "{resp}");

        // 2. A stored passkey with a session
        store_passkey(&store, "cred-1");
        let token = store.create_auth_session("cred-1", 3600).unwrap();

        // 3. Authenticated with the passkey cookie -> 200 OK
        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req_str = format!(
            "GET /api/status HTTP/1.1\r\nHost: kvm8.hosts.example\r\nCookie: hive_session={token}\r\nConnection: close\r\n\r\n"
        );
        s2.write_all(req_str.as_bytes()).await.unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).await.unwrap();
        assert!(resp2.starts_with("HTTP/1.1 200"), "{resp2}");

        handle.abort();
    }

    #[test]
    fn snippets_save_search_and_delete() {
        use crate::snippets::{CreateSnippetRequest, SnippetFilter};
        let q = |s: Option<&str>| SnippetFilter { q: s.map(Into::into), ..Default::default() };

        let store = Arc::new(Store::memory().unwrap());
        let s1 = store
            .create_snippet(&CreateSnippetRequest {
                name: "Run tests".into(),
                tags: vec!["qa".into(), "rust".into()],
                content: "cargo test --all".into(),
                ..Default::default()
            })
            .unwrap();
        let _s2 = store
            .create_snippet(&CreateSnippetRequest {
                name: "Rebase main".into(),
                tags: vec!["git".into()],
                content: "git rebase origin/main".into(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(store.list_snippets(&q(None)).unwrap().len(), 2);
        let hits = store.list_snippets(&q(Some("cargo"))).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, s1.id);
        let tag_hits = store.list_snippets(&q(Some("git"))).unwrap();
        assert_eq!(tag_hits.len(), 1);
        assert!(store.delete_snippet(&s1.id).unwrap());
        assert_eq!(store.list_snippets(&q(None)).unwrap().len(), 1);
    }

    #[test]
    fn device_code_approve_and_single_use_poll() {
        let store = Arc::new(Store::memory().unwrap());
        store_passkey(&store, "cred-dev");

        let (code, _) = store.start_device_code().unwrap();
        assert_eq!(store.poll_device_code(&code).unwrap(), None);

        store.approve_device_code(&code, "cred-dev", 3600).unwrap();
        let tok = store.poll_device_code(&code).unwrap().expect("approved token");
        assert!(store.verify_auth_session(&tok).unwrap().is_some());
        // Single-use: second poll fails.
        assert!(store.poll_device_code(&code).is_err());
    }

    #[test]
    fn workspaces_create_discover_repos_and_delete() {
        use crate::workspaces::CreateWorkspaceRequest;

        let tmp = std::env::temp_dir().join(format!("hived-ws-{}", uuid::Uuid::new_v4()));
        let repo_a = tmp.join("alpha");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();
        let plain = tmp.join("not-a-repo");
        std::fs::create_dir_all(&plain).unwrap();

        let store = Arc::new(Store::memory().unwrap());
        let folder = store
            .create_workspace(&CreateWorkspaceRequest {
                name: "Personal".into(),
                path: tmp.to_string_lossy().into_owned(),
                create_dir: false,
            })
            .unwrap();
        assert_eq!(folder.name, "Personal");
        assert_eq!(folder.repos.len(), 1);
        assert_eq!(folder.repos[0].name, "alpha");

        assert_eq!(store.list_workspaces().unwrap().len(), 1);
        assert!(store.delete_workspace(&folder.id).unwrap());
        assert!(tmp.exists()); // deleting workspace config never deletes disk files

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn host_chat_lifecycle_never_provisions_incus() {
        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        rt.set_fail_starts(true);
        let sup = Supervisor::new(store.clone(), rt.clone(), RestartPolicy::default());
        let s = sup.start_session(make_req(SessionRole::Chat, None)).unwrap();
        assert_eq!(s.status, SessionStatus::Idle);
        assert!(s.container.is_empty());
        store.update_status(&s.id, SessionStatus::Running, None).unwrap();
        assert_eq!(sup.tick().unwrap(), 0);
        sup.recover().unwrap();
        assert_eq!(sup.get_session(&s.id).unwrap().0.status, SessionStatus::Idle);
        sup.sleep_session(&s.id, "manual").unwrap();
        sup.wake_session(&s.id).unwrap();
        sup.stop_session(&s.id, "test").unwrap();
        assert_eq!(sup.manual_restart(&s.id).unwrap().status, SessionStatus::Idle);
        sup.archive_session(&s.id).unwrap();
        assert_eq!(rt.delete_count(&s.container), 0);
        assert!(sup.start_session(make_req(SessionRole::Worker, Some("isolated"))).is_err());
    }

    #[test]
    fn structured_chat_mid_thread_switching_queue_and_sleep_modes() {
        use crate::chat::{FakeChatDriver, SendPromptRequest, SleepMode, SleepSettings};

        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let driver = Arc::new(FakeChatDriver::default());
        let sup = Supervisor::new(store.clone(), rt.clone(), RestartPolicy::default())
            .with_chat_driver(driver.clone());
        // A switch without a handoff; tests/handoff.rs has the one with it.
        let off = "INSERT INTO daemon_settings VALUES ('context', '{\"on_cli_switch\": false}')";
        store.with_conn(|c| c.execute(off, [])).unwrap();

        let s = sup
            .start_session(make_req(SessionRole::Chat, None))
            .unwrap();

        // Enqueue 2 prompts with different CLI/model/effort mid-thread.
        let (q1, started1) = sup
            .submit_prompt(
                &s.id,
                &SendPromptRequest {
                    prompt: "first question".into(),
                    cli: Some("claude".into()),
                    model: Some("opus".into()),
                    effort: Some("high".into()),
                    permission_mode: None,
                },
            )
            .unwrap();
        assert!(started1);
        let (q2, started2) = sup
            .submit_prompt(
                &s.id,
                &SendPromptRequest {
                    prompt: "follow up on codex".into(),
                    cli: Some("codex".into()),
                    model: Some("gpt-5".into()),
                    effort: Some("medium".into()),
                    permission_mode: None,
                },
            )
            .unwrap();
        assert!(!started2);
        assert_ne!(q1.id, q2.id);
        let activity = store.turn_activity().unwrap();
        assert_eq!(activity[&s.id].state, "working");
        assert_eq!(activity[&s.id].cli.as_deref(), Some("claude"));

        // Drain queue: both run in order, structured messages persisted, native_session_id captured.
        assert_eq!(sup.drain_session_queue(&s.id).unwrap(), 2);
        let msgs = store.list_chat_messages(&s.id).unwrap();
        assert!(msgs.iter().any(|m| m.kind == "user" && m.content == "first question"));
        assert!(msgs.iter().any(|m| m.kind == "tool_use" && m.content == "bash"));
        assert!(msgs.iter().any(|m| m.kind == "assistant" && m.content.contains("codex/gpt-5/medium")));
        let updated = store.get_session(&s.id).unwrap().unwrap();
        assert_eq!(updated.status, SessionStatus::Idle);
        assert_eq!(store.turn_activity().unwrap()[&s.id].state, "finished");
        assert_eq!(updated.cli.as_deref(), Some("codex"));
        assert_eq!(updated.native_session_id.as_deref(), Some("native-sess-1"));

        // Sleep mode: Disabled refuses manual sleep and skips auto-sleep.
        store
            .set_sleep_settings(&SleepSettings {
                mode: SleepMode::Disabled,
                idle_minutes: 30,
            })
            .unwrap();
        assert!(sup.sleep_session(&s.id, "manual").is_err());
        assert_eq!(sup.sleep_idle_tick_at(updated.last_activity_at + 99999).unwrap(), 0);

        // Sleep mode: Manual allows manual sleep, skips auto-sleep.
        store
            .set_sleep_settings(&SleepSettings {
                mode: SleepMode::Manual,
                idle_minutes: 10,
            })
            .unwrap();
        assert_eq!(sup.sleep_idle_tick_at(updated.last_activity_at + 99999).unwrap(), 0);
        let slept = sup.sleep_session(&s.id, "manual").unwrap();
        assert_eq!(slept.status, SessionStatus::Sleeping);

        // Submitting a prompt to a sleeping session auto-wakes it.
        let (_, started3) = sup
            .submit_prompt(
                &s.id,
                &SendPromptRequest {
                    prompt: "wake up".into(),
                    cli: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                },
            )
            .unwrap();
        assert!(started3);
        assert_eq!(sup.drain_session_queue(&s.id).unwrap(), 1);
        assert_eq!(store.get_session(&s.id).unwrap().unwrap().status, SessionStatus::Idle);

        // Sleep mode: Auto sleeps after idle_minutes.
        store
            .set_sleep_settings(&SleepSettings {
                mode: SleepMode::Auto,
                idle_minutes: 5,
            })
            .unwrap();
        let after_wake = store.get_session(&s.id).unwrap().unwrap();
        assert_eq!(sup.sleep_idle_tick_at(after_wake.last_activity_at + 100).unwrap(), 0);
        assert_eq!(sup.sleep_idle_tick_at(after_wake.last_activity_at + 400).unwrap(), 1);
        assert_eq!(store.get_session(&s.id).unwrap().unwrap().status, SessionStatus::Sleeping);

        // Archive hides session from sidebar and rejects further prompts.
        let arch = sup.archive_session(&s.id).unwrap();
        assert_eq!(arch.status, SessionStatus::Archived);
        assert!(!arch.status.is_visible_in_sidebar());
    }

    #[tokio::test]
    async fn workspace_files_before_starting_a_chat() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let store = Arc::new(Store::memory().unwrap());
        let folder = store.create_workspace(&crate::workspaces::CreateWorkspaceRequest {
            name: "test".into(),
            path: env!("CARGO_MANIFEST_DIR").into(),
            create_dir: false,
        }).unwrap();
        let sup = Arc::new(Supervisor::new(store.clone(), Arc::new(FakeRuntime::default()), RestartPolicy::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router(sup)).await.unwrap() });
        for (path, status) in [("src", "200 OK"), ("..", "400 Bad Request")] {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req = format!("GET /api/workspaces/{}/files?path={path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n", folder.id);
            socket.write_all(req.as_bytes()).await.unwrap();
            let mut reply = String::new();
            socket.read_to_string(&mut reply).await.unwrap();
            assert!(reply.contains(status), "{reply}");
            if path == "src" { assert!(reply.contains("lib.rs")); }
        }
        assert!(store.list_sessions().unwrap().is_empty());
        task.abort();
    }

    #[test]
    fn workspace_listing_stays_inside_session_directory() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let base = root.as_path().join("repo");
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::write(root.as_path().join("other"), "not in repo").unwrap();
        std::fs::write(base.join("src/main.rs"), "").unwrap();
        let entries = crate::workspaces::directory_entries(&base, "src").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "main.rs");
        assert!(crate::workspaces::directory_entries(&base, "..").is_err());
        assert!(crate::workspaces::directory_entries(&base, "/").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.as_path(), base.join("link")).unwrap();
            assert!(crate::workspaces::directory_entries(&base, "link").is_err());
            std::fs::remove_file(base.join("link")).unwrap();
        }
        std::fs::remove_file(base.join("src/main.rs")).unwrap();
        std::fs::remove_file(root.join("other")).unwrap();
        std::fs::remove_dir(base.join("src")).unwrap();
        std::fs::remove_dir(base).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn terminal_resolves_host_and_container_targets() {
        use crate::terminal::{resolve_terminal_command, TerminalQuery};

        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Arc::new(Supervisor::new(store, rt, RestartPolicy::default()));
        let s = sup
            .start_session(make_req(SessionRole::Worker, Some("b2")))
            .unwrap();

        let (prog, args, _) = resolve_terminal_command(
            &sup,
            &TerminalQuery {
                target: Some("container".into()),
                session_id: Some(s.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(prog, "incus");
        assert!(args.contains(&s.container));

        let (prog2, args2, cwd2) = resolve_terminal_command(
            &sup,
            &TerminalQuery {
                target: Some("host".into()),
                cwd: Some("/tmp".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(prog2, "bash");
        assert_eq!(args2, vec!["-l"]);
        assert_eq!(cwd2.as_deref(), Some(std::path::Path::new("/tmp")));
    }

    #[test]
    fn inspect_git_diff_reports_branch_stats_and_patch() {
        use crate::gitdiff::inspect_git_diff;

        let tmp = std::env::temp_dir().join(format!("hived-diff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let git = |args: &[&str]| {
            crate::child_start::command("git")
                .args(args)
                .current_dir(&tmp)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-b", "main"]).status.success());
        std::fs::write(tmp.join("a.txt"), "hello\n").unwrap();
        assert!(git(&["add", "a.txt"]).status.success());
        assert!(git(&["commit", "-m", "init"]).status.success());

        std::fs::write(tmp.join("a.txt"), "hello\nworld\n").unwrap();
        std::fs::write(tmp.join("new.txt"), "untracked\n").unwrap();

        let res = inspect_git_diff(&Store::memory().unwrap(), &tmp).unwrap();
        assert_eq!(res.branch.as_deref(), Some("main"));
        assert!(res.head.is_some());
        assert!(res.files.iter().any(|f| f.path == "a.txt" && f.added == 1));
        assert!(res.files.iter().any(|f| f.path == "new.txt"));
        assert!(res.diff.contains("+world"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn terminal_ws_streams_real_host_shell() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as WsMsg;

        let store = Arc::new(Store::memory().unwrap());
        let rt = Arc::new(FakeRuntime::default());
        let sup = Arc::new(Supervisor::new(store, rt, RestartPolicy::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(sup);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}/api/ws/terminal?target=host&cwd=/tmp");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        ws.send(WsMsg::Text("echo HIVE_PTY_LIVE_OK\n".into()))
            .await
            .unwrap();

        let mut acc = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(Ok(WsMsg::Text(t)))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), ws.next()).await
            {
                acc.push_str(&t);
                if acc.contains("HIVE_PTY_LIVE_OK") {
                    break;
                }
            }
        }
        assert!(
            acc.contains("HIVE_PTY_LIVE_OK"),
            "expected PTY output to contain HIVE_PTY_LIVE_OK, got: {acc:?}"
        );
        let _ = ws.close(None).await;
        handle.abort();
    }
}
