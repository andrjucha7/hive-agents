"""No false green, and a rebase never hides a bug: the notes of a rebase, the checks and the head of a PR.
Run: python3 -m unittest discover -s tests -v
"""
import json
import os
import signal
import subprocess
import textwrap
import time
import unittest

from test_hive import HIVE, HiveCase, sh

CI = {"name": "ci", "workflowName": "tests", "conclusion": "SUCCESS"}
OWN = {"context": "hive/check", "state": "SUCCESS"}


class GateCase(HiveCase):
    """b is a fast-lane slice with PR 4, pushed by hive; `gh pr view` answers with view.json."""
    TOML = (HiveCase.TOML.replace("test_timeout = 60", 'test_timeout = 60\ncheck_status = "hive/check"')
            + '[agents.guard]\ncmd = "claude"\n')

    def setUp(self):
        super().setUp()
        self.gh_log, self.view = self.tmp / "gh.log", self.tmp / "view.json"
        self.gh_log.write_text("")
        (self.bin / "gh").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.gh_log}
            case "$1 $2" in
              "pr view") cat {self.view} ;;
              "run list") echo '[]' ;;
            esac
        """))
        self.wt = self.slice_wt("b", "status=pr-open", "pr=4", "role=guard")
        self.git("push", "-q", "origin", "hive/b")
        self.put(fast=True, open_hm=0, reviewed_by="pi:x", last_test="pass", pushed_sha=self.head())
        (self.home / "state/demo/slices/b/brief.md").write_text("# b\n")
        self.pr_says(CI)

    def git(self, *args, cwd=None):
        r = sh(["git", *args], cwd or self.main, self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.strip()

    def head(self):
        return self.git("rev-parse", "hive/b")

    def pushed(self):
        return self.git("rev-parse", "hive/b", cwd=self.origin)

    def put(self, sid="b", **kw):
        f = self.home / "state/demo/slices" / sid / "state.json"
        f.parent.mkdir(parents=True, exist_ok=True)
        old = json.loads(f.read_text()) if f.exists() else {"slice": sid}
        f.write_text(json.dumps({**old, **kw}))

    def commit(self, name, text="x\n", cwd=None):
        cwd = cwd or self.wt
        (cwd / name).parent.mkdir(parents=True, exist_ok=True)
        (cwd / name).write_text(text)
        self.git("add", name, cwd=cwd)
        self.git("commit", "-q", "--allow-empty-message", "-m", "", cwd=cwd)

    def move_main(self, name="other.txt", text="x\n"):
        self.commit(name, text, cwd=self.main)
        self.git("push", "-q", "origin", "main")

    def pr_says(self, *checks, files=("b.txt",), **kw):
        self.view.write_text(json.dumps({
            "number": 4, "url": "u", "title": "b", "state": "OPEN", "isDraft": False, "mergeable": "MERGEABLE",
            "headRefOid": self.pushed(), "files": [{"path": f} for f in files], "statusCheckRollup": checks,
            "additions": 1, "deletions": 0, "changedFiles": len(files), **kw}))

    def merge(self, code):
        r = self.hive("merge", "b", env={"HIVE_ROLE": "queen"})
        self.assertEqual(r.returncode, code, r.stdout + r.stderr)
        self.assertEqual("pr merge" in self.gh_log.read_text(), code == 0)
        return r.stdout + r.stderr

    def done(self, role):
        out = self.tmp / "text.md"
        out.write_text("It works\n")
        args = ["--summary", str(out), *(["--report", str(out), "--open-hm", "0"] if role == "guard" else [])]
        r = self.hive("done", *args, env={"HIVE_MAIN": str(self.main), "HIVE_SLICE": "b", "HIVE_ROLE": role})
        self.assertEqual(r.returncode, 0, r.stderr)

    def watch(self):
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)

    def prompt(self):
        """The first message of the session that hive started last."""
        return self.hc_log.read_text().split("run --bg")[-1]


class RebaseNote(GateCase):
    NOTE = {"rebase": "conflict", "rebase_at_merge": False}

    def no_note(self):
        self.assertEqual([k for k in self.state("b") if k.startswith("reb")], [])

    def test_a_bug_wins_over_the_note(self):
        self.put(**self.NOTE)
        self.assertEqual(self.hive("bug", "b", "the button does nothing").returncode, 0)
        self.no_note()
        self.commit("fix.txt")
        self.done("worker")
        self.assertEqual(self.hive("spawn", "b", "--role", "guard").returncode, 0)
        self.assertIn("bugs.md", self.prompt())
        self.assertNotIn("--rebased", self.prompt())

    def test_a_state_from_before_with_a_bug_and_a_note_gets_a_review(self):
        (self.home / "state/demo/slices/b/bugs.md").write_text("## Bug 1\n")
        for more in ({"status": "built", "role": "worker"}, {"status": "pr-open", "bugs_open": True}):
            with self.subTest(more=more):
                self.put(**self.NOTE, **more)
                self.assertEqual(self.hive("spawn", "b", "--role", "guard").returncode, 0)
                self.assertIn("bugs.md", self.prompt())
                self.assertNotIn("--rebased", self.prompt())
                self.no_note()

    def test_the_note_goes_after_done(self):
        for role, status in (("guard", "reviewing"), ("worker", "building")):
            with self.subTest(role=role):
                self.put(**self.NOTE, role=role, status=status)
                self.done(role)
                self.no_note()

    def test_the_note_goes_after_a_clean_rebase(self):
        self.put(rebase="dirty", rebase_at_merge=False)
        self.put("s1", status="merged", after_merge=True, pr=1)
        self.move_main()
        self.watch()
        self.assertEqual(self.pushed(), self.head())
        self.no_note()

    def test_host_rebased_is_refused_when_behind_main(self):
        self.put(rebase="behind", role="guard", status="reviewing")
        self.move_main()
        env = {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "b", "HIVE_ROLE": "guard"}
        r = self.hive("done", "--rebased", env=env)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("rebase onto origin/main", r.stderr)
        self.assertEqual(self.state("b")["rebase"], "behind")
        self.git("rebase", "-q", "origin/main", cwd=self.wt)
        r = self.hive("done", "--rebased", env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.no_note()


class Checks(GateCase):
    def test_a_failed_check_is_not_hidden_by_a_green_one_with_its_name(self):
        red, runs = {**CI, "conclusion": "FAILURE"}, {**CI, "conclusion": "", "status": "IN_PROGRESS"}
        for checks, code, says in (((red, CI), 3, "CI is not green (ci)"), ((CI, red), 3, "CI is not green (ci)"),
                                   ((runs, CI), 4, "CI is still running (ci)")):
            with self.subTest(checks=checks):
                self.put(fast=True)
                self.pr_says(*checks)
                self.assertIn(says, self.merge(code))

    def test_a_new_head_without_checks_is_not_green_yet(self):
        self.move_main()
        self.merge(4)  # hive rebased it and pushed
        for checks in ((), (OWN,)):  # hive's own status says nothing about CI
            for last_test in ("pass", ""):
                with self.subTest(checks=checks, last_test=last_test):
                    self.put(last_test=last_test)
                    self.pr_says(*checks)
                    self.assertIn("not green yet", self.merge(4))
                    self.assertTrue(self.state("b")["fast"])
        self.pr_says(OWN, CI)
        self.merge(0)

    def test_the_watcher_remembers_that_a_pr_had_checks(self):
        self.watch()
        self.pr_says()
        self.assertIn("not green yet", self.merge(4))

    def test_a_repo_without_ci_merges_on_the_local_test(self):
        self.pr_says(OWN)
        self.watch()
        self.merge(0)

    def test_a_repo_without_ci_rebases_and_merges_with_check_status(self):
        self.pr_says(OWN)
        self.move_main()
        self.merge(0)

    def test_check_status_alone_does_not_replace_a_local_test(self):
        self.put(last_test="")
        self.pr_says(OWN)
        self.assertIn("no CI checks and no green local test run", self.merge(3))

    def test_the_rebase_of_hive_posts_its_status(self):
        self.move_main()
        self.merge(4)
        self.assertIn(f"api -X POST repos/me/demo/statuses/{self.pushed()} -f state=success -f context=hive/check",
                      self.gh_log.read_text())


class Heads(GateCase):
    """The test command writes a line to `ran` for each run, and waits while `mode` says slow."""
    TOML = GateCase.TOML.replace("test ! -e RED", "echo x >> $HIVE_HOME/ran; while grep -q slow $HIVE_HOME/mode; do "
                                                  "sleep 0.05; done; test ! -e RED")

    def setUp(self):
        super().setUp()
        (self.home / "mode").write_text("fast")
        (self.home / "ran").write_text("")

    def runs(self):
        return len((self.home / "ran").read_text().splitlines())

    def broken_off(self, *args):
        """Kill hive while the tests run after its rebase."""
        before = self.runs()
        (self.home / "mode").write_text("slow")
        p = subprocess.Popen([str(HIVE), *args], cwd=self.main, env=self.env, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=True)
        for _ in range(400):
            if self.runs() > before:
                break
            time.sleep(0.05)
        os.killpg(p.pid, signal.SIGKILL)
        p.wait()
        (self.home / "mode").write_text("fast")
        self.assertEqual(self.runs(), before + 1)
        self.assertNotEqual(self.pushed(), self.head())

    def test_a_rebase_that_broke_off_is_tested_and_pushed_on_the_next_pass(self):
        for args in (("watch", "--once"), ("merge", "b")):
            with self.subTest(args=args):
                self.put("s1", status="merged", after_merge=args[0] == "watch", pr=1)
                self.move_main(f"{args[0]}.txt")
                self.broken_off(*args)
                n = self.runs()
                self.watch()
                self.assertEqual((self.pushed(), self.state("b")["pushed_sha"]), (self.head(), self.head()))
                self.watch()
                self.assertEqual(self.runs(), n + 1)
                self.pr_says(CI)

    def test_a_rebase_that_broke_off_and_is_red_goes_to_the_guard(self):
        self.put("s1", status="merged", after_merge=True, pr=1)
        self.move_main("RED")
        old = self.pushed()
        self.broken_off("watch", "--once")
        self.watch()
        self.assertEqual((self.state("b")["rebase"], self.pushed()), ("red", old))

    def test_merge_finishes_a_rebase_that_broke_off(self):
        self.move_main()
        self.broken_off("merge", "b")
        self.assertIn("CI runs again", self.merge(4))
        self.assertEqual(self.pushed(), self.head())

    def test_merge_refuses_when_the_local_head_is_not_the_pr_head(self):
        self.commit("late.txt")
        self.assertIn("is not the head of", self.merge(1))
        self.assertTrue(self.state("b")["fast"])

    def test_a_commit_that_nobody_reviewed_is_not_pushed_as_a_rebase(self):
        self.put("s1", status="merged", after_merge=True, pr=1)
        old = self.pushed()
        self.move_main()
        self.commit("late.txt")
        self.watch()
        self.assertEqual(self.pushed(), old)
        self.assertNotIn("rebase", self.state("b"))
        inbox = (self.home / "state/demo/queen-inbox.md").read_text()
        self.assertIn("hive spawn b --role guard", inbox)
        self.assertEqual(self.hive("spawn", "b", "--role", "guard").returncode, 0)
        self.assertIn("local commits that are not in PR #4", self.prompt())
        self.assertNotIn("--rebased", self.prompt())

    def test_a_commit_added_after_a_broken_rebase_is_not_pushed(self):
        self.put("s1", status="merged", after_merge=True, pr=1)
        old = self.pushed()
        self.move_main()
        self.broken_off("watch", "--once")
        self.commit("late.txt")
        self.watch()
        self.assertEqual(self.pushed(), old)
        self.assertNotIn("rebasing", self.state("b"))
        self.assertIn("is not the head of", self.merge(1))


class HighRisk(GateCase):
    def push(self, **kw):
        self.git("push", "-q", "origin", "hive/b")
        self.put(pushed_sha=self.head(), fast=True)
        self.pr_says(CI, **kw)

    def test_the_old_name_of_a_moved_file_counts(self):
        self.move_main("db/0001.sql", "create table a;\n" * 20)
        self.git("rebase", "-q", "origin/main", cwd=self.wt)
        (self.wt / "src").mkdir()
        self.git("mv", "db/0001.sql", "src/0001.sql", cwd=self.wt)
        self.git("commit", "-q", "--allow-empty-message", "-m", "", cwd=self.wt)
        self.git("push", "-q", "-f", "origin", "hive/b")
        self.push(files=("b.txt", "src/0001.sql"))
        self.assertIn("high-risk paths (your review required): db/0001.sql", self.hive("report", "b").stdout)
        self.assertIn("high-risk paths (db/0001.sql)", self.merge(3))

    def test_a_path_that_github_does_not_list_counts(self):
        self.commit("db/0002.sql")
        self.push(changedFiles=102)  # gh gives the first 100
        self.assertIn("high-risk paths (your review required): db/0002.sql", self.hive("report", "b").stdout)
        self.assertIn("high-risk paths (db/0002.sql)", self.merge(3))

    def test_paths_that_hive_cannot_read_go_to_the_founder(self):
        self.put(pushed_sha="0" * 40)
        self.pr_says(CI, headRefOid="0" * 40, changedFiles=102)
        self.assertIn("unknown", self.hive("report", "b").stdout)
        said = self.merge(3)
        self.assertIn("cannot read which files", said)
        self.assertIn(f"run `git fetch origin` in {self.main}, then `hive set b fast=true` and `hive merge b`", said)

    def test_a_commit_that_is_only_on_github_is_fetched_first(self):
        other = self.tmp / "other"
        self.git("clone", "-q", "-b", "hive/b", str(self.origin), str(other), cwd=self.tmp)
        self.commit("db/0003.sql", cwd=other)
        self.git("push", "-q", "origin", "hive/b", cwd=other)
        self.put(pushed_sha=self.pushed())
        self.pr_says(CI)
        self.assertIn("high-risk paths (db/0003.sql)", self.merge(3))

    def test_fetch_works_without_branch_and_refuses_flag_like_base(self):
        self.commit("db/0004.sql")
        self.push()
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        st = self.state("b")
        st.pop("branch", None)
        (self.home / "state/demo/slices/b/state.json").write_text(json.dumps(st))
        self.assertIn("high-risk paths (db/0004.sql)", self.merge(3))
        pwn = self.tmp / "pwn"
        self.put(fast=True, base=f"--upload-pack=touch {pwn}")
        self.assertIn("cannot read which files", self.merge(3))
        self.assertFalse(pwn.exists())


if __name__ == "__main__":
    unittest.main()
