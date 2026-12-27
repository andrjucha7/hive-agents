use crate::config::{current_slice, Project};
use crate::hooks::has_ai_credit;
use crate::status::{findings_read, jsonl_read};
use crate::{now, parse_opts, run_with_timeout, slug, HiveError, Result};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::env;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

const SEVERITIES: &[&str] = &["H", "M", "L"];
const FINDING_STATUSES: &[&str] = &["fixed", "deferred", "dropped", "founder"];
const RULE_KINDS: &[&str] = &["check", "fitness", "idea"];
const BLOCKING: &[&str] = &["H", "M"];
const REASON_MAX: usize = 200;

pub fn rule_kind(rule: &str) -> &str {
    if let Some((kind, _)) = rule.split_once(':')
        && RULE_KINDS.contains(&kind)
    {
        return kind;
    }
    "path"
}

pub fn rule_path(rule: &str) -> &str {
    rule.split("::").next().unwrap_or(rule)
}

fn rule_problem(rule: &str) -> Option<String> {
    if rule.trim().is_empty() || rule.contains('\n') {
        return Some("a rule is one non-empty line".into());
    }
    let kind = rule_kind(rule);
    if kind != "path" {
        let rest = rule.split_once(':').map(|(_, r)| r).unwrap_or("");
        return if rest.trim().is_empty() {
            Some(format!("name the {kind} after `{kind}:`"))
        } else {
            None
        };
    }
    let p = rule_path(rule);
    if p.starts_with('/') || Path::new(p).components().any(|c| c == std::path::Component::ParentDir) {
        return Some(format!(
            "the rule path {p} must be relative to the repo root, inside the repo"
        ));
    }
    None
}

fn needs_rule(f: &Map<String, Value>) -> bool {
    let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
    let st = f.get("status").and_then(|v| v.as_str()).unwrap_or("");
    BLOCKING.contains(&sev) && st == "fixed"
}

fn has_non_empty(f: &Map<String, Value>, k: &str) -> bool {
    f.get(k)
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

fn missing_rule(f: &Map<String, Value>) -> bool {
    needs_rule(f) && !has_non_empty(f, "rule") && !has_non_empty(f, "reason")
}

pub fn finding_line(f: &Map<String, Value>) -> String {
    let id = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
    let st = f.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let issue = f.get("issue").and_then(|v| v.as_str()).unwrap_or("");
    let mut line = format!("- {id} \u{00b7} {sev} \u{00b7} {st} \u{00b7} {issue}");
    if let Some(r) = f.get("rule").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        line.push_str(&format!(" \u{00b7} rule: `{r}`"));
    } else if let Some(r) = f.get("reason").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        line.push_str(&format!(" \u{00b7} reason: {r}"));
    } else if missing_rule(f) {
        line.push_str(" \u{00b7} NO RULE OR REASON");
    }
    line
}

pub fn findings_problems(fs: &[Map<String, Value>], wt: &Path) -> Vec<String> {
    let mut p = Vec::new();
    for f in fs {
        if !needs_rule(f) {
            continue;
        }
        let id = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
        let rule = f.get("rule").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        if missing_rule(f) {
            p.push(format!(
                "{id} ({sev}, fixed) has no rule and no reason: hive finding {id} {sev} fixed \"<issue>\" \
                 --rule <path|check:|fitness:|idea:> or --reason \"<why no rule fits>\""
            ));
        } else if let Some(r) = rule
            && rule_kind(r) == "path"
        {
            let path = rule_path(r);
            let spec = format!("HEAD:{path}");
            let ok = wt.is_dir()
                && run_with_timeout("git", &["cat-file", "-e", &spec], Some(wt), None, None)
                    .map(|res| res.status_code == 0)
                    .unwrap_or(false);
            if !ok {
                p.push(format!(
                    "{id}: the rule path {path} is not committed on this branch (diff or repo)"
                ));
            }
        }
    }
    p
}

pub fn findings_section(fs: &[Map<String, Value>]) -> String {
    if fs.is_empty() {
        return String::new();
    }
    let mut lines = vec!["## Findings: rule or reason".to_string(), String::new()];
    for f in fs {
        lines.push(finding_line(f));
    }
    format!("{}\n", lines.join("\n"))
}

