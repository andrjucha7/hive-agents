use crate::config::{current_slice, slice_worktree, Project};
use crate::findings::{finding_line, findings_problems, findings_section, rules_log};
use crate::hooks::{commit_msg_problem, fingerprint, refuse_ai_signature, run_tests, EMPTY_COMMIT};
use crate::size::{body_with_size, check_size, is_oversize, size_cell};
use crate::status::{findings_counts, findings_read};
use crate::{git, hive_push, matches, notify_queen, now, parse_opts, run_with_timeout, slug, HiveError, Result};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

pub fn record_check_status(pr: &Project, sid: &str, sha: &str, test: &str) {
    let ctx = pr.cfg["commands"]["check_status"]
        .as_str()
        .unwrap_or("")
        .trim();
    if ctx.is_empty() {
        return;
    }
    let Ok(repo) = pr.repo_slug() else {
        return;
    };
    if repo.is_empty() {
        return;
    }
    let short: String = sha.chars().take(8).collect();
    let desc: String = format!("hive ran `{test}` green on {short}")
        .chars()
        .take(140)
        .collect();
    let endpoint = format!("repos/{repo}/statuses/{sha}");
    let ctx_arg = format!("context={ctx}");
    let desc_arg = format!("description={desc}");

    let res = run_with_timeout(
        "gh",
        &[
            "api",
            "-X",
            "POST",
            &endpoint,
            "-f",
            "state=success",
            "-f",
            &ctx_arg,
            "-f",
            &desc_arg,
        ],
        None,
        None,
        Some(Duration::from_secs(30)),
    );
    match res {
        Ok(r) if r.status_code == 0 => {
            pr.log(&format!("{sid}: recorded {ctx} status on {short}"));
        }
        Ok(r) => {
            let msg = if !r.stderr.trim().is_empty() {
                r.stderr.trim()
            } else {
                r.stdout.trim()
            };
            pr.log(&format!(
                "{sid}: could not record {ctx} status on {short}: {msg}"
            ));
            eprintln!("note: could not record {ctx} commit status on {short}: {msg}");
        }
        Err(e) => {
            pr.log(&format!(
                "{sid}: could not record {ctx} status on {short}: {e}"
            ));
            eprintln!("note: could not record {ctx} commit status on {short}: {e}");
        }
    }
}

