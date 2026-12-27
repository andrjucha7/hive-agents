"""Tests for S12: server-side commit-rule check (`hive check-commits`) and worker push-credential stripping."""

from __future__ import annotations

import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class TestCheckCommitsAndWorkerCreds(HiveCase):
    def test_check_commits_passes_on_empty_messages(self):
        sh(["git", "checkout", "-q", "-b", "feat"], self.main, self.env)
        (self.main / "a.txt").write_text("ok\n")
        sh(["git", "add", "a.txt"], self.main, self.env)
        self.assertEqual(sh(EMPTY, self.main, self.env).returncode, 0)
        r = self.hive("check-commits", "--base", "origin/main")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("1 commits clean", r.stdout)

    def test_check_commits_fails_on_non_empty_or_ai_signed_commit(self):
        sh(["git", "checkout", "-q", "-b", "bad"], self.main, self.env)
        (self.main / "a.txt").write_text("bad\n")
        sh(["git", "add", "a.txt"], self.main, self.env)
        sh(["git", "commit", "-q", "-m", "feat: something\n\nCo-Authored-By: Claude"], self.main, self.env)
        r = self.hive("check-commits", "--base", "origin/main")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("commit", (r.stdout + r.stderr).lower())

    def test_worker_spawn_strips_push_credentials(self):
        brief = self.tmp / "brief.md"
        brief.write_text("# S12: creds\n\nbuild it\n")
        r = self.hive("spawn", "s12", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        launches = (self.tmp / "hc.log").read_text()
        self.assertIn("GIT_TERMINAL_PROMPT=0", launches)
        self.assertIn("GIT_ASKPASS=/bin/false", launches)
        self.assertIn("GH_TOKEN=", launches)
        self.assertIn("GITHUB_TOKEN=", launches)


if __name__ == "__main__":
    unittest.main()
