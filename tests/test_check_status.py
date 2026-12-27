"""Tests for M2 C3: recording a GitHub commit status after guard `hive done` runs tests green."""

import json
import textwrap
import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class CheckStatus(HiveCase):
    def _configure(self, check_status: str = "hive/make-check", test_cmd: str = "true", fail_api: bool = False):
        self.gh_log = self.tmp / "gh.log"
        self.gh_log.write_text("")
        gh_lines = [
            "#!/bin/sh",
            f'echo "$@" >> {self.gh_log}',
        ]
        if fail_api:
            gh_lines.append('if [ "$1" = "api" ]; then echo "forbidden" >&2; exit 1; fi')
        gh_lines += [
            'case "$1 $2" in',
            '  "pr create") echo https://github.com/me/demo/pull/42 ;;',
            "esac",
        ]
        (self.bin / "gh").write_text("\n".join(gh_lines) + "\n")
        (self.bin / "gh").chmod(0o755)
        (self.main / ".hive.toml").write_text(textwrap.dedent(f"""\
            [project]
            name = "demo"
            base = "main"
            branch_prefix = "hive/"
            repo = "me/demo"

            [commands]
            test = "{test_cmd}"
            check_status = "{check_status}"
        """))
        sh(["git", "add", ".hive.toml"], self.main, self.env)
        sh(EMPTY, self.main, self.env)
        sh(["git", "push", "-q", "origin", "main"], self.main, self.env)

        brief = self.tmp / "brief.md"
        brief.write_text("# S1: demo\n\nbuild demo\n")
        r = self.hive("spawn", "s1", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        wt = Path(json.loads(r.stdout)["worktree"])
        (wt / "feature.txt").write_text("hello\n")
        sh(["git", "add", "feature.txt"], wt, self.env)
        sh(EMPTY, wt, self.env)
        sha = sh(["git", "rev-parse", "HEAD"], wt, self.env).stdout.strip()

        summary = self.tmp / "summary.md"
        summary.write_text("## What you can do now\nDemo.\n")
        w_env = {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s1", "HIVE_ROLE": "worker"}
        r = self.hive("done", "--summary", str(summary), env=w_env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)

        r = self.hive("spawn", "s1", "--role", "guard", "--claude")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.gh_log.write_text("")

        report = self.tmp / "report.md"
        report.write_text("## What you can do now\nDemo.\n\n## Review in short\nClean.\n")
        g_env = {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s1", "HIVE_ROLE": "guard"}
        return wt, sha, summary, report, g_env

    def test_guard_done_records_commit_status(self):
        wt, sha, summary, report, g_env = self._configure(check_status="hive/make-check", test_cmd="true")
        r = self.hive("done", "--summary", str(summary), "--report", str(report), "--open-hm", "0", env=g_env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = self.gh_log.read_text().splitlines()
        status_calls = [c for c in calls if f"repos/me/demo/statuses/{sha}" in c]
        self.assertEqual(len(status_calls), 1, calls)
        self.assertIn("state=success", status_calls[0])
        self.assertIn("context=hive/make-check", status_calls[0])
        self.assertIn(sha[:8], status_calls[0])

    def test_guard_done_skips_status_when_unconfigured(self):
        wt, _, summary, report, g_env = self._configure(check_status="", test_cmd="true")
        r = self.hive("done", "--summary", str(summary), "--report", str(report), "--open-hm", "0", env=g_env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = self.gh_log.read_text().splitlines()
        self.assertFalse(any("statuses/" in c for c in calls), calls)

    def test_guard_done_skips_status_when_no_test_cmd(self):
        wt, _, summary, report, g_env = self._configure(check_status="hive/make-check", test_cmd="")
        r = self.hive("done", "--summary", str(summary), "--report", str(report), "--open-hm", "0", env=g_env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        calls = self.gh_log.read_text().splitlines()
        self.assertFalse(any("statuses/" in c for c in calls), calls)

    def test_guard_done_status_failure_is_nonfatal(self):
        wt, _, summary, report, g_env = self._configure(check_status="hive/make-check", test_cmd="true", fail_api=True)
        r = self.hive("done", "--summary", str(summary), "--report", str(report), "--open-hm", "0", env=g_env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("could not record hive/make-check", r.stderr)


if __name__ == "__main__":
    unittest.main()
