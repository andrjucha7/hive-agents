"""Tests for workers and guards in the Antigravity CLI ([agents.<role>] cmd = "agy")."""

from __future__ import annotations

import json
import shlex
import textwrap
import unittest
from pathlib import Path

from test_hive import HiveCase


class AgyRole(HiveCase):
    def setUp(self):
        super().setUp()
        self.user_home = self.tmp / "userhome"  # agy_ready reads agy's setup state under HOME
        self.user_home.mkdir()
        self.env["HOME"] = str(self.user_home)

    def setup_state(self, text):
        f = self.user_home / ".gemini/antigravity-cli/cache/onboarding.json"
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(text)

    def use_agy(self, role="worker", ready=True, extra=""):
        """An agy stub, signed in or not, and [agents.<role>] cmd = "agy"."""
        login = ("echo 'Signed in as t@t (Google OAuth).'; exit 0" if ready
                 else "echo \"Error: not signed in; run 'agy login' to sign in\" >&2; exit 1")
        p = self.bin / "agy"
        p.write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "W1222 17:53:36.185241 1 storage.go:905] keyring not there, falling back to file" >&2
            case "$*" in
              --version) echo 1.6.2 ;;
              "login --status") {login} ;;
            esac
        """))
        p.chmod(0o755)
        self.config(f'[agents.{role}]\ncmd = "agy"\n{extra}')

    def config(self, text):
        mf = self.home / "projects" / "demo.toml"
        mf.parent.mkdir(parents=True, exist_ok=True)
        mf.write_text(text)

    def launched(self):
        """The argv of the session `hc run` started (the stub logs the script unquoted: undo one level)."""
        log = self.hc_log.read_text()
        return shlex.split(log[log.rindex("exec ") + len("exec "):])

    def option(self, argv, name):
        return argv[argv.index(name) + 1]

    def test_worker_starts_in_agy_with_model_effort_and_note(self):
        self.use_agy(extra='model = "gemini-4-neon"\neffort = "medium"\n')
        r = self.hive("spawn", "s1", "--task", "do s1")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        argv = self.launched()
        self.assertEqual(argv[0], "agy")
        self.assertEqual(self.option(argv, "--model"), "gemini-4-neon")
        self.assertEqual(self.option(argv, "--effort"), "medium")
        first = self.option(argv, "-i")
        prompt = self.home / "state/demo/prompts/worker.md"
        self.assertIn(f"Read and follow your role instructions in {prompt}.", first)
        self.assertIn("hive worker for slice s1", first)
        note = prompt.read_text()
        self.assertIn("## Running in Antigravity CLI", note)
        self.assertIn("~/.agents/skills/<name>/SKILL.md", note)
        self.assertIn("hive done", note.split("## Running in Antigravity CLI")[1])
        self.assertEqual(json.loads(r.stdout)["agent"], "agy")
        self.assertEqual(self.state("s1")["agent"], "agy")

    def test_session_may_edit_and_run_commands_but_not_skip_all_permissions(self):
        self.use_agy()
        self.config('secret_paths = ["~/.config/acme/dev.env"]\n[agents.worker]\ncmd = "agy"\n')
        self.assertEqual(self.hive("spawn", "s1", "--task", "do s1").returncode, 0)
        argv = self.launched()
        self.assertEqual(self.option(argv, "--mode"), "accept-edits")
        self.assertNotIn("--dangerously-skip-permissions", argv)
        rules = json.loads(self.option(argv, "--settings"))["permissions"]
        self.assertEqual(rules["allow"], ["command(*)", "read_file(*)"])
        self.assertEqual(len(rules["deny"]), 1)
        self.assertRegex(rules["deny"][0], r"^read_file\(/.*/\.config/acme/dev\.env\)$")

    def deny_rules(self, r):
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return json.loads(self.option(self.launched(), "--settings"))["permissions"]["deny"]

    def test_plain_secret_paths_mean_the_same_as_in_pi(self):
        """A name counts in every folder; a leading "/" is the worktree or the disk, "//" the disk."""
        self.use_agy()
        wt = Path(json.loads(self.hive("spawn", "s1", "--task", "do s1").stdout)["worktree"])
        for f in ("app/web/local.key", "app/conf/a.txt", "app/web/other.txt"):
            (wt / f).parent.mkdir(parents=True, exist_ok=True)
            (wt / f).write_text("x")
        self.config('secret_paths = ["local.key", "/conf/a.txt", "//opt/x/b.txt"]\n[agents.worker]\ncmd = "agy"\n')
        deny = self.deny_rules(self.hive("spawn", "s1", "--task", "do s1"))
        self.assertEqual(set(deny), {
            "read_file(local.key)", f"read_file({wt}/app/web/local.key)",
            "read_file(conf/a.txt)", "read_file(/conf/a.txt)", f"read_file({wt}/app/conf/a.txt)",
            "read_file(/opt/x/b.txt)"})

    def test_the_users_own_deny_rules_stay(self):
        """`--settings` replaces the saved permissions, so hive passes the saved deny rules on."""
        self.use_agy()
        saved = self.user_home / ".gemini/antigravity-cli/settings.json"
        saved.parent.mkdir(parents=True)
        for i, (text, want) in enumerate([('{"permissions": {"deny": ["command(shutdown)"]}}', ["command(shutdown)"]),
                                          ('{"permissions": null}', []), ("[]", []), ("not json", [])]):
            with self.subTest(text=text):
                saved.write_text(text)
                self.assertEqual(self.deny_rules(self.hive("spawn", f"s{i}", "--task", "do it")), want)

    def test_doctor_looks_for_agy_skills_in_the_agents_folder(self):
        self.use_agy(extra='needs_skills = ["tdd"]\n')
        skill = self.user_home / ".agents/skills/tdd/SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text("---\nname: tdd\ndescription: d\n---\n")
        self.assertRegex(self.doctor_line("skill tdd (worker, agy)"), r"^ok .*/\.agents/skills/tdd/SKILL\.md$")

    def test_the_slice_worktree_is_trusted_for_this_session_only(self):
        self.use_agy()
        r = self.hive("spawn", "s1", "--task", "do s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        settings = json.loads(self.option(self.launched(), "--settings"))
        self.assertEqual(settings["trustedWorkspaces"], [json.loads(r.stdout)["worktree"]])
        self.assertFalse((self.user_home / ".gemini").exists())  # nothing saved

    def test_worker_falls_back_to_claude_until_agys_first_run_setup_is_done(self):
        self.use_agy()
        self.setup_state('{"onboardingComplete": false}')
        self.assertEqual(self.hive("spawn", "s1", "--task", "do s1").returncode, 0)
        self.assertEqual(self.launched()[0], "claude")
        inbox = (self.home / "state/demo/queen-inbox.md").read_text()
        self.assertIn("run `agy` once in a terminal and finish its setup", inbox)

    def test_a_finished_or_unreadable_setup_state_does_not_hold_agy(self):
        self.use_agy()
        for i, text in enumerate(['{"onboardingComplete": true}', "{}", "[]", "not json"]):
            with self.subTest(text=text):
                self.setup_state(text)
                self.assertEqual(self.hive("spawn", f"s{i}", "--task", "do it").returncode, 0)
                self.assertEqual(self.launched()[0], "agy")

    def test_an_agy_review_takes_the_slice_off_the_fast_lane(self):
        self.use_agy(role="guard")
        self.assertEqual(self.hive("spawn", "s1", "--role", "guard", "--fast").returncode, 0)
        st = self.state("s1")
        self.assertEqual((st["fast"], st["fast_off"]), (False, "reviewed in agy"))
        self.hive("set", "s1", "status=pr-open", "pr=9")
        r = self.hive("merge", "s1")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("the guard ran in agy", r.stdout + r.stderr)

    def test_model_and_effort_are_left_out_when_not_set(self):
        self.use_agy()
        self.assertEqual(self.hive("spawn", "s1", "--task", "do s1").returncode, 0)
        argv = self.launched()
        self.assertNotIn("--model", argv)
        self.assertNotIn("--effort", argv)

    def test_note_names_the_configured_skills_folder(self):
        self.use_agy(extra='skills = ["/opt/skills"]\n')
        self.assertEqual(self.hive("spawn", "s1", "--task", "do s1").returncode, 0)
        note = (self.home / "state/demo/prompts/worker.md").read_text()
        self.assertIn("/opt/skills/<name>/SKILL.md", note)

    def test_worker_falls_back_to_claude_when_agy_is_not_signed_in(self):
        self.use_agy(ready=False)
        r = self.hive("spawn", "s1", "--task", "do s1")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.launched()[0], "claude")
        self.assertEqual(self.state("s1")["agent"], "claude")
        inbox = (self.home / "state/demo/queen-inbox.md").read_text()
        self.assertIn("agy is not ready (Error: not signed in", inbox)
        self.assertIn("`agy login`", inbox)

    def test_guard_runs_in_agy(self):
        self.use_agy(role="guard", extra='model = "gemini-4-neon"\neffort = "high"\n')
        r = self.hive("spawn", "s1", "--role", "guard")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        argv = self.launched()
        self.assertEqual((argv[0], self.option(argv, "--effort")), ("agy", "high"))
        self.assertEqual(self.state("s1")["reviewed_by"], "agy:gemini-4-neon")
        self.assertIn("## Running in Antigravity CLI", (self.home / "state/demo/prompts/guard.md").read_text())

    def test_guard_waits_when_agy_is_not_signed_in(self):
        self.use_agy(role="guard", ready=False)
        self.hive("set", "s1", "status=built")
        r = self.hive("spawn", "s1", "--role", "guard")
        self.assertEqual(r.returncode, 75, r.stdout + r.stderr)
        self.assertNotIn("run ", self.hc_log.read_text() if self.hc_log.exists() else "")
        self.assertIn("agy login", self.state("s1")["queued_reason"])
        inbox = (self.home / "state/demo/queen-inbox.md").read_text()
        self.assertIn("the guard waits. agy is not ready", inbox)
        self.assertIn("`agy login`", inbox)
        self.assertNotIn("Pi", inbox)
        self.assertIn("`s1 claude`", inbox)

    def test_unknown_cmd_dies_with_the_list(self):
        self.config('[agents.worker]\ncmd = "nope"\n')
        r = self.hive("spawn", "s1", "--task", "do s1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("use one of: claude, pi, codex, agy", r.stderr)

    def doctor_line(self, start):
        out = self.hive("doctor").stdout
        return next((l for l in out.splitlines() if start in l), out)

    def test_doctor_says_whether_agy_is_ready_for_workers_and_guards(self):
        self.use_agy()
        self.assertRegex(self.doctor_line("cli agy (crosscheck)"), r"^ok .*1\.6\.2; ready for workers and guards$")
        self.use_agy(ready=False)
        self.assertRegex(self.doctor_line("cli agy (crosscheck)"),
                         r"^warn .*; not ready for workers and guards \(Error: not signed in")
        self.assertIn("falls back to claude", self.doctor_line("worker: agy is not ready"))


if __name__ == "__main__":
    unittest.main()
