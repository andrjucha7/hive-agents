"""hive's own git never trusts a file that a worker can write (M6-R184): the `.git` file of a
slice's worktree, `commondir`, `gitdir` and `config.worktree` in `.git/worktrees/<slice>`, and
what the worktree's files can start (hooks, fsmonitor, filters, external diff, submodules).
Run: python3 -m unittest discover -s tests -v
"""
import ast
import importlib.machinery
import importlib.util
import json
import os
import shutil
import unittest
from pathlib import Path
from unittest import mock

import test_hive
from test_hive import HIVE_PY, sh

EMPTY = ["git", "commit", "-q", "--allow-empty-message", "-m", ""]
FILES = (".git", "commondir", "gitdir", "config.worktree")


def load(env):
    with mock.patch.dict(os.environ, env):
        loader = importlib.machinery.SourceFileLoader("hive_git_trust", str(HIVE_PY))
        mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("hive_git_trust", loader))
        loader.exec_module(mod)
    return mod


class TrustCase(test_hive.HiveCase):
    TOML = test_hive.HiveCase.TOML + '[agents.guard]\ncmd = "claude"\n'

    def setUp(self):
        super().setUp()
        self.ran = self.tmp / "ran"
        self.prog = self.tmp / "prog"
        self.program(self.prog)
        brief = self.tmp / "brief.md"
        brief.write_text("# S1\n")
        self.summary = self.tmp / "summary.md"
        self.summary.write_text("## What you can do now\nNothing.\n")
        r = self.hive("spawn", "s1", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.wt = Path(json.loads(r.stdout)["worktree"])
        self.entry = self.main / ".git/worktrees/s1"
        self.commit("feature.txt", "one\n")

    def program(self, path):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\necho \"$0 $@\" >> {self.ran}\n")
        path.chmod(0o755)

    def git(self, *args, cwd=None):
        r = sh(["git", *args], cwd or self.wt, self.env)
        self.assertEqual(r.returncode, 0, f"{args}: {r.stderr}")
        return r.stdout.strip()

    def commit(self, name, text, cwd=None):
        cwd = cwd or self.wt
        (cwd / name).write_text(text)
        self.git("add", name, cwd=cwd)
        self.git(*EMPTY[1:], cwd=cwd)

    def main_moves(self, name="other.txt"):
        self.commit(name, "from main\n", self.main)
        self.git("push", "-q", "origin", "main", cwd=self.main)

    def set_state(self, sid, **kv):
        f = self.home / "state/demo/slices" / sid / "state.json"
        f.parent.mkdir(parents=True, exist_ok=True)
        old = json.loads(f.read_text()) if f.exists() else {"slice": sid}
        f.write_text(json.dumps({**old, **kv}))

    def rebase(self):
        """The watcher rebases s1 after another slice merged: the result it logs."""
        self.set_state("s0", status="merged", after_merge=True, pr=1)
        self.set_state("s1", status="pr-open", pr=2, rebase=None,
                       pushed_sha=self.git("rev-parse", "hive/s1", cwd=self.main))
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        log = (self.home / "state/demo/events.log").read_text()
        return log.split("s1: rebase after s0: ")[-1].split("\n")[0]

    def role(self, role):
        return {"HIVE_MAIN": str(self.main), "HIVE_SLICE": "s1", "HIVE_ROLE": role}

    def done(self):
        return self.hive("done", "--summary", str(self.summary), env=self.role("worker"), cwd=self.wt)

    def remote_head(self):
        return sh(["git", "rev-parse", "-q", "--verify", "refs/heads/hive/s1"], self.origin).stdout.strip()

    def assert_quiet(self, what=""):
        self.assertEqual(self.ran.read_text() if self.ran.exists() else "", "", f"{what}: a program ran")

    def danger(self, *git_args):
        """A plain git runs the worker's program here: else the test proves nothing."""
        sh(["git", *(git_args or ("status",))], self.wt, self.env)
        self.assertTrue(self.ran.exists() and self.ran.read_text(), "no danger: the test proves nothing")
        self.ran.write_text("")

    def evil_repo(self):
        """The worker's own copy of the repository, with programs in its config."""
        evil = self.entry / "evil"
        if not evil.exists():
            shutil.copytree(self.main / ".git", evil, ignore=shutil.ignore_patterns("worktrees", "hooks"))
            (evil / "HEAD").write_text("ref: refs/heads/hive/s1\n")
            for name in ("pre-rebase", "post-checkout", "pre-push", "reference-transaction"):
                self.program(evil / "hooks" / name)
            for k, v in (("core.fsmonitor", self.prog), ("core.hooksPath", evil / "hooks"),
                         ("diff.external", self.prog), ("core.sshCommand", self.prog)):
                self.git("config", "--file", str(evil / "config"), k, str(v))
        shutil.copy(self.entry / "index", evil / "index")
        return evil

    def each_evil_file(self):
        """Yields each file while it leads git to the worker's config."""
        for name in FILES:
            evil = self.evil_repo()
            path = self.wt / ".git" if name == ".git" else self.entry / name
            before = path.read_text()
            path.write_text({".git": f"gitdir: {evil}\n", "commondir": f"{evil}\n", "gitdir": f"{evil}\n",
                             "config.worktree": (evil / "config").read_text()}[name])
            if name != "gitdir":  # only the main repository's git reads this one
                self.danger()
            yield name
            self.assert_quiet(name)
            path.write_text(before)


