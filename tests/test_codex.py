"""Tests for the Codex worker adapter (S3, H-1)."""

from __future__ import annotations

import json
import unittest
from pathlib import Path

from test_hive import HiveCase


class TestCodexWorker(HiveCase):
    def _stub_codex(self, ok: bool = True, version: str = "codex-cli 0.179.0"):
        p = self.bin / "codex"
        p.write_text(
            "#!/bin/sh\n"
            f'if [ "$1" = "--version" ]; then echo "{version}"; exit 0; fi\n'
            'if [ "$1" = "login" ] && [ "$2" = "status" ]; then\n'
            + ("  echo 'Logged in'; exit 0\n" if ok else "  echo 'Not logged in' >&2; exit 1\n")
            + "fi\nexit 0\n"
        )
        p.chmod(0o755)

    def _brief(self, text: str = "# S1: codex slice\n\nbuild it\n") -> str:
        p = self.tmp / "brief.md"
        p.write_text(text)
        return str(p)

    def test_codex_worker_spawns_with_model_effort_and_note(self):
        self._stub_codex(ok=True)
        (self.main / ".hive.toml").write_text(
            self.TOML + '\n[agents.worker]\ncmd = "codex"\nmodel = "gpt-5.4"\neffort = "high"\n'
        )
        r = self.hive("spawn", "S1", "--task-file", self._brief())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        launches = (self.tmp / "hc.log").read_text()
        self.assertIn("codex -a never -s workspace-write", launches)
        self.assertIn("-m gpt-5.4", launches)
        self.assertIn('model_reasoning_effort="high"', launches)
        prompt = next(self.home.rglob("prompts/worker.md")).read_text()
        self.assertIn("Running in Codex", prompt)

    def test_codex_worker_falls_back_to_claude_when_not_logged_in(self):
        self._stub_codex(ok=False)
        (self.main / ".hive.toml").write_text(self.TOML + '\n[agents.worker]\ncmd = "codex"\n')
        r = self.hive("spawn", "S1", "--task-file", self._brief())
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        launches = (self.tmp / "hc.log").read_text()
        self.assertIn("claude --permission-mode auto", launches)
        self.assertEqual(json.loads(r.stdout)["agent"], "claude")
        self.assertEqual(self.state("s1")["agent"], "claude")

    def test_spawn_codex_flag_runs_single_slice_on_codex(self):
        self._stub_codex(ok=True)
        r = self.hive("spawn", "S1", "--task-file", self._brief(), "--codex")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        launches = (self.tmp / "hc.log").read_text()
        self.assertIn("codex -a never -s workspace-write", launches)
        self.assertEqual(json.loads(r.stdout)["agent"], "codex")
        self.assertEqual(self.state("s1")["agent"], "codex")

    def test_doctor_checks_codex_cli_login_and_skills(self):
        self._stub_codex(ok=False)
        (self.main / ".hive.toml").write_text(
            self.TOML + '\n[agents.worker]\ncmd = "codex"\nneeds_skills = ["tdd"]\n'
        )
        fake_home = self.tmp / "fakehome"
        (fake_home / ".agents/skills/tdd").mkdir(parents=True)
        (fake_home / ".agents/skills/tdd/SKILL.md").write_text("---\nname: tdd\ndescription: x\n---\n")
        env = {**self.env, "HOME": str(fake_home)}
        import subprocess
        from test_hive import HIVE
        r = subprocess.run([str(HIVE), "doctor"], cwd=self.main, env=env, text=True, capture_output=True)
        self.assertIn("cli codex (worker):", r.stdout)
        self.assertIn("falls back to claude", r.stdout)
        self.assertIn("ok   skill tdd (worker, codex):", r.stdout)


if __name__ == "__main__":
    unittest.main()
