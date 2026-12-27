"""Tests for S3 part 2: agy read-only cross-check (`hive crosscheck <slice>`)."""

from __future__ import annotations

import json
import unittest
from pathlib import Path

from test_hive import HiveCase, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]


class TestAgyCrosscheck(HiveCase):
    def _stub_agy(self, payload: str, exit_code: int = 0) -> Path:
        log = self.tmp / "agy.log"
        p = self.bin / "agy"
        p.write_text(
            "#!/bin/sh\n"
            'if [ "$1" = "--version" ]; then echo "1.5.30"; exit 0; fi\n'
            f'printf "%s\\n" "$@" > {str(log)!r}\n'
            f"cat <<'EOF'\n{payload}\nEOF\n"
            f"exit {exit_code}\n"
        )
        p.chmod(0o755)
        return log

    def _spawn_with_commit(self, sid: str = "s1") -> Path:
        brief = self.tmp / "brief.md"
        brief.write_text(f"# {sid}: test slice\n\nadd hello.txt\n")
        r = self.hive("spawn", sid, "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        wt = Path(json.loads(r.stdout)["worktree"])
        (wt / "hello.txt").write_text("hello\n")
        sh(["git", "add", "hello.txt"], wt, self.env)
        self.assertEqual(sh(EMPTY, wt, self.env).returncode, 0)
        return wt

    def test_crosscheck_runs_agy_in_plan_sandbox_mode_and_saves_report(self):
        log = self._stub_agy(json.dumps({
            "conversation_id": "conv-123",
            "status": "SUCCESS",
            "response": "H1: missing null check in hello.txt",
            "duration_seconds": 4.2,
        }))
        self._spawn_with_commit("s1")
        r = self.hive("crosscheck", "s1", "--model", "gemini-2.5-pro", "--effort", "high")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("missing null check", r.stdout)

        argv = log.read_text().splitlines()
        self.assertIn("--mode", argv)
        self.assertEqual(argv[argv.index("--mode") + 1], "plan")
        self.assertIn("--sandbox", argv)
        self.assertIn("--output-format", argv)
        self.assertEqual(argv[argv.index("--output-format") + 1], "json")
        self.assertIn("--model", argv)
        self.assertEqual(argv[argv.index("--model") + 1], "gemini-2.5-pro")
        self.assertIn("--effort", argv)
        self.assertEqual(argv[argv.index("--effort") + 1], "high")
        self.assertTrue(any(a.startswith("--print=") for a in argv), argv)

        report = self.home / "state/demo/slices/s1/crosscheck.md"
        self.assertTrue(report.is_file())
        self.assertIn("missing null check", report.read_text())
        st = self.state("s1")
        self.assertEqual(st["crosscheck"]["status"], "SUCCESS")
        self.assertEqual(st["crosscheck"]["conversation_id"], "conv-123")

    def test_crosscheck_ignores_zero_exit_code_when_json_status_is_not_success(self):
        """H-1: agy's headless exit code is not trusted; hive reads the JSON status."""
        self._stub_agy(json.dumps({
            "conversation_id": "conv-err",
            "status": "ERROR",
            "response": "rate limited",
        }), exit_code=0)
        self._spawn_with_commit("s1")
        r = self.hive("crosscheck", "s1")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("ERROR", r.stdout + r.stderr)

    def test_crosscheck_fails_on_non_json_output_even_with_exit_zero(self):
        self._stub_agy("not json at all", exit_code=0)
        self._spawn_with_commit("s1")
        r = self.hive("crosscheck", "s1")
        self.assertNotEqual(r.returncode, 0)

    def test_crosscheck_json_output(self):
        self._stub_agy(json.dumps({
            "conversation_id": "conv-j",
            "status": "SUCCESS",
            "response": "No issues found.",
            "duration_seconds": 1.5,
        }))
        self._spawn_with_commit("s1")
        r = self.hive("crosscheck", "s1", "--json")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        data = json.loads(r.stdout)
        self.assertEqual(data["slice"], "s1")
        self.assertEqual(data["status"], "SUCCESS")
        self.assertEqual(data["response"], "No issues found.")
        self.assertEqual(data["conversation_id"], "conv-j")


if __name__ == "__main__":
    unittest.main()
