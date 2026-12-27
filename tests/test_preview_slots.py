"""Preview slots: one slice per slot, also while a build runs, and `--after` on cleaned slices.
Run: python3 -m unittest discover -s tests -p test_preview_slots.py
"""
import json
import os
import signal
import subprocess
import textwrap
import time

from test_hive import HIVE, HiveCase, sh


class _SlotsBase(HiveCase):
    # A build writes <slice>.building. With HOLD-<slice> it waits for GO-<slice>; FAIL-<slice> makes it fail.
    TOML = HiveCase.TOML + textwrap.dedent("""
        [preview]
        start = '''
        echo "$HIVE_PREVIEW_SLOT" > "$OUT/$HIVE_SLICE.building"
        while [ -e "$OUT/HOLD-$HIVE_SLICE" ] && [ ! -e "$OUT/GO-$HIVE_SLICE" ]; do sleep 0.05; done
        test ! -e "$OUT/FAIL-$HIVE_SLICE"
        '''
        stop = 'echo "$HIVE_SLICE $HIVE_PREVIEW_SLOT" >> "$OUT/stops"'
        [[preview.slots]]
        name = "p1"
        url = "https://p1.example.test"
        [[preview.slots]]
        name = "p2"
        url = "https://p2.example.test"
    """)

    def setUp(self):
        super().setUp()
        self.env["OUT"] = str(self.tmp)
        for s in ("a", "b", "c"):
            self.hive("set", s, "status=reviewing")

    def begin(self, sid):
        """Start a preview whose build hangs until `finish`."""
        (self.tmp / f"{sid}.building").unlink(missing_ok=True)
        (self.tmp / f"GO-{sid}").unlink(missing_ok=True)
        (self.tmp / f"HOLD-{sid}").touch()
        p = subprocess.Popen([str(HIVE), "preview", "start", sid], cwd=self.main, env=self.env, text=True,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(p.communicate)
        self.addCleanup((self.tmp / f"GO-{sid}").touch)  # runs first: a build never outlives its test
        end = time.time() + 20
        while not (self.tmp / f"{sid}.building").exists():
            if p.poll() is not None:
                out, err = p.communicate()
                self.fail(f"the build exited {p.returncode}: {out}{err}")
            self.assertLess(time.time(), end, "the build did not start")
            time.sleep(0.02)
        return p

    def finish(self, sid, p):
        (self.tmp / f"GO-{sid}").touch()
        self.assertEqual(p.wait(timeout=20), 0)

    def slot(self, sid):
        return (self.state(sid).get("preview") or {}).get("slot")

    def stops(self):
        f = self.tmp / "stops"
        return f.read_text().splitlines() if f.exists() else []

    def name_slot(self, sid, slot, touched):
        """Write a preview into a slice's state, as an older hive or a late save leaves it."""
        f = self.home / "state/demo/slices" / sid / "state.json"
        st = json.loads(f.read_text())
        st["preview"] = {"slot": slot, "url": f"https://{slot}.example.test", "port": None,
                         "started_at": touched, "touched_at": touched}
        f.write_text(json.dumps(st))

    def shown(self, sid):
        """Whether status, report and list name a preview of the slice."""
        rows = json.loads(self.hive("status", "--json").stdout)["slices"]
        return (next(r["preview"] for r in rows if r["slice"] == sid) != "-",
                "- preview: https://" in self.hive("report", sid).stdout,
                f"  {sid}\n" in self.hive("preview", "list").stdout)


class Slots(_SlotsBase):
    def test_two_starts_at_once_get_two_slots(self):
        a = self.begin("a")
        b = self.begin("b")
        self.assertIn("p1  https://p1.example.test  a (in progress)", self.hive("preview", "list").stdout)
        r = self.hive("preview", "start", "c")
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("p1 (a), p2 (b)", r.stdout)
        self.finish("b", b)
        self.finish("a", a)
        self.assertEqual((self.slot("a"), self.slot("b"), self.slot("c")), ("p1", "p2", None))

    def test_a_second_start_of_the_same_slice_waits(self):
        self.hive("preview", "start", "b")
        a = self.begin("a")
        self.hive("preview", "stop", "b")  # p1 is free again, but a builds on p2
        r = self.hive("preview", "start", "a", timeout=20)
        self.assertEqual(r.returncode, 75, r.stderr)
        self.finish("a", a)
        self.assertEqual(self.slot("a"), "p2")

    def test_a_killed_start_frees_the_slot(self):
        a = self.begin("a")
        os.kill(a.pid, signal.SIGKILL)
        a.wait()
        self.assertEqual(self.hive("preview", "start", "b").returncode, 0)
        self.assertEqual((self.slot("a"), self.slot("b")), (None, "p1"))

    def test_a_failed_start_frees_the_slot(self):
        (self.tmp / "FAIL-a").touch()
        self.assertEqual(self.hive("preview", "start", "a").returncode, 1)
        self.assertEqual(self.hive("preview", "start", "b").returncode, 0)
        self.assertEqual((self.slot("a"), self.slot("b")), (None, "p1"))

    def test_a_slice_that_loses_its_slot_no_longer_names_it(self):
        self.hive("preview", "start", "a")
        self.hive("set", "a", "status=closed")  # a finished slice does not hold its slot
        self.hive("preview", "start", "b")
        self.assertEqual((self.slot("a"), self.slot("b")), (None, "p1"))
        self.assertEqual(self.shown("a"), (False,) * 3)
        self.assertEqual(self.shown("b"), (True,) * 3)

    def test_two_states_on_one_slot_show_the_last_start_only(self):
        self.name_slot("a", "p1", "2026-12-23T11:46:47Z")
        self.name_slot("b", "p1", "2026-12-23T11:44:22Z")
        self.assertEqual(self.shown("a"), (True,) * 3)
        self.assertEqual(self.shown("b"), (False,) * 3)
        self.assertEqual(self.hive("preview", "start", "b").returncode, 0)  # it does not take p1 back
        self.assertEqual((self.slot("a"), self.slot("b")), ("p1", "p2"))

    def test_stop_by_the_slice_that_lost_the_slot(self):
        self.name_slot("a", "p1", "2026-12-23T11:44:22Z")
        self.name_slot("b", "p1", "2026-12-23T11:46:47Z")
        r = self.hive("preview", "stop", "a")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("belongs to b", r.stdout)
        self.assertEqual((self.slot("a"), self.slot("b"), self.stops()), (None, "p1", []))
        self.hive("preview", "stop", "b")
        self.assertEqual((self.slot("b"), self.stops()), (None, ["b p1"]))

    def test_stop_while_another_slice_builds_on_the_slot(self):
        b = self.begin("b")
        self.name_slot("a", "p1", "2026-12-23T11:44:22Z")
        self.assertIn("belongs to b", self.hive("preview", "stop", "a").stdout)
        self.finish("b", b)
        self.assertEqual((self.slot("a"), self.slot("b"), self.stops()), (None, "p1", []))

    def test_stop_while_same_slice_rebuilds_waits(self):
        self.hive("preview", "start", "a")
        a = self.begin("a")
        r = self.hive("preview", "stop", "a")
        self.assertEqual(r.returncode, 75, r.stdout + r.stderr)
        self.assertIn("in progress", r.stdout)
        self.assertEqual(self.stops(), [])
        self.finish("a", a)
        self.assertEqual(self.slot("a"), "p1")

    def test_stop_winner_does_not_resurrect_loser(self):
        self.name_slot("a", "p1", "2026-12-23T11:44:22Z")
        self.name_slot("b", "p1", "2026-12-23T11:46:47Z")
        r = self.hive("preview", "stop", "b")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.slot("a"), self.slot("b"), self.stops()), (None, None, ["b p1"]))
        self.assertEqual(self.shown("a"), (False,) * 3)
        self.assertEqual(self.shown("b"), (False,) * 3)
        self.assertEqual(self.hive("preview", "start", "c").returncode, 0)
        self.assertEqual(self.slot("c"), "p1")

    def test_start_stops_preview_if_slice_finished_during_build(self):
        a = self.begin("a")
        self.hive("set", "a", "status=merged")
        (self.tmp / "GO-a").touch()
        self.assertNotEqual(a.wait(timeout=20), 0)
        self.assertEqual((self.slot("a"), self.stops()), (None, ["a p1"]))

    def test_watch_idle_skips_taken_and_rebuilding_slots(self):
        self.name_slot("a", "p1", "2020-01-01T00:00:00Z")
        self.name_slot("b", "p1", "2099-01-01T00:00:00Z")
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("stopped after", r.stdout)
        self.assertEqual((self.slot("a"), self.slot("b"), self.stops()), (None, "p1", []))
        self.name_slot("c", "p2", "2020-01-01T00:00:00Z")
        c = self.begin("c")
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("stopped after", r.stdout)
        self.assertEqual(self.stops(), [])
        self.finish("c", c)
        self.assertEqual(self.slot("c"), "p2")