pub fn gate(
    pr: &Project,
    sid: &str,
    st: &mut Map<String, Value>,
    push: bool,
) -> Result<()> {
    let wt = slice_worktree(st);
    if !wt.exists() {
        let wt_disp = st
            .get("worktree")
            .and_then(|v| v.as_str())
            .unwrap_or("None");
        return Err(HiveError::new(format!(
            "{sid} has no worktree ({wt_disp}); hive runs the gate in the slice's worktree"
        )));
    }
    let dirty = git(&["status", "--porcelain"], Some(&wt), false)?;
    if !dirty.is_empty() {
        return Err(HiveError::new(format!(
            "there are uncommitted changes or untracked files:\n{dirty}\n\
             commit them (git add <paths>; {EMPTY_COMMIT}), add them to .gitignore or remove them, then run `hive done` again"
        )));
    }
    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base)
        .to_string();
    let base = format!("origin/{base_branch}");
    let branch = st
        .get("branch")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let ahead = git(&["rev-list", "--count", &format!("{base}..HEAD")], Some(&wt), false)?;
    if ahead.is_empty() || ahead == "0" {
        return Err(HiveError::new(format!(
            "nothing is committed on {branch} beyond {base}; commit your work, then run `hive done` again"
        )));
    }
    let log_out = run_with_timeout(
        "git",
        &["log", "--format=%B%x00", &format!("{base}..HEAD")],
        Some(&wt),
        None,
        None,
    )
    .map_err(|e| HiveError::new(format!("git log failed: {e}")))?;
    for msg in log_out.stdout.split('\0') {
        if let Some(why) = commit_msg_problem(msg) {
            return Err(HiveError::new(format!(
                "{why}\nReword the commits since {base} with empty messages, then run `hive done` again"
            )));
        }
    }

    check_size(pr, sid, st, &wt)?;

    let sha = git(&["rev-parse", "HEAD"], Some(&wt), true)?;
    let fp = fingerprint(&wt)?;
    let test = pr.cfg["commands"]["test"].as_str().unwrap_or("").to_string();
    if !test.is_empty() && st.get("green_fp").and_then(|v| v.as_str()) == Some(fp.as_str()) {
        println!("`{test}` was green on exactly this state already");
    } else if !test.is_empty() {
        let (code, out, took) = run_tests(pr, sid, st, &wt)?;
        *st = pr.load(sid).unwrap_or_else(|| st.clone());
        if code != 0 {
            st.insert(
                "last_test".into(),
                Value::String(format!("FAIL {} ({took}s, exit {code})", now())),
            );
            pr.save(sid, st)?;
            let lines: Vec<&str> = out.trim().lines().collect();
            let tail = lines[lines.len().saturating_sub(60)..].join("\n");
            let log_path = pr.slice_dir(sid)?.join("test.log");
            return Err(HiveError::new(format!(
                "`{test}` is red (exit {code}); {sid} is not done. Fix it, then run `hive done` again \
                 (`hive ask` if you are stuck). Full log: {}\n\n{tail}",
                log_path.display()
            )));
        }
        if fingerprint(&wt)? != fp {
            return Err(HiveError::new(
                "the worktree changed while the tests ran; commit what changed (or remove it), then run `hive done` again",
            ));
        }
        st.insert("green_fp".into(), Value::String(fp));
        st.insert("red_stops".into(), Value::Number(0.into()));
        st.insert(
            "last_test".into(),
            Value::String(format!("pass {} ({took}s)", now())),
        );
    } else {
        let action = if push {
            "pushes without a test run"
        } else {
            "skips the test run"
        };
        println!("note: the project has no [commands] test, so hive {action}");
    }
    st.insert("tested_sha".into(), Value::String(sha.clone()));
    pr.save(sid, st)?;
    if push {
        let res = hive_push(&wt, &format!("{sha}:refs/heads/{branch}"), true)?;
        if res.status_code != 0 {
            let err = if !res.stderr.trim().is_empty() {
                res.stderr.trim()
            } else {
                res.stdout.trim()
            };
            return Err(HiveError::new(format!(
                "hive could not push {branch}: {err}"
            )));
        }
        st.insert("pushed_sha".into(), Value::String(sha.clone()));
        pr.save(sid, st)?;
        if !test.is_empty() {
            record_check_status(pr, sid, &sha, &test);
        }
    }
    Ok(())
}

fn slice_title(pr: &Project, sid: &str) -> String {
    if let Ok(sd) = pr.slice_dir(sid) {
        let brief = sd.join("brief.md");
        if let Ok(text) = fs::read_to_string(&brief) {
            for line in text.lines() {
                let trimmed = line.trim_matches(|c| c == '#' || c == ' ' || c == '\t');
                if !trimmed.is_empty() {
                    return trimmed.chars().take(120).collect();
                }
            }
        }
    }
    sid.to_string()
}

