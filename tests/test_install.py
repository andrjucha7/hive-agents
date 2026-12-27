"""install.sh puts bin/hive on PATH, never the Rust copy, and leaves a hived that the app installed."""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_hive import REPO_ROOT


def program(path, text="#!/bin/sh\n"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)
    return path


class Install(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.home, self.src = self.tmp / "home", self.tmp / "src"
        self.links = self.home / ".local/bin"
        self.links.mkdir(parents=True)
        self.src.mkdir()
        shutil.copy2(REPO_ROOT / "install.sh", self.src)
        (self.src / "Cargo.toml").write_text("")
        self.cli = program(self.src / "bin/hive")
        self.hived = self.src / "target/release/hived"
        self.cargo_log = self.tmp / "cargo.log"
        program(self.tmp / "bin/cargo", f'#!/bin/sh\necho "$@" >> {self.cargo_log}\n'
                f'mkdir -p {self.hived.parent}\ntouch {self.hived}\nchmod +x {self.hived}\n')

    def install(self, **extra_env):
        env = {k: v for k, v in os.environ.items() if k not in ("HIVE_INSTALL_PYTHON", "HIVE_REBUILD", "HIVE_HOME", "kept")}
        r = subprocess.run([str(self.src / "install.sh")], text=True, capture_output=True,
                           env={**env, **extra_env, "HOME": str(self.home), "PATH": f"{self.tmp}/bin:{os.environ['PATH']}"})
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout

    def test_hive_is_the_python_cli_also_with_a_rust_build(self):
        program(self.src / "target/release/hive")
        program(self.hived)
        (self.links / "hive").symlink_to(self.src / "target/release/hive")
        self.install()
        self.assertEqual((self.links / "hive").resolve(), self.cli)
        self.assertEqual((self.links / "hived").resolve(), self.hived)
        self.assertFalse(self.cargo_log.exists())

    def test_only_hived_is_built(self):
        self.install()
        self.assertIn("-p hived", self.cargo_log.read_text())
        self.assertEqual((self.links / "hive").resolve(), self.cli)
        self.assertEqual((self.links / "hived").resolve(), self.hived)

    def test_a_hived_that_the_app_installed_stays(self):
        new = program(self.home / ".hive/versions/9.9.9/hived")
        (self.links / "hived").symlink_to(new)
        program(self.hived)
        program(self.src / "target/release/hive")
        self.assertIn("9.9.9", self.install())
        self.assertEqual((self.links / "hived").resolve(), new)

    def test_a_link_to_a_version_that_is_gone_is_replaced(self):
        (self.links / "hived").symlink_to(self.home / ".hive/versions/9.9.9/hived")
        program(self.hived)
        self.install()
        self.assertEqual((self.links / "hived").resolve(), self.hived)

    def test_kept_in_env_does_not_skip_hived(self):
        program(self.hived)
        self.install(kept="1")
        self.assertEqual((self.links / "hived").resolve(), self.hived)

    def test_an_unrelated_versions_path_is_replaced(self):
        other = program(self.tmp / "other/versions/1.0/hived")
        (self.links / "hived").symlink_to(other)
        program(self.hived)
        self.install()
        self.assertEqual((self.links / "hived").resolve(), self.hived)


if __name__ == "__main__":
    unittest.main()
