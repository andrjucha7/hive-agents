"""`hive cleanup` removes only a slice's own worktree and only work that is saved elsewhere; `hive set`
stores real values; hive works when quota-axi is missing or hangs; the watcher is this hive's."""
import json
import os
import shutil
import textwrap
import time
import unittest
from unittest import mock

from test_git_trust import load
from test_hive import HIVE, HiveCase, sh


class CleanupCase(HiveCase):
    def git(self, *args, cwd=None):
        r = sh(["git", *args], cwd or self.main, self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.strip()

    def commit(self, wt, name):
        (wt / name).write_text(name)
        self.git("add", name, cwd=wt)
        self.git("commit", "-q", "--allow-empty-message", "-m", "", cwd=wt)
        return self.git("rev-parse", "HEAD", cwd=wt)

    def pushed(self, sid, *kv):
        """A slice whose branch is on GitHub as it is here."""
        wt = self.slice_wt(sid, *kv)
        self.git("push", "-q", "origin", f"hive/{sid}")
        self.hive("set", sid, f"pushed_sha={self.git('rev-parse', 'HEAD', cwd=wt)}")
        return wt

    def branches(self):
        return self.git("branch", "--format=%(refname:short)").split()


class WrongWorktree(CleanupCase):
    def setUp(self):
        super().setUp()
        self.settings = self.main / ".claude/settings.local.json"
        self.settings.parent.mkdir()
        self.settings.write_text("mine")

    def main_is_whole(self):
        self.assertTrue((self.main / ".git").is_dir())
        self.assertIn("main", self.branches())
        self.assertEqual(self.settings.read_text(), "mine")

    def without_a_worktree(self, status, *force):
        self.hive("set", "s1", f"status={status}")
        r = self.hive("cleanup", "s1", *force)
        self.main_is_whole()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_a_planned_slice_without_a_worktree(self):
        self.without_a_worktree("planned", "--force")

    def test_a_merged_slice_without_a_worktree(self):
        self.without_a_worktree("merged")

    def test_a_closed_slice_without_a_worktree(self):
        self.without_a_worktree("closed")

    def test_a_worktree_that_is_not_the_slices_own_is_refused(self):
        other = self.pushed("s2", "status=building")
        outside = self.tmp / "outside"
        self.git("worktree", "add", "-q", "-b", "mine", str(outside), "main")
        for wt in (outside, other, self.home / "worktrees/demo", ".", self.main):
            with self.subTest(wt=wt):
                self.hive("set", "s1", "status=merged", f"worktree={wt}", "terminal=t5")
                r = self.hive("cleanup", "s1", "--force")
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("is not the worktree of s1", r.stderr)
                self.main_is_whole()
                self.assertTrue(outside.exists() and other.exists())
                self.assertFalse(self.hc_log.exists(), "a session was looked at or ended")

    def test_a_folder_that_git_does_not_list_is_refused_before_anything_is_removed(self):
        own = self.home / "worktrees/demo/s1"
        (own / ".git").mkdir(parents=True)
        (own / ".git/keep").write_text("x")
        self.hive("set", "s1", "status=closed", f"worktree={own}")
        self.assertNotEqual(self.hive("cleanup", "s1", "--force").returncode, 0)
        self.assertTrue((own / ".git/keep").exists())

    def test_the_watcher_rebases_nothing_for_a_slice_without_a_worktree(self):
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            self.assertEqual(h.rebase_one(h.Project(self.main), "s1", {"branch": "hive/s1"}), "no-worktree")

    def test_spawn_with_an_empty_worktree_in_the_state_makes_the_slices_own(self):
        self.hive("set", "s1", "status=planned")
        f = self.home / "state/demo/slices/s1/state.json"
        f.write_text(json.dumps({**self.state("s1"), "worktree": ""}))
        r = self.hive("spawn", "s1", "--task", "x")
        self.main_is_whole()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.state("s1")["worktree"], str(self.home / "worktrees/demo/s1"))

    def test_spawn_with_a_wrong_worktree_is_refused_before_touching_it(self):
        other = self.pushed("s2", "status=building")
        (other / ".claude").mkdir(exist_ok=True)
        (other / ".claude/settings.local.json").write_text("s2-mine")
        for wt in (".", self.main, other):
            with self.subTest(wt=wt):
                self.hive("set", "s1", "status=planned", f"worktree={wt}")
                r = self.hive("spawn", "s1", "--task", "x")
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("is not the worktree of s1", r.stderr)
                self.main_is_whole()
                self.assertEqual((other / ".claude/settings.local.json").read_text(), "s2-mine")