pub fn open_or_update_pr(
    pr: &Project,
    sid: &str,
    st: &mut Map<String, Value>,
    body: &str,
    edit: bool,
    title: Option<&str>,
) -> Result<()> {
    let repo = pr.repo_slug()?;
    let branch = st
        .get("branch")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if let Some(pr_val) = st.get("pr").filter(|v| !v.is_null()) {
        let pr_str = match pr_val {
            Value::Number(n) => n.to_string(),
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => String::new(),
        };
        if !pr_str.is_empty() {
            if edit {
                let res = run_with_timeout(
                    "gh",
                    &["pr", "edit", &pr_str, "-R", &repo, "--body-file", body],
                    None,
                    None,
                    None,
                )
                .map_err(|e| HiveError::new(format!("gh pr edit failed: {e}")))?;
                if res.status_code != 0 {
                    let err = if !res.stderr.trim().is_empty() {
                        res.stderr.trim()
                    } else {
                        res.stdout.trim()
                    };
                    return Err(HiveError::new(format!(
                        "hive pushed {branch} but could not update PR #{pr_str}: {err}"
                    )));
                }
            }
            return Ok(());
        }
    }

    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base)
        .to_string();
    let pr_title = title
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| slice_title(pr, sid));

    let res = run_with_timeout(
        "gh",
        &[
            "pr",
            "create",
            "-R",
            &repo,
            "--base",
            &base_branch,
            "--head",
            &branch,
            "--title",
            &pr_title,
            "--body-file",
            body,
        ],
        None,
        None,
        None,
    )
    .map_err(|e| HiveError::new(format!("gh pr create failed: {e}")))?;
    if res.status_code != 0 {
        let err = if !res.stderr.trim().is_empty() {
            res.stderr.trim()
        } else {
            res.stdout.trim()
        };
        return Err(HiveError::new(format!(
            "hive pushed {branch} but could not open its PR: {err}"
        )));
    }
    let url = res
        .stdout
        .trim()
        .lines()
        .last()
        .unwrap_or("")
        .to_string();
    static PULL_RE: OnceLock<Regex> = OnceLock::new();
    let re = PULL_RE.get_or_init(|| Regex::new(r"/pull/(\d+)").unwrap());
    if let Some(caps) = re.captures(&url)
        && let Ok(num) = caps[1].parse::<i64>()
    {
        st.insert("pr".into(), Value::Number(num.into()));
    } else {
        st.insert("pr".into(), Value::String(url.clone()));
    }
    pr.log(&format!("{sid}: opened PR {url}"));
    Ok(())
}

