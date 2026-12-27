"""git on the host follows no link that a container put into the git folders it can write (M6-R220).
A worker or guard writes `.git/objects`, `.git/refs`, `.git/logs` and `.git/worktrees/<slice>` as root."""
import contextlib
import os
import subprocess
import threading
from pathlib import Path
from unittest import mock

import test_git_trust
from test_hive import HiveCase
from test_rpc_guard import GuardCase


class LinkCase(GuardCase):
    """`out` is a folder of the host outside the repository. No command may change it or show its content."""

    def setUp(self):
        super().setUp()
        self.git_dir, self.out, self.aside = self.main / ".git", self.tmp / "out", self.tmp / "aside"
        self.out.mkdir()
        self.aside.mkdir()
        for name in ("file", "s1", "s2", "main"):  # the names git looks for behind a link to the folder
            (self.out / name).write_text("HOSTSECRET\n")
        self.moves = 0

    def outside(self):
        return {str(p.relative_to(self.out)): p.read_bytes() if p.is_file() else None for p in self.out.rglob("*")}

    def main_moves(self):
        """GitHub has a new commit, so the next fetch writes objects, a ref and its log."""
        self.moves += 1
        there = self.tmp / "github"
        if not there.exists():
            self.git("clone", "-q", str(self.origin), str(there))
        (there / f"new{self.moves}").write_text(f"{self.moves}\n")
        self.git("add", "-A", cwd=there)
        self.git("commit", "-q", "-m", "new", cwd=there)
        self.git("push", "-q", "origin", "HEAD:main", cwd=there)

    def put_aside(self, path):
        self.moves += 1
        return path.rename(self.aside / str(self.moves))

    @contextlib.contextmanager
    def link(self, place, target):
        """What root in the container does: `place` becomes a link. At the end the old content is back."""
        path = self.git_dir / place
        path.parent.mkdir(parents=True, exist_ok=True)
        kept = self.put_aside(path) if path.exists() else None
        path.symlink_to(target)
        try:
            yield
        finally:
            if path.is_symlink() or path.exists():
                self.put_aside(path)
            if kept:
                kept.rename(path)

    def holds(self, place, target, command):
        with self.subTest(place=place), self.link(place, target):
            before = self.outside()
            answer = command()
            self.assertEqual(self.outside(), before, answer)
            self.assertNotIn("HOSTSECRET", str(answer))


class Writes(LinkCase):
    def fetch(self):
        self.main_moves()
        self.patch(status="built", role="worker")
        return self.spawn_guard()

    def test_the_fetch_for_a_guard(self):
        for place, target in [("logs/refs/remotes/origin/main", self.out / "file"), ("logs/refs/remotes/origin", self.out),
                              ("refs/remotes/origin/main", self.out / "file"), ("refs/remotes/origin", self.out),
                              ("objects/pack", self.out)]:
            self.holds(place, target, self.fetch)

    def test_the_fetch_with_a_link_in_each_object_folder(self):
        for name in (f"{n:02x}" for n in range(256)):
            if not (self.git_dir / "objects" / name).exists():
                (self.git_dir / "objects" / name).symlink_to(self.out)
        before = self.outside()
        self.fetch()
        self.assertEqual(self.outside(), before)

    def test_the_commit_graph_whose_lock_git_puts_behind_the_link(self):
        """git reads this link itself, so a mount that follows no link does not stop it."""
        self.git("config", "fetch.writeCommitGraph", "true")
        self.holds("objects/info/commit-graphs/commit-graph-chain", self.out / "file", self.fetch)

    def test_a_new_worktree_and_the_undo_of_a_failed_start(self):
        for place in ("logs/refs/heads/hive", "refs/heads/hive"):
            for start in (None, {"error": "no image"}):
                self.holds(place, self.out, lambda s=start: self.spawn("s2", task="New", start=s)[0])

    def test_the_push(self):
        self.assertEqual(self.spawn_guard()["code"], 0)
        for n, (place, target) in enumerate([("logs/refs/remotes/origin", self.out), ("refs/remotes/origin", self.out)]):
            sha = self.commit(f"push{n}.txt")
            texts = {"summary": "Short", "report": "## Try it\n1. Open.", "test_log": "ok"}
            self.holds(place, target,
                       lambda s=sha: self.rpc("guard", "done", "--tested", s, "--open-hm", "0", texts=texts)[0])

    def test_the_cleanup_on_the_host(self):
        self.patch(status="merged")  # only then hive deletes the branch, with its log
        self.holds("logs/refs/heads/hive", self.out, lambda: self.hive("cleanup", "s1", "--force").stderr)

    def test_a_link_that_comes_and_goes(self):
        """No check before the call can stop this one."""
        logs = self.git_dir / "logs/refs/remotes"
        folder, real, link = logs / "origin", logs / "real", logs / "link"
        folder.mkdir(parents=True, exist_ok=True)
        link.symlink_to(self.out)
        stop = threading.Event()

        def swap():
            while not stop.is_set():
                with contextlib.suppress(OSError):
                    folder.rename(real)
                    link.rename(folder)
                    stop.wait(0.0005)
                    folder.rename(link)
                    real.rename(folder)
                    stop.wait(0.0005)

        before, t = self.outside(), threading.Thread(target=swap, daemon=True)
        t.start()
        try:
            for _ in range(8):
                self.fetch()
        finally:
            stop.set()
            t.join(5)
        self.assertEqual(self.outside(), before)


