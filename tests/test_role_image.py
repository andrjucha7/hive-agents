"""Tests for scripts/role-image.sh with a fake incus: names, clean-up and the alias switch."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "role-image.sh"

# Keeps containers and image aliases in $FAKE_STATE and logs each call.
# A call whose arguments contain $FAKE_FAIL fails.
FAKE_INCUS = r'''#!/usr/bin/env python3
import json, os, sys
path = os.environ["FAKE_STATE"]
args = sys.argv[1:]
line = " ".join(args)
if " exec " in line:
    sys.stdin.buffer.read()   # first: the writer of a pipe calls no incus after this
state = json.load(open(path))
state["log"].append(line)
fail = os.environ.get("FAKE_FAIL")
def end(code=0, out=""):
    json.dump(state, open(path, "w"))
    if out:
        print(out)
    sys.exit(code)
if args[:2] == ["--project", "default"]:
    args = args[2:]
elif args[0] != "query" or not args[-1].endswith("?project=default"):
    end(2, "no explicit project: " + line)
verb = args[0]
if verb in ("init", "launch"):
    state["containers"][args[2]] = args[1]   # a failed start can leave a container
if fail and fail in line:
    end(1)
if verb == "delete":
    end(0 if state["containers"].pop(args[-1], None) else 1)
elif verb == "list":
    end(0, "\n".join(state["containers"]))
elif verb == "publish":
    alias = args[args.index("--alias") + 1]
    state["aliases"][alias] = "fp-" + alias
elif args[:3] == ["image", "alias", "list"]:
    end(0, "\n".join(f"{a},{t},CONTAINER," for a, t in state["aliases"].items()))
elif args[:3] == ["image", "alias", "create"]:
    state["aliases"][args[3]] = args[4]
elif args[:2] == ["image", "delete"]:
    target = state["aliases"][args[2]]
    state["aliases"] = {a: t for a, t in state["aliases"].items() if t != target}
elif verb == "query":
    name = args[-1].split("?")[0].rsplit("/", 1)[1]
    if "PUT" in args:
        state["aliases"][name] = json.loads(args[args.index("-d") + 1])["target"]
    elif name in state["aliases"]:
        end(0, json.dumps({"name": name, "target": state["aliases"][name]}))
    else:
        end(1)
end()
'''
OLD = {"hive-role": "fp-old", "hive-role-20260101-000000": "fp-old", "other": "fp-other"}


class RoleImage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        (self.tmp / "bin").mkdir()
        fake = self.tmp / "bin" / "incus"
        fake.write_text(FAKE_INCUS)
        fake.chmod(0o755)
        self.state = self.tmp / "state.json"

    def run_script(self, *args, aliases=OLD, fail="", network="br-test", path=None):
        before = {"containers": {"someone-else": "x"}, "aliases": dict(aliases), "log": []}
        self.state.write_text(json.dumps(before))
        env = {
            **os.environ,
            "PATH": path if path is not None else f"{self.tmp / 'bin'}:{os.environ['PATH']}",
            "FAKE_STATE": str(self.state),
            "FAKE_FAIL": fail,
        }
        if network is None:
            env.pop("ROLE_IMAGE_NETWORK", None)
        else:
            env["ROLE_IMAGE_NETWORK"] = network
        r = subprocess.run(["bash", str(SCRIPT), *args], capture_output=True, text=True, timeout=60, env=env)
        after = json.loads(self.state.read_text())
        self.assertEqual(after["containers"], {"someone-else": "x"}, "only its own container goes, and always")
        return r, after

    def test_build_checks_a_fresh_container_then_moves_the_alias(self):
        r, after = self.run_script()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        (new,) = set(after["aliases"]) - set(OLD)
        self.assertRegex(new, r"^hive-role-\d{8}-\d{6}$")
        self.assertEqual(after["aliases"], {**OLD, new: f"fp-{new}", "hive-role": f"fp-{new}"})
        log = after["log"]

        def first(text):
            return next(i for i, line in enumerate(log) if text in line)

        self.assertLess(first("publish"), first(" launch "))
        self.assertLess(first(" launch "), first("claude --version"))
        self.assertLess(first("hive help"), first("PUT"))
        for tool in (
            "git", "gh", "node", "npm", "python3", "gcc", "pkg-config",
            "cargo", "rustc", "cargo-clippy", "rustfmt", "claude", "codex", "agy", "quota-axi",
        ):
            self.assertTrue(any(line.endswith(f"-- {tool} --version") for line in log), tool)

    def test_build_without_network_env_omits_network_flag(self):
        r, after = self.run_script(network=None)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        init_lines = [line for line in after["log"] if " init " in line]
        self.assertEqual(len(init_lines), 1)
        self.assertNotIn("--network", init_lines[0])

    def test_missing_jq_fails_before_touching_incus(self):
        no_jq = self.tmp / "no-jq"
        no_jq.mkdir()
        (no_jq / "incus").symlink_to(self.tmp / "bin" / "incus")
        for cmd in ("bash", "env", "python3", "dirname", "uname", "date", "nproc", "od", "tr", "git", "grep", "sed", "cat"):
            src = shutil.which(cmd)
            if src:
                (no_jq / cmd).symlink_to(src)
        for args in ((), ("--use", "hive-role-20260101-000000")):
            with self.subTest(args):
                r, after = self.run_script(*args, path=str(no_jq))
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("jq", r.stderr)
                self.assertEqual(after["log"], [])
                self.assertEqual(after["aliases"], OLD)

    def test_the_first_build_creates_the_alias(self):
        r, after = self.run_script(aliases={})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(len(after["aliases"]), 2)
        self.assertEqual(len(set(after["aliases"].values())), 1)

    def test_a_failed_step_keeps_the_old_alias_and_leaves_nothing(self):
        steps = (" init ", " start ", "-- bash", "-- tar", " stop ", "publish", " launch ", "codex --version", "hive help")
        for step in steps:
            with self.subTest(step):
                r, after = self.run_script(fail=step)
                self.assertNotEqual(r.returncode, 0)
                self.assertTrue(any(step in line for line in after["log"]))
                self.assertEqual(after["aliases"], OLD)

    def test_a_failed_switch_keeps_both_images(self):
        r, after = self.run_script(fail="PUT")
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(after["aliases"]["hive-role"], "fp-old")
        self.assertEqual(len(after["aliases"]), len(OLD) + 1)

    def test_containers_get_at_most_half_of_the_cores(self):
        _, after = self.run_script()
        half = max(1, int(subprocess.check_output(["nproc"])) // 2)
        made = [line for line in after["log"] if re.search(r" (init|launch) ", line)]
        self.assertEqual(len(made), 2)
        for line in made:
            self.assertIn(f"limits.cpu={half}", line)

    def test_check_only_reads_the_current_alias(self):
        r, after = self.run_script("--check")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(after["aliases"], OLD)
        self.assertFalse(any("publish" in line or " init " in line for line in after["log"]))
        self.assertTrue(any(" launch hive-role " in line for line in after["log"]))
        r, _ = self.run_script("--check", fail="agy --version")
        self.assertNotEqual(r.returncode, 0)

    def test_use_goes_back_to_a_dated_image(self):
        aliases = {**OLD, "hive-role": "fp-new", "hive-role-20260202-000000": "fp-new"}
        r, after = self.run_script("--use", "hive-role-20260101-000000", aliases=aliases)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(after["aliases"], {**aliases, "hive-role": "fp-old"})
        for bad in ("hive-role-20250101-000000", "other", "hive-role", "../x"):
            r, after = self.run_script("--use", bad, aliases=aliases)
            self.assertNotEqual(r.returncode, 0, bad)
            self.assertEqual(after["aliases"], aliases)

    def test_unknown_arguments_change_nothing(self):
        for args in (("--help-me",), ("--check", "x"), ("--use",), ("",)):
            r, after = self.run_script(*args)
            self.assertIn("usage", r.stderr)
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(after["log"], [])

    @unittest.skipUnless(shutil.which("shellcheck"), "shellcheck is not installed")
    def test_shellcheck_is_clean(self):
        r = subprocess.run(["shellcheck", str(SCRIPT)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