pub fn rules_log(pr: &Project, sid: &str, st: &Map<String, Value>, fs: &[Map<String, Value>]) {
    let f = pr.state_dir.join("rules.jsonl");
    let seen: HashSet<(String, String, Option<String>, Option<String>)> = jsonl_read(&f)
        .into_iter()
        .map(|e| {
            (
                e.get("slice").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                e.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                e.get("rule").and_then(|v| v.as_str()).map(|s| s.to_string()),
                e.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string()),
            )
        })
        .collect();

    let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&f) else {
        return;
    };
    for x in fs {
        if !needs_rule(x) {
            continue;
        }
        let id = x.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let rule = x.get("rule").and_then(|v| v.as_str()).map(|s| s.to_string());
        let reason = x.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string());
        if seen.contains(&(sid.to_string(), id.clone(), rule.clone(), reason.clone())) {
            continue;
        }
        let kind = match &rule {
            Some(r) if !r.is_empty() => rule_kind(r),
            _ => "reason",
        };
        let mut e = Map::new();
        e.insert("at".into(), Value::String(now()));
        e.insert("slice".into(), Value::String(sid.to_string()));
        e.insert("pr".into(), st.get("pr").cloned().unwrap_or(Value::Null));
        e.insert("id".into(), Value::String(id));
        e.insert(
            "severity".into(),
            x.get("severity").cloned().unwrap_or(Value::Null),
        );
        e.insert(
            "issue".into(),
            Value::String(x.get("issue").and_then(|v| v.as_str()).unwrap_or("").into()),
        );
        e.insert("kind".into(), Value::String(kind.to_string()));
        if let Some(r) = rule.filter(|s| !s.is_empty()) {
            e.insert("rule".into(), Value::String(r));
        } else if let Some(r) = reason {
            e.insert("reason".into(), Value::String(r));
        }
        let _ = writeln!(fh, "{}", serde_json::to_string(&Value::Object(e)).unwrap());
    }
}

pub fn cmd_finding(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("rule", true), ("reason", true), ("slice", true)])?;
    let usage = "usage: hive finding <id> <H|M|L> <fixed|deferred|dropped|founder> \"<issue>\" \
                 [--rule <path|check:name|fitness:name|idea:slice>] [--reason \"<one line>\"]";
    if env::var("HIVE_ROLE").ok().as_deref() == Some("worker") {
        return Err(HiveError::new(
            "the guard records review findings, not the worker",
        ));
    }
    if o.positionals.len() != 4 {
        return Err(HiveError::new(usage));
    }
    let fid = o.positionals[0].trim();
    let sev = o.positionals[1].to_uppercase();
    let status = o.positionals[2].to_lowercase();
    let issue = o.positionals[3].trim();

    static FID_RE: OnceLock<Regex> = OnceLock::new();
    let fid_re = FID_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9._-]{1,32}$").unwrap());
    if fid.is_empty() || !fid_re.is_match(fid) {
        return Err(HiveError::new(
            "a finding ID is 1-32 letters, digits, dots, dashes or underscores (F1, H2, ...)",
        ));
    }
    if !SEVERITIES.contains(&sev.as_str()) {
        return Err(HiveError::new(format!(
            "severity is one of {}\n{usage}",
            SEVERITIES.join(", ")
        )));
    }
    if !FINDING_STATUSES.contains(&status.as_str()) {
        return Err(HiveError::new(format!(
            "status is one of {}\n{usage}",
            FINDING_STATUSES.join(", ")
        )));
    }
    if issue.is_empty() || issue.contains('\n') {
        return Err(HiveError::new("the issue is one non-empty line"));
    }
    let rule_opt = o.value("rule").map(|s| s.trim().to_string());
    let reason_opt = o.value("reason").map(|s| s.trim().to_string());
    if rule_opt.is_some() && reason_opt.is_some() {
        return Err(HiveError::new("give a rule or a reason, not both"));
    }
    if let Some(ref r) = rule_opt
        && let Some(why) = rule_problem(r)
    {
        return Err(HiveError::new(why));
    }
    if let Some(ref r) = reason_opt
        && (r.is_empty() || r.contains('\n') || r.chars().count() > REASON_MAX)
    {
        return Err(HiveError::new(format!(
            "a reason is one line of {REASON_MAX} characters or fewer: why no test, lint, fitness check or hook fits"
        )));
    }
    if has_ai_credit(issue)
        || rule_opt.as_deref().is_some_and(has_ai_credit)
        || reason_opt.as_deref().is_some_and(has_ai_credit)
    {
        return Err(HiveError::new(
            "remove the AI signature from the finding; its text goes into the PR body",
        ));
    }

    let pr = Project::find()?;
    let sid = if let Some(s) = o.value("slice") {
        let sl = slug(s.trim());
        if env::var("HIVE_ROLE").ok().as_deref() == Some("guard")
            && Some(sl.as_str()) != env::var("HIVE_SLICE").ok().as_deref()
        {
            return Err(HiveError::new(
                "a guard records findings only for its own slice",
            ));
        }
        if pr.load(&sl).is_none() {
            return Err(HiveError::new(format!("unknown slice {sl}")));
        }
        sl
    } else {
        current_slice(&pr)?.0
    };

    let mut e = Map::new();
    e.insert("at".into(), Value::String(now()));
    e.insert("id".into(), Value::String(fid.to_string()));
    e.insert("severity".into(), Value::String(sev));
    e.insert("status".into(), Value::String(status));
    e.insert("issue".into(), Value::String(issue.to_string()));
    if let Some(r) = rule_opt {
        e.insert("rule".into(), Value::String(r));
    }
    if let Some(r) = reason_opt {
        e.insert("reason".into(), Value::String(r));
    }

    let fpath = pr.slice_dir(&sid)?.join("findings.jsonl");
    let mut fh = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&fpath)
        .map_err(|err| HiveError::new(format!("cannot open {}: {err}", fpath.display())))?;
    writeln!(fh, "{}", serde_json::to_string(&Value::Object(e.clone())).unwrap())
        .map_err(|err| HiveError::new(format!("cannot write {}: {err}", fpath.display())))?;

    let mut msg = finding_line(&e);
    if missing_rule(&e) {
        msg.push_str("\nhive done refuses until it has --rule or --reason");
    }
    println!("{msg}");
    Ok(())
}

