"""The tests never use the Git settings of the machine, so a missing author fails everywhere, not only in CI.
Run: python3 -m unittest discover -s tests -p test_git_settings.py
"""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class GitSettings(unittest.TestCase):
    def test_the_suite_does_not_read_the_settings_of_the_machine(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            config = root / ".gitconfig"
            config.write_text("[user]\n\tname = machine\n\temail = machine@example.com\n")
            env = dict(os.environ, HOME=str(root), LC_ALL="C", GIT_CEILING_DIRECTORIES=str(root.parent),
                       GIT_CONFIG_GLOBAL=str(config), GIT_CONFIG_SYSTEM=str(config),
                       GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="user.name", GIT_CONFIG_VALUE_0="machine",
                       GIT_AUTHOR_NAME="machine", GIT_COMMITTER_NAME="machine", EMAIL="machine@example.com")
            for k in ("GIT_CONFIG_NOSYSTEM", "GIT_DIR", "GIT_WORK_TREE", "LANGUAGE"):
                env.pop(k, None)
            load_suite = (f"import unittest; l = unittest.TestLoader(); "
                          f"l.discover({str(Path(__file__).resolve().parent)!r}); "
                          f"assert not l.errors, l.errors; ")

            def git(setup, *args):
                code = f"{setup}import subprocess, sys; sys.exit(subprocess.run(['git', *sys.argv[1:]]).returncode)"
                return subprocess.run([sys.executable, "-c", code, *args], cwd=root, text=True, capture_output=True,
                                      env=env)

            self.assertIn("machine", git("", "config", "--list").stdout)  # the settings are there to be read
            r = git(load_suite, "config", "--list")
            self.assertEqual((r.returncode, r.stdout), (0, "user.useconfigonly=true\n"), r.stderr)
            self.assertEqual(git(load_suite, "init", "-q").returncode, 0)
            r = git(load_suite, "commit", "--allow-empty", "-m", "x")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("Please tell me who you are", r.stderr)