class SlotSlugs(_SlotsBase):
    TOML = _SlotsBase.TOML.replace('name = "p1"', 'name = "p_1"').replace('name = "p2"', 'name = "p-1"')

    def test_slots_with_same_slug_do_not_collide(self):
        a = self.begin("a")
        b = self.begin("b")
        self.finish("a", a)
        self.finish("b", b)
        self.assertEqual((self.slot("a"), self.slot("b")), ("p_1", "p-1"))


class After(HiveCase):
    def spawn_after(self, dep):
        return self.hive("spawn", "next", "--task", "x", "--after", dep)

    def test_a_merged_then_cleaned_slice_counts_as_merged(self):
        self.slice_wt("dep", "status=merged")
        sh(["git", "push", "-q", "origin", "hive/dep"], self.main, self.env)
        self.assertEqual(self.hive("cleanup", "dep").returncode, 0)
        self.assertEqual(self.state("dep")["status"], "cleaned")
        r = self.spawn_after("dep")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_cleaned_slice_with_null_merged_at_counts_as_merged(self):
        self.slice_wt("dep", "status=merged")
        sh(["git", "push", "-q", "origin", "hive/dep"], self.main, self.env)
        f = self.home / "state/demo/slices/dep/state.json"
        st = json.loads(f.read_text())
        st["merged_at"] = None  # as cmd_watch stores when gh returns null mergedAt
        f.write_text(json.dumps(st))
        self.assertEqual(self.hive("cleanup", "dep").returncode, 0)
        self.assertEqual(self.state("dep")["status"], "cleaned")
        r = self.spawn_after("dep")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_a_dropped_slice_does_not(self):
        self.slice_wt("dep", "status=building")
        self.assertEqual(self.hive("cleanup", "dep", "--force").returncode, 0)
        for status in (self.state("dep")["status"], "cleaned"):  # also when set by hand
            self.hive("set", "dep", f"status={status}")
            r = self.spawn_after("dep")
            self.assertEqual(r.returncode, 75, r.stderr)
            self.assertIn("waits for dep", r.stdout)