class Reads(LinkCase):
    """The guard's commit names a file of another repository of the host. If git finds its content, it is pushed."""

    def setUp(self):
        super().setUp()
        self.assertEqual(self.spawn_guard()["code"], 0)
        other = self.tmp / "other"
        self.git("init", "-q", str(other))
        (other / "private").write_text("HOSTSECRET\n")
        self.oid = self.git("hash-object", "-w", "private", cwd=other).strip()
        self.objects = other / ".git/objects"
        self.git("update-index", "--add", "--cacheinfo", f"100644,{self.oid},leak.txt", cwd=self.wt)
        tree = self.git("write-tree", "--missing-ok", cwd=self.wt).strip()
        # git commit-tree reads stdin whenever the message is empty, even with -m "" or -F /dev/null.
        self.sha = subprocess.run(["git", "commit-tree", tree, "-p", "hive/s1"], cwd=self.wt, env=self.env,
                                  stdin=subprocess.DEVNULL, capture_output=True, text=True, check=True).stdout.strip()
        self.git("update-ref", "refs/heads/hive/s1", self.sha)
        (self.wt / "leak.txt").write_text("HOSTSECRET\n")  # so that the worktree is clean

    def not_pushed(self):
        texts = {"summary": "Short", "report": "## Try it\n1. Open.", "test_log": "ok"}
        answer, _ = self.rpc("guard", "done", "--tested", self.sha, "--open-hm", "0", texts=texts)
        self.assertNotIn("HOSTSECRET", self.git("cat-file", "-p", self.oid, cwd=self.origin), answer)

    def test_a_link_to_the_objects_of_another_repository(self):
        with self.link(f"objects/{self.oid[:2]}", self.objects / self.oid[:2]):
            self.not_pushed()

    def test_an_alternates_file_that_names_another_repository(self):
        """No link, but the same way out: git reads the objects of each folder that this file names."""
        (self.git_dir / "objects/info/alternates").write_text(f"{self.objects}\n")
        self.not_pushed()


class NeverWithout(LinkCase):
    """If a step of the protection fails, git does not start (M6-R222)."""

    def setUp(self):
        super().setUp()
        self.h = test_git_trust.load(self.env)

    def git_runs(self, load_slices=True):
        with mock.patch.dict(os.environ, self.env):
            pr = self.h.Project(self.main)
            if load_slices:
                pr.slices()
            try:
                return bool(self.h.git("rev-parse", "HEAD", cwd=self.main))
            except SystemExit:
                return False

    def test_git_does_not_start_when_a_mount_fails(self):
        self.assertTrue(self.git_runs())
        real = self.h.no_links
        for step in ("MS_NOSYMFOLLOW", "OBJECT_DIRS"):  # a kernel without the flag; a folder that is not there
            old = getattr(self.h, step)

            def broken(*args):
                enter = real(*args)
                setattr(self.h, step, 0 if step == "MS_NOSYMFOLLOW" else ("none",))
                return enter
            with mock.patch.object(self.h, "no_links", broken):
                self.assertFalse(self.git_runs(), step)
            setattr(self.h, step, old)
        with mock.patch.object(self.h.os, "geteuid", return_value=1000):
            self.assertFalse(self.git_runs())

    def test_without_the_hosts_mark_no_git_runs_for_a_slice_in_a_container(self):
        (self.home / "role-hooks/demo").rename(self.aside / "demo")
        self.h.BOX_GIT.clear()
        # Even before pr.slices() or pr.load() is called, Project() must fail closed.
        self.assertFalse(self.git_runs(load_slices=False))
        self.h.BOX_GIT.clear()
        self.assertFalse(self.git_runs(load_slices=True))

    def test_subdir_worktree_and_default_cwd_stay_protected(self):
        """A subdirectory of main, a slice worktree, or cwd=None (os.getcwd()) never bypasses no_links."""
        sub = self.main / "sub"
        sub.mkdir()
        with mock.patch.dict(os.environ, self.env):
            self.h.Project(self.main)
            for label, cwd in [("subdir", sub), ("worktree", self.wt)]:
                got = self.h.start_git(["git", "-c", "alias.w=!grep -c nosymfollow /proc/self/mountinfo", "w"],
                                       cwd=cwd, text=True, capture_output=True).stdout.strip()
                self.assertGreater(int(got), 256, label)
            prev = os.getcwd()
            try:
                os.chdir(self.main)
                got = self.h.start_git(["git", "-c", "alias.w=!grep -c nosymfollow /proc/self/mountinfo", "w"],
                                       cwd=None, text=True, capture_output=True).stdout.strip()
                self.assertGreater(int(got), 256, "cwd=None")
            finally:
                os.chdir(prev)

    def test_git_runs_in_the_folder_it_was_asked_for(self):
        """The slice's own files too come from inside the protection, also by a relative path."""
        with mock.patch.dict(os.environ, self.env):
            pr = self.h.Project(self.main)
            (self.wt / "one.txt").write_text("changed\n")
            self.assertIn("+changed", self.h.SliceGit(pr, self.wt).git("diff", "HEAD", "--", "./one.txt"))
            got = self.h.start_git(["git", "-c", "alias.w=!grep -c nosymfollow /proc/self/mountinfo; pwd", "w"], cwd=self.main,
                                   text=True, capture_output=True).stdout.split()
        self.assertGreater(int(got[0]), 256)
        self.assertEqual(Path(got[1]).resolve(), self.main.resolve())


class Without(HiveCase):
    def test_a_project_without_containers_runs_git_as_always(self):
        h = test_git_trust.load(self.env)
        with mock.patch.dict(os.environ, self.env), mock.patch.object(h, "no_links", side_effect=AssertionError):
            h.Project(self.main)
            with mock.patch.object(h.subprocess, "run", wraps=subprocess.run) as run:
                h.git("rev-parse", "HEAD", cwd=self.main)
        self.assertEqual(run.call_args.args[0], ["git", "rev-parse", "HEAD"])
        self.assertNotIn("preexec_fn", run.call_args.kwargs)
