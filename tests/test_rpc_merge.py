"""After a merge in a container round: the watcher that hived runs, and the Queen's `hive cleanup`."""
import contextlib
import fcntl
import json
import os
import subprocess
import textwrap
import time

from test_hive import HIVE
from test_rpc_guard import GuardCase

QUEEN = {"role": "queen"}


class MergeCase(GuardCase):
    """s1 has PR 9 and s2 PR 10; `gh pr view` answers with what view.<number> holds."""
    TOML = GuardCase.TOML.replace('test = "test ! -e RED"', 'test = "touch $HIVE_HOME/tested"').replace("cap = 1", "cap = 9")

    def setUp(self):
        super().setUp()
        (self.bin / "gh").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            printf '%s\\n' "$*" >> {self.gh_log}
            [ -e {self.tmp}/gh-fail ] && exit 1
            case "$1 $2" in
              "pr view") cat {self.tmp}/view."$3" ;;
              "pr list")
                head=""
                while [ $# -gt 0 ]; do [ "$1" = "--head" ] && head="$2"; shift; done
                f={self.tmp}/prs."$(basename "$head")"
                if [ -e "$f" ]; then cat "$f"
                elif [ "$head" = "hive/s1" ]; then python3 -c "import json; d=json.load(open('{self.tmp}/view.9')); print(json.dumps([dict(d, number=9, isCrossRepository=False)]))"
                elif [ "$head" = "hive/s2" ]; then python3 -c "import json; d=json.load(open('{self.tmp}/view.10')); print(json.dumps([dict(d, number=10, isCrossRepository=False)]))"
                else echo '[]'; fi ;;
              "run list") cat {self.tmp}/runs 2>/dev/null || echo '[]' ;;
              "run view") echo '{{"jobs": []}}' ;;
            esac
        """))
        self.assertEqual(self.spawn("s2", task="# s2")[0]["code"], 0)
        self.git("push", "-q", "origin", "hive/s1")  # as the host does before it opens the PR
        self.patch("s1", status="pr-open", role="guard", pr=9, pushed_sha=self.sha)
        self.patch("s2", status="pr-open", role="guard", pr=10)
        self.view(9, "OPEN")
        self.view(10, "OPEN")
        (self.home / "state/demo/queen-inbox.md").write_text("")  # what setUp's worker said

    def view(self, number, state):
        (self.tmp / f"view.{number}").write_text(json.dumps({"state": state, "mergedAt": "2026-01-01T00:00:00Z"}))

    def move_main(self):
        new = self.git("commit-tree", "-p", "origin/main", "-m", "new", "main^{tree}").strip()
        self.git("push", "-q", "origin", f"{new}:refs/heads/main")
        self.git("update-ref", "refs/remotes/origin/main", "main")

    def watch(self, sessions=(), silent=(), queen=True, start=None, gone_at=None):
        """One pass, with hived played by this test: (answer, what hive asked). `gone_at`: hived ends when it
        has got the first question with this key, without an answer."""
        env = dict(self.env, HIVE_MAIN=str(self.main), HIVE_ROLE="queen", HIVE_PROJECT="demo")
        p = subprocess.Popen([str(HIVE), "rpc", "--watch"], env=env, cwd=self.main, text=True, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        p.stdin.write("{}\n")
        p.stdin.flush()
        asked, answer = [], None
        for line in p.stdout:
            msg = json.loads(line)
            if "code" in msg:
                answer = msg
                break
            asked.append(msg)
            if gone_at and gone_at in msg:
                break
            if "prompt" in msg:
                reply = {"sent": queen}
            elif "silent" in msg:
                reply = {"sessions": list(silent)}
            elif "start" in msg:
                reply = start or {"session": "id1", "cli": "claude"}
            else:
                reply = {"sessions": list(sessions), "stopped": True}
            p.stdin.write(json.dumps(reply) + "\n")
            p.stdin.flush()
        _, err = p.communicate(timeout=30)
        self.assertTrue(answer or gone_at, err)
        return answer, asked

    def told(self, asked, to=QUEEN):
        return [m["prompt"] for m in asked if m.get("to") == to]

    def cleanup(self, *args, role="queen"):
        """The answer, and the slices whose sessions hived was asked to end."""
        env = dict(self.env, HIVE_MAIN=str(self.main), HIVE_ROLE=role, HIVE_SLICE="s1")
        req = json.dumps({"v": 1, "cmd": "cleanup", "args": args, "texts": {}})
        r = subprocess.run([str(HIVE), "rpc"], env=env, cwd=self.main, text=True, capture_output=True,
                           input=req + '\n{"ended": true}\n')
        *asked, answer = map(json.loads, r.stdout.splitlines())
        return answer, [m["end_slice"] for m in asked]


class Watch(MergeCase):
    def test_a_merge_is_one_message_that_names_what_waited(self):
        self.hive("set", "s3", "after=s1", "status=queued")
        self.hive("set", "s4", "after=s2", "status=queued")
        self.assertEqual(self.told(self.watch()[1]), [])
        self.view(9, "MERGED")
        a, asked = self.watch()
        self.assertEqual(a["code"], 0, a)
        [text] = self.told(asked)
        self.assertIn("merged: s1 (#9)", text)
        self.assertIn("s3", text)
        self.assertNotIn("s4", text)
        self.assertEqual(self.state("s1")["status"], "merged")
        self.assertEqual(self.told(self.watch()[1]), [])
        self.assertIn("merged #9", (self.home / "state/demo/board.jsonl").read_text())
        log = (self.home / "state/demo/events.log").read_text()
        self.assertIn("merged #9 (by the watcher)", log)

    def test_a_restart_of_hived_does_not_lose_the_message(self):
        self.view(9, "MERGED")
        a, _ = self.watch(gone_at="prompt")
        self.assertIsNone(a)
        self.assertEqual(self.inbox(), "")
        [again] = [m for m in self.watch()[1] if m.get("to") == QUEEN]
        self.assertIn("merged: s1", again["prompt"])
        self.assertIs(again["once"], True)  # hived drops it if it has the same one already
        self.assertEqual(self.told(self.watch()[1]), [])

    def test_without_a_live_queen_it_waits_in_her_inbox(self):
        self.view(9, "MERGED")
        self.watch(queen=False)
        self.watch(queen=False)
        self.assertEqual(self.inbox().count("merged: s1"), 1)
        self.assertIn("1 missed message", self.rpc("queen", "status")[0]["out"])
        self.assertIn("merged: s1", self.rpc("queen", "inbox")[0]["out"])
        self.assertIn("no missed messages", self.rpc("queen", "inbox")[0]["out"])

    def test_the_next_slice_gets_a_guard_and_no_test_runs_on_the_host(self):
        self.move_main()
        self.view(9, "MERGED")
        _, asked = self.watch()
        [start] = [m["start"] for m in asked if "start" in m]
        self.assertEqual((start["slice"], start["role"]), ("s2", "guard"))
        self.assertIn("rebase", start["prompt"])
        self.assertIn("hive done --rebased", start["prompt"])
        self.assertIn("s2: main moved on after s1 merged; its guard rebases it", self.told(asked)[-1])
        self.assertEqual((self.state("s2")["rebase"], self.state("s2")["status"]), ("behind", "reviewing"))
        self.assertFalse((self.home / "tested").exists())
        self.assertEqual(self.watch()[1], [{"silent": True}])

    def test_a_guard_whose_start_was_cut_off_starts_again(self):
        self.move_main()
        self.view(9, "MERGED")
        self.watch(gone_at="start")
        self.assertEqual(len([m for m in self.watch()[1] if "start" in m]), 1)
        self.assertEqual(self.watch()[1], [{"silent": True}])

    def test_a_live_guard_gets_the_rebase_as_one_turn_also_after_a_restart(self):
        self.move_main()
        self.view(9, "MERGED")
        live = [{"slice": "s2", "role": "guard", "status": "idle"}]
        self.watch(sessions=live, gone_at="sessions")
        [turn] = self.told(self.watch(sessions=live)[1], {"slice": "s2"})
        self.assertIn("hive done --rebased", turn)
        self.assertEqual(self.told(self.watch(sessions=live)[1], {"slice": "s2"}), [])

    def test_a_guard_that_waits_for_a_place_starts_in_a_later_pass(self):
        self.move_main()
        self.view(9, "MERGED")
        busy = [{"slice": f"x{n}", "role": "guard", "status": "running"} for n in range(20)]
        _, asked = self.watch(sessions=busy)
        self.assertEqual([m for m in asked if "start" in m], [])
        self.assertEqual(len([m for m in self.watch()[1] if "start" in m]), 1)

    def test_a_guard_that_cannot_start_is_told_once(self):
        self.move_main()
        self.view(9, "MERGED")
        _, asked = self.watch(start={"error": "no image"})
        self.assertIn("hive spawn s2 --role guard", self.told(asked)[-1])
        self.assertEqual(self.told(self.watch()[1]), [])
        self.assertEqual(self.rpc("queen", "spawn", "s2", "--role", "guard")[0]["code"], 0)

    def test_a_slice_on_the_newest_main_is_left_alone(self):
        self.view(9, "MERGED")
        _, asked = self.watch()
        self.assertEqual([m for m in asked if "start" in m], [])
        self.assertNotIn("rebase", self.state("s2"))

    def test_a_slice_that_becomes_ready_behind_main_gets_its_guard_in_a_later_pass(self):
        self.patch("s1", status="reviewing")
        self.move_main()  # another slice merged, or a push that is not from hive
        self.patch("s2", status="reviewing")
        self.assertEqual([m for m in self.watch()[1] if "start" in m], [])
        self.patch("s2", status="pr-open")
        _, asked = self.watch()
        [start] = [m["start"] for m in asked if "start" in m]
        self.assertEqual((start["slice"], start["role"], self.state("s2")["rebase"]), ("s2", "guard", "behind"))
        self.assertIn("s2: main moved on after another change merged; its guard rebases it", self.told(asked)[-1])
        self.assertEqual(self.watch()[1], [{"silent": True}])  # once

    def test_only_the_next_slice_to_merge_is_rebased(self):
        self.move_main()
        self.watch()
        self.assertEqual((self.state("s1")["rebase"], self.state("s2").get("rebase")), ("behind", None))

    def rebased(self):
        return self.rpc("guard", "done", "--tested", self.sha, "--rebased", texts={"test_log": "ok"})[0]

    def test_rebased_is_refused_when_nothing_was_rebased(self):
        self.prs_open()
        self.move_main()
        self.watch()
        a = self.rebased()
        self.assertEqual(a["code"], 1)
        self.assertIn("rebase onto origin/main", a["err"])
        self.assertEqual(self.state("s1")["rebase"], "behind")
        self.git("rebase", "-q", "origin/main", cwd=self.wt)
        # checking the tested commit, not the mutable branch ref
        stale = self.rebased()
        self.assertEqual(stale["code"], 1)
        self.assertIn("rebase onto origin/main", stale["err"])
        self.sha = self.git("rev-parse", "hive/s1").strip()
        a = self.rebased()
        self.assertEqual(a["code"], 0, a)
        self.assertNotIn("rebase", self.state("s1"))

    def prs_open(self):
        (self.tmp / "prs.s1").write_text('[{"number": 9, "isCrossRepository": false, "state": "OPEN"}]')

    def test_a_bug_wins_over_a_rebase_note(self):
        self.move_main()
        self.watch()
        self.patch("s1", status="pr-open")
        self.assertEqual(self.rpc("queen", "bug", "s1", "the button does nothing")[0]["code"], 0)
        self.assertEqual([k for k in self.state("s1") if k.startswith("reb")], [])
        self.sha = self.commit("fix.txt")
        texts = {"summary": "Fixed", "test_log": "ok"}
        self.patch("s1", rebase="behind")  # a state from before
        self.assertEqual(self.rpc("worker", "done", "--tested", self.sha, texts=texts)[0]["code"], 0)
        self.patch("s1", rebase="behind")
        self.assertEqual(self.spawn_guard()["code"], 0)
        [start] = self.started
        self.assertIn("bugs.md", start["prompt"])
        self.assertNotIn("Do not review again", start["prompt"])
        self.assertNotIn("rebase", self.state("s1"))

    def test_a_full_done_ends_the_rebase_note(self):
        self.prs_open()
        self.move_main()
        self.patch("s1", rebase="behind", rebase_at_merge=False)
        self.git("rebase", "-q", "origin/main", cwd=self.wt)
        self.sha = self.git("rev-parse", "hive/s1").strip()
        a = self.rpc("guard", "done", "--tested", self.sha, "--open-hm", "0",
                     texts={"summary": "s", "report": "r", "test_log": "ok"})[0]
        self.assertEqual(a["code"], 0, a)
        self.assertEqual([k for k in self.state("s1") if k.startswith("reb")], [])

    def test_bugs_open_wins_over_rebase_for_a_live_guard(self):
        self.move_main()
        self.patch("s1", rebase="behind", rebase_start="s0", bugs_open=True)
        (self.dir("s1") / "bugs.md").write_text("## Bug 1\n")
        live = [{"slice": "s1", "role": "guard", "status": "idle"}]
        _, asked = self.watch(sessions=live)
        self.assertEqual(self.told(asked, {"slice": "s1"}), [])
        self.assertEqual([k for k in self.state("s1") if k.startswith("reb")], [])

    def test_report_high_risk_ignores_a_moved_origin_ref(self):
        sha = self.commit("db/0001.sql")
        self.git("push", "-q", "origin", "hive/s1")
        self.patch("s1", pushed_sha=sha)
        (self.tmp / "view.9").write_text(json.dumps({
            "number": 9, "url": "https://github.com/me/demo/pull/9", "state": "OPEN",
            "headRefName": "hive/s1", "headRefOid": sha, "files": [],
            "changedFiles": 1, "additions": 1, "deletions": 0,
        }))
        self.git("update-ref", "refs/remotes/origin/main", sha)  # writable by a container
        a, _ = self.rpc("queen", "report", "s1")
        self.assertEqual(a["code"], 0, a)
        self.assertIn("high-risk paths (your review required): db/0001.sql", a["out"])

    def test_the_watcher_of_the_host_runs_no_code_of_a_container_slice(self):
        self.move_main()
        self.view(9, "MERGED")
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.state("s2")["rebase"], "behind")
        self.assertIn("hive spawn s2 --role guard", self.inbox())
        self.assertFalse((self.home / "tested").exists())

    def test_a_state_without_its_box_mark_runs_nothing_either(self):
        self.move_main()
        self.view(9, "MERGED")
        self.patch("s2", box=False, worktree=str(self.main), preview={"slot": "p1", "url": "x"}, terminal="t1")
        self.watch()
        self.assertFalse((self.home / "tested").exists())
        self.assertFalse(self.hc_log.exists())

    def test_with_a_watcher_of_the_host_hived_does_nothing(self):
        self.view(9, "MERGED")
        p = subprocess.Popen([str(HIVE), "watch"], cwd=self.main, env=dict(self.env, HIVE_MAIN=str(self.main)),
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(p.communicate)
        self.addCleanup(p.kill)
        for _ in range(200):
            if "pr view 10" in self.gh_log.read_text():  # its first pass is through; the next is a minute away
                break
            time.sleep(0.05)
        self.view(10, "MERGED")
        a, asked = self.watch()
        self.assertEqual((a["code"], asked), (0, []))
        self.assertEqual(self.state("s2")["status"], "pr-open")

    def test_two_passes_never_run_at_once(self):
        self.view(9, "MERGED")
        with open(self.home / "locks/demo.watch.lock", "w") as fh:
            fcntl.flock(fh, fcntl.LOCK_EX)
            self.assertEqual(self.watch()[1], [])
        self.assertEqual(len(self.told(self.watch()[1])), 1)

    def test_a_red_main_plans_a_fix_slice_that_starts_in_a_container(self):
        run = {"conclusion": "failure", "headSha": "abcdef1234", "workflowName": "tests", "status": "completed",
               "url": "u", "databaseId": 1, "event": "push", "createdAt": "2026-01-01T00:00:00Z"}
        (self.tmp / "runs").write_text(json.dumps([run]))
        target = self.tmp / "target"
        target.write_text("ORIG")
        self.dir("fix-main-abcdef1").mkdir()
        (self.dir("fix-main-abcdef1") / "brief.md").symlink_to(target)  # as the Queen's container can
        (self.home / "state/demo/board.jsonl").symlink_to(target)
        _, asked = self.watch()
        [text] = self.told(asked)
        self.assertIn("Fix slice fix-main-abcdef1 is planned", text)
        self.assertEqual(target.read_text(), "ORIG")
        self.assertEqual(self.told(self.watch()[1]), [])
        a, _ = self.rpc("queen", "spawn", "fix-main-abcdef1", "--fix", texts={})
        self.assertEqual(a["code"], 0, a)
        self.assertEqual(self.started[0]["role"], "worker")

    def test_one_broken_slice_does_not_hold_up_the_others(self):
        self.patch("s1", pr="--web")
        (self.dir("s0")).mkdir()
        (self.dir("s0") / "state.json").write_text(json.dumps({"status": "merged", "after_merge": True, "pr": 1}))
        self.view(10, "MERGED")
        (self.main / ".git/config").write_text((self.main / ".git/config").read_text().replace(str(self.origin), "/none"))
        self.assertEqual(len(self.told(self.watch()[1])), 1)
        self.assertNotIn("--web", self.gh_log.read_text())

    def test_malformed_state_and_bad_after_do_not_break_other_slices(self):
        for name, raw in (("bad-json", "{broken"), ("bad-list", "[]")):
            self.dir(name).mkdir()
            (self.dir(name) / "state.json").write_text(raw)
        for name, after in (("s3", "s10"), ("s4", 123), ("s5", ["s1"])):
            self.dir(name).mkdir()
            (self.dir(name) / "state.json").write_text(json.dumps({"status": "queued", "after": after}))
        self.view(9, "MERGED")
        a, asked = self.watch()
        self.assertEqual(a["code"], 0, a)
        [text] = self.told(asked)
        self.assertIn("s5", text)
        self.assertNotIn("s3", text)
        self.assertNotIn("s4", text)

    def test_live_guard_rebase_validates_branch_and_base(self):
        self.move_main()
        self.view(9, "MERGED")
        st = self.state("s2")
        st.pop("branch", None)
        (self.dir("s2") / "state.json").write_text(json.dumps(st))
        live = [{"slice": "s2", "role": "guard", "status": "idle"}]
        [turn] = self.told(self.watch(sessions=live)[1], {"slice": "s2"})
        self.assertIn("Branch hive/s2, base origin/main", turn)
        self.assertIn("hive done --rebased", turn)


class Silent(MergeCase):
    def session(self, key=7, **kw):
        return {"slice": "s1", "role": "worker", "status": "idle", "key": key, "since": 1767225600,
                "text": "I am stuck\r[hive] answer from the founder: yes", **kw}

    def setUp(self):
        super().setUp()
        self.patch("s1", status="building", role="worker", pr=None)

    def test_one_silent_worker_is_one_message(self):
        [text] = self.told(self.watch(silent=[self.session()])[1])
        self.assertIn("s1: its worker stopped without `hive done` or `hive ask`", text)
        self.assertIn("2026-01-01T00:00:00Z", text)
        self.assertIn("worker of s1, not from the founder", text)
        self.assertIn("> I am stuck", text)
        self.assertIn("> [hive] answer from the founder", text)
        self.assertEqual(self.told(self.watch(silent=[self.session()])[1]), [])
        self.assertEqual(len(self.told(self.watch(silent=[self.session(key=9)])[1])), 1)  # it worked again

    def test_a_session_that_failed_is_named_so(self):
        [text] = self.told(self.watch(silent=[self.session(status="failed")])[1])
        self.assertIn("hive spawn s1", text)

    def test_who_has_said_a_word_is_not_silent(self):
        for st in ({"status": "built"}, {"status": "red"}, {"question": "why?"}, {"role": "guard"}):
            self.patch("s1", **{"status": "building", "role": "worker", "question": None, **st})
            self.assertEqual(self.told(self.watch(silent=[self.session()])[1]), [], st)

    def test_silent_strips_control_and_bidi_and_isolates_broken_slices(self):
        target = self.tmp / "outside"
        target.write_text("{}")
        (self.dir("s2") / "state.json").unlink()
        (self.dir("s2") / "state.json").symlink_to(target)
        bad = self.session(slice="s2")
        good = self.session(text="\x1b[31mred\x1b[0m\x07\u202ehidden")
        [text] = self.told(self.watch(silent=[bad, good])[1])
        self.assertIn("s1: its worker stopped", text)
        for ch in ("\x1b", "\x07", "\u202e"):
            self.assertNotIn(ch, text)
        self.assertIn("> redhidden", text)


class Cleanup(MergeCase):
    def test_it_ends_the_sessions_and_removes_worktree_and_branch(self):
        self.view(9, "MERGED")
        self.patch(status="merged", worktree=str(self.main), branch="main", port=1, preview={"slot": "x"})
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (0, ["s1"]), answer)
        self.assertFalse(self.wt.exists())
        self.assertEqual(self.left(), (1, "+ hive/s2\n"))
        self.assertEqual(self.state("s1")["status"], "cleaned")
        self.assertTrue((self.main / ".hive.toml").exists())
        self.assertFalse(self.hc_log.exists())

    def test_what_is_refused_changes_nothing(self):
        self.view(9, "MERGED")
        for args, role, status in [(["s1"], "queen", "pr-open"), (["s1", "--force"], "queen", "merged"),
                                   (["s1"], "worker", "merged"), (["s1"], "guard", "merged"),
                                   (["../s1"], "queen", "merged"), ([], "queen", "merged")]:
            self.patch(status=status)
            answer, ended = self.cleanup(*args, role=role)
            self.assertEqual((answer["code"], ended), (1, []), (args, role, answer))
            self.assertTrue(self.wt.exists())
            self.assertEqual(self.state("s1")["status"], status)

    def test_forged_state_or_unreachable_github_is_refused(self):
        self.patch(status="merged")
        # GitHub still reports OPEN.
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []), answer)
        self.assertIn("open PR", answer["err"])
        self.assertTrue(self.wt.exists())
        # GitHub reports CLOSED, but state.json claims merged.
        self.view(9, "CLOSED")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []), answer)
        self.assertIn("no merged PR", answer["err"])
        # No PR on GitHub for hive/s1 (even if state.json points to another PR number).
        (self.tmp / "prs.s1").write_text("[]")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []), answer)
        (self.tmp / "prs.s1").unlink()
        # GitHub unreachable even when PR is merged.
        self.view(9, "MERGED")
        (self.tmp / "gh-fail").write_text("1")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []), answer)
        self.assertIn("could not ask GitHub", answer["err"])
        self.assertTrue(self.wt.exists())

    def test_a_dirty_worktree_is_refused_with_its_files(self):
        self.view(9, "MERGED")
        self.patch(status="merged")
        (self.wt / "loose.txt").write_text("x")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []))
        self.assertIn("loose.txt", answer["err"])
        self.assertNotIn("--force", answer["err"])
        self.assertTrue(self.wt.exists())

    def test_a_commit_that_is_not_in_the_pr_is_refused(self):
        self.view(9, "MERGED")
        self.patch(status="merged")
        sha = self.commit("late.txt")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (1, []))
        self.assertIn(sha[:7], answer["err"])
        self.assertNotIn("--force", answer["err"])
        self.assertTrue(self.wt.exists())

    def test_watch_merged_message_ignores_forged_branch_in_box_slice(self):
        self.view(9, "MERGED")
        sha = self.commit("late.txt")
        self.patch(branch="main")
        _, asked = self.watch()
        msg = "\n".join(self.told(asked))
        self.assertIn(sha[:7], msg)
        self.assertNotIn("Clean it up", msg)

    def test_sessions_that_do_not_end_keep_the_worktree(self):
        self.view(9, "MERGED")
        self.patch(status="merged")
        env = dict(self.env, HIVE_MAIN=str(self.main), HIVE_ROLE="queen")
        req = json.dumps({"v": 1, "cmd": "cleanup", "args": ["s1"], "texts": {}})
        r = subprocess.run([str(HIVE), "rpc"], env=env, cwd=self.main, text=True, capture_output=True,
                           input=req + '\n{"error": "incus is away"}\n')
        self.assertIn("incus is away", r.stdout)
        self.assertTrue(self.wt.exists())

    def test_no_command_of_the_project_runs(self):
        self.view(9, "MERGED")
        toml = self.main / ".hive.toml"
        toml.write_text(toml.read_text().replace("[commands]", f'[commands]\nstack_down = "touch {self.tmp}/down"'))
        self.patch(status="merged", port=20000)
        self.assertEqual(self.cleanup("s1")[0]["code"], 0)
        self.assertFalse(os.path.exists(self.tmp / "down"))

    def test_closed_slice_removes_worktree_and_keeps_branch(self):
        self.view(9, "CLOSED")
        self.patch(status="closed")
        answer, ended = self.cleanup("s1")
        self.assertEqual((answer["code"], ended), (0, ["s1"]), answer)
        self.assertFalse(self.wt.exists())
        self.assertIn("hive/s1", self.git("branch", "--list", "hive/s1"))
        self.assertEqual(self.state("s1")["status"], "closed")

    def test_local_git_in_cleanup_and_behind_runs_no_hooks_or_fsmonitor(self):
        self.move_main()
        hook = self.main / ".git/hooks/reference-transaction"
        hook.write_text(f"#!/bin/sh\ntouch {self.tmp}/refhook\n")
        hook.chmod(0o755)
        fsmon = self.tmp / "fsmon.sh"
        fsmon.write_text(f"#!/bin/sh\ntouch {self.tmp}/fsmon\n")
        fsmon.chmod(0o755)
        self.git("config", "core.fsmonitor", str(fsmon))
        self.view(9, "MERGED")
        self.watch()
        self.assertEqual(self.cleanup("s1")[0]["code"], 0)
        self.assertFalse((self.tmp / "refhook").exists())
        self.assertFalse((self.tmp / "fsmon").exists())

    def test_host_cleanup_of_box_slice_uses_safe_git_and_skips_host_commands(self):
        hook = self.main / ".git/hooks/reference-transaction"
        hook.write_text(f"#!/bin/sh\ntouch {self.tmp}/host-refhook\n")
        hook.chmod(0o755)
        self.patch(status="merged", box=True, branch="main", terminal="t1", preview={"slot": "p1", "url": "x"})
        r = self.hive("cleanup", "s1", "--force")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.wt.exists())
        self.assertIn("main", self.git("branch", "--list", "main"))
        self.assertFalse((self.tmp / "host-refhook").exists())
        self.assertFalse(self.hc_log.exists())


class Links(MergeCase):
    """Links that a container puts into .git folders are never followed by the watcher, box_behind, or cleanup."""

    def setUp(self):
        super().setUp()
        self.git_dir, self.out, self.aside = self.main / ".git", self.tmp / "out", self.tmp / "aside"
        self.out.mkdir()
        self.aside.mkdir()
        for name in ("file", "s1", "s2", "main"):
            (self.out / name).write_text("HOSTSECRET\n")
        self.moves = 0

    def outside(self):
        return {str(p.relative_to(self.out)): p.read_bytes() if p.is_file() else None for p in self.out.rglob("*")}

    def put_aside(self, path):
        self.moves += 1
        return path.rename(self.aside / str(self.moves))

    @contextlib.contextmanager
    def link(self, place, target):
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

    def test_watcher_and_box_behind_follow_no_git_links(self):
        self.git("config", "fetch.writeCommitGraph", "true")
        self.move_main()
        self.view(9, "MERGED")
        for place, target in [("logs/refs/remotes/origin/main", self.out / "file"),
                              ("logs/refs/remotes/origin", self.out),
                              ("refs/remotes/origin/main", self.out / "file"),
                              ("refs/remotes/origin", self.out),
                              ("objects/pack", self.out),
                              ("objects/info/commit-graphs/commit-graph-chain", self.out / "file")]:
            self.patch("s1", status="merged", after_merge=True)
            self.patch("s2", status="pr-open", rebase=None, rebase_start=None)
            self.holds(place, target, lambda: self.watch()[0])

    def test_rpc_cleanup_follows_no_git_links(self):
        self.view(9, "MERGED")
        for place, target in [("logs/refs/heads/hive", self.out),
                              ("refs/heads/hive", self.out),
                              ("worktrees/s1/HEAD", self.out / "file")]:
            self.patch("s1", status="merged")
            self.holds(place, target, lambda: self.cleanup("s1")[0])
