"""Full gates take turns: at most `gate_slots` test runs at once per machine.
Run: python3 -m unittest discover -s tests -p test_gate_slots.py
"""
import fcntl
import json
import os
import stat
import subprocess
import sys
import textwrap
import time

from test_hive import HIVE, HIVE_PY, HiveCase, sh

LOAD = ("import importlib.util, importlib.machinery, sys; sys.dont_write_bytecode = True; "
        f"s = importlib.util.spec_from_loader('h', importlib.machinery.SourceFileLoader('h', {str(HIVE_PY)!r})); "
        "h = importlib.util.module_from_spec(s); s.loader.exec_module(h); ")


class GateSlots(HiveCase):
    # The tests of a slice write <slice>.running. With HOLD-<slice> they wait for GO-<slice>.
    TOML = HiveCase.TOML.replace('test = "test ! -e RED"', textwrap.dedent("""\
        test = '''
        touch "$OUT/$HIVE_SLICE.running"
        while [ -e "$OUT/HOLD-$HIVE_SLICE" ] && [ ! -e "$OUT/GO-$HIVE_SLICE" ]; do sleep 0.05; done
        test ! -e RED
        '''"""))

    def setUp(self):
        super().setUp()
        self.env["OUT"] = str(self.tmp)
        self.summary = self.tmp / "summary.md"
        self.summary.write_text("## What you can do now\nTake notes.\n")
        self.wts = {s: self.slice_wt(s, "role=worker", "status=building") for s in ("a", "b", "c")}

    def role_env(self, sid):
        return dict(self.env, HIVE_MAIN=str(self.main), HIVE_SLICE=sid, HIVE_ROLE="worker")

    def start(self, sid, hold=False):
        """`hive done` for a slice; its stderr goes to <slice>.err. With `hold` its tests hang until `release`."""
        if hold:
            (self.tmp / f"HOLD-{sid}").touch()
        with (self.tmp / f"{sid}.err").open("w") as err:
            p = subprocess.Popen([str(HIVE), "done", "--summary", str(self.summary)], cwd=self.wts[sid],
                                 env=self.role_env(sid), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err)
        def finish(proc=p):
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        self.addCleanup(finish)
        for s in self.wts:  # runs first, for all: this gate may wait for the slot of another one
            self.addCleanup(self.release, s)
        return p

    def release(self, sid):
        (self.tmp / f"GO-{sid}").touch()

    def running(self, sid):
        return (self.tmp / f"{sid}.running").exists()

    def err(self, sid):
        return (self.tmp / f"{sid}.err").read_text()

    def waits(self, sid):
        """The lines in which the gate says that it waits."""
        return [l for l in self.err(sid).splitlines() if "test slot" in l]

    def until(self, what, cond):
        end = time.time() + 20
        while not cond():
            self.assertLess(time.time(), end, f"not in 20s: {what}")
            time.sleep(0.02)

    def hold_both(self):
        ps = [self.start(s, hold=True) for s in ("a", "b")]
        self.until("a and b run", lambda: self.running("a") and self.running("b"))
        return ps

    def config(self, text):
        self.home.mkdir(parents=True, exist_ok=True)
        (self.home / "config.toml").write_text(text)

    def test_a_third_gate_waits_and_starts_when_one_ends(self):
        self.hold_both()
        cfg = self.main / ".hive.toml"
        cfg.write_text(cfg.read_text().replace("test_timeout = 60", "test_timeout = 2"))
        c = self.start("c")
        self.until("c says that it waits", lambda: self.waits("c"))
        time.sleep(3)  # longer than its test_timeout, and more than one look at the slots
        self.assertFalse(self.running("c"))
        self.release("a")
        self.assertEqual(c.wait(timeout=20), 0, self.err("c"))
        lines = self.waits("c")
        self.assertEqual(len(lines), 1, lines)
        self.assertRegex(lines[0], r"in use by (a, b|b, a)$")
        self.assertRegex(self.state("c")["last_test"], r"^pass .*\([012]s\)$")  # the wait (3s) is not test time

    def test_a_killed_gate_frees_its_slot(self):
        a, _ = self.hold_both()
        c = self.start("c")
        self.until("c says that it waits", lambda: self.waits("c"))
        a.kill()  # its tests still hang: the slot goes with the hive process
        self.assertEqual(c.wait(timeout=20), 0, self.err("c"))

    def test_zero_slots_is_no_limit(self):
        self.config("gate_slots = 0\n")
        self.hold_both()
        self.assertEqual(self.start("c").wait(timeout=20), 0, self.err("c"))
        self.assertEqual(self.waits("c"), [])

    def test_the_machine_sets_the_number_not_the_project(self):
        self.config("gate_slots = 1\n")
        cfg = self.main / ".hive.toml"
        cfg.write_text("gate_slots = 0\n" + cfg.read_text())
        local = self.home / "projects" / "demo.toml"
        local.parent.mkdir(parents=True, exist_ok=True)
        local.write_text("gate_slots = 0\n")
        self.start("a", hold=True)
        self.until("a runs", lambda: self.running("a"))
        self.start("b")
        self.until("b says that it waits", lambda: self.waits("b"))
        self.assertFalse(self.running("b"))
        self.assertEqual(json.loads(self.hive("config").stdout)["config"]["gate_slots"], 1)

    def test_invalid_gate_slots_in_config_is_rejected(self):
        for bad in ("-1", "false", '"two"', "2000"):
            with self.subTest(bad):
                self.config(f"gate_slots = {bad}\n")
                r = self.hive("config")
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("gate_slots", r.stderr)

    def test_symlink_lock_file_is_refused_without_truncating_target(self):
        target = self.tmp / "victim.txt"
        target.write_text("keep")
        slots_dir = self.home / "gate-slots"
        slots_dir.mkdir(parents=True, exist_ok=True)
        (slots_dir / "0.lock").symlink_to(target)
        r = self.start("c")
        self.assertNotEqual(r.wait(timeout=20), 0)
        self.assertEqual(target.read_text(), "keep")

    def test_gate_slots_dir_is_private_and_symlink_dir_is_refused(self):
        self.assertEqual(self.start("a").wait(timeout=20), 0, self.err("a"))
        mode = stat.S_IMODE((self.home / "gate-slots").stat().st_mode)
        self.assertEqual(mode & 0o077, 0, oct(mode))
        other = self.tmp / "other-dir"
        other.mkdir()
        slots_dir = self.home / "gate-slots"
        for f in slots_dir.iterdir():
            f.unlink()
        slots_dir.rmdir()
        slots_dir.symlink_to(other)
        r = self.start("b")
        self.assertNotEqual(r.wait(timeout=20), 0)
        self.assertEqual(list(other.iterdir()), [])

    def test_lock_holder_text_is_bounded_and_sanitized(self):
        slots_dir = self.home / "gate-slots"
        slots_dir.mkdir(parents=True, exist_ok=True)
        evil = "slice\x1b[2J\ninjected line " + "x" * 500
        held = []
        try:
            for i in range(2):
                fh = (slots_dir / f"{i}.lock").open("w+")
                fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
                fh.write(evil)
                fh.flush()
                held.append(fh)
            r = self.stop_hook(0.2)
        finally:
            for fh in held:
                fh.close()
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertNotIn("\x1b", r.stderr)
        self.assertNotIn("\ninjected", r.stderr)
        self.assertLess(len(r.stderr), 600)

    def test_stop_hook_fails_closed_when_a_lock_file_is_unusable(self):
        slots_dir = self.home / "gate-slots"
        slots_dir.mkdir(parents=True, exist_ok=True)
        (slots_dir / "0.lock").mkdir()  # directory instead of regular file -> OSError
        r = self.stop_hook(1)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertFalse(self.running("c"))
        self.assertNotIn("red_stops", self.state("c"))

    def test_pick_lock_is_not_held_while_tests_run_and_try_lock_closes_fd_on_error(self):
        self.hold_both()
        pick = self.home / "gate-slots" / "pick.lock"
        self.assertTrue(pick.exists())
        with pick.open("r+") as fh:
            fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)  # succeeds: not held during tests
        # try_lock must not leak an fd if writing the holder fails
        r = sh([sys.executable, "-c", LOAD + """
import os, pathlib, tempfile
p = pathlib.Path(tempfile.mkdtemp()) / "0.lock"
before = set(os.listdir("/proc/self/fd"))
orig_flock = h.fcntl.flock
def boom(fh, flags): raise OSError("boom")
h.fcntl.flock = boom
try:
    h.try_lock(p, "s1")
except OSError:
    pass
after = set(os.listdir("/proc/self/fd"))
assert after <= before, f"leaked fds: {after - before}"
"""], self.main, self.env)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_rebase_one_waits_for_a_slot(self):
        # Advance origin/main so rebase_one actually rebases and runs tests for slice c.
        head = sh(["git", "rev-parse", "HEAD"], self.wts["c"], self.env).stdout.strip()
        self.hive("set", "c", f"pushed_sha={head}")
        (self.main / "base.txt").write_text("base\n")
        for cmd in (["add", "base.txt"], ["commit", "-m", "base"], ["push", "origin", "main"]):
            r = sh(["git", *cmd], self.main, self.env)
            self.assertEqual(r.returncode, 0, r.stderr)
        self.hold_both()
        p = subprocess.Popen(
            [sys.executable, "-c", LOAD + "pr = h.Project.find(); print(h.rebase_one(pr, 'c', pr.load('c')))"],
            cwd=self.main, env=dict(self.env, HIVE_SLICE="c"), text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.until("rebase_one waits", lambda: p.poll() is None and not self.running("c"))
        time.sleep(1.0)
        self.assertFalse(self.running("c"))
        self.release("a")
        out, err = p.communicate(timeout=20)
        self.assertEqual(p.returncode, 0, err)
        self.assertEqual(out.strip(), "clean")
        self.assertTrue(self.running("c"))
        self.assertIn("in use by", err)

    def stop_hook(self, wait):
        return subprocess.run([sys.executable, "-c", LOAD + f"h.STOP_SLOT_WAIT = {wait}; h.hook_stop()"],
                              cwd=self.wts["c"], env=self.role_env("c"), text=True, input="{}",
                              capture_output=True, timeout=30)

    def test_the_stop_hook_waits_a_short_time_and_never_lets_the_session_stop_untested(self):
        self.hold_both()
        r = self.stop_hook(0.5)
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("the tests did not run", r.stderr)
        self.assertIn("hive done", r.stderr)
        self.assertFalse(self.running("c"))
        self.assertNotIn("red_stops", self.state("c"))  # not a red run
        self.release("a")
        r = self.stop_hook(20)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.running("c"))

    def test_the_wait_of_the_stop_hook_fits_in_its_time_limit(self):
        r = sh([sys.executable, "-c", LOAD + "pr = h.Project.find(); "
                "t = h.worker_settings(pr)['hooks']['Stop'][0]['hooks'][0]['timeout']; "
                "print(t - pr.cfg['commands']['test_timeout'] - h.STOP_SLOT_WAIT)"], self.main, self.env)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertGreaterEqual(int(r.stdout), 30)  # left for git around the tests
