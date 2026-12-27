"""The nightly state is the newest run on the base branch that says something: no PR runs, no other
branch, and no skipped, cancelled, neutral or unfinished run.
Run: python3 -m unittest discover -s tests -p test_nightly.py
"""
import json
import sys
import textwrap

import test_red_main
from test_red_main import run


def night(conclusion, rid, event="schedule", branch="main", status="completed"):
    return dict(run("nightly", conclusion, event=event, rid=rid, status=status), headBranch=branch)


class Nightly(test_red_main.RedMain):
    def setUp(self):
        super().setUp()
        # Unlike the stub of RedMain, this gh filters and cuts the runs as the real one does.
        (self.bin / "gh").write_text(textwrap.dedent(f"""\
            #!{sys.executable}
            import json, sys
            a = sys.argv[1:]
            with open({str(self.gh_log)!r}, "a") as fh:
                fh.write(" ".join(a) + "\\n")
            if a[:2] != ["run", "list"]:
                sys.exit(1)
            opt = lambda k, d=None: a[a.index(k) + 1] if k in a else d
            runs = json.load(open({str(self.nightly)!r} if "--workflow" in a else {str(self.runs)!r}))
            runs = [r for r in runs if opt("--branch") in (None, r.get("headBranch", "main"))
                    and opt("--event") in (None, r["event"])]
            print(json.dumps(runs[:int(opt("--limit", 20))]))
        """))

    def state_after(self, *nightly):
        """Main's state with these nightly runs, newest first."""
        self.ci([run("ci", "success")], list(nightly))
        return json.loads(self.hive("status", "--json").stdout)["main"]["state"]

    def test_pr_runs_do_not_push_a_red_night_out(self):
        prs = [night("success", 100 - i, event="pull_request", branch=f"hive/s{i}") for i in range(10)]
        self.assertEqual(self.state_after(*prs, night("failure", 51)), "red")

    def test_pr_runs_of_a_fork_branch_named_main_do_not_push_it_out_either(self):
        prs = [night("success", 100 - i, event="pull_request") for i in range(10)]
        self.assertEqual(self.state_after(*prs, night("failure", 51)), "red")

    def test_a_run_by_hand_on_another_branch_does_not_count(self):
        for c in ("skipped", "success"):
            with self.subTest(c):
                self.assertEqual(self.state_after(night(c, 52, event="workflow_dispatch", branch="hive/x"),
                                                  night("failure", 51)), "red")

    def test_a_run_that_says_nothing_leaves_the_night_as_it_was(self):
        for c in ("skipped", "cancelled", "neutral"):
            with self.subTest(c):
                by_hand = night(c, 52, event="workflow_dispatch")
                self.assertEqual(self.state_after(by_hand, night("failure", 51)), "red")
                self.assertEqual(self.state_after(by_hand, night("success", 51), night("failure", 50)), "green")

    def test_a_green_run_by_hand_on_main_clears_a_red_night(self):
        self.assertEqual(self.state_after(night("success", 52, event="workflow_dispatch"), night("failure", 51)), "green")

    def test_a_timeout_is_red(self):
        self.assertEqual(self.state_after(night("timed_out", 52), night("success", 51)), "red")

    def test_a_run_in_progress_leaves_the_one_before(self):
        for before, state in (("failure", "red"), ("success", "green")):
            with self.subTest(before):
                self.assertEqual(self.state_after(night("", 52, status="in_progress"), night(before, 51)), state)

    def test_one_call_per_workflow(self):
        self.state_after(night("skipped", 52), night("failure", 51))
        self.assertEqual(len(self.gh_log.read_text().splitlines()), 2)  # main, and one for the nightly

    def test_a_full_page_of_non_decisive_runs_is_unknown(self):
        skipped = [night("skipped", 200 - i, event="workflow_dispatch") for i in range(100)]
        self.assertEqual(self.state_after(*skipped, night("failure", 1)), "unknown")
        # A short history of only skipped runs is not truncated: still green.
        self.assertEqual(self.state_after(*skipped[:3]), "green")
        # A known red main still stays red when the nightly page is truncated.
        self.ci([run("ci", "failure")], [*skipped, night("failure", 1)])
        self.assertEqual(json.loads(self.hive("status", "--json").stdout)["main"]["state"], "red")
