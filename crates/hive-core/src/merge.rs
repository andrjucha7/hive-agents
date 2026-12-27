use crate::board::board_post;
use crate::config::{slice_worktree, Project};
use crate::done::pr_view;
use crate::hooks::run_tests;
use crate::preview::preview_stop;
use crate::size::{is_oversize, OVERSIZE};
use crate::status::{findings_counts, findings_read, live_terminals, merge_order, slice_note};
use crate::{
    git, hive_push, matches, notify_queen, now, parse_opts, run_with_timeout, self_exe_path, slug,
    HiveError, Result,
};
use serde_json::{json, Map, Value};
use std::env;
use std::path::PathBuf;

const GREEN: &[&str] = &["SUCCESS", "NEUTRAL", "SKIPPED"];
const PENDING: &[&str] = &[
    "PENDING",
    "EXPECTED",
    "QUEUED",
    "IN_PROGRESS",
    "WAITING",
    "REQUESTED",
];

pub fn rebase_note(key: &str) -> Option<&'static str> {
    match key {
        "conflict" => Some("the rebase on main conflicts"),
        "red" => Some("the tests fail after the rebase on main"),
        "dirty" => Some("the worktree has uncommitted changes, so hive did not rebase it"),
        "push-failed" => Some("the push after the rebase failed"),
        _ => None,
    }
}

pub fn rebase_one(pr: &Project, sid: &str, st: &Map<String, Value>) -> Result<&'static str> {
    let wt = PathBuf::from(st.get("worktree").and_then(|v| v.as_str()).unwrap_or(""));
    if wt.as_os_str().is_empty() || !wt.exists() {
        return Ok("no-worktree");
    }
    let base = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let _ = run_with_timeout("git", &["fetch", "-q", "origin", base], Some(&wt), None, None);
    let origin_base = format!("origin/{base}");
    if run_with_timeout(
        "git",
        &["merge-base", "--is-ancestor", &origin_base, "HEAD"],
        Some(&wt),
        None,
        None,
    )
    .map(|r| r.status_code == 0)
    .unwrap_or(false)
    {
        return Ok("current");
    }
    if !git(&["status", "--porcelain"], Some(&wt), false)?.is_empty() {
        return Ok("dirty");
    }
    if run_with_timeout("git", &["rebase", &origin_base], Some(&wt), None, None)
        .map(|r| r.status_code != 0)
        .unwrap_or(true)
    {
        let _ = run_with_timeout("git", &["rebase", "--abort"], Some(&wt), None, None);
        return Ok("conflict");
    }
    let sha = git(&["rev-parse", "HEAD"], Some(&wt), true)?;
    let tested = !pr.cfg["commands"]["test"].as_str().unwrap_or("").is_empty();
    if tested && run_tests(pr, sid, st, &wt)?.0 != 0 {
        return Ok("red");
    }
    let branch = st.get("branch").and_then(|v| v.as_str()).unwrap_or("");
    if hive_push(&wt, &format!("{sha}:refs/heads/{branch}"), true)?.status_code != 0 {
        return Ok("push-failed");
    }
    let mut updated = pr.load(sid).unwrap_or_else(|| st.clone());
    updated.insert("pushed_sha".into(), Value::String(sha));
    if tested {
        updated.insert(
            "last_test".into(),
            Value::String(format!("pass {} (after a rebase)", now())),
        );
    }
    pr.save(sid, &mut updated)?;
    Ok("clean")
}

pub fn check_states(checks: &[Value]) -> (Vec<String>, Vec<String>) {
    let mut order: Vec<String> = Vec::new();
    let mut res: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for c in checks {
        let name = c
            .get("name")
            .and_then(|v| v.as_str())
            .or_else(|| c.get("context").and_then(|v| v.as_str()))
            .unwrap_or("None")
            .to_string();
        let val = c
            .get("conclusion")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| c.get("state").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .map(|s| s.to_string());
        if !res.contains_key(&name) {
            order.push(name.clone());
        }
        res.insert(name, val);
    }
    let mut bad = Vec::new();
    let mut running = Vec::new();
    for n in order {
        match res.get(&n).and_then(|v| v.as_deref()) {
            Some(v) if !GREEN.contains(&v) && !PENDING.contains(&v) => bad.push(n),
            Some(v) if PENDING.contains(&v) => running.push(n),
            None => running.push(n),
            _ => {}
        }
    }
    (bad, running)
}

