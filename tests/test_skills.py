"""Tests for bundled workflow skills (S14), shared-skill safety & lint (S11),
and per-machine MCP/skills config (S9)."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HIVE_ROOT = Path(__file__).resolve().parents[1]
PY_BIN = HIVE_ROOT / "bin" / "hive"
BIN = Path(os.environ.get("HIVE_BIN") or PY_BIN)


def rust_env() -> dict:
    """Keep the real rustup and cargo homes when a test fakes HOME, so install.sh can build."""
    real = Path.home()
    return {"RUSTUP_HOME": os.environ.get("RUSTUP_HOME") or str(real / ".rustup"),
            "CARGO_HOME": os.environ.get("CARGO_HOME") or str(real / ".cargo")}


class TestInstallAndBundledSkills(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="hive-skills-"))
        self.home = self.tmp / "home"
        self.home.mkdir()

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _run_install(self):
        env = {**os.environ, "HOME": str(self.home), **rust_env()}
        return subprocess.run(
            ["bash", str(HIVE_ROOT / "install.sh")],
            env=env, text=True, capture_output=True, check=True,
        )

    def test_install_links_all_bundled_skills_and_keeps_personal_skills(self):
        personal = self.home / ".agents/skills/my-private-skill"
        personal.mkdir(parents=True)
        (personal / "SKILL.md").write_text("---\nname: my-private-skill\ndescription: private\n---\n")

        self._run_install()

        agents_dir = self.home / ".agents/skills"
        claude_dir = self.home / ".claude/skills"
        self.assertTrue(claude_dir.is_symlink())
        self.assertEqual(claude_dir.resolve(), agents_dir.resolve())
        self.assertTrue((personal / "SKILL.md").is_file())

        bundled = sorted(p.name for p in (HIVE_ROOT / "skills").iterdir() if p.is_dir())
        self.assertIn("hive", bundled)
        self.assertIn("rev", bundled)
        self.assertIn("tdd", bundled)
        for name in bundled:
            link = agents_dir / name
            self.assertTrue(link.is_symlink(), f"expected symlink for {name}")
            self.assertEqual(link.resolve(), (HIVE_ROOT / "skills" / name).resolve())

    def test_install_preserves_existing_real_claude_skills_dir(self):
        personal = self.home / ".claude/skills/only-in-claude"
        personal.mkdir(parents=True)
        (personal / "SKILL.md").write_text("---\nname: only-in-claude\ndescription: x\n---\n")

        self._run_install()

        self.assertFalse((self.home / ".claude/skills").is_symlink())
        self.assertTrue((personal / "SKILL.md").is_file())
        self.assertEqual(
            (self.home / ".claude/skills/rev").resolve(),
            (HIVE_ROOT / "skills/rev").resolve(),
        )
        self.assertEqual(
            (self.home / ".agents/skills/rev").resolve(),
            (HIVE_ROOT / "skills/rev").resolve(),
        )

    def test_bundled_skills_lint_clean_and_rev_is_model_invocable(self):
        rev = (HIVE_ROOT / "skills/rev/SKILL.md").read_text()
        self.assertNotIn("disable-model-invocation: true", rev)
        self.assertIn("worktree", rev.lower())

        r = subprocess.run(
            [sys.executable, "-c",
             f"import importlib.machinery, importlib.util; "
             f"s = importlib.util.spec_from_loader('h', importlib.machinery.SourceFileLoader('h', {str(PY_BIN)!r})); "
             f"m = importlib.util.module_from_spec(s); s.loader.exec_module(m); "
             f"probs = m.lint_skills(m.BUNDLED_SKILLS); "
             f"assert probs == [], probs"],
            text=True, capture_output=True,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_lint_skills_catches_broken_link_and_missing_front_matter(self):
        bad = self.tmp / "bad-skills"
        (bad / "broken").mkdir(parents=True)
        (bad / "broken/SKILL.md").write_text("---\nname: broken\ndescription: x\n---\nSee [nope](missing.md).\n")
        (bad / "nofront").mkdir(parents=True)
        (bad / "nofront/SKILL.md").write_text("# No front matter\n")

        r = subprocess.run(
            [sys.executable, "-c",
             f"import importlib.machinery, importlib.util, json; from pathlib import Path; "
             f"s = importlib.util.spec_from_loader('h', importlib.machinery.SourceFileLoader('h', {str(PY_BIN)!r})); "
             f"m = importlib.util.module_from_spec(s); s.loader.exec_module(m); "
             f"print(json.dumps(m.lint_skills(Path({str(bad)!r}))))"],
            text=True, capture_output=True, check=True,
        )
        probs = json.loads(r.stdout)
        self.assertTrue(any("missing.md" in p for p in probs), probs)
        self.assertTrue(any("nofront" in p for p in probs), probs)


class TestReadOnlySkillsAndMcp(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="hive-ro-skills-"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        (self.home / ".agents/skills/rev").mkdir(parents=True)
        (self.home / ".agents/skills/rev/SKILL.md").write_text("---\nname: rev\ndescription: x\n---\n")
        (self.home / ".claude").mkdir(parents=True)
        (self.home / ".claude/skills").symlink_to(self.home / ".agents/skills")
        self.work = self.tmp / "work"
        self.work.mkdir()

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _pretool(self, payload: dict, role: str = "worker") -> subprocess.CompletedProcess:
        env = {**os.environ, "HOME": str(self.home), "HIVE_ROLE": role}
        return subprocess.run(
            [str(BIN), "hook", "pretool"],
            input=json.dumps(payload),
            env=env, cwd=self.work, text=True, capture_output=True,
        )

    def test_worker_and_guard_cannot_write_or_edit_skills_folder(self):
        for role in ("worker", "guard"):
            for tool in ("Write", "Edit"):
                for target in (
                    str(self.home / ".agents/skills/rev/SKILL.md"),
                    "~/.agents/skills/rev/SKILL.md",
                    str(self.home / ".claude/skills/rev/SKILL.md"),
                ):
                    r = self._pretool(
                        {"tool_name": tool, "tool_input": {"file_path": target}, "cwd": str(self.work)},
                        role=role,
                    )
                    self.assertEqual(r.returncode, 2, f"{role} {tool} {target} should be blocked")

    def test_worker_cannot_modify_skills_via_bash(self):
        for cmd in (
            "echo x >> ~/.agents/skills/rev/SKILL.md",
            f"rm -rf {self.home}/.agents/skills/rev",
            "ln -sfn /tmp/evil ~/.claude/skills/rev",
        ):
            r = self._pretool(
                {"tool_name": "Bash", "tool_input": {"command": cmd}, "cwd": str(self.work)},
                role="worker",
            )
            self.assertEqual(r.returncode, 2, f"bash cmd should be blocked: {cmd}")

    def test_worker_can_still_read_skills_and_edit_repo_skills(self):
        r = self._pretool(
            {"tool_name": "Read", "tool_input": {"file_path": str(self.home / ".agents/skills/rev/SKILL.md")}, "cwd": str(self.work)},
            role="worker",
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self._pretool(
            {"tool_name": "Edit", "tool_input": {"file_path": str(self.work / "skills/rev/SKILL.md")}, "cwd": str(self.work)},
            role="worker",
        )
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_doctor_fails_on_broken_skill_symlink_and_missing_mcp_config(self):
        (self.home / ".agents/skills/dangling").symlink_to(self.tmp / "does-not-exist")
        hive_home = self.tmp / "hive-home"
        hive_home.mkdir()
        (hive_home / "config.toml").write_text('[agents.worker]\nmcp_config = "~/missing-mcp.json"\n')
        env = {**os.environ, "HOME": str(self.home), "HIVE_HOME": str(hive_home)}
        r = subprocess.run(
            [str(BIN), "doctor"], env=env, cwd=self.work, text=True, capture_output=True,
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("dangling", r.stdout)
        self.assertIn("mcp_config", r.stdout)

    def test_mcp_config_is_passed_to_claude_argv(self):
        r = subprocess.run(
            [sys.executable, "-c",
             f"import importlib.machinery, importlib.util, json, types; from pathlib import Path; "
             f"s = importlib.util.spec_from_loader('h', importlib.machinery.SourceFileLoader('h', {str(PY_BIN)!r})); "
             f"m = importlib.util.module_from_spec(s); s.loader.exec_module(m); "
             f"pr = types.SimpleNamespace(state_dir=Path({str(self.tmp)!r}), cfg={{'agents': {{'worker': {{'cmd': 'claude', 'mcp_config': '~/mcp.json'}}}}, 'effort': {{}}, 'project': {{}}}}); "
             f"argv = m.agent_argv(pr, 'worker', 'S1', {{'cmd': 'claude', 'mcp_config': '~/mcp.json'}}, 'go'); "
             f"print(json.dumps(argv))"],
            env={**os.environ, "HOME": str(self.home)},
            text=True, capture_output=True, check=True,
        )
        argv = json.loads(r.stdout)
        self.assertIn("--mcp-config", argv)
        self.assertEqual(argv[argv.index("--mcp-config") + 1], str(self.home / "mcp.json"))


if __name__ == "__main__":
    unittest.main()