pub fn pr_view(repo: &str, number: &Value) -> Map<String, Value> {
    let num_str = match number {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return Map::new(),
    };
    let fields = "number,url,title,state,mergedAt,isDraft,additions,deletions,changedFiles,files,\
                  statusCheckRollup,headRefName,headRefOid,mergeable,mergeCommit";
    let Ok(res) = run_with_timeout(
        "gh",
        &["pr", "view", &num_str, "-R", repo, "--json", fields],
        None,
        None,
        None,
    ) else {
        return Map::new();
    };
    if res.status_code != 0 {
        return Map::new();
    }
    serde_json::from_str::<Value>(&res.stdout)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn cmd_done(args: &[String]) -> Result<()> {
    let o = parse_opts(
        args,
        &[
            ("summary", true),
            ("report", true),
            ("red", false),
            ("open-hm", true),
            ("rebased", false),
            ("title", true),
        ],
    )?;
    if !o.positionals.is_empty() {
        return Err(HiveError::new(format!(
            "unknown argument(s) for hive done: {}",
            o.positionals.join(" ")
        )));
    }
    let pr = Project::find()?;
    let (sid, mut st) = current_slice(&pr)?;
    let sd = pr.slice_dir(&sid)?;
    let guard = st.get("role").and_then(|v| v.as_str()) == Some("guard");
    let role_disp = st
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("None")
        .to_string();

    if o.flag("rebased") {
        if !guard {
            return Err(HiveError::new("--rebased is for a guard that fixed a rebase"));
        }
        let problems = findings_problems(&findings_read(&pr, &sid), &slice_worktree(&st));
        if !problems.is_empty() {
            return Err(HiveError::new(format!(
                "after the rebase a finding's rule is gone; restore it or record the finding again:\n  {}",
                problems.join("\n  ")
            )));
        }
        gate(&pr, &sid, &mut st, true)?;
        st.remove("rebase");
        st.remove("rebase_at_merge");
        let has_pr = st.get("pr").is_some_and(|v| !v.is_null());
        let new_status = if has_pr { "pr-open" } else { "reviewed" };
        st.insert("status".into(), Value::String(new_status.into()));
        st.insert("done_at".into(), Value::String(now()));
        pr.save(&sid, &mut st)?;
        notify_queen(
            &pr,
            &format!("[hive] {sid}: rebased on main and green again (guard finished)"),
        );
        let branch = st.get("branch").and_then(|v| v.as_str()).unwrap_or("");
        println!("{sid} is {new_status}; hive pushed {branch}. End your turn now");
        return Ok(());
    }

    if sd.join("question.md").exists() && !guard && !o.flag("red") {
        println!("note: a question is still open; the queen relays it before the guard starts");
    }

    let findings = if guard {
        findings_read(&pr, &sid)
    } else {
        Vec::new()
    };

    if guard
        && (o.value("report").is_none()
            || o.value("summary").is_none()
            || (o.value("open-hm").is_none() && findings.is_empty()))
    {
        return Err(HiveError::new(
            "the guard finishes with --summary <short report> --report <full PR body> --open-hm <number of H \
             and M findings not fixed> (hive tests, pushes and opens or updates the PR); with findings \
             recorded by `hive finding`, hive counts --open-hm itself",
        ));
    }

    let mut open_hm_val: Option<i64> = None;
    if let Some(oh) = o.value("open-hm") {
        if oh.is_empty() || !oh.chars().all(|c| c.is_ascii_digit()) {
            return Err(HiveError::new(
                "--open-hm is a number: the H and M findings that are not fixed",
            ));
        }
        open_hm_val = oh.parse::<i64>().ok();
    }

    if !findings.is_empty() {
        let counted = findings_counts(&findings)["open_hm"].as_i64().unwrap_or(0);
        if let Some(given) = open_hm_val
            && given != counted
        {
            return Err(HiveError::new(format!(
                "--open-hm {given} does not match the findings: {counted} H/M are deferred or for \
                 the founder (`hive findings`). Record every finding, or drop --open-hm"
            )));
        }
        open_hm_val = Some(counted);
        let problems = findings_problems(&findings, &slice_worktree(&st));
        if !problems.is_empty() {
            return Err(HiveError::new(format!(
                "every fixed H or M finding needs a rule (a test, lint, fitness check or hook that catches it \
                 next time) or a one-line reason why no rule fits:\n  {}",
                problems.join("\n  ")
            )));
        }
    }

    if !guard && o.flag("red") {
        st.insert("status".into(), Value::String("red".into()));
        st.insert("done_at".into(), Value::String(now()));
        pr.save(&sid, &mut st)?;
        notify_queen(
            &pr,
            &format!("[hive] {sid}: red ({role_disp} finished)"),
        );
        println!("{sid} is red; end your turn now");
        return Ok(());
    }

    if !guard && o.value("summary").is_none() {
        return Err(HiveError::new(
            "the worker finishes with --summary <file>: What you can do now, Try it, What you can't click",
        ));
    }

    let summary_path = o.value("summary").unwrap();
    let mut texts = vec![summary_path];
    if guard {
        texts.push(o.value("report").unwrap());
    }
    for &f in &texts {
        if !Path::new(f).is_file() {
            return Err(HiveError::new(format!("no such file: {f}")));
        }
    }
    refuse_ai_signature(&texts)?;

    if guard {
        let report_path = o.value("report").unwrap();
        let report = fs::read_to_string(report_path)
            .map_err(|e| HiveError::new(format!("cannot read {report_path}: {e}")))?;
        let section = findings_section(&findings);
        let pr_body = sd.join("pr-body.md");
        let body_text = if section.is_empty() {
            report.clone()
        } else {
            format!("{}\n\n{section}", report.trim_end_matches('\n'))
        };
        fs::write(&pr_body, &body_text)
            .map_err(|e| HiveError::new(format!("cannot write pr-body.md: {e}")))?;
        let pr_body_str = pr_body.to_string_lossy().into_owned();
        refuse_ai_signature(&[pr_body_str.as_str()])?;
        gate(&pr, &sid, &mut st, true)?;
        let body_file = body_with_size(&pr, &sid, &st, &pr_body_str)?;
        open_or_update_pr(&pr, &sid, &mut st, &body_file, true, o.value("title"))?;
        let summary_txt = fs::read_to_string(summary_path)
            .map_err(|e| HiveError::new(format!("cannot read {summary_path}: {e}")))?;
        fs::write(sd.join("summary.md"), summary_txt)
            .map_err(|e| HiveError::new(format!("cannot write summary.md: {e}")))?;
        fs::write(sd.join("report.md"), report)
            .map_err(|e| HiveError::new(format!("cannot write report.md: {e}")))?;
        st.insert("open_hm".into(), Value::Number(open_hm_val.unwrap_or(0).into()));
        rules_log(&pr, &sid, &st, &findings);
        st.insert("status".into(), Value::String("pr-open".into()));
        st.insert("done_at".into(), Value::String(now()));
        pr.save(&sid, &mut st)?;
        let pr_disp = match st.get("pr") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => "None".into(),
        };
        notify_queen(
            &pr,
            &format!("[hive] {sid}: pr-open ({role_disp} finished, PR #{pr_disp})"),
        );
        let branch = st.get("branch").and_then(|v| v.as_str()).unwrap_or("");
        println!("{sid} is pr-open; hive pushed {branch} (PR #{pr_disp}). End your turn now");
    } else {
        gate(&pr, &sid, &mut st, false)?;
        let summary_txt = fs::read_to_string(summary_path)
            .map_err(|e| HiveError::new(format!("cannot read {summary_path}: {e}")))?;
        fs::write(sd.join("summary.md"), summary_txt)
            .map_err(|e| HiveError::new(format!("cannot write summary.md: {e}")))?;
        st.insert("status".into(), Value::String("built".into()));
        st.remove("bugs_open");
        st.insert("done_at".into(), Value::String(now()));
        pr.save(&sid, &mut st)?;
        notify_queen(
            &pr,
            &format!("[hive] {sid}: built, not pushed ({role_disp} finished)"),
        );
        println!("{sid} is built (not pushed); end your turn now");
    }
    Ok(())
}