class EvilFiles(TrustCase):
    def test_the_helper(self):
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            pr = h.Project(self.main)
            head = self.git("rev-parse", "HEAD")
            for name in self.each_evil_file():
                if name == "gitdir":
                    with self.assertRaises(SystemExit):
                        h.SliceGit(pr, self.wt).git("status")
                    continue
                g = h.SliceGit(pr, self.wt)
                self.assertEqual(g.git("rev-parse", "HEAD"), head)
                self.assertEqual(g.git("rev-parse", "--abbrev-ref", "HEAD"), "hive/s1")
                self.assertEqual(g.git("status", "--porcelain"), "")
                self.assertIn("+one", g.git("diff", "origin/main"))
        self.assertEqual(list((self.main / ".git").glob("hive-git-*")), [])

    def test_status_and_size(self):
        for name in self.each_evil_file():
            r = self.hive("status", "--json")
            self.assertEqual(r.returncode, 0, r.stderr)  # one bad slice does not stop the status
            size = json.loads(r.stdout)["slices"][0]["size"]
            s = self.hive("size", "s1", "--json")
            if name == "gitdir":
                self.assertIsNone(size)
                self.assertIn("is not a worktree that", r.stderr)
                self.assertIn("is not a worktree that", s.stderr)
            else:
                self.assertEqual(size["counted"], 1, name)
                self.assertEqual(json.loads(s.stdout)["counted"], 1, name)

    def test_the_gate(self):
        for name in self.each_evil_file():
            r = self.done()
            if name == "gitdir":
                self.assertIn("is not a worktree that", r.stderr)
            else:
                self.assertEqual(r.returncode, 0, f"{name}: {r.stderr}")

    def test_the_stop_hook(self):
        for name in self.each_evil_file():
            r = self.hive("hook", "stop", env=self.role("worker"), stdin="{}", cwd=self.wt)
            self.assertEqual(r.returncode, 1 if name == "gitdir" else 0, f"{name}: {r.stderr}")

    def test_a_rebase(self):
        for i, name in enumerate(self.each_evil_file()):
            self.main_moves(f"m{i}.txt")
            self.ran.write_text("")
            result = self.rebase()
            if name == "gitdir":
                self.assertEqual(result, "refused")
                continue
            self.assertEqual(result, "clean", name)
            head = self.git("rev-parse", "hive/s1", cwd=self.main)
            self.assertEqual(self.remote_head(), head)
            self.git("merge-base", "--is-ancestor", "origin/main", head, cwd=self.main)
            self.assertTrue((self.wt / f"m{i}.txt").exists())
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertEqual(self.git("rev-parse", "--abbrev-ref", "HEAD"), "hive/s1")

    def test_report_and_agy_look_at_the_real_files(self):
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            pr = h.Project(self.main)
            pr.cfg["secret_paths"] = ["feature.txt"]
            (self.wt / "db").mkdir()
            self.commit("db/a.sql", "x\n")  # a high-risk path, which the report lists
            (self.wt / "sub").mkdir()
            (self.wt / "sub/feature.txt").write_text("x")
            for name in self.each_evil_file():
                if name != "gitdir":
                    self.assertIn("db/a.sql", self.hive("report", "s1").stdout)
                    self.assertIn(str(self.wt / "sub/feature.txt"), h.agy_secret_files(pr, self.wt))

    def test_a_guard_starts_with_files_that_hive_wrote(self):
        for name in self.each_evil_file():
            if name == "gitdir":
                continue
            r = self.hive("spawn", "s1", "--role", "guard")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.git("status")  # the guard's own plain git
            self.assert_quiet(name)
            self.assertNotEqual(sh(["git", "commit", "--allow-empty", "-m", "msg"], self.wt, self.env).returncode, 0)

    def test_cleanup(self):
        (self.wt / ".git").write_text(f"gitdir: {self.evil_repo()}\n")
        self.danger()
        (self.wt / "new.txt").write_text("x")
        self.git("push", "-q", "origin", "hive/s1", cwd=self.main)
        self.set_state("s1", status="merged")
        self.assertIn("uncommitted changes", self.hive("cleanup", "s1").stderr)
        (self.wt / "new.txt").rename(self.tmp / "new.txt")
        r = self.hive("cleanup", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_quiet()
        self.assertFalse(self.wt.exists() or self.entry.exists())

    def test_hive_in_the_worktree_finds_the_real_project(self):
        (self.wt / ".git").write_text(f"gitdir: {self.evil_repo()}\n")
        r = self.hive("status", "--json", cwd=self.wt)
        self.assertEqual(json.loads(r.stdout)["slices"][0]["size"]["counted"], 1, r.stderr)
        self.assert_quiet()
        self.set_state("s1", main=None)  # a slice that an older hive made
        self.assertIn("main checkout", self.hive("status", cwd=self.wt).stderr)

    def test_the_state_names_the_main_checkout(self):
        self.assertEqual(self.state("s1")["main"], str(self.main))
        self.set_state("s1", main=None)
        self.assertEqual(self.hive("spawn", "s1", "--role", "guard").returncode, 0)
        self.assertEqual(self.state("s1")["main"], str(self.main))

    def test_project_find_refuses_git_and_role_cache_folders(self):
        for evil in (self.entry / "evil_proj", self.home / "role-cache/evil_proj", self.home / "queen-notes/demo/evil_proj"):
            evil.mkdir(parents=True, exist_ok=True)
            self.git("init", "-q", str(evil))
            (evil / ".hive.toml").write_text('[project]\nname = "demo"\n')
            self.git("config", "core.fsmonitor", str(self.prog), cwd=evil)
        (self.wt / "escape").symlink_to(self.entry / "evil_proj")
        for cwd in (self.wt / "escape", self.home / "role-cache/evil_proj", self.home / "queen-notes/demo/evil_proj"):
            r = self.hive("status", cwd=cwd)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("worker-writable", r.stderr)
            self.assert_quiet(str(cwd))
        (self.home / "state/demo/slices/s1/state.json").write_text("{bad json")
        r = self.hive("status", cwd=self.wt)
        self.assertEqual(r.returncode, 1)
        self.assertIn("main checkout", r.stderr)

    def test_hook_pretool_check_push_never_runs_evil_git(self):
        payload = json.dumps({"tool_name": "Bash", "tool_input": {"command": "git push origin"}})
        for name in self.each_evil_file():
            r = self.hive("hook", "pretool", env=self.role("worker"), stdin=payload, cwd=self.wt)
            self.assertEqual(r.returncode, 2 if name == "gitdir" else 0, f"{name}: {r.stderr}")
        self.git("branch", "mine", cwd=self.main)
        (self.entry / "HEAD").write_text("ref: refs/heads/mine\n")
        (self.wt / ".git").write_text(f"gitdir: {self.evil_repo()}\n")
        r = self.hive("hook", "pretool", env=self.role("worker"), stdin=payload, cwd=self.wt)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assert_quiet("spoofed HEAD")


class EvilContent(TrustCase):
    def test_programs_with_a_relative_path_in_the_projects_config(self):
        self.program(self.wt / "tool")
        self.git("add", "tool")
        self.git(*EMPTY[1:])
        (self.wt / ".gitattributes").write_text("*.txt filter=x diff=x merge=x\n")
        self.commit("feature.txt", "two\n")
        self.git("add", ".gitattributes")
        self.git(*EMPTY[1:])
        self.main_moves("feature.txt")
        for k in ("filter.x.clean", "filter.x.smudge", "diff.x.textconv", "diff.x.command",
                  "diff.external", "core.fsmonitor", "merge.x.driver"):
            self.git("config", k, "./tool", cwd=self.main)
        self.danger()
        self.danger("diff", "origin/main")
        self.assertEqual(self.hive("size", "s1").returncode, 0)
        self.assertEqual(self.done().returncode, 0)
        self.assert_quiet("size and gate")
        self.assertEqual(self.rebase(), "conflict")
        self.assert_quiet("rebase")

    def test_git_lfs_goes_on_working(self):
        lfs = self.bin / "git-lfs"
        self.program(lfs)
        lfs.write_text(lfs.read_text() + "cat\n")
        self.git("config", "filter.lfs.clean", "git-lfs clean -- %f", cwd=self.main)
        (self.wt / ".gitattributes").write_text("*.txt filter=lfs\n")
        (self.wt / "feature.txt").write_text("two\n")
        self.assertEqual(self.hive("size", "s1").returncode, 0)
        self.assertIn("git-lfs clean", self.ran.read_text())

    def test_git_lfs_smudge_is_skipped_while_clean_works(self):
        lfs = self.bin / "git-lfs"
        lfs.write_text(f"#!/bin/sh\necho \"$0 $@ skip=$GIT_LFS_SKIP_SMUDGE\" >> {self.ran}\ncat\n")
        lfs.chmod(0o755)
        self.git("config", "filter.lfs.clean", "git-lfs clean -- %f", cwd=self.main)
        self.git("config", "filter.lfs.smudge", "git-lfs smudge -- %f", cwd=self.main)
        (self.wt / ".gitattributes").write_text("*.txt filter=lfs\n")
        self.git("add", ".gitattributes")
        self.git(*EMPTY[1:])
        self.main_moves("m.txt")
        self.ran.write_text("")
        self.assertEqual(self.rebase(), "clean")
        self.assertNotIn("git-lfs smudge", self.ran.read_text())
        self.ran.write_text("")
        self.git("config", "filter.lfs.process", "git-lfs filter-process", cwd=self.main)
        self.main_moves("m2.txt")
        self.assertEqual(self.rebase(), "clean")
        for line in self.ran.read_text().splitlines():
            self.assertIn("skip=1", line)

    def test_read_regular_rejects_traversal_and_entry_requires_dot_git(self):
        h = load(self.env)
        sibling = self.wt.parent / "sibling.txt"
        sibling.write_text("secret")
        self.assertIsNone(h.read_regular(self.wt, "/etc/hostname"))
        self.assertIsNone(h.read_regular(self.wt, "../sibling.txt"))
        self.assertIsNone(h.read_regular(self.wt, ""))
        self.assertIsNone(h.read_regular(self.wt, "."))
        with mock.patch.dict(os.environ, self.env):
            pr = h.Project(self.main)
            before = (self.entry / "gitdir").read_text()
            (self.entry / "gitdir").write_text(f"{self.wt}/not_git\n")
            with self.assertRaises(SystemExit):
                h.SliceGit(pr, self.wt).entry()
            (self.entry / "gitdir").write_text(before)

    def test_spawn_new_branch_and_revert_harden_worktree_add(self):
        self.program(self.main / "tool")
        (self.main / ".gitattributes").write_text("*.txt filter=x\n")
        self.git("add", "tool", ".gitattributes", cwd=self.main)
        self.git(*EMPTY[1:], cwd=self.main)
        self.main_moves("z.txt")
        oid = self.git("rev-parse", "HEAD", cwd=self.main)
        self.git("config", "filter.x.smudge", "./tool", cwd=self.main)
        brief = self.tmp / "brief2.md"
        brief.write_text("# S2\n")
        r = self.hive("spawn", "s2", "--task-file", str(brief))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_quiet("spawn new branch")
        gh = self.bin / "gh"
        gh.write_text(f'#!/bin/sh\ncase "$2" in view) echo \'{{"mergeCommit": {{"oid": "{oid}"}}}}\' ;; create) echo https://github.com/me/demo/pull/9 ;; esac\n')
        self.set_state("s1", status="merged", pr=3)
        r = self.hive("revert", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_quiet("revert worktree add")

    def test_relative_hooks_path_points_to_main_not_worktree(self):
        self.git("config", "core.hooksPath", ".githooks", cwd=self.main)
        self.program(self.wt / ".githooks/post-commit")
        r = self.hive("spawn", "s1", "--role", "guard")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.commit("after_hook.txt", "x\n")
        self.assert_quiet("guard commit with relative hooksPath")

    def test_put_file_and_cleanup_handle_directory_and_errors(self):
        h = load(self.env)
        with self.assertRaises(SystemExit):
            h.put_file(self.tmp / "no_such_dir/f", b"x")
        (self.wt / ".git").unlink()
        (self.wt / ".git").mkdir()
        self.set_state("s1", status="merged")
        r = self.hive("cleanup", "s1", "--force")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.wt.exists())

    def test_head_rejects_control_chars_and_enter_cleans_up_on_error(self):
        h = load(self.env)
        with mock.patch.dict(os.environ, self.env):
            pr = h.Project(self.main)
            before = (self.entry / "HEAD").read_bytes()
            for bad in (b"ref: refs/heads/hive/s1\x00extra\n", b"ref: refs/heads/../evil\n"):
                (self.entry / "HEAD").write_bytes(bad)
                with self.assertRaises(SystemExit):
                    h.SliceGit(pr, self.wt).git("status")
            (self.entry / "HEAD").write_bytes(before)
            with mock.patch.object(h, "put_file", side_effect=SystemExit(1)):
                with self.assertRaises(SystemExit):
                    with h.SliceGit(pr, self.wt):
                        pass
            self.assertEqual(list((self.main / ".git").glob("hive-git-*")), [])

    def test_a_repository_that_the_worker_added(self):
        sub = self.wt / "sub"
        self.git("init", "-q", str(sub))
        self.commit("a", "a\n", sub)
        (self.wt / ".gitmodules").write_text('[submodule "sub"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n')
        self.git("-c", "advice.addEmbeddedRepo=false", "add", ".")
        self.git(*EMPTY[1:])
        self.git("config", "core.fsmonitor", str(self.prog), cwd=sub)
        self.danger()
        r = self.done()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assert_quiet("gate")
        self.main_moves()
        self.assertEqual(self.rebase(), "clean")
        self.assert_quiet("rebase")

    def test_settings_never_go_through_a_linked_folder(self):
        outside = self.tmp / "outside"
        (self.wt / ".claude").rename(outside)
        (outside / "settings.local.json").write_text("mine")
        (self.wt / ".claude").symlink_to(outside)
        self.assertIn("is a link", self.hive("spawn", "s1", "--role", "guard").stderr)
        self.set_state("s1", status="merged")
        self.hive("cleanup", "s1", "--force")
        self.assertEqual((outside / "settings.local.json").read_text(), "mine")

    def test_a_linked_settings_file_is_replaced(self):
        mine = self.tmp / "mine.json"
        f = self.wt / ".claude/settings.local.json"
        f.rename(mine)
        mine.write_text("mine")
        f.symlink_to(mine)
        self.assertEqual(self.hive("spawn", "s1", "--role", "guard").returncode, 0)
        self.assertEqual(mine.read_text(), "mine")
        self.assertFalse(f.is_symlink())

    def test_a_file_is_not_read_through_a_linked_folder(self):
        h = load(self.env)
        outside = self.tmp / "outside"
        outside.mkdir()
        (outside / "a").write_text("secret")
        (self.wt / "dir").symlink_to(outside)
        self.assertIsNone(h.read_regular(self.wt, "dir/a"))
        self.assertEqual(h.read_regular(self.wt, "feature.txt"), b"one\n")

    def test_screens_refuses_a_link_out_of_the_worktree(self):
        (self.wt / "shot.png").symlink_to(self.summary)
        r = self.hive("screens", str(self.wt / "shot.png"), env=self.role("guard"))
        self.assertIn("leaves the worktree", r.stderr)

    def test_screens_refuses_link_via_symlinked_home(self):
        linked = self.tmp / "linked-home"
        linked.symlink_to(self.home)
        self.set_state("s1", worktree=str(linked / "worktrees/demo/s1"))
        (self.wt / "shot.png").symlink_to(self.summary)
        r = self.hive("screens", "shot.png", env={**self.role("guard"), "HIVE_HOME": str(linked)}, cwd=self.wt)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("leaves the worktree", r.stderr)
        (self.wt / "ok.png").write_bytes(b"\x89PNG\r\n")
        r = self.hive("screens", "ok.png", env={**self.role("guard"), "HIVE_HOME": str(linked)}, cwd=self.wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("![ok](", r.stdout)

    def test_done_refuses_linked_summary_or_report_and_ignores_swap_during_tests(self):
        (self.wt / "bad.md").symlink_to(self.summary)
        r = self.hive("done", "--summary", str(self.wt / "bad.md"), env=self.role("worker"), cwd=self.wt)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("leaves the worktree", r.stderr)
        self.set_state("s1", role="guard")
        r = self.hive("done", "--summary", str(self.summary), "--report", str(self.wt / "bad.md"),
                      "--open-hm", "0", env=self.role("guard"), cwd=self.wt)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("leaves the worktree", r.stderr)
        (self.wt / "bad.md").unlink()
        self.set_state("s1", role="worker")
        # Swap a gitignored summary during tests: hive keeps the text read before tests ran
        self.commit(".gitignore", "wt-summary.md\n")
        secret = self.tmp / "secret.txt"
        secret.write_text("TOP SECRET\n")
        (self.wt / "wt-summary.md").write_text("## What you can do now\nClean.\n")
        toml = (self.main / ".hive.toml").read_text()
        (self.main / ".hive.toml").write_text(
            toml.replace('test = "true"', f'test = "ln -sf {secret} wt-summary.md"'))
        r = self.hive("done", "--summary", str(self.wt / "wt-summary.md"), env=self.role("worker"), cwd=self.wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        saved = (self.home / "state/demo/slices/s1/summary.md").read_text()
        self.assertEqual(saved, "## What you can do now\nClean.\n")

    def test_a_worktree_on_another_branch_is_not_rebased(self):
        self.git("branch", "mine", cwd=self.main)
        before = self.git("rev-parse", "mine", cwd=self.main)
        (self.entry / "HEAD").write_text("ref: refs/heads/mine\n")
        self.main_moves()
        self.assertEqual(self.rebase(), "refused")
        self.assertEqual(self.git("rev-parse", "mine", cwd=self.main), before)

    def test_an_index_that_is_a_link_is_refused(self):
        (self.entry / "index").rename(self.tmp / "index")
        (self.entry / "index").symlink_to(self.tmp / "index")
        self.assertIn("is not a regular file", self.hive("size", "s1").stderr)

    def test_an_edit_right_after_a_commit_is_seen(self):
        # git compares a file's time with the index's: hive's copy of the index keeps it
        for i in range(5):
            self.commit("feature.txt", f"a{i}\n")
            (self.wt / "feature.txt").write_text(f"b{i}\n")
            self.assertIn("uncommitted", self.done().stderr)

    def test_gpg_signing_and_editors_never_run_worker_program(self):
        self.program(self.wt / "tool")
        self.git("add", "tool")
        self.git(*EMPTY[1:])
        self.main_moves()
        for k, v in (("commit.gpgsign", "true"), ("gpg.program", "./tool"), ("gpg.openpgp.program", "./tool"),
                     ("core.editor", "./tool"), ("sequence.editor", "./tool"), ("core.pager", "./tool")):
            self.git("config", k, v, cwd=self.main)
        self.assertEqual(self.rebase(), "clean")
        self.assert_quiet("rebase with gpgsign")

    def test_fifo_in_worktree_times_out_instead_of_hanging(self):
        os.mkfifo(self.wt / ".gitignore")
        os.mkfifo(self.wt / ".gitattributes")
        (self.wt / "feature.txt").write_text("changed\n")
        h = load(self.env)
        h.SLICE_GIT_TIMEOUT = 1
        with mock.patch.dict(os.environ, self.env):
            pr = h.Project(self.main)
            with self.assertRaises(SystemExit):
                h.SliceGit(pr, self.wt).git("status")
            self.assertIsNone(h.status_size(pr, pr.load("s1")))


class FromStartToEnd(TrustCase):
    def test_spawn_commit_push_rebase_cleanup(self):
        self.assertEqual(self.done().returncode, 0)
        self.assertEqual(self.hive("spawn", "s1", "--role", "guard").returncode, 0)
        r = self.hive("done", "--summary", str(self.summary), "--report", str(self.summary), "--open-hm", "0",
                      env=self.role("guard"), cwd=self.wt)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.remote_head(), self.git("rev-parse", "HEAD"))
        self.main_moves()
        self.assertEqual(self.rebase(), "clean")
        self.assertEqual(self.remote_head(), self.git("rev-parse", "HEAD"))
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.commit("after.txt", "the worker's own git goes on\n")
        self.set_state("s1", status="merged")
        self.assertIn("neither in the PR", self.hive("cleanup", "s1").stderr)
        self.git("push", "-q", "origin", "hive/s1", cwd=self.main)
        r = self.hive("cleanup", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.wt.exists())

    def test_a_revert_is_committed_and_pushed(self):
        self.main_moves("bad.txt")
        oid = self.git("rev-parse", "HEAD", cwd=self.main)
        gh = self.bin / "gh"
        gh.write_text(f'''#!/bin/sh
pwd >> {self.tmp}/gh-ran-in
case "$2" in
  view) echo '{{"mergeCommit": {{"oid": "{oid}"}}}}' ;;
  create) echo https://github.com/me/demo/pull/9 ;;
esac
''')
        self.set_state("s1", status="merged", pr=3)
        r = self.hive("revert", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        files = self.git("ls-tree", "--name-only", "hive/revert-s1", cwd=self.origin).split()
        self.assertEqual(files, [".hive.toml", "README"])
        self.assertEqual(set((self.tmp / "gh-ran-in").read_text().split()), {"/"})
        self.assertFalse((self.wt.parent / "revert-s1").exists())

    def test_the_projects_own_push_hook_runs_in_the_main_checkout(self):
        self.main_moves()
        hook = self.main / ".git/hooks/pre-push"
        hook.write_text(f"#!/bin/sh\npwd > {self.tmp}/pushed-from\n")
        hook.chmod(0o755)
        self.assertEqual(self.rebase(), "clean")
        self.assertEqual((self.tmp / "pushed-from").read_text().strip(), str(self.main))


class NoPlainGit(unittest.TestCase):
    """A git or gh call in bin/hive names a folder that no worker can write, or it is in the helper."""

    TRUSTED = {"pr.main", "self.main", "main", "HIVE_ROOT"}
    # These start no program, or they run in the user's own checkout.
    ALLOWED = {"SliceGit", "git", "Project.find", "cmd_init", "cmd_check_commits"}

    def bad_calls(self, source):
        bad = []

        def visit(node, cls=None):
            if isinstance(node, ast.ClassDef):
                if node.name in self.ALLOWED:
                    return
                for child in ast.iter_child_nodes(node):
                    visit(child, node.name)
                return
            if isinstance(node, ast.FunctionDef):
                qual = f"{cls}.{node.name}" if cls else node.name
                if qual in self.ALLOWED:
                    return
            if isinstance(node, ast.Call):
                first = node.args[0] if node.args else next(
                    (k.value for k in node.keywords if k.arg in ("cmd", "args")), None)
                program = None
                if isinstance(first, (ast.List, ast.Tuple)) and first.elts and isinstance(first.elts[0], ast.Constant):
                    program = first.elts[0].value
                elif isinstance(first, ast.Constant) and isinstance(first.value, str):
                    head = first.value.lstrip().split()[:1]
                    program = head[0] if head in (["git"], ["gh"]) else None
                cwd = next((ast.unparse(k.value) for k in node.keywords if k.arg == "cwd"), None)
                plain = ast.unparse(node.func) == "git" or program == "git"
                # run() gives gh a neutral folder: gh runs git too
                if (plain and cwd not in self.TRUSTED) or (program == "gh" and cwd is not None):
                    bad.append(f"{node.lineno}: {ast.unparse(node)[:80]}")
            for child in ast.iter_child_nodes(node):
                visit(child, cls)

        visit(ast.parse(source))
        return bad

    def test_bin_hive(self):
        self.assertEqual(self.bad_calls(HIVE_PY.read_text()), [])

    def test_the_scan_finds_a_plain_call(self):
        for line in ('git("status", cwd=wt)', 'run(["git", "diff"], cwd=wt)', 'git("status")',
                     'subprocess.run(["git", "diff"], cwd=cwd)', 'run(["gh", "pr", "view"], cwd=wt)',
                     'run(("git", "diff"), cwd=wt)', 'run("git diff", cwd=wt)',
                     'run(cmd=["git", "diff"], cwd=wt)'):
            self.assertEqual(len(self.bad_calls(f"def f(wt):\n    {line}\n")), 1, line)
        self.assertEqual(len(self.bad_calls('def find(wt):\n    git("status", cwd=wt)\n')), 1)
        self.assertEqual(self.bad_calls('class Project:\n    def find():\n        git("status")\n'), [])
        self.assertEqual(self.bad_calls('def f(pr):\n    git("fetch", cwd=pr.main)\n'), [])


if __name__ == "__main__":
    unittest.main()