pub fn rebase_trouble(
    pr: &Project,
    sid: &str,
    result: &str,
    why: &str,
    at_merge: bool,
) -> Result<()> {
    let mut st = pr.load(sid).unwrap_or_default();
    st.insert("rebase".into(), Value::String(result.to_string()));
    st.insert("rebase_at_merge".into(), Value::Bool(at_merge));
    pr.save(sid, &mut st)?;
    let started = if result == "conflict" || result == "red" {
        let me = self_exe_path().to_string_lossy().into_owned();
        let main_s = pr.main.to_string_lossy().into_owned();
        let ok = run_with_timeout(
            &me,
            &["spawn", sid, "--role", "guard"],
            None,
            Some(&[("HIVE_MAIN", main_s.as_str())]),
            None,
        )
        .map(|r| r.status_code == 0)
        .unwrap_or(false);
        if ok {
            "its guard fixes it"
        } else {
            "its guard is queued"
        }
    } else {
        "look at it"
    };
    let note = rebase_note(result).unwrap_or(result);
    notify_queen(pr, &format!("[hive] {sid}: {note} {why}; {started}."));
    Ok(())
}

pub fn after_merge(pr: &Project, sid: &str) -> Result<()> {
    let slices = pr.slices();
    let order = merge_order(pr, &slices);
    let next_item = order.into_iter().find(|(s, _)| s != sid);
    match next_item {
        None => pr.log(&format!("after {sid}: no slice is ready to merge next")),
        Some((nxt, nst)) => {
            let reb = nst.get("rebase").and_then(|v| v.as_str()).unwrap_or("");
            let term = nst.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
            if reb == "conflict" || reb == "red" {
                pr.log(&format!(
                    "{nxt}: next to merge; its guard is already fixing a rebase"
                ));
            } else if !term.is_empty() && live_terminals().contains_key(term) {
                pr.log(&format!(
                    "{nxt}: next to merge; a session is working on it, so hive does not rebase it"
                ));
            } else {
                let result = rebase_one(pr, &nxt, &nst)?;
                pr.log(&format!("{nxt}: rebase after {sid}: {result}"));
                if !matches!(result, "clean" | "current" | "no-worktree") {
                    rebase_trouble(pr, &nxt, result, &format!("after {sid} merged"), false)?;
                }
            }
        }
    }
    let mut st = pr.load(sid).unwrap_or_default();
    st.remove("after_merge");
    pr.save(sid, &mut st)?;
    Ok(())
}

pub fn fast_lane_problems(
    pr: &Project,
    sid: &str,
    st: &Map<String, Value>,
    info: &Map<String, Value>,
) -> Vec<String> {
    let mut p = Vec::new();
    if is_oversize(st) {
        p.push(OVERSIZE.to_string());
    }
    let counts = findings_counts(&findings_read(pr, sid));
    let missing = counts["missing"].as_i64().unwrap_or(0);
    if missing > 0 {
        p.push(format!("{missing} fixed H/M findings have no rule or reason"));
    }
    let counts_open = counts["open_hm"].as_i64().unwrap_or(0);
    let st_open = st.get("open_hm").and_then(|v| v.as_i64()).unwrap_or(0);
    if counts_open > st_open {
        p.push(format!("{counts_open} open H/M findings recorded"));
    }
    if st.get("fast").and_then(|v| v.as_bool()) != Some(true) {
        let off = st
            .get("fast_off")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        p.push(match off {
            Some(r) => format!("it is not on the fast lane ({r})"),
            None => "it is not on the fast lane".into(),
        });
    }
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("None");
    if status != "pr-open" {
        p.push(format!("its status is {status}, not pr-open"));
    }
    let has_q = st
        .get("question")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    let has_b = st.get("bugs_open").and_then(|v| v.as_bool()).unwrap_or(false);
    if has_q || has_b {
        p.push("a question or bug is open".into());
    }
    let rev_by = st.get("reviewed_by").and_then(|v| v.as_str()).unwrap_or("");
    if !rev_by.starts_with("pi") && !rev_by.starts_with("codex") {
        p.push("no review by a second model (the guard ran on Claude)".into());
    }
    match st.get("open_hm").and_then(|v| v.as_i64()) {
        None => p.push("the guard did not report its open H/M findings".into()),
        Some(n) if n > 0 => p.push(format!("{n} open H/M findings")),
        _ => {}
    }
    if info.is_empty() {
        p.push("hive cannot read the PR".into());
        return p;
    }
    let pr_state = info.get("state").and_then(|v| v.as_str()).unwrap_or("");
    let is_draft = info
        .get("isDraft")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if pr_state != "OPEN" || is_draft {
        p.push("the PR is not open and ready".into());
    }
    if info.get("mergeable").and_then(|v| v.as_str()) == Some("CONFLICTING") {
        p.push("the PR has merge conflicts".into());
    }
    let pushed_sha = st
        .get("pushed_sha")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let head_oid = info
        .get("headRefOid")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if pushed_sha.is_empty() || head_oid != pushed_sha {
        p.push("the PR head is not the commit hive tested and pushed".into());
    }
    let files: Vec<String> = info
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    for (key, label) in [("high_risk", "high-risk"), ("ui_paths", "UI")] {
        let pats: Vec<String> = pr.cfg["review"][key]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let hit = matches(&files, &pats);
        if !hit.is_empty() {
            let sample: Vec<&str> = hit.iter().take(3).map(|s| s.as_str()).collect();
            p.push(format!("it changes {label} paths ({})", sample.join(", ")));
        }
    }
    let checks = info
        .get("statusCheckRollup")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if !checks.is_empty() {
        let (bad, _) = check_states(&checks);
        if !bad.is_empty() {
            let sample: Vec<&str> = bad.iter().take(3).map(|s| s.as_str()).collect();
            p.push(format!("CI is not green ({})", sample.join(", ")));
        }
    } else if !st
        .get("last_test")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .starts_with("pass")
    {
        p.push("no CI checks and no green local test run".into());
    }
    p
}

