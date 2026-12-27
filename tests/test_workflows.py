"""Rules for .github/workflows: pinned actions, and tests.yml runs what `[commands] test` runs."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
TESTS = ROOT / ".github" / "workflows" / "tests.yml"
SUITES = ["python", "rust", "clippy", "app", "web"]


def run_lines(text: str) -> list[str]:
    """The shell text of each `run:`, one line or a block."""
    return [m[1] for m in re.findall(r"(?m)^( *)(?:- )?run: (.*(?:\n\1 +.*|\n(?=\n))*)", text)]


def script(step: str, nth: int = 1) -> str:
    """The shell block of the step with this name; `nth`: which one, if several jobs have it."""
    block = TESTS.read_text().split(f"- name: {step}\n")[nth].split("run: |\n")[1]
    return textwrap.dedent(re.match(r"(?:(?: {10}.*)?\n)+", block)[0])


def toml_commands() -> list[tuple[str, str]]:
    """(folder, command) for each part of the `[commands] test` line."""
    line = re.search(r'(?m)^test = "([^"]+)"', (ROOT / ".hive.toml").read_text())[1]
    folder, out = "", []
    for part in line.split(" && "):
        if part.startswith("cd "):
            folder = part[3:]
        else:
            out.append((folder, part))
    return out


class EveryWorkflow(unittest.TestCase):
    def test_actions_are_pinned_to_a_commit(self):
        self.assertIn(TESTS, WORKFLOWS)
        for wf in WORKFLOWS:
            uses = re.findall(r"(?m)^[ -]*uses: *(.+)$", wf.read_text())
            self.assertTrue(uses, wf.name)
            for line in uses:
                self.assertRegex(line, r"^[\w-]+/[\w./-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$", wf.name)

    def test_one_version_of_an_action_everywhere(self):
        pins: dict[str, set[str]] = {}
        for wf in WORKFLOWS:
            for action, sha in re.findall(r"uses: ([\w-]+/[\w-]+)[\w/-]*@(\w+)", wf.read_text()):
                pins.setdefault(action, set()).add(sha)
        self.assertEqual({a: s for a, s in pins.items() if len(s) > 1}, {})

    def test_safe_for_a_pr(self):
        for wf in WORKFLOWS:
            text = wf.read_text()
            self.assertNotIn("pull_request_target", text, wf.name)
            self.assertNotIn("secrets.", text, wf.name)
            self.assertIn("\npermissions:\n  contents: read\n", text, wf.name)
            self.assertEqual(text.count("actions/checkout@"), text.count("persist-credentials: false"), wf.name)
            for run in run_lines(text):
                self.assertNotIn("${{", run, wf.name)

    def test_a_job_that_builds_the_web_app_gives_node_enough_memory(self):
        found = []
        for wf in WORKFLOWS:
            for job in re.split(r"(?m)^  (?=[\w-]+:\n)", wf.read_text().split("\njobs:\n")[1]):
                if any("npm run build" in run for run in run_lines(job)):
                    found.append(wf.name)
                    self.assertRegex(job, r"(?m)^    env:\n(?: {6}.*\n)*? {6}NODE_OPTIONS: --max-old-space-size=4096\b",
                                     f"{wf.name}: {job.splitlines()[0]}")
        self.assertEqual(sorted(found), ["release.yml", "tests.yml"])


class TestsWorkflow(unittest.TestCase):
    def setUp(self):
        self.text = TESTS.read_text()
        parts = re.split(r"(?m)^  ([\w-]+):\n", self.text.split("\njobs:\n")[1])
        self.jobs = dict(zip(parts[1::2], parts[2::2]))

    def test_jobs_run_the_commands_of_the_test_gate(self):
        found = []
        for name in SUITES:
            step = self.jobs[name].split("- name: Test\n")
            self.assertEqual(len(step), 2, f"{name}: one step with the name Test")
            step = step[1].split("\n      - ")[0]
            folder = re.search(r"working-directory: (.+)", step)
            found.append((folder[1] if folder else "", re.search(r"run: (.+)", step)[1]))
        self.assertEqual(found, toml_commands())

    def test_the_tests_job_needs_all_others_and_always_runs(self):
        self.assertEqual(list(self.jobs), ["changes", *SUITES, "tests"])
        needs = re.search(r"needs: \[(.+)\]", self.jobs["tests"])[1].split(", ")
        self.assertEqual(needs, ["changes", *SUITES])
        self.assertIn("if: always()", self.jobs["tests"])
        for name in SUITES:
            self.assertIn(f"if: needs.changes.outputs.{name} == 'true'\n", self.jobs[name])
        self.assertNotIn("continue-on-error", self.text)

    def test_root_gets_nothing_of_the_jobs_environment(self):
        lines = [l.strip() for run in run_lines(self.text) for l in run.splitlines() if "sudo" in l]
        self.assertEqual(len(lines), 2)
        for line in lines:
            self.assertRegex(line, r'^(run: )?sudo env -i "PATH=/usr/bin:/bin:\$\{node%/\*\}" HOME=/root ')
        for name in ("python", "rust"):
            self.assertEqual(self.jobs[name].count("- name: Test as root what needs root\n"), 1)
            self.assertIn('node="$(command -v node)"\n', self.jobs[name])
            self.assertIn("set -o pipefail\n", self.jobs[name])
            self.assertNotRegex(self.jobs[name], r"TOKEN|github\.token")
        self.assertIn("--show-output", self.jobs["rust"])
        for target in ("role_links", "role_api", "round_watch", "review_pane"):
            self.assertIn(target, self.jobs["rust"])

    def test_every_job_has_a_timeout(self):
        for name, job in self.jobs.items():
            self.assertRegex(job, r"timeout-minutes: \d+", name)

    def test_only_main_writes_a_cache(self):
        saves = self.text.split("actions/cache/save@")[:-1]
        self.assertTrue(saves)
        for before in saves:
            self.assertIn("if: github.event_name != 'pull_request'", before.rsplit("\n      - ", 1)[1])
        self.assertNotRegex(self.text, r"actions/cache@")

    def test_hive_watches_the_nightly_run(self):
        name = re.search(r"(?m)^name: (.+)$", self.text)[1]
        self.assertIn(f'\nnightly = ["{name}"]', (ROOT / ".hive.toml").read_text())
        self.assertRegex(self.text, r"(?m)^  schedule:\n    - cron: ")
        self.assertNotRegex(self.text, r"(?m)^  push:")


@unittest.skipUnless(shutil.which("jq"), "jq is not installed")
class Verdict(unittest.TestCase):
    """The last job: green only when each job is green or was left out on purpose."""

    def verdict(self, changes="success", **jobs):
        outputs = {s: "false" if jobs.get(s) == "left out" else "true" for s in SUITES}
        needs = {s: {"result": "skipped" if jobs.get(s) == "left out" else jobs.get(s, "success"), "outputs": {}}
                 for s in SUITES}
        needs["changes"] = {"result": changes, "outputs": outputs if changes == "success" else {}}
        r = subprocess.run(["bash", "-e", "-c", script("Check the result of every job")], text=True,
                           capture_output=True, env=dict(os.environ, NEEDS=json.dumps(needs)))
        return r.returncode == 0

    def test_green(self):
        self.assertTrue(self.verdict())
        self.assertTrue(self.verdict(rust="left out", clippy="left out"))
        self.assertTrue(self.verdict(**{s: "left out" for s in SUITES}))

    def test_red(self):
        for result in ("failure", "cancelled", "skipped"):
            for suite in SUITES:
                self.assertFalse(self.verdict(**{suite: result}), f"{suite} {result}")
        self.assertFalse(self.verdict(changes="failure", **{s: "skipped" for s in SUITES}))


@unittest.skipUnless(shutil.which("jq"), "jq is not installed")
class RootSteps(unittest.TestCase):
    """The steps that run as root are red when a test was skipped there. `sudo` and `cargo` are stand-ins:
    nothing runs as root here."""

    def step(self, nth, *logs, code=0):
        """The exit code of the step's script, when the programs that it runs print `logs`, one after the other."""
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            for i, log in enumerate(logs):
                (tmp / f"log{i}").write_text(log + "\n")
            programs = ("role_links", "role_api", "round_watch", "review_pane")
            (tmp / "built").write_text("".join(
                json.dumps({"target": {"name": n}, "profile": {"test": True}, "executable": "/bin/true"}) + "\n"
                for n in programs))
            stand_ins = {"node": "", "cargo": f"cat {tmp}/built",
                         "sudo": f"n=$(ls {tmp} | grep -c ^ran); touch {tmp}/ran$n; cat {tmp}/log$n; exit {code}"}
            for name, text in stand_ins.items():
                (tmp / name).write_text(f"#!/bin/sh\n{text}\n")
                (tmp / name).chmod(0o755)
            env = dict(os.environ, PATH=f"{tmp}:{os.environ['PATH']}", RUNNER_TEMP=d)
            return subprocess.run(["bash", "-e", "-c", script("Test as root what needs root", nth)],
                                  text=True, capture_output=True, env=env).returncode

    def test_python(self):
        self.assertEqual(self.step(1, "Ran 9 tests\nOK"), 0)
        self.assertNotEqual(self.step(1, "Ran 9 tests\nOK (skipped=1)"), 0)
        self.assertNotEqual(self.step(1, "Ran 9 tests\nOK", code=1), 0)

    def test_rust(self):
        ok = "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured"
        self.assertEqual(self.step(2, ok, ok, ok, ok), 0)
        self.assertNotEqual(self.step(2, ok, ok, ok, ok, code=1), 0)
        for bad in (f"skipped: needs root\n{ok}", ok.replace("0 ignored", "1 ignored")):
            for at in range(4):
                logs = [ok] * 4
                logs[at] = bad
                self.assertNotEqual(self.step(2, *logs), 0, (at, bad))


