"""Tests for S15: spawning a guard on the worker's local commits without a PR or remote branch.
Run: python3 -m unittest discover -s tests -v
"""
import json
import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class GuardSpawnLocal(HiveCase):
    def test_guard_starts_on_worker_local_commits_with_no_pr_or_remote_branch(self):
        brief = self.tmp / "brief.md"
        brief.write_text("# S15: local guard\n\nbuild it\n")
        r = self.hive("spawn", "s15", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        wt = Path(json.loads(r.stdout)["worktree"])

        (wt / "feature.txt").write_text("hello\n")
        sh(["git", "add", "feature.txt"], wt, self.env)
        self.assertEqual(sh(EMPTY, wt, self.env).returncode, 0)
        worker_head = sh(["git", "rev-parse", "HEAD"], wt, self.env).stdout.strip()

        summary = self.tmp / "summary.md"
        summary.write_text("## What you can do now\nHello.\n")
        env = {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s15", "HIVE_ROLE": "worker"}
        r = self.hive("done", "--summary", str(summary), env=env, cwd=wt)
        self.assertEqual(r.returncode, 0, r.stderr)

        # No PR and no remote branch exist yet
        self.assertNotIn("pr", self.state("s15"))
        remote = sh(["git", "rev-parse", "--verify", "-q", "refs/heads/hive/s15"], self.origin).stdout.strip()
        self.assertEqual(remote, "")

        # Guard starts in the same worktree on the worker's local commits
        r = self.hive("spawn", "s15", "--role", "guard", "--claude")
        self.assertEqual(r.returncode, 0, r.stderr)
        spawned = json.loads(r.stdout)
        self.assertEqual(Path(spawned["worktree"]), wt)
        self.assertEqual(sh(["git", "rev-parse", "HEAD"], wt, self.env).stdout.strip(), worker_head)
        st = self.state("s15")
        self.assertEqual(st["role"], "guard")
        self.assertEqual(st["status"], "reviewing")


if __name__ == "__main__":
    unittest.main()
