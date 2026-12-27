use hived::incus::IncusCliRuntime;
use hived::passkey::AuthConfig;
use hived::role_box::Settings;
use hived::server::{parse_loopback_addr, serve};
use hived::store::{Store, unix_now};
use hived::supervisor::{RestartPolicy, Supervisor};
use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

const HELP: &str = "\
usage: hived                                                    start the daemon
       hived sync-token create <name> | list | revoke <name>    manage sync keys
       hived --help | --version

HIVED_LISTEN sets the address and HIVED_DB the database.";

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "update-apply") {
        if let Err(e) = hived::updates::apply::run_helper(&args[1..]) {
            eprintln!("hived: update-apply: {e}");
            std::process::exit(1);
        }
        return;
    }

    let db_path = env::var("HIVED_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| hive_core::hive_home().join("hived.db"));
    if args.first().is_some_and(|a| a == "sync-token") {
        if let Err(e) = hived::coordinator::sync_token::run(&args[1..], &db_path) {
            eprintln!("hived: sync-token: {e}");
            std::process::exit(1);
        }
        return;
    }

    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    match argv.as_slice() {
        [] => {}
        ["--help" | "-h"] => {
            println!("{HELP}");
            return;
        }
        ["--version"] => {
            println!("hived {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        ["--help" | "-h" | "--version", arg, ..] | [arg, ..] => {
            eprintln!("hived: unknown argument {arg:?}; see hived --help");
            std::process::exit(2);
        }
    }

    let listen_env = env::var("HIVED_LISTEN").ok();
    let addr = match parse_loopback_addr(listen_env.as_deref()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("hived: {e}");
            std::process::exit(1);
        }
    };

    let member = match hived::coordinator::sync::Member::from_vars(|k| env::var(k).ok()) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("hived: {e}");
            std::process::exit(1);
        }
    };

    let auth_cfg = match AuthConfig::from_vars(|k| env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("hived: {e}");
            std::process::exit(1);
        }
    };

    let image = env::var("HIVED_IMAGE").unwrap_or_else(|_| "nest-thread".into());
    let home = hive_core::hive_home();
    let role_box = match Settings::from_vars(|k| env::var(k).ok(), &home, addr) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("hived: {e}");
            std::process::exit(1);
        }
    };
    let incus_project = role_box.incus_project.clone();
    let poll_secs: u64 = env::var("HIVED_POLL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);

    // Before the database: a second hived must not touch the running one's sessions.
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("hived: failed to bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    let store = match Store::open(&db_path) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("hived: cannot open {}: {e}", db_path.display());
            std::process::exit(1);
        }
    };
    let chat_driver =
        hived::chat::CliChatDriver::new(incus_project.clone()).with_policy(store.clone());
    hived::mcp::containers::enable(incus_project.clone());
    let runtime = Arc::new(IncusCliRuntime::new(image, incus_project));
    eprintln!(
        "hived: auth_required={} rp_id={} cf_access={}",
        auth_cfg.require_auth,
        auth_cfg.rp_id,
        auth_cfg.cf_access_aud.is_some()
    );
    let role_socket = role_box.role_socket();
    let supervisor = Supervisor::new(store, runtime, RestartPolicy::default());
    let chat_driver = Arc::new(chat_driver.with_approvals(supervisor.approvals.clone()).with_role_box(role_box.clone()));
    let supervisor = Arc::new(
        supervisor
            .with_chat_driver(chat_driver)
            .with_auth_config(auth_cfg)
            .with_role_box(role_box),
    );

    // Before the first container starts. Without it hived still serves everything else.
    match hived::role_api::bind(&role_socket) {
        Ok(l) => {
            let app = hived::role_api::router(supervisor.clone(), Default::default());
            tokio::spawn(async move {
                if let Err(e) = axum::serve(l, app).await {
                    eprintln!("hived: role socket error: {e}");
                }
            });
        }
        Err(e) => eprintln!("hived: hive in role containers does not work: {}: {e}", role_socket.display()),
    }

    match supervisor.recover() {
        Ok(n) if n > 0 => eprintln!("hived: recovered {n} session(s) from {}", db_path.display()),
        Ok(_) => {}
        Err(e) => eprintln!("hived: recovery warning: {e}"),
    }

    hived::loops::spawn_scheduler(supervisor.clone(), Duration::from_secs(poll_secs));
    hived::inbox::recorder::spawn(supervisor.store.clone(), supervisor.events.clone());
    if let Some(files) = hived::mcp::adapters_cfg::CliFiles::from_env() {
        hived::mcp::adapters_cfg::spawn(supervisor.store.clone(), supervisor.events.clone(), files);
    }
    hived::providers::usage::spawn_poller(
        supervisor.events.clone(),
        hived::providers::usage::POLL_INTERVAL,
    );
    hived::providers::usage_policy::spawn(supervisor.clone());
    hived::director::runner::spawn(supervisor.clone());
    hived::hive_round::spawn(supervisor.clone(), hived::hive_round::POLL_INTERVAL);
    hived::round_watch::spawn(supervisor.clone(), hived::round_watch::EVERY, hived::round_watch::LIMIT);
    hived::updates::spawn(
        supervisor.clone(),
        hived::updates::release_url(),
        hived::updates::CHECK_INTERVAL,
    );
    tokio::spawn(hived::updates::apply::watch(
        supervisor.clone(),
        hived::updates::apply::Config::from_env(),
    ));

    if let Err(e) = hived::coordinator::sync::spawn(
        supervisor.clone(),
        member,
        hived::coordinator::sync::POLL_INTERVAL,
    ) {
        eprintln!("hived: config sync: {e}");
        std::process::exit(1);
    }

    let bg = supervisor.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(poll_secs));
        loop {
            interval.tick().await;
            bg.tick_in_background();
            let sup = bg.clone();
            let _ = tokio::task::spawn_blocking(move || {
                hived::director::act::tick(&sup, unix_now());
                if let Err(e) = sup.sleep_idle_tick_at(unix_now()) {
                    eprintln!("hived: idle sleep tick error: {e}");
                }
            })
            .await;
        }
    });

    eprintln!("hived: listening on http://{addr}");
    if let Err(e) = serve(listener, supervisor).await {
        eprintln!("hived: server error: {e}");
        std::process::exit(1);
    }
}
