use crate::board::{board_drop, board_post};
use crate::config::{
    agent_argv, agent_for, allocate_port, codex_ready, role_cfg, worker_settings, Project, FINISHED,
};
use crate::hooks::install_git_hooks;
use crate::merge::rebase_note;
use crate::preview::preview_stop;
use crate::size::full_lane_if_oversize;
use crate::status::{ci_failures, ci_line, live_terminals, quota_remaining};
use crate::watch::is_fix;
use crate::{
    files_overlap, git, hc, notify_queen, now, parse_opts, run_shell, run_with_timeout,
    self_exe_path, shlex_join, slug, term_info, HiveError, Result, EXIT_QUEUED,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn cmd_spawn(args: &[String]) -> Result<()> {
    let o = parse_opts(
        args,
        &[
            ("role", true),
            ("task", true),
            ("task-file", true),
            ("base", true),
            ("after", true),
            ("lane", true),
            ("force", false),
            ("files", true),
            ("fast", false),
            ("full", false),
            ("claude", false),
            ("codex", false),
            ("fix", false),
            ("oversize", false),
        ],
    )?;
    if o.positionals.len() != 1 {
        return Err(HiveError::new(
            "usage: hive spawn <slice> [--role worker|guard] [--task-file F | --task TEXT] \
             [--files a,b] [--fast | --full] [--oversize] [--after S1,S2] [--lane NAME] [--base BRANCH] \
             [--claude | --codex] [--fix] [--force]",
        ));
    }
    if o.flag("oversize")
        && matches!(
            env::var("HIVE_ROLE").ok().as_deref(),
            Some("worker" | "guard")
        )
    {
        return Err(HiveError::new("only the queen plans a slice as oversize"));
    }

    let pr = Project::find()?;
    let sid = slug(&o.positionals[0]);
    let role = o.value("role").unwrap_or("worker");
    if role != "worker" && role != "guard" {
        return Err(HiveError::new("--role is worker or guard"));
    }

    let mut st = pr.load(&sid).unwrap_or_else(|| {
        let mut m = Map::new();
        m.insert("slice".into(), Value::String(sid.clone()));
        m.insert("created_at".into(), Value::String(now()));
        m
    });

    let cur_status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if FINISHED.contains(&cur_status) {
        return Err(HiveError::new(format!(
            "{sid} is {cur_status}; nothing to spawn"
        )));
    }

    if let Some(after_raw) = o.value("after") {
        let after: Vec<Value> = after_raw
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(slug(s)))
            .collect();
        st.insert("after".into(), Value::Array(after));
    }
    if let Some(lane) = o.value("lane") {
        st.insert("lane".into(), Value::String(lane.to_string()));
    }
    if let Some(files_raw) = o.value("files") {
        let set: BTreeSet<String> = files_raw
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        st.insert(
            "files".into(),
            Value::Array(set.into_iter().map(Value::String).collect()),
        );
    }
    if o.flag("fix") {
        st.insert("fix".into(), Value::Bool(true));
    }
    if o.flag("fast") || o.flag("full") {
        st.insert("fast".into(), Value::Bool(o.flag("fast")));
        st.remove("fast_off");
    }
    if o.flag("oversize") {
        st.insert("oversize".into(), Value::Bool(true));
    }
    full_lane_if_oversize(&mut st);

    if !st.contains_key("base") {
        let base = o.value("base").unwrap_or(&pr.base);
        st.insert("base".into(), Value::String(base.to_string()));
    }
    if !st.contains_key("branch") {
        st.insert(
            "branch".into(),
            Value::String(format!("{}{sid}", pr.prefix)),
        );
    }
    if !st.contains_key("worktree") {
        st.insert(
            "worktree".into(),
            Value::String(pr.wt_root.join(&sid).to_string_lossy().into_owned()),
        );
    }

    let sd = pr.slice_dir(&sid)?;
    if let Some(tf) = o.value("task-file") {
        let txt = fs::read_to_string(tf)
            .map_err(|e| HiveError::new(format!("cannot read {tf}: {e}")))?;
        fs::write(sd.join("brief.md"), txt)
            .map_err(|e| HiveError::new(format!("cannot write brief.md: {e}")))?;
    } else if let Some(t) = o.value("task") {
        fs::write(sd.join("brief.md"), format!("{t}\n"))
            .map_err(|e| HiveError::new(format!("cannot write brief.md: {e}")))?;
    }
    if role == "worker" && !sd.join("brief.md").exists() {
        return Err(HiveError::new(format!(
            "{sid} has no brief; pass --task-file or --task"
        )));
    }

    let others: Vec<(String, Map<String, Value>)> = pr
        .slices()
        .into_iter()
        .filter(|(k, _)| k != &sid)
        .collect();
    let live = live_terminals();
    let force = o.flag("force");

    let queue = |st: &mut Map<String, Value>, reason: &str| -> Result<()> {
        st.insert("status".into(), Value::String("queued".into()));
        st.insert("queued_reason".into(), Value::String(reason.to_string()));
        pr.save(&sid, st)?;
        let files = str_list(st.get("files"));
        board_post(
            &pr,
            &sid,
            "blocked",
            &format!("{role}: {reason}"),
            Some(&files),
            true,
        )?;
        println!("queued: {sid} ({reason})");
        Err(HiveError::with_code("", EXIT_QUEUED))
    };

    // red main (Q22)
    if role == "worker" && st.get("started_at").is_none() && !is_fix(&pr, &sid, &st) {
        let (state, fails) = ci_failures(&pr);
        if state == "red" {
            let lines = fails.iter().map(ci_line).collect::<Vec<_>>().join("; ");
            return queue(
                &mut st,
                &format!("main is red: {lines}. Spawn the fix slice first (--fix)"),
            );
        }
        if state == "unknown" {
            eprintln!(
                "hive: WARNING: cannot tell whether main is green (gh failed); starting anyway"
            );
        }
    }

    // dependencies
    let waiting: Vec<String> = str_list(st.get("after"))
        .into_iter()
        .filter(|d| {
            pr.load(d)
                .and_then(|s| s.get("status").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .as_deref()
                != Some("merged")
        })
        .collect();
    if !waiting.is_empty() && !force {
        return queue(&mut st, &format!("waits for {}", waiting.join(", ")));
    }

    // serial lanes
    if let Some(lane) = st
        .get("lane")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        && let Some(lane_cfg) = pr.cfg["lanes"].get(&lane)
        && lane_cfg.get("serial").and_then(|v| v.as_bool()).unwrap_or(true)
    {
        let busy: Vec<String> = others
            .iter()
            .filter(|(_, v)| {
                let s = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
                v.get("lane").and_then(|x| x.as_str()) == Some(lane.as_str())
                    && !FINISHED.contains(&s)
                    && s != "queued"
            })
            .map(|(k, _)| k.clone())
            .collect();
        if !busy.is_empty() && !force {
            return queue(
                &mut st,
                &format!("lane {lane} is busy with {}", busy.join(", ")),
            );
        }
    }

    // files overlap
    let my_files = str_list(st.get("files"));
    if role == "worker" && st.get("terminal").is_none() && !my_files.is_empty() && !force {
        for (k, v) in &others {
            let s = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
            if FINISHED.contains(&s) || s == "queued" || s == "planned" {
                continue;
            }
            let both = files_overlap(&my_files, &str_list(v.get("files")));
            if !both.is_empty() {
                let sample: Vec<&str> = both.iter().take(3).map(|s| s.as_str()).collect();
                return queue(
                    &mut st,
                    &format!("files overlap with {k} ({})", sample.join(", ")),
                );
            }
        }
    }

    // capacity
    let cap_key = if role == "worker" { "cap" } else { "guard_cap" };
    let cap = pr.cfg["project"][cap_key].as_u64().unwrap_or(10) as usize;
    let running: Vec<String> = others
        .iter()
        .filter(|(_, v)| {
            v.get("role").and_then(|x| x.as_str()) == Some(role)
                && v.get("terminal")
                    .and_then(|x| x.as_str())
                    .is_some_and(|t| live.contains_key(t))
        })
        .map(|(k, _)| k.clone())
        .collect();
    if running.len() >= cap && !force {
        return queue(
            &mut st,
            &format!("{} {role}s already running ({})", running.len(), running.join(", ")),
        );
    }

    let (mut agent, mut fallback) = agent_for(&pr, role)?;
    if o.flag("codex") {
        let (ready, why) = codex_ready();
        if ready {
            let mut rc = role_cfg(&pr.cfg, role);
            rc.insert("cmd".into(), Value::String("codex".into()));
            agent = rc;
            fallback = None;
        } else {
            let mut m = Map::new();
            m.insert("cmd".into(), Value::String("claude".into()));
            agent = m;
            fallback = Some(format!("codex is not ready ({why})"));
        }
    }
    if role == "guard" && o.flag("claude") {
        let mut m = Map::new();
        m.insert("cmd".into(), Value::String("claude".into()));
        agent = m;
        fallback = None;
        if st.get("fast").and_then(|v| v.as_bool()) == Some(true) {
            st.insert("fast".into(), Value::Bool(false));
            st.insert("fast_off".into(), Value::String("reviewed on Claude".into()));
        }
    } else if role == "guard"
        && let Some(ref fb) = fallback
    {
        notify_queen(
            &pr,
            &format!(
                "[hive] {sid}: the guard waits. Pi is not ready: {fb}. Ask the founder to \
                 sign in (`pi`, then `/login`), or to reply `{sid} claude` \
                 (review on Claude once, no fast lane)."
            ),
        );
        return queue(&mut st, &format!("guard waits for a Pi login ({fb})"));
    }

    let agent_cmd = agent
        .get("cmd")
        .and_then(|v| v.as_str())
        .unwrap_or("claude")
        .to_string();
    let left = if agent_cmd == "claude" {
        quota_remaining()
    } else {
        None
    };
    let floor = pr.cfg["quota"]["min_remaining"].as_i64().unwrap_or(15);
    if let Some(l) = left
        && l < floor
        && !force
    {
        return queue(
            &mut st,
            &format!("usage limit: {l}% left, floor is {floor}%"),
        );
    }

    // worktree
    let base_branch = st["base"].as_str().unwrap_or(&pr.base).to_string();
    let branch = st["branch"].as_str().unwrap_or("").to_string();
    let wt = PathBuf::from(st["worktree"].as_str().unwrap_or(""));
    if !wt.exists() {
        git(&["fetch", "--quiet", "origin", &base_branch], Some(&pr.main), true)?;
        let exists = run_with_timeout(
            "git",
            &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")],
            Some(&pr.main),
            None,
            None,
        )
        .map(|r| r.status_code == 0)
        .unwrap_or(false);
        if let Some(parent) = wt.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| HiveError::new(format!("cannot create worktree parent: {e}")))?;
        }
        let wt_str = wt.to_string_lossy().into_owned();
        if exists {
            git(&["worktree", "add", &wt_str, &branch], Some(&pr.main), true)?;
        } else {
            let origin_base = format!("origin/{base_branch}");
            git(
                &["worktree", "add", "-b", &branch, &wt_str, &origin_base],
                Some(&pr.main),
                true,
            )?;
        }
    }

    let common = PathBuf::from(git(
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Some(&wt),
        true,
    )?);
    let excl = common.join("info").join("exclude");
    if let Some(parent) = excl.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let excl_txt = fs::read_to_string(&excl).unwrap_or_default();
    if !excl_txt.contains(".claude/settings.local.json")
        && let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&excl)
    {
        let _ = writeln!(fh, "\n.claude/settings.local.json");
    }
    let claude_dir = wt.join(".claude");
    fs::create_dir_all(&claude_dir)
        .map_err(|e| HiveError::new(format!("cannot create .claude dir: {e}")))?;
    fs::write(
        claude_dir.join("settings.local.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&worker_settings(&pr)).unwrap()
        ),
    )
    .map_err(|e| HiveError::new(format!("cannot write settings.local.json: {e}")))?;
    install_git_hooks(&pr, &sid, &wt)?;

    let port = allocate_port(&pr, &sid)?;
    if let Some(p) = port {
        st.insert("port".into(), Value::Number(p.into()));
    }

    if let Some(old_term) = st.get("terminal").and_then(|v| v.as_str())
        && live.contains_key(old_term)
    {
        let _ = hc(&["kill", old_term], false);
    }

    let mut env_pairs: Vec<(String, String)> = vec![
        ("HIVE_PROJECT".into(), pr.name.clone()),
        ("HIVE_MAIN".into(), pr.main.to_string_lossy().into_owned()),
        ("HIVE_SLICE".into(), sid.clone()),
        ("HIVE_ROLE".into(), role.to_string()),
    ];
    if role == "worker" {
        env_pairs.push(("GH_TOKEN".into(), String::new()));
        env_pairs.push(("GITHUB_TOKEN".into(), String::new()));
        env_pairs.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
        env_pairs.push(("GIT_ASKPASS".into(), "/bin/false".into()));
    }
    if let Some(p) = port {
        let port_env = pr.cfg["ports"]["env"].as_str().unwrap_or("");
        if !port_env.is_empty() {
            env_pairs.push((port_env.to_string(), p.to_string()));
        }
    }

    let bugs = sd.join("bugs.md");
    let brief_path = sd.join("brief.md");
    let summary_path = sd.join("summary.md");
    let bugs_open = st.get("bugs_open").and_then(|v| v.as_bool()).unwrap_or(false);
    let rebase_key = st.get("rebase").and_then(|v| v.as_str()).unwrap_or("");

    let first = if role == "worker" && bugs_open {
        format!(
            "hive worker for slice {sid}. The founder tested the preview and found bugs: {}. \
             Fix the open ones test-first, then update your summary. Brief: {}. \
             Branch {branch}, base origin/{base_branch}.",
            bugs.display(),
            brief_path.display()
        )
    } else if role == "worker" {
        format!(
            "hive worker for slice {sid}. Your brief is {}; read it and build the slice. \
             Branch {branch}, base origin/{base_branch}.",
            brief_path.display()
        )
    } else if let Some(rnote) = rebase_note(rebase_key) {
        let why = if st.get("rebase_at_merge").and_then(|v| v.as_bool()).unwrap_or(false) {
            "The PR was behind main at its merge"
        } else {
            "Another slice merged"
        };
        format!(
            "hive guard for slice {sid}. {why} and {rnote}. \
             Rebase onto origin/{base_branch}, resolve it (`hive ask` if a conflict needs a decision), \
             make the full check green and commit, then run `hive done --rebased` (it tests and pushes). \
             Update the PR body only if what the founder sees changed. Brief: {}.",
            brief_path.display()
        )
    } else {
        let mut msg = format!(
            "hive guard for slice {sid}. Review the range origin/{base_branch}...HEAD with /rev, \
             then finish with `hive done` as your instructions say (hive tests, pushes and opens or updates the PR). \
             Brief: {}. The worker's summary: {}.",
            brief_path.display(),
            summary_path.display()
        );
        if bugs.exists() {
            let pr_ref = match st.get("pr") {
                Some(Value::Number(n)) => format!("PR #{n}"),
                Some(Value::String(s)) if !s.is_empty() => format!("PR #{s}"),
                _ => "the PR".to_string(),
            };
            msg.push_str(&format!(
                " The founder reported bugs ({}): check each fix on the preview, \
                 then `hive done` puts your full report in {pr_ref}.",
                bugs.display()
            ));
        }
        msg
    };

    if agent_cmd == "pi" {
        env_pairs.push((
            "HIVE_BIN".into(),
            self_exe_path().to_string_lossy().into_owned(),
        ));
        env_pairs.push((
            "HIVE_TEST_TIMEOUT".into(),
            pr.cfg["commands"]["test_timeout"]
                .as_i64()
                .unwrap_or(3600)
                .to_string(),
        ));
    }

    if let Some(ref fb) = fallback {
        pr.log(&format!("{sid}: {role} falls back to claude: {fb}"));
        let hint = if fb.contains("codex") {
            "`codex login`"
        } else {
            "`pi`, then `/login`"
        };
        notify_queen(
            &pr,
            &format!(
                "[hive] {sid}: the {role} runs on Claude: {fb}. To use it again, sign in ({hint})."
            ),
        );
    }

    let cmd = agent_argv(&pr, role, &sid, &agent, &first)?;
    let setup = if role == "worker" {
        pr.cfg["commands"]["setup"].as_str().unwrap_or("")
    } else {
        ""
    };
    let script = if !setup.is_empty() {
        format!(
            "{setup} || echo 'hive: setup failed, the session starts anyway'; exec {}",
            shlex_join(&cmd)
        )
    } else {
        format!("exec {}", shlex_join(&cmd))
    };

    let proj8: String = pr.name.chars().take(8).collect();
    let rchar = role.chars().next().unwrap_or('w');
    let tname: String = format!("{proj8}-{sid}-{rchar}").chars().take(32).collect();
    let wt_str = wt.to_string_lossy().into_owned();
    let lbl_proj = format!("hive.project={}", pr.name);
    let lbl_slice = format!("hive.slice={sid}");
    let lbl_role = format!("hive.role={role}");
    let env_kv: Vec<String> = env_pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();

    let mut hc_args: Vec<&str> = vec![
        "run",
        "--bg",
        "--json",
        "--name",
        &tname,
        "--cwd",
        &wt_str,
        "--outlive-parent",
        "--label",
        &lbl_proj,
        "--label",
        &lbl_slice,
        "--label",
        &lbl_role,
    ];
    let queen_addr = pr.queen();
    if let Some(ref qa) = queen_addr
        && term_info(Some(qa)).is_some()
    {
        hc_args.push("--parent");
        hc_args.push(qa);
    }
    hc_args.push("env");
    for kv in &env_kv {
        hc_args.push(kv);
    }
    hc_args.push("bash");
    hc_args.push("-lc");
    hc_args.push(&script);

    let res = hc(&hc_args, true)?;
    let addr = serde_json::from_str::<Value>(&res.stdout)
        .ok()
        .and_then(|v| v.get("address").cloned())
        .unwrap_or(Value::Null);

    st.insert("role".into(), Value::String(role.to_string()));
    st.insert("terminal".into(), addr.clone());
    st.insert(
        "status".into(),
        Value::String(if role == "worker" {
            "building"
        } else {
            "reviewing"
        }
        .into()),
    );
    st.insert("started_at".into(), Value::String(now()));
    st.insert("agent".into(), Value::String(agent_cmd.clone()));

    if role == "guard" {
        let rev_by = if agent_cmd == "pi" {
            format!(
                "pi:{}",
                agent.get("model").and_then(|v| v.as_str()).unwrap_or("")
            )
        } else if agent_cmd == "codex" {
            match agent.get("model").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                Some(m) => format!("codex:{m}"),
                None => "codex".to_string(),
            }
        } else {
            "claude".to_string()
        };
        st.insert("reviewed_by".into(), Value::String(rev_by));
    }
    st.remove("queued_reason");
    pr.save(&sid, &mut st)?;
    board_drop(&pr, &sid, "blocked")?;
    let files_after = str_list(st.get("files"));
    if role == "worker" && !files_after.is_empty() {
        board_post(
            &pr,
            &sid,
            "touches",
            &format!("changes {}", files_after.join(", ")),
            Some(&files_after),
            true,
        )?;
    }

    let out = json!({
        "slice": sid,
        "role": role,
        "agent": agent_cmd,
        "terminal": addr,
        "branch": branch,
        "worktree": wt_str,
        "port": port,
    });
    println!("{}", serde_json::to_string(&out).unwrap());
    Ok(())
}

