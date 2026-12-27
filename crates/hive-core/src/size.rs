use crate::config::Project;
use crate::{fnmatch, parse_opts, slug, HiveError, Result};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::env;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

pub const SIZE_TEST_GLOBS: &[&str] = &[
    "tests/",
    "test/",
    "__tests__/",
    "spec/",
    "testdata/",
    "test_*.py",
    "*_test.py",
    "*_test.go",
    "*.test.*",
    "*.spec.*",
    "*_spec.rb",
    "*Test.java",
    "*Tests.cs",
];

pub const SIZE_LOCKFILE_GLOBS: &[&str] = &[
    "*.lock",
    "*.lockb",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "go.sum",
    "go.work.sum",
    "Package.resolved",
    "gradle.lockfile",
];

const GENERATED_HEAD: usize = 4096;
const GENERATED_LINES: usize = 5;

fn generated_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(//|#|/?\*|<!--|--|;|%).*(Code generated .* DO NOT EDIT|@generated)")
            .unwrap()
    })
}

pub fn size_glob(path: &str, pat: &str) -> bool {
    if pat.ends_with('/') {
        let dir = pat.trim_matches('/');
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() <= 1 {
            return false;
        }
        return parts[..parts.len() - 1].contains(&dir);
    }
    if !pat.contains('/') {
        let base = path.rsplit('/').next().unwrap_or(path);
        return fnmatch(base, pat);
    }
    fnmatch(path, pat.trim_start_matches('/'))
}

pub fn size_limits(cfg: &Value) -> Result<(i64, i64)> {
    let sc = &cfg["size"];
    let soft = sc["soft"].as_i64();
    let hard = sc["hard"].as_i64();
    let (Some(soft), Some(hard)) = (soft, hard) else {
        return Err(HiveError::new(
            "[size] soft and hard are numbers of changed lines",
        ));
    };
    if !(soft > 0 && soft <= hard) {
        return Err(HiveError::new(format!(
            "[size] needs 0 < soft <= hard (soft is {soft}, hard is {hard})"
        )));
    }
    Ok((soft, hard))
}

pub const OVERSIZE: &str = "the queen planned it as oversize";

pub fn is_oversize(st: &Map<String, Value>) -> bool {
    st.get("oversize").and_then(|v| v.as_bool()) == Some(true)
}

pub fn full_lane_if_oversize(st: &mut Map<String, Value>) {
    if is_oversize(st) {
        st.insert("fast".into(), Value::Bool(false));
        st.insert("fast_off".into(), Value::String(OVERSIZE.into()));
    }
}

struct NumstatRow {
    added: String,
    deleted: String,
    path: Vec<u8>,
    old: Option<Vec<u8>>,
}

fn numstat(cwd: &Path, rev: &[&str]) -> Result<Vec<NumstatRow>> {
    let mut cmd = Command::new("git");
    cmd.args(["diff", "--numstat", "-z", "-M"])
        .args(rev)
        .current_dir(cwd);
    let res = cmd
        .output()
        .map_err(|e| HiveError::new(format!("git diff failed in {}: {e}", cwd.display())))?;
    if !res.status.success() {
        return Err(HiveError::new(format!(
            "git diff failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&res.stderr).trim()
        )));
    }
    let parts: Vec<&[u8]> = res.stdout.split(|&b| b == 0).collect();
    let mut rows = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let rec = parts[i];
        i += 1;
        if rec.is_empty() {
            continue;
        }
        let mut fields = rec.splitn(3, |&b| b == b'\t');
        let a = String::from_utf8_lossy(fields.next().unwrap_or(b"")).into_owned();
        let d = String::from_utf8_lossy(fields.next().unwrap_or(b"")).into_owned();
        let path_bytes = fields.next().unwrap_or(b"");
        if path_bytes.is_empty() {
            let old = parts.get(i).copied().unwrap_or(b"").to_vec();
            let new = parts.get(i + 1).copied().unwrap_or(b"").to_vec();
            i += 2;
            rows.push(NumstatRow {
                added: a,
                deleted: d,
                path: new,
                old: Some(old),
            });
        } else {
            rows.push(NumstatRow {
                added: a,
                deleted: d,
                path: path_bytes.to_vec(),
                old: None,
            });
        }
    }
    Ok(rows)
}

