//! Source-level and unit checks for `hived::child_start`. Kept separate from
//! `tests/child_start.rs` so the env-mutating integration test runs alone in its binary.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Uncleaned process-spawning helpers in `hive_core`.
const HIVE_CORE_SPAWNERS: [&str; 8] = [
    "run_with_timeout",
    "run_shell",
    "git",
    "hive_push",
    "hc",
    "term_info",
    "notify",
    "notify_queen",
];

#[test]
fn hived_names_are_its_own_and_others_are_not() {
    for name in [
        "HIVED_COORDINATOR_TOKEN",
        "HIVED_SOME_FUTURE_SETTING",
        "HIVED_URL",
        "CF_ACCESS_CLIENT_ID",
        "CF_ACCESS_CLIENT_SECRET",
        "CF_ACCESS_TEAM",
        "CF_ACCESS_AUD",
    ] {
        assert!(hived::child_start::is_own(OsStr::new(name)), "{name}");
    }
    for name in [
        "PATH",
        "HOME",
        "DBUS_SESSION_BUS_ADDRESS",
        "ANTHROPIC_API_KEY",
        "HIVE_RUNNER",
        "HIVE_HOME",
        "XHIVED_X",
    ] {
        assert!(!hived::child_start::is_own(OsStr::new(name)), "{name}");
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Blanks Rust comments and string/char literals while preserving newlines.
fn strip_comments_and_literals(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 1usize;
            i += 2;
            out.push(' ');
            while i < b.len() && depth > 0 {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    if b[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        let raw_prefix = match b[i] {
            b'r' if i == 0 || !is_ident_char(b[i - 1]) => Some(i + 1),
            b'b' | b'c' if b.get(i + 1) == Some(&b'r') && (i == 0 || !is_ident_char(b[i - 1])) => {
                Some(i + 2)
            }
            _ => None,
        };
        if let Some(mut j) = raw_prefix {
            let mut hashes = 0usize;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                j += 1;
                out.push(' ');
                while j < b.len() {
                    if b[j] == b'"'
                        && b.get(j + 1..j + 1 + hashes)
                            .is_some_and(|s| s.iter().all(|&c| c == b'#'))
                    {
                        j += 1 + hashes;
                        break;
                    }
                    if b[j] == b'\n' {
                        out.push('\n');
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        if b[i] == b'"' {
            i += 1;
            out.push(' ');
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    if b[i + 1] == b'\n' {
                        out.push('\n');
                    }
                    i += 2;
                } else if b[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if b[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        if b[i] == b'\'' {
            if b.get(i + 1) == Some(&b'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != b'\'' && b[j] != b'\n' {
                    j += 1;
                }
                if b.get(j) == Some(&b'\'') {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            } else if let Some(ch) = src[i + 1..].chars().next()
                && ch != '\''
                && ch != '\n'
                && b.get(i + 1 + ch.len_utf8()) == Some(&b'\'')
            {
                out.push(' ');
                i = i + 2 + ch.len_utf8();
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn has_ident(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_char(hb[start - 1]);
        let right_ok = end == hb.len() || !is_ident_char(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Collapses whitespace around `::` so multi-line paths like `Command::\nnew` match.
fn normalize_paths(stripped: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(stripped.len());
    let mut lines = Vec::with_capacity(stripped.len());
    let bytes = stripped.as_bytes();
    let mut i = 0;
    let mut line = 1usize;
    while i < bytes.len() {
        if bytes[i] == b':' && bytes.get(i + 1) == Some(&b':') {
            while out.ends_with(|c: char| c.is_ascii_whitespace()) {
                out.pop();
                lines.pop();
            }
            out.push_str("::");
            lines.push(line);
            lines.push(line);
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            continue;
        }
        let ch = stripped[i..].chars().next().unwrap();
        if ch == '\n' {
            line += 1;
        }
        out.push(ch);
        for _ in 0..ch.len_utf8() {
            lines.push(line);
        }
        i += ch.len_utf8();
    }
    (out, lines)
}

fn scan_source(rel_path: &Path, text: &str) -> Vec<String> {
    if rel_path == Path::new("child_start.rs") {
        return Vec::new();
    }
    let stripped = strip_comments_and_literals(text);
    let (norm, line_of) = normalize_paths(&stripped);
    let orig_lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    let mut record = |byte_idx: usize| {
        let ln = line_of.get(byte_idx).copied().unwrap_or(1);
        let snippet = orig_lines.get(ln.saturating_sub(1)).copied().unwrap_or("");
        found.push(format!("{}:{ln}: {}", rel_path.display(), snippet.trim()));
    };

    for pat in [
        "Command::new",
        "CommandBuilder::new",
        "libc::exec",
        "libc::posix_spawn",
    ] {
        let mut from = 0;
        while let Some(rel) = norm[from..].find(pat) {
            let idx = from + rel;
            if idx == 0 || !is_ident_char(norm.as_bytes()[idx - 1]) {
                record(idx);
            }
            from = idx + pat.len();
        }
    }

    for helper in HIVE_CORE_SPAWNERS {
        let pat = format!("hive_core::{helper}");
        let mut from = 0;
        while let Some(rel) = norm[from..].find(&pat) {
            let idx = from + rel;
            let end = idx + pat.len();
            let left_ok = idx == 0 || !is_ident_char(norm.as_bytes()[idx - 1]);
            let right_ok = end == norm.len() || !is_ident_char(norm.as_bytes()[end]);
            if left_ok && right_ok {
                record(idx);
            }
            from = end;
        }
    }

    let mut from = 0;
    while let Some(rel) = norm[from..].find("run_with_timeout") {
        let idx = from + rel;
        let end = idx + "run_with_timeout".len();
        let left_ok = idx == 0 || !is_ident_char(norm.as_bytes()[idx - 1]);
        let right_ok = end == norm.len() || !is_ident_char(norm.as_bytes()[end]);
        let allowed = norm[..idx].ends_with("child_start::");
        let already_recorded = norm[..idx].ends_with("hive_core::");
        if left_ok && right_ok && !allowed && !already_recorded {
            record(idx);
        }
        from = end;
    }

    let mut pos = 0;
    while let Some(rel) = norm[pos..].find("use ") {
        let start = pos + rel;
        if start > 0 && is_ident_char(norm.as_bytes()[start - 1]) {
            pos = start + 4;
            continue;
        }
        let Some(semi) = norm[start..].find(';') else {
            break;
        };
        let stmt = &norm[start..start + semi];
        let aliases_command = stmt.contains("Command as ");
        let imports_hive_core_spawner = stmt.contains("hive_core::")
            && HIVE_CORE_SPAWNERS.iter().any(|h| has_ident(stmt, h));
        if aliases_command || imports_hive_core_spawner {
            record(start);
        }
        pos = start + semi + 1;
    }

    found.sort();
    found.dedup();
    found
}

/// Every file under `dir` that ends in `.rs`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_process_start_goes_through_child_start() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut found = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&src).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        found.extend(scan_source(rel, &text));
    }
    assert!(
        found.is_empty(),
        "start these through hived::child_start:\n{}",
        found.join("\n")
    );
}

#[test]
fn source_scanner_catches_hive_core_helpers_and_syntax_bypasses() {
    assert!(!scan_source(Path::new("sub/child_start.rs"), "Command::new(\"sh\");").is_empty());
    assert!(
        !scan_source(
            Path::new("a.rs"),
            "let u = \"https://example.com\"; Command::new(\"sh\");"
        )
        .is_empty()
    );
    assert!(!scan_source(Path::new("a.rs"), "Command::\n    new(\"sh\");").is_empty());
    assert!(!scan_source(Path::new("a.rs"), "let f = Command::new;").is_empty());
    assert!(
        !scan_source(
            Path::new("a.rs"),
            "let _ = child_start::command(\"a\"); Command::new(\"b\");"
        )
        .is_empty()
    );
    for sample in [
        "hive_core::run_shell(\"ls\", None, None, None);",
        "hive_core::git(&[\"status\"], None, false);",
        "hive_core::hive_push(p, \"main\", false);",
        "hive_core::hc(&[\"ls\"], false);",
        "hive_core::term_info(None);",
        "hive_core::notify(None, \"hi\");",
        "hive_core::notify_queen(pr, \"hi\");",
        "use hive_core::{slug, run_shell};",
        "use std::process::Command as Cmd;",
        "libc::execv(a, b);",
    ] {
        assert!(
            !scan_source(Path::new("a.rs"), sample).is_empty(),
            "missed: {sample}"
        );
    }
    assert!(
        scan_source(
            Path::new("a.rs"),
            "// Command::new(\"sh\")\n/* hive_core::git() */\nlet s = \"Command::new(x)\";\nlet _ = crate::child_start::run_with_timeout(\"git\", &[], None, None, None);\n"
        )
        .is_empty()
    );
}
