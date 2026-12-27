use hive_core::{
    board, config, doctor, done, findings, help, hooks, merge, preview, queen, simple, size,
    spawn, status, watch, HiveError, Result,
};
use std::env;
use std::process;

fn die(err: HiveError) -> ! {
    if !err.message.is_empty() {
        eprintln!("hive: {}", err.message);
    }
    process::exit(err.code);
}

fn finish(res: Result<()>) -> ! {
    match res {
        Ok(()) => process::exit(0),
        Err(e) => die(e),
    }
}

fn finish_code(res: Result<i32>) -> ! {
    match res {
        Ok(code) => process::exit(code),
        Err(e) => die(e),
    }
}

const KNOWN_COMMANDS: &[&str] = &[
    "queen",
    "init",
    "spawn",
    "set",
    "ask",
    "answer",
    "done",
    "status",
    "report",
    "watch",
    "cleanup",
    "quota",
    "config",
    "preview",
    "screens",
    "bug",
    "inbox",
    "board",
    "merge",
    "digest",
    "revert",
    "doctor",
    "quarantine",
    "finding",
    "findings",
    "rules",
    "stop",
    "size",
    "check-commits",
    "crosscheck",
];

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        finish(queen::cmd_queen(&[]));
    }

    let (cmd, rest) = (&args[0], &args[1..]);
    if cmd.starts_with('-') && cmd != "-h" && cmd != "--help" {
        finish(queen::cmd_queen(&args));
    }

    if matches!(cmd.as_str(), "help" | "-h" | "--help") {
        println!("{}", help::HELP);
        return;
    }

    if cmd == "hook" {
        match rest.first().map(|s| s.as_str()) {
            Some("pretool") => finish_code(hooks::hook_pretool()),
            Some("stop") => finish_code(hooks::hook_stop()),
            Some("commit-msg") => {
                let p = rest.get(1).map(|s| s.as_str()).unwrap_or("");
                finish(hooks::hook_commit_msg(p));
            }
            _ => die(HiveError::new("hook pretool|stop|commit-msg")),
        }
    }

    if KNOWN_COMMANDS.contains(&cmd.as_str())
        && rest.first().is_some_and(|a| a == "-h" || a == "--help")
    {
        println!("{}", help::command_help(cmd));
        return;
    }

    match cmd.as_str() {
        "queen" => finish(queen::cmd_queen(rest)),
        "init" => finish(simple::cmd_init(rest)),
        "spawn" => finish(spawn::cmd_spawn(rest)),
        "set" => finish(simple::cmd_set(rest)),
        "ask" => finish(simple::cmd_ask(rest)),
        "answer" => finish(simple::cmd_answer(rest)),
        "done" => finish(done::cmd_done(rest)),
        "status" => finish(status::cmd_status(rest)),
        "report" => finish(done::cmd_report(rest)),
        "watch" => finish(watch::cmd_watch(rest)),
        "cleanup" => finish(spawn::cmd_cleanup(rest)),
        "quota" => finish(simple::cmd_quota(rest)),
        "config" => finish(config::cmd_config(rest)),
        "preview" => finish(preview::cmd_preview(rest)),
        "screens" => finish(preview::cmd_screens(rest)),
        "bug" => finish(simple::cmd_bug(rest)),
        "inbox" => finish(simple::cmd_inbox(rest)),
        "board" => finish(board::cmd_board(rest)),
        "merge" => finish_code(merge::cmd_merge(rest)),
        "digest" => finish(merge::cmd_digest(rest)),
        "revert" => finish(merge::cmd_revert(rest)),
        "doctor" => finish_code(doctor::cmd_doctor(rest)),
        "quarantine" => finish(simple::cmd_quarantine(rest)),
        "finding" => finish(findings::cmd_finding(rest)),
        "findings" => finish(findings::cmd_findings(rest)),
        "rules" => finish(findings::cmd_rules(rest)),
        "stop" => finish(queen::cmd_stop(rest)),
        "size" => finish(size::cmd_size(rest)),
        "check-commits" => finish_code(hooks::cmd_check_commits(rest)),
        "crosscheck" => finish(hooks::cmd_crosscheck(rest)),
        _ => die(HiveError::new(format!(
            "unknown command {cmd}; see `hive help`"
        ))),
    }
}