pub fn cmd_report(args: &[String]) -> Result<()> {
    if args.len() != 1 {
        return Err(HiveError::new("usage: hive report <slice>"));
    }
    let pr = Project::find()?;
    let sid = slug(&args[0]);
    let Some(st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    let sd = pr.slice_dir(&sid)?;
    let branch = st.get("branch").and_then(|v| v.as_str()).unwrap_or("None");
    let base = st.get("base").and_then(|v| v.as_str()).unwrap_or("None");
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("None");
    let mut out = vec![
        format!("# {sid}"),
        format!("- branch: {branch} (base {base})"),
        format!("- status: {status}"),
    ];

    let info = if let Some(pr_val) = st.get("pr").filter(|v| !v.is_null())
        && let Ok(repo) = pr.repo_slug()
    {
        pr_view(&repo, pr_val)
    } else {
        Map::new()
    };

    let mut files: Vec<String> = info
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("path").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    if files.is_empty()
        && let Some(wt) = st.get("worktree").and_then(|v| v.as_str())
        && Path::new(wt).exists()
    {
        let diff = git(
            &["diff", "--name-only", &format!("origin/{base}...HEAD")],
            Some(Path::new(wt)),
            false,
        )?;
        files = diff.split_whitespace().map(|s| s.to_string()).collect();
    }

    if !info.is_empty() {
        let checks = info
            .get("statusCheckRollup")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let bad: Vec<String> = checks
            .iter()
            .filter_map(|c| {
                let val = c
                    .get("conclusion")
                    .and_then(|v| v.as_str())
                    .or_else(|| c.get("state").and_then(|v| v.as_str()));
                if let Some(v) = val
                    && !matches!(v, "SUCCESS" | "NEUTRAL" | "SKIPPED")
                {
                    return c.get("name").and_then(|n| n.as_str()).map(|s| s.to_string());
                }
                None
            })
            .collect();
        let pending: Vec<String> = checks
            .iter()
            .filter_map(|c| {
                let st_v = c.get("status").and_then(|v| v.as_str());
                if let Some(v) = st_v
                    && v != "COMPLETED"
                {
                    return c.get("name").and_then(|n| n.as_str()).map(|s| s.to_string());
                }
                None
            })
            .collect();
        let url = info.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let state = info.get("state").and_then(|v| v.as_str()).unwrap_or("");
        let draft = if info.get("isDraft").and_then(|v| v.as_bool()).unwrap_or(false) {
            ", draft"
        } else {
            ""
        };
        let cf = info.get("changedFiles").and_then(|v| v.as_i64()).unwrap_or(0);
        let add = info.get("additions").and_then(|v| v.as_i64()).unwrap_or(0);
        let del = info.get("deletions").and_then(|v| v.as_i64()).unwrap_or(0);
        let bad_s = if bad.is_empty() {
            "none".to_string()
        } else {
            bad.join(", ")
        };
        let pend_s = if pending.is_empty() {
            "none".to_string()
        } else {
            pending.join(", ")
        };
        out.push(format!("- PR: {url} ({state}{draft})"));
        out.push(format!("- size: {cf} files, +{add} \u{2212}{del}"));
        out.push(format!(
            "- CI: {} checks; failing: {bad_s}; running: {pend_s}",
            checks.len()
        ));
    }

    let hr_pats: Vec<String> = pr.cfg["review"]["high_risk"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let risky = matches(&files, &hr_pats);
    out.push(format!(
        "- high-risk paths (your review required): {}",
        if risky.is_empty() {
            "none".to_string()
        } else {
            risky.join(", ")
        }
    ));

    if st.get("fast").is_some_and(|v| !v.is_null())
        || st.get("fast_off").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty())
    {
        let merge_str = if st.get("fast").and_then(|v| v.as_bool()) == Some(true) {
            "fast lane (the queen merges after hive's checks)".to_string()
        } else {
            match st.get("fast_off").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                Some(off) => format!("your sign-off ({off})"),
                None => "your sign-off".to_string(),
            }
        };
        out.push(format!("- merge: {merge_str}"));
    }

    if let Some(ohm) = st.get("open_hm") {
        let rev = st
            .get("reviewed_by")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        out.push(format!("- open H/M findings: {ohm} \u{00b7} reviewed by {rev}"));
    }

    if let Some(Value::Object(sz)) = st.get("size") {
        let mut sz_with = sz.clone();
        sz_with.insert("oversize".into(), Value::Bool(is_oversize(&st)));
        let soft = sz.get("soft").and_then(|v| v.as_i64()).unwrap_or(400);
        let hard = sz.get("hard").and_then(|v| v.as_i64()).unwrap_or(800);
        out.push(format!(
            "- counted size: {} changed lines (soft {soft}, hard {hard}; tests, lockfiles, generated files not counted)",
            size_cell(Some(&Value::Object(sz_with)))
        ));
    }

    let fs_list = findings_read(&pr, &sid);
    if !fs_list.is_empty() {
        out.push("- findings (rule or reason for each fixed H/M):".into());
        for f in &fs_list {
            out.push(format!("  {}", finding_line(f)));
        }
    }

    let last_test = st
        .get("last_test")
        .and_then(|v| v.as_str())
        .unwrap_or("never");
    out.push(format!("- last local test run: {last_test}"));

    if let Some(Value::Object(pv)) = st.get("preview") {
        let url = pv.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let slot = pv.get("slot").and_then(|v| v.as_str()).unwrap_or("");
        out.push(format!("- preview: {url} (slot {slot})"));
    } else {
        out.push("- preview: not running".into());
    }

    if let Some(bugs) = st.get("bugs").and_then(|v| v.as_i64()).filter(|&n| n > 0) {
        let state = if st.get("bugs_open").and_then(|v| v.as_bool()).unwrap_or(false) {
            "open"
        } else {
            "fixed, check again"
        };
        out.push(format!("- bugs you reported: {bugs} ({state})"));
    }

    if st.get("question").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()) {
        out.push(format!("- OPEN QUESTION: {}", sd.join("question.md").display()));
    }

    let sum_path = sd.join("summary.md");
    if sum_path.exists() {
        out.push(String::new());
        out.push(fs::read_to_string(&sum_path).unwrap_or_default().trim().to_string());
    }

    let rep_path = sd.join("report.md");
    if rep_path.exists() {
        let where_s = if st.get("pr").is_some_and(|v| !v.is_null()) {
            "the PR description".to_string()
        } else {
            rep_path.display().to_string()
        };
        out.push(String::new());
        out.push(format!(
            "Full report with screenshots: {where_s} (copy at {})",
            rep_path.display()
        ));
    }

    let ans_path = sd.join("answers.md");
    if ans_path.exists() {
        out.push(String::new());
        out.push("## Decisions taken during the slice".into());
        out.push(String::new());
        out.push(fs::read_to_string(&ans_path).unwrap_or_default().trim().to_string());
    }

    println!("{}", out.join("\n"));
    Ok(())
}