fn untracked(cwd: &Path) -> Vec<Vec<u8>> {
    let Ok(res) = Command::new("git")
        .args(["ls-files", "-z", "--others", "--exclude-standard"])
        .current_dir(cwd)
        .output()
    else {
        return Vec::new();
    };
    res.stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| p.to_vec())
        .collect()
}

fn read_regular(cwd: &Path, path: &[u8], limit: Option<usize>) -> Option<Vec<u8>> {
    let full = cwd.join(OsStr::from_bytes(path));
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&full)
        .ok()?;
    let meta = file.metadata().ok()?;
    let ft = meta.file_type();
    if !ft.is_file() || ft.is_fifo() || ft.is_symlink() {
        return None;
    }
    let mut buf = Vec::new();
    match limit {
        Some(n) => {
            let mut take = file.take(n as u64);
            take.read_to_end(&mut buf).ok()?;
        }
        None => {
            file.read_to_end(&mut buf).ok()?;
        }
    }
    Some(buf)
}

fn untracked_lines(cwd: &Path, path: &[u8]) -> String {
    let Some(data) = read_regular(cwd, path, None) else {
        return "-".into();
    };
    let head = &data[..data.len().min(8000)];
    if head.contains(&0) {
        return "-".into();
    }
    let newlines = data.iter().filter(|&&b| b == b'\n').count();
    let extra = if !data.is_empty() && !data.ends_with(b"\n") {
        1
    } else {
        0
    };
    (newlines + extra).to_string()
}

fn file_head(cwd: &Path, path: &[u8], rev: Option<&str>) -> Vec<u8> {
    if rev.is_none() {
        return read_regular(cwd, path, Some(GENERATED_HEAD)).unwrap_or_default();
    }
    let rev_str = rev.unwrap();
    let mut spec = Vec::with_capacity(rev_str.len() + 1 + path.len());
    spec.extend_from_slice(rev_str.as_bytes());
    spec.push(b':');
    spec.extend_from_slice(path);
    let Ok(res) = Command::new("git")
        .arg("show")
        .arg(OsStr::from_bytes(&spec))
        .current_dir(cwd)
        .output()
    else {
        return Vec::new();
    };
    if !res.status.success() {
        return Vec::new();
    }
    res.stdout.into_iter().take(GENERATED_HEAD).collect()
}

fn glob_why(cfg: &Value, path: &str) -> Option<&'static str> {
    let sc = &cfg["size"];
    let use_defaults = sc["defaults"].as_bool().unwrap_or(true);
    if use_defaults {
        if SIZE_TEST_GLOBS.iter().any(|p| size_glob(path, p)) {
            return Some("test");
        }
        if SIZE_LOCKFILE_GLOBS.iter().any(|p| size_glob(path, p)) {
            return Some("lockfile");
        }
    }
    if let Some(arr) = sc["exclude"].as_array()
        && arr
            .iter()
            .filter_map(|v| v.as_str())
            .any(|p| size_glob(path, p))
    {
        return Some("excluded");
    }
    None
}

fn size_why(
    cfg: &Value,
    cwd: &Path,
    path_str: &str,
    row: &NumstatRow,
    mb: &str,
    head: Option<&str>,
    binary: bool,
) -> Option<&'static str> {
    if let Some(why) = glob_why(cfg, path_str) {
        return Some(why);
    }
    if binary {
        return Some("binary");
    }
    if cfg["size"]["defaults"].as_bool().unwrap_or(true) {
        let mut start = file_head(cwd, &row.path, head);
        if start.is_empty() {
            start = file_head(cwd, row.old.as_deref().unwrap_or(&row.path), Some(mb));
        }
        let text = String::from_utf8_lossy(&start);
        let re = generated_re();
        if text.lines().take(GENERATED_LINES).any(|line| re.is_match(line)) {
            return Some("generated");
        }
    }
    None
}

