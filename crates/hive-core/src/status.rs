use crate::config::{Project, FINISHED};
use crate::size::{is_oversize, size_cell, slice_size};
use crate::{now, queen_gone_msg, run_with_timeout, ts_age, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

const RUN_FIELDS: &str =
    "conclusion,headSha,workflowName,status,url,databaseId,event,createdAt";
const OWN_EVENTS: &[&str] = &["push", "schedule", "workflow_dispatch", "merge_group"];
const CI_RED: &[&str] = &["failure", "timed_out", "startup_failure"];
const QUEEN_RESTART_WINDOW: f64 = 15.0 * 60.0;
const SEVERITIES: &[&str] = &["H", "M", "L"];
const BLOCKING: &[&str] = &["H", "M"];
const OPEN_STATUSES: &[&str] = &["deferred", "founder"];

pub fn live_terminals() -> HashMap<String, Value> {
    let Ok(res) = run_with_timeout("hc", &["ls", "--json"], None, None, None) else {
        return HashMap::new();
    };
    if res.status_code != 0 {
        return HashMap::new();
    }
    let Ok(data) = serde_json::from_str::<Value>(if res.stdout.trim().is_empty() {
        "{}"
    } else {
        &res.stdout
    }) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(arr) = data.get("terminals").and_then(|v| v.as_array()) {
        for t in arr {
            if let Some(addr) = t.get("address").and_then(|v| v.as_str()) {
                out.insert(addr.to_string(), t.clone());
            }
        }
    }
    out
}

pub fn quota_remaining() -> Option<i64> {
    let res = run_with_timeout(
        "quota-axi",
        &["--provider", "claude", "--json", "--max-age", "5m"],
        None,
        None,
        None,
    )
    .ok()?;
    if res.status_code != 0 {
        return None;
    }
    let data: Value = serde_json::from_str(&res.stdout).ok()?;
    let prov = data
        .get("providers")?
        .as_array()?
        .iter()
        .find(|p| p.get("provider").and_then(|v| v.as_str()) == Some("claude"))?;
    let eff = prov
        .get("quotaSemantics")?
        .get("effectiveAvailability")?
        .as_array()?;
    let mut min_val: Option<f64> = None;
    for e in eff {
        if e.get("scope").and_then(|v| v.as_str()) == Some("all_models")
            && let Some(v) = e.get("effectivePercentRemaining").and_then(|v| v.as_f64())
        {
            min_val = Some(match min_val {
                Some(cur) => cur.min(v),
                None => v,
            });
        }
    }
    min_val.map(|v| v as i64)
}

pub(crate) fn gh_json(args: &[&str]) -> Option<Value> {
    let res = run_with_timeout("gh", args, None, None, Some(Duration::from_secs(30))).ok()?;
    if res.timed_out || res.status_code != 0 {
        return None;
    }
    serde_json::from_str(&res.stdout).ok()
}

pub(crate) fn gh_text(v: Option<&Value>, cap: usize) -> String {
    let raw = match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let cleaned: String = raw
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0x1f || (0x7f..=0x9f).contains(&code) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(cap).collect()
}

fn own_runs(val: Option<Value>) -> Option<Vec<Map<String, Value>>> {
    let arr = val?.as_array()?.clone();
    let mut out = Vec::new();
    for item in arr {
        if let Value::Object(mut obj) = item {
            let ev = obj.get("event").and_then(|v| v.as_str()).unwrap_or("");
            if OWN_EVENTS.contains(&ev) {
                let wf = gh_text(obj.get("workflowName"), 120);
                let url = gh_text(obj.get("url"), 200);
                obj.insert("workflowName".into(), Value::String(wf));
                obj.insert("url".into(), Value::String(url));
                out.push(obj);
            }
        }
    }
    Some(out)
}

pub fn ci_failures(pr: &Project) -> (&'static str, Vec<Value>) {
    let Ok(repo) = pr.repo_slug() else {
        return ("unknown", Vec::new());
    };
    let ci = &pr.cfg["ci"];
    let branch = ci["main_branch"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let nightly: Vec<String> = ci["nightly"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let Some(runs) = own_runs(gh_json(&[
        "run",
        "list",
        "-R",
        &repo,
        "--branch",
        branch,
        "--limit",
        "50",
        "--json",
        RUN_FIELDS,
    ])) else {
        return ("unknown", Vec::new());
    };

    let mut fails: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let head = runs
        .first()
        .and_then(|r| r.get("headSha"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    for r in &runs {
        let wf = r
            .get("workflowName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let r_head = r.get("headSha").and_then(|v| v.as_str());
        let status = r.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if r_head != head.as_deref()
            || nightly.contains(&wf)
            || status != "completed"
            || seen.contains(&wf)
        {
            continue;
        }
        seen.insert(wf);
        let conc = r.get("conclusion").and_then(|v| v.as_str()).unwrap_or("");
        if CI_RED.contains(&conc) {
            let mut item = r.clone();
            item.insert("kind".into(), Value::String("main".into()));
            fails.push(Value::Object(item));
        }
    }

    for wf in &nightly {
        let Some(nr) = own_runs(gh_json(&[
            "run",
            "list",
            "-R",
            &repo,
            "--workflow",
            wf,
            "--limit",
            "10",
            "--json",
            RUN_FIELDS,
        ])) else {
            return (if fails.is_empty() { "unknown" } else { "red" }, fails);
        };
        if let Some(last) = nr
            .into_iter()
            .find(|r| r.get("status").and_then(|v| v.as_str()) == Some("completed"))
        {
            let conc = last
                .get("conclusion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if CI_RED.contains(&conc) {
                let mut item = last;
                item.insert("kind".into(), Value::String("nightly".into()));
                let existing_wf = item
                    .get("workflowName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if existing_wf.is_empty() {
                    item.insert("workflowName".into(), Value::String(wf.clone()));
                }
                fails.push(Value::Object(item));
            }
        }
    }

    (if fails.is_empty() { "green" } else { "red" }, fails)
}

pub fn ci_line(f: &Value) -> String {
    let kind = f["kind"].as_str().unwrap_or("");
    let where_str = if kind == "main" {
        let sha = f["headSha"].as_str().unwrap_or("None");
        let short: String = sha.chars().take(7).collect();
        format!("main {short}")
    } else {
        let created = f["createdAt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("?");
        let day: String = created.chars().take(10).collect();
        format!("nightly {day}")
    };
    let wf = f["workflowName"].as_str().unwrap_or("None");
    let url = f["url"].as_str().unwrap_or("None");
    format!("{wf} failed on {where_str} ({url})")
}

fn is_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().map(|x| x != 0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn merge_order(
    pr: &Project,
    slices: &BTreeMap<String, Map<String, Value>>,
) -> Vec<(String, Map<String, Value>)> {
    let mut ready: Vec<(u64, usize, String, Map<String, Value>)> = Vec::new();
    for (i, (sid, st)) in slices.iter().enumerate() {
        let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status != "pr-open" && status != "reviewed" {
            continue;
        }
        if !is_truthy(st.get("pr")) {
            continue;
        }
        let base = st
            .get("base")
            .and_then(|v| v.as_str())
            .unwrap_or(&pr.base);
        if base != pr.base {
            continue;
        }
        if is_truthy(st.get("question")) || is_truthy(st.get("bugs_open")) {
            continue;
        }
        let pr_num = match st.get("pr") {
            Some(Value::Number(n)) => n.as_u64().unwrap_or(1 << 30),
            Some(Value::String(s)) => s.parse::<u64>().unwrap_or(1 << 30),
            _ => 1 << 30,
        };
        ready.push((pr_num, i, sid.clone(), st.clone()));
    }
    ready.sort_by_key(|(num, idx, _, _)| (*num, *idx));
    ready
        .into_iter()
        .map(|(_, _, sid, st)| (sid, st))
        .collect()
}

pub fn queen_read(pr: &Project) -> Map<String, Value> {
    let f = pr.state_dir.join("queen.json");
    let Ok(text) = fs::read_to_string(&f) else {
        return Map::new();
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn recent_restarts(q: &Map<String, Value>) -> Vec<String> {
    let Some(arr) = q.get("restarts").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str())
        .filter(|t| ts_age(t).is_some_and(|age| age < QUEEN_RESTART_WINDOW))
        .map(|s| s.to_string())
        .collect()
}

pub fn queen_state(q: &Map<String, Value>, live: &HashMap<String, Value>) -> (&'static str, usize) {
    let state = q.get("state").and_then(|v| v.as_str()).unwrap_or("");
    if state == "gave_up" {
        let count = q
            .get("restarts")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        return ("gave_up", count);
    }
    let n = recent_restarts(q).len();
    if state == "stopped" {
        return ("stopped", n);
    }
    let term = q.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
    if !term.is_empty() && live.contains_key(term) {
        ("running", n)
    } else {
        ("gone", n)
    }
}

pub fn inbox_count(pr: &Project) -> usize {
    let f = pr.state_dir.join("queen-inbox.md");
    let Ok(text) = fs::read_to_string(&f) else {
        return 0;
    };
    text.lines().count()
}

pub fn quarantine_read(pr: &Project) -> Vec<Map<String, Value>> {
    let f = pr.state_dir.join("quarantine.json");
    let Ok(text) = fs::read_to_string(&f) else {
        return Vec::new();
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|v| v.as_object().cloned())
                .collect()
        })
        .unwrap_or_default()
}

pub fn quarantine_line(q: &Map<String, Value>) -> String {
    let expires = q.get("expires").and_then(|v| v.as_str()).unwrap_or("");
    let test_id = q.get("test").and_then(|v| v.as_str()).unwrap_or("");
    let slice_id = q.get("slice").and_then(|v| v.as_str()).unwrap_or("");
    let tag = if expires <= now().as_str() {
        format!("EXPIRED {expires} (red: fix it or take the test out)")
    } else {
        format!("until {expires}")
    };
    format!("quarantine: {test_id} \u{00b7} fix slice {slice_id} \u{00b7} {tag}")
}

pub fn jsonl_read(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            out.push(obj);
        }
    }
    out
}

pub fn findings_read(pr: &Project, sid: &str) -> Vec<Map<String, Value>> {
    let f = pr.state_dir.join("slices").join(sid).join("findings.jsonl");
    let mut order: Vec<String> = Vec::new();
    let mut latest: HashMap<String, Map<String, Value>> = HashMap::new();
    for e in jsonl_read(&f) {
        let id = match e.get("id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => continue,
        };
        if !latest.contains_key(&id) {
            order.push(id.clone());
        }
        latest.insert(id, e);
    }
    order
        .into_iter()
        .filter_map(|id| latest.remove(&id))
        .collect()
}

fn needs_rule(f: &Map<String, Value>) -> bool {
    let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
    let st = f.get("status").and_then(|v| v.as_str()).unwrap_or("");
    BLOCKING.contains(&sev) && st == "fixed"
}

fn missing_rule(f: &Map<String, Value>) -> bool {
    needs_rule(f) && !is_truthy(f.get("rule")) && !is_truthy(f.get("reason"))
}

pub fn findings_counts(fs: &[Map<String, Value>]) -> Value {
    let mut out = Map::new();
    for &sev in SEVERITIES {
        let c = fs
            .iter()
            .filter(|f| f.get("severity").and_then(|v| v.as_str()) == Some(sev))
            .count();
        out.insert(sev.to_string(), Value::Number(c.into()));
    }
    let fixed = fs
        .iter()
        .filter(|f| f.get("status").and_then(|v| v.as_str()) == Some("fixed"))
        .count();
    let open_hm = fs
        .iter()
        .filter(|f| {
            let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
            let st = f.get("status").and_then(|v| v.as_str()).unwrap_or("");
            BLOCKING.contains(&sev) && OPEN_STATUSES.contains(&st)
        })
        .count();
    let rule = fs
        .iter()
        .filter(|f| needs_rule(f) && is_truthy(f.get("rule")))
        .count();
    let reason = fs
        .iter()
        .filter(|f| needs_rule(f) && is_truthy(f.get("reason")))
        .count();
    let missing = fs.iter().filter(|f| missing_rule(f)).count();

    out.insert("fixed".into(), Value::Number(fixed.into()));
    out.insert("open_hm".into(), Value::Number(open_hm.into()));
    out.insert("rule".into(), Value::Number(rule.into()));
    out.insert("reason".into(), Value::Number(reason.into()));
    out.insert("missing".into(), Value::Number(missing.into()));
    Value::Object(out)
}

pub fn slice_note(st: &Map<String, Value>) -> String {
    if let Some(qr) = st.get("queued_reason").and_then(|v| v.as_str())
        && !qr.is_empty()
    {
        return qr.to_string();
    }
    let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status == "built" || status == "reviewing" {
        let pushed = st.get("pushed_sha").and_then(|v| v.as_str()).unwrap_or("");
        let tested = st.get("tested_sha").and_then(|v| v.as_str()).unwrap_or("");
        if pushed.is_empty() || (!tested.is_empty() && tested != pushed) {
            return "built, not pushed".into();
        }
    }
    String::new()
}

fn val_to_cell(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

pub fn cmd_status(args: &[String]) -> Result<()> {
    let pr = Project::find()?;
    let live = live_terminals();
    let slices = pr.slices();
    let mut rows: Vec<Map<String, Value>> = Vec::new();

    for (sid, st) in &slices {
        let term = st.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
        let t = if term.is_empty() {
            None
        } else {
            live.get(term)
        };
        let session = if let Some(t_obj) = t {
            let tstat = match t_obj.get("status") {
                Some(Value::Object(m)) => m
                    .get("state")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "None".into()),
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => "None".into(),
                Some(other) => other.to_string(),
            };
            format!("{term}:{tstat}")
        } else {
            "-".into()
        };

        let pr_val = match st.get("pr") {
            Some(v) if is_truthy(Some(v)) => v.clone(),
            _ => Value::String("-".into()),
        };

        let after_str = st
            .get("after")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".into());

        let lane = st
            .get("lane")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("-");

        let question = if is_truthy(st.get("question")) {
            "yes"
        } else {
            "-"
        };

        let merge = match st.get("fast").and_then(|v| v.as_bool()) {
            Some(true) => "fast",
            Some(false) => "full",
            None => "-",
        };

        let preview = st
            .get("preview")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("url"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");

        let status_str = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let live_size = if !FINISHED.contains(&status_str) {
            slice_size(&pr, st)?
        } else {
            None
        };
        let size_val = match live_size {
            Some(s) => s,
            None => match st.get("size").and_then(|v| v.as_object()) {
                Some(saved) => {
                    let mut m = saved.clone();
                    m.insert("oversize".into(), Value::Bool(is_oversize(st)));
                    Value::Object(m)
                }
                None => Value::Null,
            },
        };

        let mut row = Map::new();
        row.insert("slice".into(), Value::String(sid.clone()));
        row.insert(
            "status".into(),
            st.get("status").cloned().unwrap_or(Value::Null),
        );
        row.insert(
            "role".into(),
            st.get("role").cloned().unwrap_or(Value::Null),
        );
        row.insert("session".into(), Value::String(session));
        row.insert("pr".into(), pr_val);
        row.insert("after".into(), Value::String(after_str));
        row.insert("lane".into(), Value::String(lane.into()));
        row.insert("question".into(), Value::String(question.into()));
        row.insert("merge".into(), Value::String(merge.into()));
        row.insert("preview".into(), Value::String(preview.into()));
        row.insert("size".into(), size_val);
        row.insert("note".into(), Value::String(slice_note(st)));
        rows.push(row);
    }

    let order = merge_order(&pr, &slices);
    let nxt = order.first().map(|(sid, st)| {
        json!({
            "slice": sid,
            "pr": st.get("pr").cloned().unwrap_or(Value::Null),
        })
    });
    let (ci_state, fails) = ci_failures(&pr);
    let now_str = now();
    let quarantine: Vec<Map<String, Value>> = quarantine_read(&pr)
        .into_iter()
        .map(|mut q| {
            let exp = q
                .get("expires")
                .and_then(|v| v.as_str())
                .map(|e| e <= now_str.as_str())
                .unwrap_or(false);
            q.insert("expired".into(), Value::Bool(exp));
            q
        })
        .collect();
    let qrec = queen_read(&pr);
    let (qstate, qrestarts) = queen_state(&qrec, &live);
    let queen_addr = pr.queen();
    let queen_live = queen_addr
        .as_deref()
        .is_some_and(|addr| live.contains_key(addr));

    if args.iter().any(|a| a == "--json") {
        for r in &mut rows {
            let sid = r["slice"].as_str().unwrap_or("");
            r.insert(
                "findings".into(),
                findings_counts(&findings_read(&pr, sid)),
            );
        }
        let payload = json!({
            "project": pr.name,
            "main": {"state": ci_state, "failures": fails},
            "queen": queen_addr,
            "queen_live": queen_live,
            "queen_state": qstate,
            "queen_restarts": qrestarts,
            "queen_inbox": inbox_count(&pr),
            "quota_left": quota_remaining(),
            "quarantine": quarantine.into_iter().map(Value::Object).collect::<Vec<_>>(),
            "next_merge": nxt,
            "slices": rows.into_iter().map(Value::Object).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
        return Ok(());
    }

    let ci_label = match ci_state {
        "red" => "RED",
        "green" => "green",
        _ => "unknown (gh failed)",
    };
    let mut main_line = format!("main: {ci_label}");
    for f in &fails {
        main_line.push_str("\n  ");
        main_line.push_str(&ci_line(f));
    }
    println!("{main_line}");

    for x in &quarantine {
        println!("{}", quarantine_line(x));
    }

    let left = quota_remaining();
    let qdesc = match qstate {
        "running" => {
            if qrestarts > 0 {
                format!(" \u{00b7} running (restarted {qrestarts} times)")
            } else {
                " \u{00b7} running".into()
            }
        }
        "gone" => " (GONE)".into(),
        "stopped" => " \u{00b7} stopped".into(),
        _ => format!(" \u{00b7} GAVE UP after {qrestarts} restarts"),
    };
    let left_str = left
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".to_string());
    println!(
        "project {} \u{00b7} queen {}{} \u{00b7} usage left {}%",
        pr.name,
        queen_addr.as_deref().unwrap_or("-"),
        qdesc,
        left_str
    );

    match qstate {
        "gone" => {
            println!(
                "WARNING: {}",
                queen_gone_msg(queen_addr.as_deref().unwrap_or("(none)"))
            );
        }
        "stopped" => {
            let reason = qrec
                .get("stop_reason")
                .map(val_to_cell)
                .unwrap_or_else(|| "None".into());
            println!(
                "the queen was stopped ({reason}); the watcher does not restart her. \
                 `hive` or `hive -r` starts her again."
            );
        }
        "gave_up" => {
            println!(
                "WARNING: the watcher gave up restarting the queen. Run `hive -r` in a Herdr tab."
            );
        }
        _ => {}
    }

    let n = inbox_count(&pr);
    if n > 0 {
        println!("{n} missed message(s) for the queen: run `hive inbox`.");
    }
    if rows.is_empty() {
        println!("no slices yet");
        return Ok(());
    }

    let cols = [
        "slice", "status", "role", "session", "pr", "merge", "size", "preview", "after", "lane",
        "question", "note",
    ];
    let cells: Vec<HashMap<&str, String>> = rows
        .iter()
        .map(|r| {
            let mut m = HashMap::new();
            for &c in &cols {
                let s = if c == "size" {
                    let sv = r.get("size").filter(|v| !v.is_null());
                    size_cell(sv)
                } else {
                    r.get(c).map(val_to_cell).unwrap_or_else(|| "None".into())
                };
                m.insert(c, s);
            }
            m
        })
        .collect();

    let widths: Vec<usize> = cols
        .iter()
        .map(|&c| {
            let max_cell = cells.iter().map(|r| r[c].len()).max().unwrap_or(0);
            c.len().max(max_cell)
        })
        .collect();

    let header: Vec<String> = cols
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{:<width$}", c, width = widths[i]))
        .collect();
    println!("{}", header.join("  "));

    for r in &cells {
        let line: Vec<String> = cols
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:<width$}", r[c], width = widths[i]))
            .collect();
        println!("{}", line.join("  "));
    }

    if let Some(nxt_obj) = nxt {
        let s = nxt_obj["slice"].as_str().unwrap_or("");
        let p = val_to_cell(&nxt_obj["pr"]);
        println!(
            "next to merge: {s} (#{p}); after each merge hive rebases only this PR"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slice_note_built_not_pushed() {
        let mut st = Map::new();
        st.insert("status".into(), Value::String("built".into()));
        assert_eq!(slice_note(&st), "built, not pushed");

        st.insert("pushed_sha".into(), Value::String("abc".into()));
        st.insert("tested_sha".into(), Value::String("abc".into()));
        assert_eq!(slice_note(&st), "");

        st.insert("queued_reason".into(), Value::String("cap reached".into()));
        assert_eq!(slice_note(&st), "cap reached");
    }
}
