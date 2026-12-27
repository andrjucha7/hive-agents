"""Tests for S15: `hive status` and queen notifications say "built, not pushed" until the guard finishes.
Run: python3 -m unittest discover -s tests -v
"""
import json
import textwrap
import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class StatusNotPushed(HiveCase):
    def setUp(self):
        super().setUp()
        (self.bin / "gh").write_text(textwrap.dedent("""\
            #!/bin/sh
            case "$1 $2" in
              "pr create") echo https://github.com/me/demo/pull/15 ;;
            esac
        """))
        (self.bin / "gh").chmod(0o755)
        brief = self.tmp / "brief.md"
        brief.write_text("# S15: status\n\nbuild it\n")
        r = self.hive("spawn", "s15", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.wt = Path(json.loads(r.stdout)["worktree"])

    def role_env(self, role="worker"):
        return {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s15", "HIVE_ROLE": role}

    def test_status_and_queen_note_say_built_not_pushed_until_guard_finishes(self):
        (self.wt / "feature.txt").write_text("x\n")
        sh(["git", "add", "feature.txt"], self.wt, self.env)
        self.assertEqual(sh(EMPTY, self.wt, self.env).returncode, 0)

        summary = self.tmp / "summary.md"
        summary.write_text("## What you can do now\nX.\n")
        r = self.hive("done", "--summary", str(summary), env=self.role_env("worker"), cwd=self.wt)
        self.assertEqual(r.returncode, 0, r.stderr)

        # Queen inbox / notification says "built, not pushed"
        inbox = self.hive("inbox").stdout
        self.assertIn("built, not pushed", inbox)

        # hive status (both human and --json) says "built, not pushed"
        st_out = self.hive("status").stdout
        self.assertIn("built, not pushed", st_out)
        st_json = json.loads(self.hive("status", "--json").stdout)
        row = next(s for s in st_json["slices"] if s["slice"] == "s15")
        self.assertEqual(row["status"], "built")
        self.assertEqual(row["note"], "built, not pushed")

        # While the guard is reviewing (not finished yet), status still says "built, not pushed"
        r = self.hive("spawn", "s15", "--role", "guard", "--claude")
        self.assertEqual(r.returncode, 0, r.stderr)
        st_json = json.loads(self.hive("status", "--json").stdout)
        row = next(s for s in st_json["slices"] if s["slice"] == "s15")
        self.assertEqual(row["status"], "reviewing")
        self.assertEqual(row["note"], "built, not pushed")

        # Once the guard finishes, the PR is open and the note clears
        report = self.tmp / "report.md"
        report.write_text("Full report.\n")
        r = self.hive(
            "done", "--summary", str(summary), "--report", str(report), "--open-hm", "0",
            env=self.role_env("guard"), cwd=self.wt,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        st_json = json.loads(self.hive("status", "--json").stdout)
        row = next(s for s in st_json["slices"] if s["slice"] == "s15")
        self.assertEqual(row["status"], "pr-open")
        self.assertEqual(row["pr"], 15)
        self.assertEqual(row["note"], "")


if __name__ == "__main__":
    unittest.main()