pub fn count_size(cfg: &Value, cwd: &Path, base: &str, ref_arg: Option<&str>) -> Result<Option<Value>> {
    let (soft, hard) = size_limits(cfg)?;
    let target = ref_arg.unwrap_or("HEAD");
    let mb_res = Command::new("git")
        .args(["merge-base", base, target])
        .current_dir(cwd)
        .output()
        .map_err(|e| HiveError::new(format!("git merge-base failed: {e}")))?;
    let mb = String::from_utf8_lossy(&mb_res.stdout).trim().to_string();
    if mb.is_empty() || !mb_res.status.success() {
        return Ok(None);
    }

    let mut rows = if let Some(r) = ref_arg {
        numstat(cwd, &[&mb, r])?
    } else {
        numstat(cwd, &[&mb])?
    };

    if ref_arg.is_none() {
        for p in untracked(cwd) {
            let lines = untracked_lines(cwd, &p);
            rows.push(NumstatRow {
                added: lines,
                deleted: "0".into(),
                path: p,
                old: None,
            });
        }
    }

    let mut files: Vec<Value> = Vec::new();
    let mut excluded: Vec<Value> = Vec::new();
    let mut skipped: HashMap<&'static str, i64> = HashMap::new();

    for r in rows {
        let binary = r.added == "-";
        let added: i64 = if binary { 0 } else { r.added.parse().unwrap_or(0) };
        let deleted: i64 = if binary { 0 } else { r.deleted.parse().unwrap_or(0) };
        let path_str = String::from_utf8_lossy(&r.path).into_owned();
        if let Some(why) = size_why(cfg, cwd, &path_str, &r, &mb, ref_arg, binary) {
            excluded.push(json!({
                "path": path_str,
                "added": added,
                "deleted": deleted,
                "why": why,
            }));
            *skipped.entry(why).or_insert(0) += added + deleted;
        } else {
            files.push(json!({
                "path": path_str,
                "added": added,
                "deleted": deleted,
            }));
        }
    }

    let added_total: i64 = files.iter().map(|f| f["added"].as_i64().unwrap_or(0)).sum();
    let deleted_total: i64 = files.iter().map(|f| f["deleted"].as_i64().unwrap_or(0)).sum();
    let n = added_total + deleted_total;

    let mut skipped_vec: Vec<(&'static str, i64)> = skipped.into_iter().collect();
    skipped_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut not_counted = Map::new();
    for (k, v) in skipped_vec {
        not_counted.insert(k.to_string(), Value::Number(v.into()));
    }

    files.sort_by(|a, b| {
        let ta = a["added"].as_i64().unwrap_or(0) + a["deleted"].as_i64().unwrap_or(0);
        let tb = b["added"].as_i64().unwrap_or(0) + b["deleted"].as_i64().unwrap_or(0);
        tb.cmp(&ta)
    });
    excluded.sort_by(|a, b| {
        let pa = a["path"].as_str().unwrap_or("");
        let pb = b["path"].as_str().unwrap_or("");
        pa.cmp(pb)
    });

    let level = if n > hard {
        "hard"
    } else if n > soft {
        "soft"
    } else {
        "ok"
    };

    Ok(Some(json!({
        "counted": n,
        "added": added_total,
        "deleted": deleted_total,
        "soft": soft,
        "hard": hard,
        "not_counted": Value::Object(not_counted),
        "level": level,
        "files": files,
        "excluded": excluded,
    })))
}

pub fn slice_size(pr: &Project, st: &Map<String, Value>) -> Result<Option<Value>> {
    let Some(wt) = st.get("worktree").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    let wt_path = Path::new(wt);
    if !wt_path.is_dir() {
        return Ok(None);
    }
    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let base_ref = format!("origin/{base_branch}");
    let Some(mut s) = count_size(&pr.cfg, wt_path, &base_ref, None)? else {
        return Ok(None);
    };
    if let Some(obj) = s.as_object_mut() {
        obj.insert("oversize".into(), Value::Bool(is_oversize(st)));
    }
    Ok(Some(s))
}

pub fn shown(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if !c.is_control() && c != '\u{FFFD}' {
            out.push(c);
        } else {
            let code = c as u32;
            match c {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ if code <= 0xFF => out.push_str(&format!("\\x{code:02x}")),
                _ if code <= 0xFFFF => out.push_str(&format!("\\u{code:04x}")),
                _ => out.push_str(&format!("\\U{code:08x}")),
            }
        }
    }
    out
}

pub fn size_cell(s: Option<&Value>) -> String {
    let Some(s) = s else {
        return "-".into();
    };
    let counted = s["counted"].as_i64().unwrap_or(0);
    let mark = match s["level"].as_str().unwrap_or("ok") {
        "soft" => " >soft",
        "hard" => " >HARD",
        _ => "",
    };
    let over = if s["oversize"].as_bool().unwrap_or(false) {
        " (oversize)"
    } else {
        ""
    };
    format!("{counted}{mark}{over}")
}