pub fn cmd_findings(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("json", false)])?;
    let pr = Project::find()?;
    let sid = if let Some(p) = o.positionals.first() {
        slug(p)
    } else {
        current_slice(&pr)?.0
    };
    let fs = findings_read(&pr, &sid);
    if o.flag("json") {
        let arr: Vec<Value> = fs.into_iter().map(Value::Object).collect();
        println!("{}", serde_json::to_string_pretty(&arr).unwrap());
        return Ok(());
    }
    if fs.is_empty() {
        println!("no findings recorded for {sid}");
    } else {
        for f in &fs {
            println!("{}", finding_line(f));
        }
    }
    Ok(())
}

pub fn cmd_rules(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("json", false)])?;
    let pr = Project::find()?;
    let mut order: Vec<(String, String)> = Vec::new();
    let mut latest: std::collections::HashMap<(String, String), Map<String, Value>> =
        std::collections::HashMap::new();
    for e in jsonl_read(&pr.state_dir.join("rules.jsonl")) {
        let key = (
            e.get("slice").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            e.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        );
        order.retain(|k| k != &key);
        order.push(key.clone());
        latest.insert(key, e);
    }

    type RuleGroupMap = std::collections::HashMap<(bool, String), (String, Vec<Map<String, Value>>)>;
    let mut group_order: Vec<(bool, String)> = Vec::new();
    let mut groups: RuleGroupMap = std::collections::HashMap::new();

    for key in order.into_iter().rev() {
        let Some(e) = latest.remove(&key) else {
            continue;
        };
        let rule = e
            .get("rule")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let name = match rule {
            Some(r) => {
                if rule_kind(r) == "path" {
                    rule_path(r).to_string()
                } else {
                    r.to_string()
                }
            }
            None => "reason".to_string(),
        };
        let kind = e
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("reason")
            .to_string();
        let gkey = (rule.is_some(), name.clone());
        if !groups.contains_key(&gkey) {
            group_order.push(gkey.clone());
            groups.insert(gkey.clone(), (kind, Vec::new()));
        }
        groups.get_mut(&gkey).unwrap().1.push(e);
    }

    let out: Vec<Value> = group_order
        .into_iter()
        .map(|gkey| {
            let (kind, entries) = groups.remove(&gkey).unwrap();
            let count = entries.len();
            json!({
                "rule": gkey.1,
                "kind": kind,
                "entries": entries.into_iter().map(Value::Object).collect::<Vec<_>>(),
                "count": count,
            })
        })
        .collect();

    if o.flag("json") {
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        return Ok(());
    }
    if out.is_empty() {
        println!("no rules or reasons recorded yet");
        return Ok(());
    }
    for g in &out {
        println!(
            "{} ({}\u{00d7}, {})",
            g["rule"].as_str().unwrap_or(""),
            g["count"].as_u64().unwrap_or(0),
            g["kind"].as_str().unwrap_or("")
        );
        if let Some(entries) = g["entries"].as_array() {
            for e in entries {
                let at = e.get("at").and_then(|v| v.as_str()).unwrap_or("?");
                let slice = e.get("slice").and_then(|v| v.as_str()).unwrap_or("");
                let pr_disp = match e.get("pr") {
                    Some(Value::Number(n)) => n.to_string(),
                    Some(Value::String(s)) if !s.is_empty() => s.clone(),
                    _ => "-".to_string(),
                };
                let id = e.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let sev = e.get("severity").and_then(|v| v.as_str()).unwrap_or("");
                let issue = e.get("issue").and_then(|v| v.as_str()).unwrap_or("");
                let tail = match e.get("reason").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    Some(r) => format!(" \u{2014} {r}"),
                    None => String::new(),
                };
                println!("  {at} {slice} #{pr_disp} {id} {sev}: {issue}{tail}");
            }
        }
    }
    Ok(())
}
