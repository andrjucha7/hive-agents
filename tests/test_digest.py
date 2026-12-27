"""Tests for S5: tier-1 auto-merge digest (`hive digest`) and second-model reviewer check."""

from __future__ import annotations

import json
import unittest
from pathlib import Path
from unittest import mock

from test_hive import HiveCase, sh


class TestDigestAndFastLane(HiveCase):
    def _write_state(self, sid: str, st: dict) -> None:
        sd = self.home / "state" / "demo" / "slices" / sid
        sd.mkdir(parents=True, exist_ok=True)
        (sd / "state.json").write_text(json.dumps({"slice": sid, **st}, indent=2) + "\n")

    def test_digest_groups_auto_merged_signoff_and_in_flight(self):
        self._write_state("s1", {
            "status": "merged", "merged_by": "hive merge", "merged_at": "2026-12-20T06:00:00Z",
            "pr": 101, "reviewed_by": "pi:gemini", "open_hm": 0, "diff_lines": 80,
        })
        self._write_state("s2", {
            "status": "pr-open", "fast": False, "fast_off": "it changes high-risk paths (Makefile)",
            "pr": 102, "reviewed_by": "pi:gemini", "open_hm": 0,
        })
        self._write_state("s3", {
            "status": "building", "role": "worker",
        })
        r = self.hive("digest")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("Merged automatically", r.stdout)
        self.assertIn("s1", r.stdout)
        self.assertIn("#101", r.stdout)
        self.assertIn("Needs your sign-off", r.stdout)
        self.assertIn("s2", r.stdout)
        self.assertIn("high-risk", r.stdout)
        self.assertIn("In flight", r.stdout)
        self.assertIn("s3", r.stdout)

    def test_digest_json_and_since_filter(self):
        self._write_state("old", {
            "status": "merged", "merged_by": "hive merge", "merged_at": "2026-12-01T00:00:00Z",
            "pr": 50, "reviewed_by": "pi:gemini",
        })
        self._write_state("new", {
            "status": "merged", "merged_by": "hive merge", "merged_at": "2026-12-20T07:00:00Z",
            "pr": 105, "reviewed_by": "codex:gpt-5.4",
        })
        r = self.hive("digest", "--json", "--since", "2026-12-19T00:00:00Z")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        data = json.loads(r.stdout)
        self.assertEqual([x["slice"] for x in data["merged_auto"]], ["new"])

    def test_fast_lane_accepts_codex_as_second_model_reviewer(self):
        import importlib.machinery
        import importlib.util
        import os
        from test_hive import HIVE_PY

        spec = importlib.util.spec_from_loader("h", importlib.machinery.SourceFileLoader("h", str(HIVE_PY)))
        m = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(m)
        # its own project, also when the tests run in a hive session
        with mock.patch.dict(os.environ, HIVE_HOME=str(self.home), HIVE_MAIN=str(self.main)):
            pr = m.Project.find()
        sha = sh(["git", "rev-parse", "origin/main"], self.main).stdout.strip()
        st = {
            "slice": "s1", "fast": True, "status": "pr-open",
            "reviewed_by": "codex:gpt-5.4", "open_hm": 0, "pushed_sha": sha,
            "last_test": "pass",
        }
        info = {
            "state": "OPEN", "isDraft": False, "mergeable": "MERGEABLE",
            "headRefOid": sha, "files": [{"path": "src/a.py"}],
            "statusCheckRollup": [{"conclusion": "SUCCESS", "status": "COMPLETED", "name": "ci"}],
        }
        self.assertEqual(m.fast_lane_problems(pr, "s1", st, info), [])


if __name__ == "__main__":
    unittest.main()