pub fn cmd_cleanup(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("force", false)])?;
    if o.positionals.len() != 1 {
        return Err(HiveError::new("usage: hive cleanup <slice> [--force]"));
    }
    let pr = Project::find()?;
    let sid = slug(&o.positionals[0]);
    let Some(mut st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    let force = o.flag("force");
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status != "merged" && status != "closed" && !force {
        return Err(HiveError::new(format!(
            "{sid} is {status}, not merged or closed (use --force to throw it away)"
        )));
    }
    if let Some(term) = st.get("terminal").and_then(|v| v.as_str())
        && term_info(Some(term)).is_some()
    {
        let _ = hc(&["kill", term], false);
    }
    if st.get("preview").is_some_and(|v| !v.is_null()) {
        preview_stop(&pr, &sid)?;
        st = pr.load(&sid).unwrap_or(st);
    }
    let wt = PathBuf::from(st.get("worktree").and_then(|v| v.as_str()).unwrap_or(""));
    if !wt.as_os_str().is_empty() && wt.exists() {
        let down = pr.cfg["commands"]["stack_down"].as_str().unwrap_or("");
        let port_env = pr.cfg["ports"]["env"].as_str().unwrap_or("");
        if !down.is_empty()
            && !port_env.is_empty()
            && let Some(p) = st.get("port").and_then(|v| v.as_u64())
        {
            let p_str = p.to_string();
            let _ = run_shell(
                down,
                Some(&wt),
                Some(&[(port_env, p_str.as_str())]),
                Some(Duration::from_secs(300)),
            );
        }
        let _ = fs::remove_file(wt.join(".claude").join("settings.local.json"));
        let dirty = git(&["status", "--porcelain"], Some(&wt), false)?;
        if !dirty.is_empty() && !force {
            return Err(HiveError::new(format!(
                "{} has uncommitted changes; look at them, then rerun with --force",
                wt.display()
            )));
        }
        let wt_str = wt.to_string_lossy().into_owned();
        if force {
            git(&["worktree", "remove", "--force", &wt_str], Some(&pr.main), true)?;
        } else {
            git(&["worktree", "remove", &wt_str], Some(&pr.main), true)?;
        }
    }
    let cur_status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if cur_status == "merged" {
        if let Some(branch) = st.get("branch").and_then(|v| v.as_str()) {
            let _ = git(&["branch", "-D", branch], Some(&pr.main), false);
        }
        st.insert("status".into(), Value::String("cleaned".into()));
    }
    st.insert("cleaned_at".into(), Value::String(now()));
    pr.save(&sid, &mut st)?;
    println!("{sid} cleaned up");
    Ok(())
}