pub fn size_note(s: &Value, oversize: bool) -> String {
    let level = s["level"].as_str().unwrap_or("ok");
    let counted = s["counted"].as_i64().unwrap_or(0);
    let soft = s["soft"].as_i64().unwrap_or(400);
    let hard = s["hard"].as_i64().unwrap_or(800);
    if level == "ok" {
        return String::new();
    }
    if level == "soft" {
        return format!(
            "Size: {counted} changed lines, over the soft limit ({soft}); tests, lockfiles and generated files not counted."
        );
    }
    if !oversize {
        return format!(
            "Size: {counted} changed lines, over the hard limit ({hard}): split the slice."
        );
    }
    format!(
        "Size: {counted} changed lines, over the hard limit ({hard}). The queen planned this slice as oversize: full lane, the founder's sign-off is needed."
    )
}

pub fn size_line(s: &Value) -> String {
    let counted = s["counted"].as_i64().unwrap_or(0);
    let soft = s["soft"].as_i64().unwrap_or(400);
    let hard = s["hard"].as_i64().unwrap_or(800);
    let skipped = s
        .get("not_counted")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .map(|(why, n)| format!("{} {why}", n.as_i64().unwrap_or(0)))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if skipped.is_empty() {
        format!("Size: {counted} changed lines (limits: soft {soft}, hard {hard}).")
    } else {
        format!(
            "Size: {counted} changed lines (limits: soft {soft}, hard {hard}); not counted: {skipped}."
        )
    }
}

pub fn check_size(
    pr: &Project,
    sid: &str,
    st: &mut Map<String, Value>,
    wt: &Path,
) -> Result<()> {
    let base_branch = st
        .get("base")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&pr.base);
    let base = format!("origin/{base_branch}");
    let Some(s) = count_size(&pr.cfg, wt, &base, Some("HEAD"))? else {
        return Err(HiveError::new(format!(
            "hive cannot count the size of {sid}: HEAD has no merge base with {base}. \
             Start the branch from {base} again, then run `hive done` again"
        )));
    };
    let mut summary = Map::new();
    for k in [
        "counted",
        "added",
        "deleted",
        "soft",
        "hard",
        "level",
        "not_counted",
    ] {
        if let Some(v) = s.get(k) {
            summary.insert(k.into(), v.clone());
        }
    }
    st.insert("size".into(), Value::Object(summary));
    let planned = is_oversize(st);
    let hard = s["level"].as_str() == Some("hard");
    let note = size_note(&s, planned);
    if !note.is_empty() {
        st.insert("size_warning".into(), Value::String(note.clone()));
    } else {
        st.remove("size_warning");
    }
    full_lane_if_oversize(st);
    pr.save(sid, st)?;
    if hard && !planned {
        let top = s["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .take(10)
                    .map(|f| {
                        let tot =
                            f["added"].as_i64().unwrap_or(0) + f["deleted"].as_i64().unwrap_or(0);
                        let p = shown(f["path"].as_str().unwrap_or(""));
                        format!("  {tot:>6}  {p}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        return Err(HiveError::new(format!(
            "{sid} has {} changed lines, over the hard limit ({}); tests, lockfiles \
             and generated files are not counted (`hive size` lists every file). {sid} is not done. \
             Split the slice: keep one part of it on this branch, then `hive ask` the queen to plan \
             the rest as a new slice.\n{top}",
            s["counted"].as_i64().unwrap_or(0),
            s["hard"].as_i64().unwrap_or(0),
        )));
    }
    if !note.is_empty() {
        eprintln!("hive: WARNING: {note}");
    }
    Ok(())
}

