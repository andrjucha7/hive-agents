"""Tests for scripts/statusline.sh: the line itself, and its setup in a made-up home folder."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "statusline.sh"
ITEMS = ["current-dir", "git-branch", "total-input-tokens", "total-output-tokens",
         "context-used", "context-remaining", "five-hour-limit", "weekly-limit"]
# Like the real one, `codex features list` fails when config.toml is not valid.
FAKE_CODEX = f"""#!{sys.executable}
import os, sys
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib
home = os.environ.get("CODEX_HOME") or os.environ["HOME"] + "/.codex"
try:
    tomllib.load(open(home + "/config.toml", "rb"))
except FileNotFoundError:
    pass
except Exception as e:
    sys.exit(f"Error: {{e}}")
"""


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.home = self.tmp / "a home"
        self.home.mkdir()
        self.bin = self.tmp / "bin"
        self.bin.mkdir()

    def run_script(self, *args, stdin="", script=SCRIPT):
        env = {"HOME": str(self.home), "PATH": f"{self.bin}:/usr/local/bin:/usr/bin:/bin"}
        return subprocess.run(["bash", str(script), *args], input=stdin, env=env, capture_output=True, text=True, timeout=30)


class Line(Base):
    def setUp(self):
        super().setUp()
        self.repo = self.tmp / "hive"
        subprocess.run(["git", "init", "-q", "-b", "main", str(self.repo)], check=True)
        self.claude = {
            "workspace": {"current_dir": str(self.repo)},
            "context_window": {"total_input_tokens": 234813, "total_output_tokens": 368, "context_window_size": 400000,
                               "used_percentage": 59, "remaining_percentage": 41},
            "rate_limits": {"five_hour": {"used_percentage": 1.2}, "seven_day": {"used_percentage": 14}},
        }

    def line(self, data):
        r = self.run_script(stdin=data if isinstance(data, str) else json.dumps(data))
        self.assertEqual((r.returncode, r.stderr), (0, ""))
        if r.stdout:
            self.assertTrue(r.stdout.startswith("\033[2m") and r.stdout.endswith("\033[0m"), r.stdout)
        return r.stdout[4:-4]

    def test_full_line_of_claude(self):
        self.assertEqual(self.line(self.claude),
                         "hive (main) | 234813 in / 368 out | ctx 59.0% used / 41.0% left | 5h:1% 7d:14%")

    def test_line_of_agy_counts_only_the_gemini_limits(self):
        self.claude.pop("rate_limits")
        self.claude["quota"] = {"3p-5h": {"remaining_fraction": 0.1}, "gemini-5h": {"remaining_fraction": 0.9595},
                                "gemini-weekly": {"remaining_fraction": 0.8261}}
        self.assertTrue(self.line(self.claude).endswith("41.0% left | 5h:4% 7d:17%"))

    def test_leaves_out_what_is_missing(self):
        d = self.claude
        del d["rate_limits"]["five_hour"]
        self.assertTrue(self.line(d).endswith("left | 7d:14%"))
        del d["rate_limits"]
        d["context_window"]["used_percentage"] = d["context_window"]["remaining_percentage"] = None
        self.assertEqual(self.line(d), "hive (main) | 234813 in / 368 out")
        d["context_window"] = {"total_input_tokens": 0, "total_output_tokens": 0, "context_window_size": 0,
                               "used_percentage": 0, "remaining_percentage": 0}
        self.assertEqual(self.line(d), "hive (main)")
        plain = self.tmp / "plain folder"
        plain.mkdir()
        self.assertEqual(self.line({"cwd": str(plain)}), "plain folder")
        self.assertEqual(self.line({"cwd": "/gone/away"}), "away")

    def test_survives_broken_input(self):
        for bad in ("", "{", "[]", "null", '"x"', "{}"):
            self.assertEqual(self.line(bad), "", bad)
        odd = {"cwd": str(self.repo), "context_window": "x", "rate_limits": {"five_hour": 3, "seven_day": {"used_percentage": "y"}}}
        self.assertEqual(self.line(odd), "hive (main)")

    def test_no_escape_codes_from_a_folder_name(self):
        self.assertEqual(self.line({"cwd": "/x/a\033[31mb\nc"}), "a[31mbc")

    def test_no_escape_codes_from_a_branch_name(self):
        repo = self.tmp / "escaped"
        subprocess.run(["git", "init", "-q", "-b", "feat/\u009b31mred", str(repo)], check=True)
        self.assertEqual(self.line({"cwd": str(repo)}), "escaped (feat/31mred)")

    def test_empty_current_dir_and_root_folder(self):
        self.assertEqual(self.line({"workspace": {"current_dir": ""}, "cwd": str(self.repo)}), "hive (main)")
        self.assertEqual(self.line({"cwd": "/"}), "/")


class Setup(Base):
    def setUp(self):
        super().setUp()
        self.add_cli("claude", "agy", "codex")
        self.claude = self.home / ".claude/settings.json"
        self.agy = self.home / ".gemini/antigravity-cli/settings.json"
        self.codex = self.home / ".codex/config.toml"
        self.copy = self.home / ".hive/statusline.sh"
        for f in (self.claude, self.agy, self.codex):
            f.parent.mkdir(parents=True)

    def add_cli(self, *names):
        for cli in names:
            (self.bin / cli).write_text(FAKE_CODEX if cli == "codex" else "#!/bin/sh\n")
            (self.bin / cli).chmod(0o755)

    def write(self, claude='{"model": "opus"}', agy='{"trustedWorkspaces": ["/w"]}', codex='model = "x"\n\n[tui]\ntheme = "dark"\n'):
        for f, text in ((self.claude, claude), (self.agy, agy), (self.codex, codex)):
            f.write_text(text)
            f.chmod(0o600)

    def ok(self, *args, code=0):
        r = self.run_script(*args)
        self.assertEqual((r.returncode, r.stderr), (code, ""), r.stdout)
        return r.stdout

    def files(self):
        return {str(p): p.read_bytes() for p in self.home.rglob("*") if p.is_file()}

    def test_install_keeps_other_settings_mode_and_a_backup(self):
        self.write()
        before = {f: f.read_bytes() for f in (self.claude, self.agy, self.codex)}
        out = self.ok("install")
        self.assertEqual(json.loads(self.claude.read_text())["model"], "opus")
        self.assertEqual(json.loads(self.agy.read_text())["trustedWorkspaces"], ["/w"])
        self.assertEqual(tomllib.loads(self.codex.read_text()), {"model": "x", "tui": {"theme": "dark", "status_line": ITEMS}})
        for f, old in before.items():
            self.assertIn(str(f), out)
            self.assertEqual(f.stat().st_mode & 0o777, 0o600)
            backup, = f.parent.glob(f.name + ".hive-backup-*")
            self.assertEqual((backup.read_bytes(), backup.stat().st_mode & 0o777), (old, 0o600))
        # The command works as the CLIs run it: through a shell, also with a space in the path.
        for f in (self.claude, self.agy):
            s = json.loads(f.read_text())["statusLine"]
            self.assertEqual(s["type"], "command")
            r = subprocess.run(["sh", "-c", s["command"]], input='{"cwd": "/x/demo"}', capture_output=True, text=True)
            self.assertIn("demo", r.stdout)

    def test_second_install_changes_nothing(self):
        self.write()
        self.ok("install")
        before = self.files()
        self.assertEqual(self.ok("install").count("already"), 3)
        self.assertEqual(self.files(), before)

    def test_install_from_the_copy_and_update_of_the_copy(self):
        self.write()
        self.ok("install")
        self.assertEqual(self.run_script("install", script=self.copy).returncode, 0)
        self.assertEqual(self.copy.read_bytes(), SCRIPT.read_bytes())
        self.copy.write_text("old")
        self.ok("install")
        self.assertEqual(self.copy.read_bytes(), SCRIPT.read_bytes())

    def test_own_status_line_stays(self):
        own = '{"statusLine": {"type": "command", "command": "mine"}}'
        for codex in ('[tui]\nstatus_line = ["model"]\n', "[tui]\n'status_line' = [\"model\"]\n",
                      "['tui']\nstatus_line = [\"model\"]\n", 'tui.status_line = []\n', 'tui = { status_line = ["model"] }\n'):
            self.write(own, own, codex)
            before = self.files()
            self.assertEqual(self.ok("install").count("own status line"), 3)
            self.assertEqual(self.files(), before)
            self.assertEqual(self.ok("uninstall").count("nothing to take back"), 3)
            self.assertEqual(self.files(), before)

    def test_broken_settings_are_left_alone(self):
        self.write("{ // note\n}", "[1]", "a = = b\n")
        before = self.files()
        self.assertEqual(self.ok("install", code=1).count("not valid"), 3)
        self.assertEqual(self.files(), before)

    def test_uninstall_takes_back_only_its_own(self):
        self.write()
        self.ok("install")
        s = json.loads(self.claude.read_text())
        s["theme"] = "light"
        self.claude.write_text(json.dumps(s))
        self.ok("uninstall")
        self.assertEqual(json.loads(self.claude.read_text()), {"model": "opus", "theme": "light"})
        self.assertEqual(json.loads(self.agy.read_text()), {"trustedWorkspaces": ["/w"]})
        self.assertEqual(self.codex.read_text(), 'model = "x"\n\n[tui]\ntheme = "dark"\n')
        self.assertFalse(self.copy.exists())
        self.assertEqual(self.ok("uninstall").count("nothing to take back"), 3)

    def test_uninstall_keeps_the_script_while_a_broken_file_may_name_it(self):
        self.write()
        self.ok("install")
        self.claude.write_text(self.claude.read_text() + "}")
        self.assertIn("not valid", self.ok("uninstall", code=1))
        self.assertTrue(self.copy.exists())

    def test_without_settings_files(self):
        self.ok("install")
        self.assertEqual(tomllib.loads(self.codex.read_text()), {"tui": {"status_line": ITEMS}})
        self.assertIn("statusLine", json.loads(self.claude.read_text()))
        self.ok("uninstall")
        self.assertEqual(self.files(), {})

    def test_codex_sections(self):
        # A subtable alone gets a [tui] of its own, which goes again, unless the user filled it.
        sub = 'model = "x"\n[tui.colors]\na = 1'
        self.write(codex=sub)
        self.ok("install")
        self.assertEqual(tomllib.loads(self.codex.read_text())["tui"], {"colors": {"a": 1}, "status_line": ITEMS})
        filled = self.codex.read_text() + 'theme = "dark"\n'
        self.ok("uninstall")
        self.assertEqual(self.codex.read_text(), sub + "\n")
        self.codex.write_text(filled)
        self.ok("uninstall")
        self.assertEqual(tomllib.loads(self.codex.read_text())["tui"], {"colors": {"a": 1}, "theme": "dark"})
        # Written in a way that the script cannot add to: it says so.
        for text in ('tui.theme = "dark"\n', 'tui = { theme = "dark" }\n'):
            self.write(codex=text)
            self.assertIn("by hand", self.ok("install", code=1))
            self.assertEqual(self.codex.read_text(), text)

    def test_only_installed_clis_and_a_linked_settings_file(self):
        self.bin = self.tmp / "only-claude"
        self.bin.mkdir()
        self.add_cli("claude")
        self.write()
        real = self.home / "dotfiles.json"
        self.claude.rename(real)
        self.claude.symlink_to(real)
        before = self.agy.read_text(), self.codex.read_text()
        self.ok("install")
        self.assertTrue(self.claude.is_symlink())
        self.assertIn("statusLine", json.loads(real.read_text()))
        self.assertEqual((self.agy.read_text(), self.codex.read_text()), before)

    def test_unknown_word(self):
        r = self.run_script("instal")
        self.assertEqual(r.returncode, 2)
        self.assertIn("install", r.stderr)

    def test_home_with_apostrophe_in_compat32(self):
        self.home = self.tmp / "o'connor;echo PWNED;#"
        self.home.mkdir()
        self.claude = self.home / ".claude/settings.json"
        self.agy = self.home / ".gemini/antigravity-cli/settings.json"
        env = {"HOME": str(self.home), "PATH": f"{self.bin}:/usr/local/bin:/usr/bin:/bin"}
        r = subprocess.run(["bash", "-O", "compat32", str(SCRIPT), "install"], env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual((r.returncode, r.stderr), (0, ""), r.stdout)
        for f in (self.claude, self.agy):
            cmd = json.loads(f.read_text())["statusLine"]["command"]
            out = subprocess.run(["sh", "-c", cmd], input='{"cwd": "/x/demo"}', capture_output=True, text=True)
            self.assertEqual((out.returncode, out.stderr), (0, ""))
            self.assertNotIn("PWNED", out.stdout)
            self.assertIn("demo", out.stdout)

    def test_codex_rollback_and_glob_chars_in_home(self):
        # Fake codex rejects config once status_line is written, triggering rollback.
        reject = FAKE_CODEX + 'if b"status_line" in open(home + "/config.toml", "rb").read(): sys.exit("bad")\n'
        (self.bin / "codex").write_text(reject)
        (self.bin / "codex").chmod(0o755)
        original = 'model = "x"\n\n'
        self.codex.write_text(original)
        self.ok("install", code=1)
        self.assertEqual(self.codex.read_text(), original)
        self.assertEqual(list(self.codex.parent.glob("config.toml.hive-backup-*")), [])
        # Also when config.toml did not exist before install.
        self.codex.unlink()
        self.ok("install", code=1)
        self.assertFalse(self.codex.exists())
        # Glob metacharacters in HOME must not make drop_if_ours delete a pre-existing empty file.
        self.home = self.tmp / "home[1]"
        self.claude = self.home / ".claude/settings.json"
        self.claude.parent.mkdir(parents=True)
        self.claude.write_text("{}\n")
        self.bin = self.tmp / "only-c"
        self.bin.mkdir()
        self.add_cli("claude")
        self.ok("install")
        self.ok("uninstall")
        self.assertTrue(self.claude.exists())
        self.assertEqual(json.loads(self.claude.read_text()), {})

    def test_dangling_symlink_is_left_alone(self):
        self.bin = self.tmp / "only-c2"
        self.bin.mkdir()
        self.add_cli("claude")
        target = self.home / "missing.json"
        self.claude.symlink_to(target)
        self.ok("install", code=1)
        self.assertTrue(self.claude.is_symlink())
        self.assertFalse(target.exists())

    def test_install_skips_copy_when_unused(self):
        self.bin = self.tmp / "only-codex"
        self.bin.mkdir()
        self.add_cli("codex")
        self.ok("install")
        self.assertFalse(self.copy.exists())
        self.assertEqual(tomllib.loads(self.codex.read_text()), {"tui": {"status_line": ITEMS}})

    @unittest.skipUnless(shutil.which("shellcheck"), "shellcheck is not installed")
    def test_shellcheck_is_clean(self):
        r = subprocess.run(["shellcheck", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
