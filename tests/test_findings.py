"""Rule or reason (S6, Q7): every fixed H or M review finding ends in a rule (a test, lint,
fitness check or hook that would catch it next time) or a one-line reason why no rule fits.
The guard records findings with `hive finding`; `hive done` refuses while a fixed H/M finding
has neither, puts them in the PR body and logs each rule or reason for the project.
"""
import json
import textwrap

from test_gates import EMPTY
from test_hive import HiveCase, sh


class FindingsCase(HiveCase):
    def setUp(self):
        super().setUp()
        self.gh_log = self.tmp / "gh.log"
        self.gh_log.write_text("")
        self.body_copy = self.tmp / "body.md"
        (self.bin / "gh").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.gh_log}
            case "$1 $2" in
              "pr create") echo https://github.com/me/demo/pull/12 ;;
              "pr edit") cp "$7" {self.body_copy} ;;
              "pr view") exit 1 ;;
              "run list") echo "[]" ;;
            esac
        """))
        (self.bin / "gh").chmod(0o755)
        self.wt = self.slice_wt("s1", "role=guard", "status=reviewing", "pr=12")
        (self.wt / "tests").mkdir()
        (self.wt / "tests/test_notes.py").write_text("def test_x(): pass\n")
        sh(["git", "add", "tests/test_notes.py"], self.wt, self.env)
        sh(EMPTY, self.wt, self.env)
        self.rep = self.tmp / "rep.md"
        self.rep.write_text("## What you can do now\nTake notes.\n")

    def env_for(self, role="guard", sid="s1"):
        return {"HIVE_MAIN": str(self.main), "HIVE_SLICE": sid, "HIVE_ROLE": role}

    def finding(self, *args, role="guard"):
        return self.hive("finding", *args, env=self.env_for(role), cwd=self.wt)

    def done(self, *extra):
        return self.hive("done", "--summary", str(self.rep), "--report", str(self.rep), *extra,
                         env=self.env_for(), cwd=self.wt)

    def rules_log(self):
        f = self.home / "state/demo/rules.jsonl"
        return [json.loads(l) for l in f.read_text().splitlines()] if f.exists() else []


class Findings(FindingsCase):
    # ---- recording

    def test_finding_records_and_the_latest_entry_per_id_wins(self):
        r = self.finding("F1", "H", "fixed", "notes lost on reload")
        self.assertEqual(r.returncode, 0, r.stderr)
        r = self.finding("F1", "H", "fixed", "notes lost on reload", "--rule", "tests/test_notes.py")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.finding("F2", "L", "deferred", "a name").returncode, 0)
        data = json.loads(self.hive("findings", "s1", "--json").stdout)
        self.assertEqual([f["id"] for f in data], ["F1", "F2"])
        self.assertEqual(data[0]["rule"], "tests/test_notes.py")

    def test_finding_checks_its_fields(self):
        self.assertNotEqual(self.finding("F1", "X", "fixed", "t").returncode, 0)
        self.assertNotEqual(self.finding("F1", "H", "done", "t").returncode, 0)
        self.assertNotEqual(self.finding("F1", "H", "fixed").returncode, 0)  # needs the issue
        r = self.finding("F1", "H", "fixed", "t", "--rule", "tests/test_notes.py", "--reason", "x")
        self.assertNotEqual(r.returncode, 0)  # one or the other
        r = self.finding("F1", "H", "fixed", "t", "--reason", "first line\nsecond line")
        self.assertNotEqual(r.returncode, 0)  # a reason is one line
        r = self.finding("F1", "H", "fixed", "t", "--rule", "../outside.py")
        self.assertNotEqual(r.returncode, 0)  # a rule path stays in the repo

    def test_a_worker_cannot_record_findings(self):
        r = self.finding("F1", "H", "fixed", "t", role="worker")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("guard", r.stderr)

    # ---- the gate

    def test_done_refuses_a_fixed_h_or_m_finding_without_rule_or_reason(self):
        self.finding("F1", "M", "fixed", "empty note saved")
        r = self.done()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("F1", r.stderr)
        self.assertIn("--rule", r.stderr)
        self.assertEqual(self.state("s1")["status"], "reviewing")
        self.assertEqual(self.rules_log(), [])
        self.finding("F1", "M", "fixed", "empty note saved", "--reason", "one-off typo in a constant")
        r = self.done()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.state("s1")["status"], "pr-open")

    def test_a_rule_path_must_exist_in_the_diff_or_the_repo(self):
        self.finding("F1", "H", "fixed", "t", "--rule", "tests/test_missing.py")
        r = self.done()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("tests/test_missing.py", r.stderr)
        self.finding("F1", "H", "fixed", "t", "--rule", "tests/test_notes.py::test_x")  # in the diff
        self.finding("F2", "M", "fixed", "t", "--rule", "README")  # already in the repo
        self.assertEqual(self.done().returncode, 0)

    def test_an_uncommitted_rule_file_does_not_count(self):
        (self.wt / "tests/test_later.py").write_text("x = 1\n")
        sh(["git", "add", "tests/test_later.py"], self.wt, self.env)  # staged, not committed
        self.finding("F1", "H", "fixed", "t", "--rule", "tests/test_later.py")
        r = self.done()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("tests/test_later.py", r.stderr)

    def test_named_checks_fitness_rules_and_slice_ideas_count_as_rules(self):
        self.finding("F1", "H", "fixed", "a", "--rule", "check:ruff B006")
        self.finding("F2", "M", "fixed", "b", "--rule", "fitness:no-db-in-handlers")
        self.finding("F3", "M", "fixed", "c", "--rule", "idea:S12 server-side commit check")
        self.assertNotEqual(self.finding("F4", "M", "fixed", "d", "--rule", "check:").returncode, 0)
        r = self.done()
        self.assertEqual(r.returncode, 0, r.stderr)
        kinds = {e["id"]: e["kind"] for e in self.rules_log()}
        self.assertEqual(kinds, {"F1": "check", "F2": "fitness", "F3": "idea"})

    def test_low_deferred_dropped_and_founder_findings_need_no_rule(self):
        self.finding("F1", "L", "fixed", "a name")
        self.finding("F2", "H", "deferred", "b")
        self.finding("F3", "M", "dropped", "c")
        self.finding("F4", "M", "founder", "d")
        r = self.done()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.rules_log(), [])

    def test_open_hm_comes_from_the_findings_and_must_agree(self):
        self.finding("F1", "H", "deferred", "b")
        self.finding("F2", "M", "founder", "c")
        self.finding("F3", "M", "dropped", "d")
        r = self.done("--open-hm", "0")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("2", r.stderr)
        r = self.done()  # no --open-hm: hive counts
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.state("s1")["open_hm"], 2)

    def test_without_findings_the_guard_still_gives_open_hm(self):
        r = self.done()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("--open-hm", r.stderr)
        self.assertEqual(self.done("--open-hm", "0").returncode, 0)

    # ---- where findings show up

    def test_pr_body_report_and_status_show_the_findings(self):
        self.finding("F1", "H", "fixed", "notes lost on reload", "--rule", "tests/test_notes.py")
        self.finding("F2", "M", "fixed", "wrong sort", "--reason", "sort key now comes from the schema")
        self.finding("F3", "L", "deferred", "a name")
        self.assertEqual(self.done().returncode, 0)
        body = self.body_copy.read_text()
        self.assertIn("Take notes.", body)
        self.assertIn("F1", body)
        self.assertIn("rule: `tests/test_notes.py`", body)
        self.assertIn("reason: sort key now comes from the schema", body)
        out = self.hive("report", "s1").stdout
        self.assertIn("rule: `tests/test_notes.py`", out)
        self.assertIn("reason: sort key now comes from the schema", out)
        row = json.loads(self.hive("status", "--json").stdout)["slices"][0]
        self.assertEqual(row["findings"], {"H": 1, "M": 1, "L": 1, "fixed": 2, "open_hm": 0,
                                           "rule": 1, "reason": 1, "missing": 0})

    # ---- the project log

    def test_rules_log_is_appended_once_and_listed_newest_first_by_rule(self):
        self.finding("F1", "H", "fixed", "notes lost", "--rule", "tests/test_notes.py")
        self.finding("F2", "M", "fixed", "typo", "--reason", "one-off typo")
        self.assertEqual(self.done().returncode, 0)
        self.assertEqual(self.done().returncode, 0)  # a second done logs nothing twice
        self.assertEqual([e["id"] for e in self.rules_log()], ["F1", "F2"])
        # another slice hits the same rule later
        wt2 = self.slice_wt("s2", "role=guard", "status=reviewing", "pr=13")
        e2 = self.env_for(sid="s2")
        r = self.hive("finding", "F1", "H", "fixed", "notes lost again", "--rule", "README", env=e2, cwd=wt2)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.hive("finding", "F2", "M", "fixed", "dup", "--rule", "check:ruff B006", env=e2, cwd=wt2)
        r = self.hive("done", "--summary", str(self.rep), "--report", str(self.rep), env=e2, cwd=wt2)
        self.assertEqual(r.returncode, 0, r.stderr)
        groups = json.loads(self.hive("rules", "--json").stdout)
        self.assertEqual([g["rule"] for g in groups][:1], ["check:ruff B006"])  # newest group first
        self.assertEqual({g["rule"]: len(g["entries"]) for g in groups},
                         {"check:ruff B006": 1, "README": 1, "tests/test_notes.py": 1, "reason": 1})
        text = self.hive("rules").stdout
        self.assertIn("tests/test_notes.py", text)
        self.assertIn("one-off typo", text)
        self.assertIn("s2", text)

    def test_rules_groups_repeats_of_one_rule(self):
        self.finding("F1", "H", "fixed", "a", "--rule", "check:ruff B006")
        self.finding("F2", "M", "fixed", "b", "--rule", "check:ruff B006")
        self.assertEqual(self.done().returncode, 0)
        groups = json.loads(self.hive("rules", "--json").stdout)
        self.assertEqual(len(groups), 1)
        self.assertEqual([e["id"] for e in groups[0]["entries"]], ["F2", "F1"])  # newest first
        self.assertIn("2×", self.hive("rules").stdout)


class FindingsReview(FindingsCase):
    """Findings from the /rev review of S6."""

    def test_finding_text_with_an_ai_signature_is_refused(self):
        r = self.finding("F1", "L", "dropped", "🤖 Generated with Claude Code")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("AI signature", r.stderr)
        r = self.finding("F2", "M", "fixed", "x", "--reason", "Co-Authored-By: Claude <noreply@anthropic.com>")
        self.assertNotEqual(r.returncode, 0)

    def test_queen_cannot_record_for_an_unknown_slice(self):
        r = self.hive("finding", "F1", "H", "fixed", "t", "--slice", "nope",
                      env={"HIVE_MAIN": str(self.main), "HIVE_ROLE": "queen"})
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse((self.home / "state/demo/slices/nope").exists())

    def test_a_dot_slash_rule_path_counts(self):
        self.finding("F1", "H", "fixed", "t", "--rule", "./tests/test_notes.py")
        r = self.done()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_rules_shows_the_latest_rule_per_slice_and_finding(self):
        self.finding("F1", "H", "fixed", "t", "--rule", "check:old")
        self.assertEqual(self.done().returncode, 0)
        self.finding("F1", "H", "fixed", "t", "--rule", "check:new")
        self.assertEqual(self.done().returncode, 0)
        groups = json.loads(self.hive("rules", "--json").stdout)
        self.assertEqual([g["rule"] for g in groups], ["check:new"])

    def test_rules_group_tests_by_their_file(self):
        self.finding("F1", "H", "fixed", "a", "--rule", "tests/test_notes.py::test_x")
        self.finding("F2", "M", "fixed", "b", "--rule", "tests/test_notes.py")
        self.assertEqual(self.done().returncode, 0)
        groups = json.loads(self.hive("rules", "--json").stdout)
        self.assertEqual([(g["rule"], g["count"]) for g in groups], [("tests/test_notes.py", 2)])

    def test_a_rule_path_named_reason_is_not_a_reason(self):
        (self.wt / "reason").write_text("x\n")
        sh(["git", "add", "reason"], self.wt, self.env)
        sh(EMPTY, self.wt, self.env)
        self.finding("F1", "H", "fixed", "a", "--rule", "reason")
        self.finding("F2", "M", "fixed", "b", "--reason", "one-off")
        self.assertEqual(self.done().returncode, 0)
        groups = json.loads(self.hive("rules", "--json").stdout)
        self.assertEqual(sorted((g["kind"], g["count"]) for g in groups), [("path", 1), ("reason", 1)])

    def test_rebased_done_checks_the_rule_paths_again(self):
        self.finding("F1", "H", "fixed", "t", "--rule", "tests/test_notes.py")
        self.assertEqual(self.done().returncode, 0)
        sh(["git", "rm", "-q", "tests/test_notes.py"], self.wt, self.env)  # a conflict fix dropped the test
        sh(EMPTY, self.wt, self.env)
        r = self.hive("done", "--rebased", env=self.env_for(), cwd=self.wt)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("tests/test_notes.py", r.stderr)

    def test_fast_lane_merge_reads_the_findings_not_only_open_hm(self):
        self.assertEqual(self.done("--open-hm", "0").returncode, 0)
        self.hive("set", "s1", "fast=true", "reviewed_by=pi")
        # recorded after done: a fixed H with no rule
        self.hive("finding", "F1", "H", "fixed", "late", "--slice", "s1",
                  env={"HIVE_MAIN": str(self.main), "HIVE_ROLE": "queen"})
        r = self.hive("merge", "s1", env={"HIVE_ROLE": "queen"})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no rule or reason", self.state("s1")["fast_off"])