class Changes(unittest.TestCase):
    """The first job picks the jobs from the files that a PR changes."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts" / "role-image.sh", self.repo / "scripts")
        self.git("init", "-q")
        self.commit()

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *args], cwd=self.repo, check=True)

    def commit(self, *files):
        for f in files:
            (self.repo / f).parent.mkdir(parents=True, exist_ok=True)
            with open(self.repo / f, "a") as out:  # role-image.sh keeps its Rust version
                out.write("x\n")
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "--allow-empty-message", "-m", "")

    def pick(self, event="pull_request", last_run="", sha="abc"):
        (self.tmp / "gh").write_text(f"#!/bin/sh\necho '{last_run}'\n" if last_run else "#!/bin/sh\nexit 1\n")
        (self.tmp / "gh").chmod(0o755)
        out = self.tmp / "out"
        out.write_text("")
        r = subprocess.run(["bash", "-e", "-c", script("Pick the jobs")], cwd=self.repo, text=True,
                           capture_output=True,
                           env=dict(os.environ, PATH=f"{self.tmp}:{os.environ['PATH']}", GITHUB_EVENT_NAME=event,
                                    GITHUB_OUTPUT=str(out), GITHUB_SHA=sha, GITHUB_REPOSITORY="me/demo",
                                    RUNNER_TEMP=str(self.tmp)))
        self.assertEqual(r.returncode, 0, r.stderr)
        values = dict(line.split("=", 1) for line in out.read_text().splitlines())
        self.assertRegex(values.pop("rust-version"), r"^\d+\.\d+\.\d+$")
        self.assertEqual(sorted(values), sorted(SUITES))
        return [s for s in SUITES if values[s] == "true"]

    def picked(self, *files):
        self.commit(*files)
        return self.pick()

    def test_only_the_changed_parts_run(self):
        self.assertEqual(self.picked("apps/desktop/src/App.tsx"), ["app", "web"])
        self.assertEqual(self.picked("crates/hived/src/lib.rs"), ["rust", "clippy"])
        self.assertEqual(self.picked("docs/ci.md"), ["python"])
        self.assertEqual(self.picked("skills/x.md", "apps/desktop/a b\n.ts"), ["python", "app", "web"])

    def test_what_the_rust_tests_run_of_hive_runs_them_too(self):
        for f in ("bin/hive", "prompts/worker.md", "tests/test_hive.py"):
            self.assertEqual(self.picked(f), ["python", "rust", "clippy"], f)

    def test_files_that_python_tests_read_outside_their_part(self):
        for f in ("Cargo.toml", "crates/hived/src/version.rs", "scripts/role-image.sh"):
            self.assertEqual(self.picked(f), ["python", "rust", "clippy"], f)

    def test_rust_config_files_run_rust_and_clippy(self):
        for f in (".cargo/config.toml", "clippy.toml", ".clippy.toml", "rust-toolchain", "rust-toolchain.toml"):
            self.assertEqual(self.picked(f), ["rust", "clippy"], f)

    def test_workflow_lockfile_and_hive_toml_run_all(self):
        for f in (".github/workflows/tests.yml", "Cargo.lock", "apps/desktop/package-lock.json", ".hive.toml"):
            self.assertEqual(self.picked(f), SUITES, f)

    def test_a_moved_file_counts_in_both_places(self):
        self.commit("crates/hived/src/a.rs")
        (self.repo / "docs").mkdir()
        self.git("mv", "crates/hived/src/a.rs", "docs/a.rs")
        self.commit()
        self.assertEqual(self.pick(), ["python", "rust", "clippy"])

    def test_no_changed_file_runs_all(self):
        self.assertEqual(self.picked(), SUITES)

    def test_the_nightly_run_skips_only_a_commit_that_is_already_green(self):
        self.assertEqual(self.pick("schedule", "success abc"), [])
        self.assertEqual(self.pick("schedule", "success def"), SUITES)
        self.assertEqual(self.pick("schedule", "failure abc"), SUITES)
        self.assertEqual(self.pick("schedule"), SUITES)  # GitHub does not answer
        self.assertEqual(self.pick("workflow_dispatch", "success abc"), SUITES)


if __name__ == "__main__":
    unittest.main()