pub fn body_with_size(
    pr: &Project,
    sid: &str,
    st: &Map<String, Value>,
    src: &str,
) -> Result<String> {
    let text = std::fs::read_to_string(src)
        .map_err(|e| HiveError::new(format!("cannot read {src}: {e}")))?;
    let text = text.trim_end();
    let pv = st.get("preview").and_then(|v| v.as_object());
    let pv_url = pv
        .and_then(|m| m.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let pv_line = if !pv_url.is_empty() && !text.contains(pv_url) {
        if let Some(slot) = pv
            .and_then(|m| m.get("slot"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            format!("Preview: {pv_url} (slot {slot})")
        } else {
            format!("Preview: {pv_url}")
        }
    } else {
        String::new()
    };
    let mut parts = Vec::new();
    if !pv_line.is_empty() {
        parts.push(pv_line);
    }
    if let Some(sz) = st.get("size").filter(|v| !v.is_null()) {
        parts.push(size_line(sz));
    }
    if let Some(warn) = st
        .get("size_warning")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        parts.push(warn.to_string());
    }
    if parts.is_empty() {
        return Ok(src.to_string());
    }
    let note = parts.join("\n\n");
    let out = pr.slice_dir(sid)?.join("pr-body.md");
    std::fs::write(&out, format!("{text}\n\n---\n\n{note}\n"))
        .map_err(|e| HiveError::new(format!("cannot write {}: {e}", out.display())))?;
    Ok(out.to_string_lossy().into_owned())
}

pub fn cmd_size(args: &[String]) -> Result<()> {
    let o = parse_opts(args, &[("json", false)])?;
    if o.positionals.len() > 1 {
        return Err(HiveError::new("usage: hive size [<slice>] [--json]"));
    }
    let pr = Project::find()?;
    let sid = if let Some(p) = o.positionals.first() {
        slug(p)
    } else if let Ok(env_sid) = env::var("HIVE_SLICE") {
        if env_sid.is_empty() {
            return Err(HiveError::new(
                "usage: hive size [<slice>] [--json]   (inside a worker or guard the slice is your own)",
            ));
        }
        env_sid
    } else {
        return Err(HiveError::new(
            "usage: hive size [<slice>] [--json]   (inside a worker or guard the slice is your own)",
        ));
    };

    let Some(st) = pr.load(&sid) else {
        return Err(HiveError::new(format!("unknown slice {sid}")));
    };
    let Some(mut s) = slice_size(&pr, &st)? else {
        let wt_disp = st
            .get("worktree")
            .and_then(|v| v.as_str())
            .unwrap_or("None");
        return Err(HiveError::new(format!(
            "{sid} has no worktree to count ({wt_disp})"
        )));
    };

    if o.flag("json") {
        if let Some(obj) = s.as_object_mut() {
            obj.insert("slice".into(), Value::String(sid));
        }
        println!("{}", serde_json::to_string_pretty(&s).unwrap());
        return Ok(());
    }

    let counted = s["counted"].as_i64().unwrap_or(0);
    let added = s["added"].as_i64().unwrap_or(0);
    let deleted = s["deleted"].as_i64().unwrap_or(0);
    let soft = s["soft"].as_i64().unwrap_or(400);
    let hard = s["hard"].as_i64().unwrap_or(800);
    let oversize = s["oversize"].as_bool().unwrap_or(false);
    let verdict = match s["level"].as_str().unwrap_or("ok") {
        "ok" => format!("under the soft limit ({soft})"),
        "soft" => format!("over the soft limit ({soft})"),
        _ => format!("OVER THE HARD LIMIT ({hard})"),
    };
    let over_str = if oversize { "; planned oversize" } else { "" };
    println!(
        "{sid}: {counted} changed lines (+{added} \u{2212}{deleted}), {verdict}; hard limit {hard}{over_str}"
    );
    if let Some(files) = s["files"].as_array() {
        for f in files {
            let fa = f["added"].as_i64().unwrap_or(0);
            let fd = f["deleted"].as_i64().unwrap_or(0);
            let fp = shown(f["path"].as_str().unwrap_or(""));
            println!("  +{fa:<5} \u{2212}{fd:<5} {fp}");
        }
    }
    if let Some(excluded) = s["excluded"].as_array()
        && !excluded.is_empty()
    {
        println!("not counted:");
        for f in excluded {
            let fa = f["added"].as_i64().unwrap_or(0);
            let fd = f["deleted"].as_i64().unwrap_or(0);
            let fp = shown(f["path"].as_str().unwrap_or(""));
            let why = f["why"].as_str().unwrap_or("");
            println!("  +{fa:<5} \u{2212}{fd:<5} {fp} ({why})");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_size_glob_rules() {
        assert!(size_glob("pkg/tests/helper.py", "tests/"));
        assert!(!size_glob("src/tests.py", "tests/"));
        assert!(size_glob("src/test_util.py", "test_*.py"));
        assert!(size_glob("docs/guide.md", "docs/*"));
        assert!(!size_glob("a/docs/guide.md", "docs/*"));
    }

    #[test]
    fn test_shown_escapes_control_chars() {
        assert_eq!(shown("a\x1b[2Jb.py"), "a\\x1b[2Jb.py");
        assert_eq!(shown("tests/t\x07.py"), "tests/t\\x07.py");
        assert_eq!(shown("src/app.py"), "src/app.py");
    }
}
