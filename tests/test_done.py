"""Tests for S15: the PR opens after the guard finishes.
Worker `hive done` tests and records `tested_sha` locally without pushing or opening a PR;
guard `hive done` tests, pushes once, opens the PR with the report and findings, and records `pushed_sha`.
Run: python3 -m unittest discover -s tests -v
"""
import json
import re
import textwrap
import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class PrAfterGuard(HiveCase):
    def setUp(self):
        super().setUp()
        self.gh_log = self.tmp / "gh.log"
        self.gh_log.write_text("")
        (self.bin / "gh").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.gh_log}
            case "$1 $2" in
              "pr create") echo https://github.com/me/demo/pull/15 ;;
            esac
        """))
        (self.bin / "gh").chmod(0o755)
        brief = self.tmp / "brief.md"
        brief.write_text("# S15: notes\n\nbuild notes\n")
        r = self.hive("spawn", "s15", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.wt = Path(json.loads(r.stdout)["worktree"])
        self.gh_log.write_text("")
        self.summary = self.tmp / "summary.md"
        self.summary.write_text("## What you can do now\nTake notes.\n")
        self.report = self.tmp / "report.md"
        self.report.write_text("## What you can do now\nTake notes.\n\n## Review in short\nClean.\n")

    def role_env(self, role="worker"):
        return {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s15", "HIVE_ROLE": role}

    def git(self, *args):
        return sh(["git", *args], self.wt, self.env)

    def commit(self, name, text="x\n"):
        (self.wt / name).write_text(text)
        self.git("add", name)
        r = sh(EMPTY, self.wt, self.env)
        self.assertEqual(r.returncode, 0, r.stderr)

    def remote_head(self, branch="hive/s15"):
        return sh(["git", "rev-parse", "--verify", "-q", f"refs/heads/{branch}"], self.origin).stdout.strip()

    def local_head(self):
        return self.git("rev-parse", "HEAD").stdout.strip()

    def gh_calls(self):
        return self.gh_log.read_text().splitlines()

    def done(self, *args, role="worker"):
        return self.hive("done", *args, env=self.role_env(role), cwd=self.wt)

    def test_worker_done_tests_and_records_tested_sha_without_pushing_or_opening_pr(self):
        self.commit("feature.txt")
        r = self.done("--summary", str(self.summary))
        self.assertEqual(r.returncode, 0, r.stderr)
        st = self.state("s15")
        self.assertEqual(st["status"], "built")
        self.assertEqual(st["tested_sha"], self.local_head())
        self.assertTrue(st["last_test"].startswith("pass"))
        self.assertNotIn("pushed_sha", st)
        self.assertNotIn("pr", st)
        self.assertEqual(self.remote_head(), "")
        self.assertEqual(self.gh_calls(), [])
        self.assertIn("not pushed", r.stdout)

    def test_worker_done_refuses_while_tests_are_red(self):
        self.commit("RED")
        r = self.done("--summary", str(self.summary))
        self.assertNotEqual(r.returncode, 0)
        st = self.state("s15")
        self.assertEqual(st["status"], "building")
        self.assertNotIn("tested_sha", st)
        self.assertNotIn("pushed_sha", st)
        self.assertNotIn("pr", st)
        self.assertEqual(self.remote_head(), "")
        self.assertEqual(self.gh_calls(), [])

    def test_worker_marked_red_is_never_pushed(self):
        self.commit("feature.txt")
        r = self.done("--red")
        self.assertEqual(r.returncode, 0, r.stderr)
        st = self.state("s15")
        self.assertEqual(st["status"], "red")
        self.assertNotIn("pushed_sha", st)
        self.assertNotIn("pr", st)
        self.assertEqual(self.remote_head(), "")
        self.assertEqual(self.gh_calls(), [])

    def test_guard_done_tests_pushes_once_opens_pr_with_report_and_findings_and_records_pushed_sha(self):
        self.commit("feature.txt")
        self.assertEqual(self.done("--summary", str(self.summary)).returncode, 0)
        self.assertEqual(self.remote_head(), "")
        self.assertEqual(self.gh_calls(), [])

        r = self.hive("spawn", "s15", "--role", "guard", "--claude")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.commit("fix.txt")
        rf = self.hive(
            "finding", "F1", "M", "fixed", "missing check", "--reason", "one-off typo",
            env=self.role_env("guard"), cwd=self.wt,
        )
        self.assertEqual(rf.returncode, 0, rf.stderr)

        r = self.done("--summary", str(self.summary), "--report", str(self.report), role="guard")
        self.assertEqual(r.returncode, 0, r.stderr)
        st = self.state("s15")
        self.assertEqual(st["status"], "pr-open")
        self.assertEqual(st["pr"], 15)
        self.assertEqual(st["pushed_sha"], self.local_head())
        self.assertEqual(st["tested_sha"], self.local_head())
        self.assertEqual(self.remote_head(), self.local_head())

        creates = [c for c in self.gh_calls() if c.startswith("pr create")]
        edits = [c for c in self.gh_calls() if c.startswith("pr edit")]
        self.assertEqual(len(creates), 1, self.gh_calls())
        self.assertEqual(len(edits), 0, self.gh_calls())
        body_path = Path(re.search(r"--body-file (\S+)", creates[0]).group(1))
        body = body_path.read_text()
        self.assertIn("Review in short", body)
        self.assertIn("F1", body)
        self.assertIn("one-off typo", body)

    def test_guard_done_refuses_ai_signature_in_finding_before_pushing(self):
        self.commit("feature.txt")
        self.assertEqual(self.done("--summary", str(self.summary)).returncode, 0)
        self.hive("set", "s15", "role=guard", "status=reviewing")
        # Simulate a finding recorded before the `hive finding` AI-signature check existed
        fp = self.tmp / "hivehome/state/demo/slices/s15/findings.jsonl"
        fp.write_text(json.dumps({
            "id": "F1", "severity": "M", "status": "fixed",
            "issue": "issue", "reason": "Generated with Claude Code",
        }) + "\n")
        r = self.done("--summary", str(self.summary), "--report", str(self.report), role="guard")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("AI signature", r.stderr)
        self.assertEqual(self.remote_head(), "")
        self.assertEqual(self.gh_calls(), [])

    def test_guard_done_saves_green_fp_and_tested_sha_when_push_fails(self):
        self.commit("feature.txt")
        self.hive("set", "s15", "role=guard", "status=reviewing")
        # Break the remote so hive_push fails after tests pass
        self.git("remote", "set-url", "origin", str(self.tmp / "nonexistent-origin.git"))
        r = self.done("--summary", str(self.summary), "--report", str(self.report), "--open-hm", "0", role="guard")
        self.assertNotEqual(r.returncode, 0)
        st = self.state("s15")
        self.assertEqual(st.get("tested_sha"), self.local_head())
        self.assertTrue(st.get("green_fp"))
        self.assertNotIn("pushed_sha", st)

    def test_guard_done_includes_preview_url_in_pr_body_when_preview_is_running(self):
        self.commit("feature.txt")
        self.hive("set", "s15", "role=guard", "status=reviewing")
        st_path = self.tmp / "hivehome/state/demo/slices/s15/state.json"
        st = json.loads(st_path.read_text())
        st["preview"] = {"slot": "p1", "url": "https://p1.preview.example.com", "port": 21100}
        st_path.write_text(json.dumps(st, indent=2) + "\n")
        r = self.done("--summary", str(self.summary), "--report", str(self.report), "--open-hm", "0", role="guard")
        self.assertEqual(r.returncode, 0, r.stderr)
        creates = [c for c in self.gh_calls() if c.startswith("pr create")]
        self.assertEqual(len(creates), 1, self.gh_calls())
        body = Path(re.search(r"--body-file (\S+)", creates[0]).group(1)).read_text()
        self.assertIn("Preview: https://p1.preview.example.com (slot p1)", body)

    def test_guard_done_does_not_duplicate_preview_url_when_already_in_report(self):
        self.commit("feature.txt")
        self.hive("set", "s15", "role=guard", "status=reviewing")
        st_path = self.tmp / "hivehome/state/demo/slices/s15/state.json"
        st = json.loads(st_path.read_text())
        st["preview"] = {"slot": "p1", "url": "https://p1.preview.example.com", "port": 21100}
        st_path.write_text(json.dumps(st, indent=2) + "\n")
        self.report.write_text(self.report.read_text() + "\nTry it at https://p1.preview.example.com\n")
        r = self.done("--summary", str(self.summary), "--report", str(self.report), "--open-hm", "0", role="guard")
        self.assertEqual(r.returncode, 0, r.stderr)
        creates = [c for c in self.gh_calls() if c.startswith("pr create")]
        body = Path(re.search(r"--body-file (\S+)", creates[0]).group(1)).read_text()
        self.assertEqual(body.count("https://p1.preview.example.com"), 1)


if __name__ == "__main__":
    unittest.main()