fn pr_str(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

pub fn cmd_digest(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("json", false), ("since", true)])?;
    if !o.positionals.is_empty() {
        return Err(HiveError::new("usage: hive digest [--since ISO] [--json]"));
    }
    let pr = Project::find()?;
    let since = o.value("since").unwrap_or("");
    let mut merged_auto: Vec<Value> = Vec::new();
    let mut merged_founder: Vec<Value> = Vec::new();
    let mut needs_signoff: Vec<Value> = Vec::new();
    let mut in_flight: Vec<Value> = Vec::new();

    for (sid, st) in pr.slices() {
        let status = st
            .get("status")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        if status == "merged" || status == "cleaned" {
            let when = st.get("merged_at").and_then(|v| v.as_str()).unwrap_or("");
            if !since.is_empty() && !when.is_empty() && when < since {
                continue;
            }
            let entry = json!({
                "slice": sid,
                "pr": st.get("pr").cloned().unwrap_or(Value::Null),
                "reviewed_by": st.get("reviewed_by").cloned().unwrap_or(Value::Null),
                "merged_at": when,
                "merged_by": st.get("merged_by").cloned().unwrap_or(Value::Null),
                "diff_lines": st.get("diff_lines").cloned().unwrap_or(Value::Null),
            });
            if st.get("merged_by").and_then(|v| v.as_str()) == Some("hive merge") {
                merged_auto.push(entry);
            } else {
                merged_founder.push(entry);
            }
        } else if status == "closed" {
            continue;
        } else if status == "pr-open" && st.get("fast").and_then(|v| v.as_bool()) != Some(true) {
            let reason = st
                .get("fast_off")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("full lane");
            needs_signoff.push(json!({
                "slice": sid,
                "pr": st.get("pr").cloned().unwrap_or(Value::Null),
                "reviewed_by": st.get("reviewed_by").cloned().unwrap_or(Value::Null),
                "reason": reason,
            }));
        } else {
            in_flight.push(json!({
                "slice": sid,
                "status": status,
                "role": st.get("role").cloned().unwrap_or(Value::Null),
                "pr": st.get("pr").cloned().unwrap_or(Value::Null),
                "note": slice_note(&st),
            }));
        }
    }

    let payload = json!({
        "project": pr.name,
        "since": if since.is_empty() { Value::Null } else { Value::String(since.into()) },
        "merged_auto": merged_auto,
        "merged_founder": merged_founder,
        "needs_signoff": needs_signoff,
        "in_flight": in_flight,
    });

    if o.flag("json") {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
        return Ok(());
    }

    println!("# Round digest \u{2014} {}", pr.name);
    println!("\n## Merged automatically (tier 1)");
    if let Some(arr) = payload["merged_auto"].as_array()
        && !arr.is_empty()
    {
        for e in arr {
            let prs = pr_str(e.get("pr"))
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "no PR".into());
            let rev = e
                .get("reviewed_by")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|r| format!(", reviewed by {r}"))
                .unwrap_or_default();
            let sz = e
                .get("diff_lines")
                .and_then(|v| v.as_i64())
                .map(|n| format!(", {n} lines"))
                .unwrap_or_default();
            println!("- {} ({prs}{rev}{sz})", e["slice"].as_str().unwrap_or(""));
        }
    } else {
        println!("- none");
    }

    println!("\n## Needs your sign-off");
    if let Some(arr) = payload["needs_signoff"].as_array()
        && !arr.is_empty()
    {
        for e in arr {
            let prs = pr_str(e.get("pr"))
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "no PR".into());
            println!(
                "- {} ({prs}): {}",
                e["slice"].as_str().unwrap_or(""),
                e["reason"].as_str().unwrap_or("")
            );
        }
    } else {
        println!("- none");
    }

    if let Some(arr) = payload["merged_founder"].as_array()
        && !arr.is_empty()
    {
        println!("\n## Merged by founder");
        for e in arr {
            let prs = pr_str(e.get("pr"))
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "no PR".into());
            println!("- {} ({prs})", e["slice"].as_str().unwrap_or(""));
        }
    }

    if let Some(arr) = payload["in_flight"].as_array()
        && !arr.is_empty()
    {
        println!("\n## In flight");
        for e in arr {
            let note = e["note"].as_str().unwrap_or("");
            let extra = if note.is_empty() {
                String::new()
            } else {
                format!(" \u{2014} {note}")
            };
            println!(
                "- {}: {}{extra}",
                e["slice"].as_str().unwrap_or(""),
                e["status"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}

pub fn cmd_merge(args: &[String]) -> Result<i32> {
    if args.len() != 1 {
        return Err(HiveError::new(
            "usage: hive merge <slice>   (queen: fast-lane slices only)",
        ));
    }
    if matches!(
        env::var("HIVE_ROLE").ok().as_deref(),
        Some("worker" | "guard")
    ) {
        return Err(HiveError::new(
            "only the queen merges, and only fast-lane slices",
        ));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    let mut st = pr.load(&sid).unwrap_or_default();
    let Some(pr_val) = st.get("pr").cloned().filter(|v| !v.is_null()) else {
        return Err(HiveError::new(format!("{sid} has no PR")));
    };
    let pr_num_s = pr_str(Some(&pr_val)).unwrap_or_default();
    if pr_num_s.is_empty() {
        return Err(HiveError::new(format!("{sid} has no PR")));
    }
    let repo = pr.repo_slug()?;
    let info = pr_view(&repo, &pr_val);
    let problems = fast_lane_problems(&pr, &sid, &st, &info);
    if !problems.is_empty() {
        let joined = problems.join("; ");
        st.insert("fast".into(), Value::Bool(false));
        st.insert("fast_off".into(), Value::String(joined.clone()));
        pr.save(&sid, &mut st)?;
        println!(
            "{sid} needs the founder's sign-off: {joined}. Give the founder the full report."
        );
        return Ok(3);
    }

    let checks = info
        .get("statusCheckRollup")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let (_, running) = check_states(&checks);
    if !running.is_empty() {
        let sample: Vec<&str> = running.iter().take(3).map(|s| s.as_str()).collect();
        println!(
            "{sid}: CI is still running ({}). Run `hive merge {sid}` again once it is green.",
            sample.join(", ")
        );
        return Ok(4);
    }

    let mut oid = info
        .get("headRefOid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let wt = slice_worktree(&st);
    if let Some(ref cur_oid) = oid
        && wt.exists()
        && git(&["rev-parse", "HEAD"], Some(&wt), false).ok().as_deref() == Some(cur_oid.as_str())
    {
        let result = rebase_one(&pr, &sid, &st)?;
        pr.log(&format!("{sid}: rebase before merge: {result}"));
        if result != "clean" && result != "current" {
            rebase_trouble(&pr, &sid, result, "before its merge", true)?;
            let base = st.get("base").and_then(|v| v.as_str()).unwrap_or(&pr.base);
            let note = rebase_note(result).unwrap_or(result);
            return Err(HiveError::new(format!(
                "{sid} is behind {base} and {note}; not merged"
            )));
        }
        if result == "clean" {
            st = pr.load(&sid).unwrap_or(st);
            oid = st
                .get("pushed_sha")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if !checks.is_empty() {
                let base = st.get("base").and_then(|v| v.as_str()).unwrap_or(&pr.base);
                println!(
                    "{sid} was behind {base}: hive rebased it, the tests are green and it is \
                     pushed. CI runs again on #{pr_num_s}; run `hive merge {sid}` once it is green."
                );
                return Ok(4);
            }
        }
    }

    let mut merge_args = vec!["pr", "merge", &pr_num_s, "-R", &repo, "--squash"];
    if let Some(ref h) = oid {
        merge_args.push("--match-head-commit");
        merge_args.push(h);
    }
    let res = run_with_timeout("gh", &merge_args, None, None, None)
        .map_err(|e| HiveError::new(format!("gh pr merge failed: {e}")))?;
    if res.status_code != 0 {
        let err = if !res.stderr.trim().is_empty() {
            res.stderr.trim()
        } else {
            res.stdout.trim()
        };
        return Err(HiveError::new(format!(
            "the merge of #{pr_num_s} failed: {err}"
        )));
    }

    st.insert("status".into(), Value::String("merged".into()));
    st.insert("merged_at".into(), Value::String(now()));
    st.insert("merged_by".into(), Value::String("hive merge".into()));
    st.insert("after_merge".into(), Value::Bool(true));
    pr.save(&sid, &mut st)?;

    let files: Vec<String> = st
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    board_post(
        &pr,
        &sid,
        "merged",
        &format!("merged #{pr_num_s}"),
        Some(&files),
        true,
    )?;
    preview_stop(&pr, &sid)?;
    pr.log(&format!("{sid}: fast-lane merge of #{pr_num_s}"));
    let title = info.get("title").and_then(|v| v.as_str()).unwrap_or("");
    println!("Merged {sid} (#{pr_num_s}): {title}. Undo: hive revert {sid}");
    println!(
        "Next: hive cleanup {sid}, then spawn what waited for it. The watcher rebases the next PR to merge."
    );
    Ok(0)
}

pub fn cmd_revert(args: &[String]) -> Result<()> {
    if args.len() != 1 {
        return Err(HiveError::new("usage: hive revert <slice>"));
    }
    if matches!(
        env::var("HIVE_ROLE").ok().as_deref(),
        Some("worker" | "guard")
    ) {
        return Err(HiveError::new(
            "only the queen or the founder reverts a slice",
        ));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    let st = pr.load(&sid).unwrap_or_default();
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let Some(pr_val) = st.get("pr").filter(|v| !v.is_null()) else {
        return Err(HiveError::new(format!("{sid} is not merged")));
    };
    if status != "merged" && status != "cleaned" {
        return Err(HiveError::new(format!("{sid} is not merged")));
    }
    let pr_num_s = pr_str(Some(pr_val)).unwrap_or_default();
    let repo = pr.repo_slug()?;
    let info = pr_view(&repo, pr_val);
    let oid = info
        .get("mergeCommit")
        .and_then(|v| v.as_object())
        .and_then(|m| m.get("oid"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let Some(oid) = oid else {
        return Err(HiveError::new(format!(
            "cannot find the merge commit of #{pr_num_s}"
        )));
    };

    let base = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let branch = format!("{}revert-{sid}", pr.prefix);
    let wt = pr.wt_root.join(format!("revert-{sid}"));
    let wt_str = wt.to_string_lossy().into_owned();
    let origin_base = format!("origin/{base}");

    git(&["fetch", "-q", "origin", base], Some(&pr.main), true)?;
    git(
        &["worktree", "add", "-q", "-b", &branch, &wt_str, &origin_base],
        Some(&pr.main),
        true,
    )?;

    let res = (|| -> Result<String> {
        git(&["revert", "--no-commit", oid], Some(&wt), true)?;
        git(
            &["commit", "--allow-empty-message", "-m", ""],
            Some(&wt),
            true,
        )?;
        if hive_push(&wt, &branch, false)?.status_code != 0 {
            return Err(HiveError::new(format!("could not push {branch}")));
        }
        let title = format!("Revert {sid}");
        let body = format!("Reverts #{pr_num_s} ({sid}).");
        let out = run_with_timeout(
            "gh",
            &[
                "pr", "create", "-R", &repo, "--base", base, "--head", &branch, "--title", &title,
                "--body", &body,
            ],
            Some(&wt),
            None,
            None,
        )
        .map_err(|e| HiveError::new(format!("gh pr create failed: {e}")))?;
        if out.status_code != 0 {
            return Err(HiveError::new(format!(
                "gh pr create failed: {}",
                out.stderr.trim()
            )));
        }
        Ok(out.stdout.trim().to_string())
    })();

    let _ = git(
        &["worktree", "remove", "--force", &wt_str],
        Some(&pr.main),
        false,
    );

    let url = res?;
    pr.log(&format!("{sid}: revert PR {url}"));
    println!("Revert PR for {sid}: {url}. Merge it on GitHub to undo the slice.");
    Ok(())
}
