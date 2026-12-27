"""A bug and a sign-off that the founder gives in the app: hived runs `hive bug --app` and `hive signoff`.
test_rpc_app.py has the same in a container round."""
import fcntl
import json
import subprocess
import time

from test_done import PrAfterGuard
from test_hive import HIVE, HiveCase

ROLES = ("worker", "guard", "queen")
SIGNED = ("founder_approved_at", "founder_approved_sha")


class OnTheHost(HiveCase):
    def setUp(self):
        super().setUp()
        self.dir = self.home / "state/demo/slices/s1"
        self.hive("set", "s1", "role=guard", "status=pr-open", "pr=7", "pushed_sha=" + "a" * 40)
        (self.dir / "brief.md").write_text("brief")
        (self.home / "state/demo/queen.json").write_text(json.dumps({"terminal": "tq"}))

    def queen_lives(self):
        hc = self.bin / "hc"
        hc.write_text(hc.read_text().replace("get) exit 1", """get) echo '{"address":"tq","state":"live"}'"""))
        self.hc_log.touch()

    def said(self):
        return [line for line in self.hc_log.read_text().splitlines() if line.startswith("send tq")]

    def test_a_bug_starts_a_worker_and_the_queen_hears_the_founders_words(self):
        self.queen_lives()
        self.assertEqual(self.hive("signoff", "s1").returncode, 0)
        text = "--role guard $(touch x)\n## Bug 7\n`id`"
        r = self.hive("bug", "--app", "s1", text)
        self.assertEqual(r.returncode, 0, r.stderr)
        st = self.state("s1")
        self.assertEqual((st["bugs"], st["bugs_open"], st["role"], st["status"]), (1, True, "worker", "building"))
        self.assertFalse(set(SIGNED) & set(st))
        bugs = (self.dir / "bugs.md").read_text()
        self.assertIn("> --role guard $(touch x)\n> ## Bug 7\n> `id`", bugs)
        said = self.said()[-1]
        self.assertIn("the founder's words from the app", said)
        self.assertIn("$(touch x)", said)
        self.assertFalse((self.main / "x").exists())

    def test_without_a_queen_the_bug_is_saved_once_and_the_answer_says_so(self):
        for _ in range(2):  # two clicks without a live Queen save once and queue one inbox message
            r = self.hive("bug", "--app", "s1", "The list is empty")
            self.assertEqual(r.returncode, 1)
            self.assertIn("The bug is saved, but no live Queen got the message", r.stderr)
        self.assertEqual(self.state("s1")["bugs"], 1)
        inbox = (self.home / "state/demo/queen-inbox.md").read_text()
        self.assertEqual(inbox.count("The list is empty"), 1, inbox)
        self.queen_lives()
        for _ in range(2):  # the next click brings her the message, the one after nothing
            r = self.hive("bug", "--app", "s1", "The list is empty")
            self.assertEqual((r.returncode, len(self.said())), (0, 1), r.stderr)
        self.assertEqual((self.state("s1")["bugs"], (self.dir / "bugs.md").read_text().count("## Bug")), (1, 1))
        self.hive("bug", "--app", "s1", "Another one")
        self.assertEqual(self.state("s1")["bugs"], 2)

    def test_a_worker_that_does_not_start_is_in_the_message(self):
        self.queen_lives()
        hc = self.bin / "hc"
        hc.write_text(hc.read_text().replace("""run) echo '{"address":"t99"}'""", "run) echo no-room >&2; exit 1"))
        r = self.hive("bug", "--app", "s1", "x")
        self.assertEqual((r.returncode, self.state("s1")["bugs_open"]), (0, True), r.stderr)
        self.assertIn("no worker started", self.said()[-1])

    def test_a_sign_off_names_the_commit_and_merges_nothing(self):
        r = self.hive("signoff", "s1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("no live Queen got the message", r.stderr)
        self.queen_lives()
        r = self.hive("signoff", "s1")
        self.assertEqual(r.returncode, 0, r.stderr)
        st = self.state("s1")
        self.assertEqual((st["founder_approved_sha"], st["status"]), ("a" * 40, "pr-open"))
        self.assertTrue(st["founder_approved_at"])
        self.assertIn("signed off s1", self.said()[-1])

    def test_only_the_founder_signs_off(self):
        self.queen_lives()
        for role in ROLES:
            r = self.hive("signoff", "s1", env={"HIVE_ROLE": role, "HIVE_SLICE": "s1", "HIVE_MAIN": str(self.main)})
            self.assertEqual(r.returncode, 1, role)
            self.assertIn("only the founder", r.stderr)
        for slice_val in ("s1", ""):
            r = self.hive("signoff", "s1", env={"HIVE_SLICE": slice_val, "HIVE_MAIN": str(self.main)})
            self.assertEqual(r.returncode, 1, repr(slice_val))
            self.assertIn("only the founder", r.stderr)
        hook_in = json.dumps({"tool_name": "Bash", "tool_input": {"command": "hive signoff s1"}, "cwd": str(self.main)})
        for extra in ({"HIVE_ROLE": "worker"}, {"HIVE_ROLE": "guard"}, {"HIVE_ROLE": "queen"}, {"HIVE_SLICE": "s1"}):
            r = subprocess.run([str(HIVE), "hook", "pretool"], cwd=self.main,
                               env={**self.env, "HIVE_MAIN": str(self.main), **extra},
                               input=hook_in, capture_output=True, text=True)
            self.assertEqual(r.returncode, 2, (extra, r.stderr))
            self.assertIn("only the founder", r.stderr)
        self.assertNotIn("founder_approved_at", self.state("s1"))

    def test_host_bug_refuses_container_project(self):
        self.queen_lives()
        (self.home / "role-hooks/demo").mkdir(parents=True)
        r = self.hive("bug", "--app", "s1", "should not run on host")
        self.assertEqual(r.returncode, 1)
        self.assertIn("container round", r.stderr)
        self.assertFalse((self.dir / "bugs.md").exists())

    def test_a_bug_stops_a_running_preview(self):
        self.queen_lives()
        stopped = self.tmp / "preview-stopped"
        toml = self.main / ".hive.toml"
        toml.write_text(toml.read_text() + f'\n[preview]\nstart = "true"\nstop = "touch {stopped}"\n'
                        '[[preview.slots]]\nname = "p1"\nurl = "https://p1.example.test"\nport = 21000\n')
        st = self.state("s1")
        st["preview"] = {"slot": "p1", "url": "https://p1.example.test", "port": 21000}
        (self.dir / "state.json").write_text(json.dumps(st))
        r = self.hive("bug", "--app", "s1", "broken button")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(stopped.exists())
        self.assertNotIn("preview", self.state("s1"))

    def test_what_is_refused(self):
        self.queen_lives()
        for args in (("bug", "--app", "s1", "x" * 8001), ("bug", "--app", "s1", " "), ("bug", "--app", "none", "x"),
                     ("signoff", "none"), ("signoff",)):
            self.assertEqual(self.hive(*args).returncode, 1, args[:3])
        self.hive("set", "s1", "bugs_open=true")
        self.assertIn("bug", self.hive("signoff", "s1").stderr)
        self.hive("set", "s1", "bugs_open=false", "status=merged")
        self.assertEqual([self.hive(*a).returncode for a in (("signoff", "s1"), ("bug", "--app", "s1", "x"))], [1, 1])
        self.assertFalse((self.dir / "bugs.md").exists())
        self.assertEqual(self.said(), [])


class DuringDone(PrAfterGuard):
    """`hive done` of a guard keeps a bug that comes in meanwhile, and does not hold it up during its tests."""

    def role_waits_in(self, where, role="guard"):
        """Starts `hive done` and waits until it is in `where`: the tests, or `gh pr create`. It goes on
        when the file that this returns is there."""
        there, go = self.tmp / "there", self.tmp / "go"
        wait = f"touch {there}; for i in $(seq 600); do [ ! -e {go} ] || break; sleep 0.05; done"
        if where == "tests":
            toml = self.main / ".hive.toml"
            toml.write_text(toml.read_text().replace('test = "test ! -e RED"', f'test = "{wait}"'))
        else:
            gh = self.bin / "gh"
            gh.write_text(gh.read_text().replace('"pr create") ', f'"pr create") {wait}; '))
        self.commit("feature.txt")
        self.hive("set", "s15", f"role={role}", f"status={'reviewing' if role == 'guard' else 'building'}")
        args = [str(HIVE), "done", "--summary", str(self.summary)]
        if role == "guard":
            args += ["--report", str(self.report), "--open-hm", "0"]
        done = subprocess.Popen(
            args, cwd=self.wt, env={**self.env, **self.role_env(role)}, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(done.communicate)
        self.addCleanup(go.touch)
        until = time.time() + 30
        while not there.exists():
            self.assertLess(time.time(), until, "hive done does not get there")
            time.sleep(0.05)
        return done, go

    def guard_waits_in(self, where):
        return self.role_waits_in(where, role="guard")

    def test_a_bug_during_the_tests_does_not_wait_and_stays(self):
        done, go = self.guard_waits_in("tests")
        r = self.hive("bug", "--app", "s15", "The list is empty", timeout=20)
        self.assertIn("The bug is saved", r.stderr)
        go.touch()
        _, err = done.communicate(timeout=60)
        self.assertNotEqual(done.returncode, 0, err)
        st = self.state("s15")
        self.assertEqual((st["bugs"], st["bugs_open"], st["role"], st["status"]), (1, True, "worker", "building"))

    def test_a_bug_during_worker_tests_keeps_bugs_open(self):
        done, go = self.role_waits_in("tests", role="worker")
        r = self.hive("bug", "--app", "s15", "Another fault", timeout=20)
        self.assertIn("The bug is saved", r.stderr)
        go.touch()
        _, err = done.communicate(timeout=60)
        self.assertNotEqual(done.returncode, 0, err)
        st = self.state("s15")
        self.assertEqual((st["bugs"], st["bugs_open"], st["role"], st["status"]), (1, True, "worker", "building"))

    def test_a_bug_during_the_push_waits_and_stays(self):
        done, go = self.guard_waits_in("gh")
        with (self.home / "locks/demo.s15.slice.lock").open() as fh, self.assertRaises(BlockingIOError):
            fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
        bug = subprocess.Popen([str(HIVE), "bug", "--app", "s15", "x"], cwd=self.main, env=self.env, text=True,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(bug.communicate)
        go.touch()
        _, err = done.communicate(timeout=60)
        self.assertEqual(done.returncode, 0, err)
        bug.communicate(timeout=60)
        st = self.state("s15")
        self.assertEqual((st["pr"], st["pushed_sha"], st["bugs"], st["bugs_open"]), (15, self.local_head(), 1, True))


# Only the classes above: the imported ones run in their own files.
del HiveCase, PrAfterGuard