class Unsaved(CleanupCase):
    def test_commits_that_are_not_in_the_pr_are_named_and_kept(self):
        wt = self.pushed("s1", "status=merged", "terminal=t5")
        fix = self.commit(wt, "fix.txt")
        r = self.hive("cleanup", "s1")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(fix[:7], r.stderr)
        self.assertIn("--force", r.stderr)
        self.assertTrue(wt.exists())
        self.assertIn("hive/s1", self.branches())
        self.assertFalse(self.hc_log.exists(), "the session was ended")
        self.assertEqual(self.hive("cleanup", "s1", "--force").returncode, 0)
        self.assertNotIn("hive/s1", self.branches())

    def test_also_when_the_worktree_is_gone(self):
        wt = self.pushed("s1", "status=merged")
        fix = self.commit(wt, "fix.txt")
        self.git("worktree", "remove", str(wt))
        r = self.hive("cleanup", "s1")
        self.assertIn(fix[:7], r.stderr)
        self.assertIn("hive/s1", self.branches())

    def test_a_squash_merge_with_everything_pushed_is_cleaned_up(self):
        wt = self.pushed("s1", "status=merged")
        self.git("merge", "-q", "--squash", "hive/s1")
        self.git("commit", "-qm", "squash")
        self.git("push", "-q", "origin", "main")
        r = self.hive("cleanup", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(wt.exists())
        self.assertNotIn("hive/s1", self.branches())

    def test_commits_on_the_base_are_saved(self):
        self.slice_wt("s1", "status=merged")
        self.git("push", "-q", "origin", "hive/s1:main")
        r = self.hive("cleanup", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_a_closed_slice_keeps_its_commits_on_its_branch(self):
        wt = self.slice_wt("s1", "status=closed")
        r = self.hive("cleanup", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(wt.exists())
        self.assertIn("hive/s1", self.branches())

    def test_commits_on_no_branch_are_unsaved_also_when_closed(self):
        wt = self.slice_wt("s1", "status=closed")
        self.git("checkout", "-q", "--detach", cwd=wt)
        loose = self.commit(wt, "loose.txt")
        self.assertIn(loose[:7], self.hive("cleanup", "s1").stderr)
        self.assertTrue(wt.exists())

    def test_uncommitted_work_is_found_before_the_session_and_the_stack_end(self):
        toml = self.main / ".hive.toml"
        toml.write_text(toml.read_text().replace("[commands]", f'[commands]\nstack_down = "touch {self.tmp}/down"')
                        + '\n[ports]\nenv = "PORT"\n')
        wt = self.pushed("s1", "status=merged", "terminal=t5", "port=20000")
        (wt / "loose.txt").write_text("x")
        r = self.hive("cleanup", "s1")
        self.assertIn("loose.txt", r.stderr)
        self.assertFalse(self.hc_log.exists(), "the session was ended")
        self.assertFalse((self.tmp / "down").exists())
        (wt / "loose.txt").rename(self.tmp / "loose.txt")
        self.assertEqual(self.hive("cleanup", "s1").returncode, 0)
        self.assertTrue((self.tmp / "down").exists())

    def merged_message(self):
        (self.bin / "gh").write_text('#!/bin/sh\ncase "$1 $2" in\n  "pr view") echo \'{"state": "MERGED"}\' ;;\n'
                                     '  "run list") echo "[]" ;;\nesac\n')
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        return (self.home / "state/demo/queen-inbox.md").read_text()

    def test_the_watchers_message_names_them(self):
        wt = self.pushed("s1", "status=building", "pr=9")
        fix = self.commit(wt, "fix.txt")
        text = self.merged_message()
        self.assertIn("merged: s1 (#9)", text)
        self.assertIn(fix[:7], text)
        self.assertNotIn("Clean it up", text)

    def test_the_watchers_message_without_them(self):
        self.pushed("s1", "status=pr-open", "pr=9")
        self.assertIn("merged: s1 (#9). Clean it up", self.merged_message())

    def test_the_watchers_message_names_detached_head_commits(self):
        wt = self.pushed("s1", "status=pr-open", "pr=9")
        self.git("checkout", "-q", "--detach", cwd=wt)
        loose = self.commit(wt, "loose.txt")
        text = self.merged_message()
        self.assertIn("merged: s1 (#9)", text)
        self.assertIn(loose[:7], text)
        self.assertNotIn("Clean it up", text)

    def test_range_ref_in_state_does_not_crash_unsaved_commits(self):
        self.pushed("s1", "status=merged")
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            self.assertEqual(h.unsaved_commits(h.Project(self.main), {"status": "merged", "branch": "main..hive/s1"}), [])


class SetValues(HiveCase):
    def test_true_and_false(self):
        for key in ("fast", "fix", "bugs_open", "oversize"):
            for text, value in (("false", False), ("true", True)):
                r = self.hive("set", "s1", f"{key}={text}")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertIs(self.state("s1")[key], value)
            self.assertNotEqual(self.hive("set", "s1", f"{key}=maybe").returncode, 0)

    def test_files_are_a_list_and_block_a_second_slice(self):
        self.hive("set", "s1", "status=building", "files=src/b.py, src/a.py")
        self.assertEqual(self.state("s1")["files"], ["src/a.py", "src/b.py"])
        r = self.hive("spawn", "s2", "--task", "x", "--files", "src/a.py")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("files overlap with s1", r.stdout)

    def test_an_unknown_key_changes_nothing(self):
        self.hive("set", "s1", "status=planned")
        r = self.hive("set", "s1", "status=building", "stauts=merged")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("stauts", r.stderr)
        self.assertEqual(self.state("s1")["status"], "planned")

    def test_an_empty_value_removes_any_key_that_is_there(self):
        self.hive("set", "s1", "status=planned")
        f = self.home / "state/demo/slices/s1/state.json"
        f.write_text(json.dumps({**self.state("s1"), "stauts": "x"}))
        self.assertEqual(self.hive("set", "s1", "stauts=").returncode, 0)
        self.assertNotIn("stauts", self.state("s1"))

    def test_a_bare_key_without_equals_is_refused_and_changes_nothing(self):
        self.hive("set", "s1", "status=planned", "after=s0")
        for bad in ("status", "after", "fast"):
            with self.subTest(bad=bad):
                self.assertNotEqual(self.hive("set", "s1", bad).returncode, 0)
        self.assertEqual(self.state("s1")["status"], "planned")
        self.assertEqual(self.state("s1")["after"], ["s0"])

    def test_numeric_keys_are_integers_and_protected_keys_stay(self):
        self.hive("set", "s1", "port=20000", "open_hm=0")
        self.assertIs(type(self.state("s1")["port"]), int)
        self.assertEqual(self.state("s1")["port"], 20000)
        self.assertIs(type(self.state("s1")["open_hm"]), int)
        self.assertEqual(self.state("s1")["open_hm"], 0)
        self.assertNotEqual(self.hive("set", "s1", "port=abc").returncode, 0)
        self.assertNotEqual(self.hive("set", "s1", "open_hm=x").returncode, 0)
        f = self.home / "state/demo/slices/s1/state.json"
        f.write_text(json.dumps({**self.state("s1"), "box": True}))
        self.assertNotEqual(self.hive("set", "s1", "box=").returncode, 0)
        self.assertTrue(self.state("s1")["box"])


class Quota(HiveCase):
    def test_without_quota_axi(self):
        (self.bin / "quota-axi").rename(self.tmp / "quota-axi")
        path = [d for d in self.env["PATH"].split(os.pathsep) if not os.path.exists(os.path.join(d, "quota-axi"))]
        for tool in ("git", "python3", "bash", "sh"):  # one of these may live beside a real quota-axi
            if not shutil.which(tool, path=os.pathsep.join(path)):
                (self.bin / tool).symlink_to(shutil.which(tool))
        env = {"PATH": os.pathsep.join(path)}
        r = self.hive("quota", env=env)
        self.assertEqual((r.returncode, r.stdout), (0, "usage left: not known\n"), r.stderr)
        r = self.hive("status", env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("usage left: not known", r.stdout)
        r = self.hive("status", "--json", env=env)
        self.assertIsNone(json.loads(r.stdout)["quota_left"], r.stderr)
        r = self.hive("spawn", "s1", "--task", "x", env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("usage is not known", r.stderr)

    def test_when_quota_axi_hangs(self):
        """Its child holds the output open: that must not hold hive."""
        (self.bin / "quota-axi").write_text("#!/bin/sh\nsleep 30\necho late\n")
        h = load(self.env)
        start = time.time()
        with mock.patch.dict(os.environ, self.env), mock.patch.object(h, "QUOTA_TIMEOUT", 0.5, create=True):
            self.assertIsNone(h.quota_remaining())
        self.assertLess(time.time() - start, 15)


class Watcher(HiveCase):
    def ensure(self, *argv):
        info = json.dumps({"address": "t7", "state": "live", "argv": list(argv), "labels": {"hive.role": "watch"}})
        (self.bin / "hc").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.hc_log}
            case "$1" in
              ls) echo '{{"terminals":[{{"address":"t7"}}]}}' ;;
              get) echo '{info}' ;;
              run) echo '{{"address":"t99"}}' ;;
            esac
        """))
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            return h.ensure_watcher(h.Project(self.main))

    def test_a_watcher_of_this_hive_stays(self):
        self.assertEqual(self.ensure("env", "HIVE_MAIN=/x", str(HIVE.resolve()), "watch"), "t7")
        self.assertNotIn("kill", self.hc_log.read_text())

    def test_a_watcher_of_another_hive_is_replaced(self):
        self.assertEqual(self.ensure("env", "HIVE_MAIN=/x", "/old/target/release/hive", "watch"), "t99")
        self.assertIn("kill t7\n", self.hc_log.read_text())

    def test_a_foreign_watcher_after_this_hives_is_also_killed(self):
        mine = json.dumps({"address": "t7", "state": "live", "argv": ["env", str(HIVE.resolve()), "watch"],
                           "labels": {"hive.role": "watch"}})
        old = json.dumps({"address": "t8", "state": "live", "argv": ["/old/target/release/hive", "watch"],
                          "labels": {"hive.role": "watch"}})
        (self.bin / "hc").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.hc_log}
            case "$1" in
              ls) echo '{{"terminals":[{{"address":"t7"}},{{"address":"t8"}}]}}' ;;
              get) case "$2" in t7) echo '{mine}' ;; t8) echo '{old}' ;; esac ;;
              run) echo '{{"address":"t99"}}' ;;
            esac
        """))
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            self.assertEqual(h.ensure_watcher(h.Project(self.main)), "t7")
        log = self.hc_log.read_text()
        self.assertIn("kill t8\n", log)
        self.assertNotIn("kill t7\n", log)
        self.assertNotIn("run ", log)


if __name__ == "__main__":
    unittest.main()
