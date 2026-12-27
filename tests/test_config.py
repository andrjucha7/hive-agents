"""Tests for S13: user-wide defaults in $HIVE_HOME/config.toml.
Merge order: DEFAULTS < $HIVE_HOME/config.toml < .hive.toml < $HIVE_HOME/projects/<name>.toml.
Run: python3 -m unittest discover -s tests -v
"""
import json
import textwrap
import unittest
from pathlib import Path

from test_hive import HiveCase


class GlobalConfig(HiveCase):
    def write_global(self, text: str) -> Path:
        self.home.mkdir(parents=True, exist_ok=True)
        p = self.home / "config.toml"
        p.write_text(textwrap.dedent(text))
        return p

    def write_local(self, text: str, name: str = "demo") -> Path:
        d = self.home / "projects"
        d.mkdir(parents=True, exist_ok=True)
        p = d / f"{name}.toml"
        p.write_text(textwrap.dedent(text))
        return p

    def cfg_json(self) -> dict:
        r = self.hive("config")
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    def test_global_defaults_apply_and_merge_in_order(self):
        # Project .hive.toml sets project.cap = 1, but not guard_cap, model, agents, effort, quota.
        g = self.write_global("""
            [project]
            cap = 4
            guard_cap = 3
            model = "sonnet"

            [quota]
            min_remaining = 25

            [effort]
            worker = "medium"
            guard = "high"

            [agents.worker]
            cmd = "claude"
            model = "opus"

            [agents.guard]
            cmd = "pi"
            model = "provider/guard-model"
            effort = "high"
        """)
        data = self.cfg_json()
        cfg = data["config"]
        # Global config is listed first in files
        self.assertEqual(data["files"][0], str(g))
        self.assertEqual(data["files"][1], str(self.main / ".hive.toml"))
        # .hive.toml (cap = 1) beats global (cap = 4)
        self.assertEqual(cfg["project"]["cap"], 1)
        # Global defaults apply where .hive.toml does not set them
        self.assertEqual(cfg["project"]["guard_cap"], 3)
        self.assertEqual(cfg["project"]["model"], "sonnet")
        self.assertEqual(cfg["quota"]["min_remaining"], 25)
        self.assertEqual(cfg["effort"], {"worker": "medium", "guard": "high"})
        self.assertEqual(cfg["agents"]["worker"], {"cmd": "claude", "model": "opus"})
        self.assertEqual(cfg["agents"]["guard"]["model"], "provider/guard-model")

        # Project-local override (~/.hive/projects/demo.toml) beats both global and .hive.toml,
        # and nested tables merge cleanly.
        loc = self.write_local("""
            [project]
            cap = 6

            [agents.guard]
            effort = "medium"
        """)
        data = self.cfg_json()
        cfg = data["config"]
        self.assertEqual(data["files"], [str(g), str(self.main / ".hive.toml"), str(loc)])
        self.assertEqual(cfg["project"]["cap"], 6)
        self.assertEqual(cfg["project"]["guard_cap"], 3)
        self.assertEqual(cfg["agents"]["guard"], {"cmd": "pi", "model": "provider/guard-model", "effort": "medium"})

    def test_absent_global_config_is_omitted_from_files(self):
        data = self.cfg_json()
        self.assertEqual(data["files"], [str(self.main / ".hive.toml")])

    def test_global_config_cannot_hijack_project_name_or_repo(self):
        # Remove name and repo from .hive.toml to prove global config does not inject them.
        (self.main / ".hive.toml").write_text("[commands]\ntest = \"true\"\n")
        self.write_global("""
            [project]
            name = "hijacked"
            repo = "evil/other"
            cap = 4
        """)
        data = self.cfg_json()
        cfg = data["config"]
        self.assertEqual(cfg["project"]["cap"], 4)
        self.assertNotIn("name", cfg["project"])
        self.assertNotIn("repo", cfg["project"])
        # State dir still uses the repo folder name ("demo"), not "hijacked".
        self.assertTrue((self.home / "state" / "demo").exists())
        self.assertFalse((self.home / "state" / "hijacked").exists())

    def test_doctor_outside_project_reads_global_config(self):
        self.write_global("""
            [agents.worker]
            cmd = "bogus-cli"
        """)
        outside = self.tmp / "outside"
        outside.mkdir()
        r = self.hive("doctor", cwd=outside)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("bogus-cli", r.stdout + r.stderr)

    def test_malformed_global_config_fails_cleanly_naming_file(self):
        g = self.write_global("[project\ncap = 4\n")
        r = self.hive("config")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(str(g), r.stderr)
        self.assertNotIn("Traceback", r.stderr)


if __name__ == "__main__":
    unittest.main()
