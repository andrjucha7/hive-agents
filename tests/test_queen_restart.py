"""Tests for the queen's supervision (decision Q21): the watcher restarts a queen whose tab or
process is gone, with backoff and a cap, never after a deliberate stop.
Run: python3 -m unittest discover -s tests -v
"""
import json
import os
import socket
import subprocess
import textwrap
import unittest
from datetime import datetime, timedelta, timezone

from test_hive import HiveCase


SID = "0b6f7c1e-3a52-4c1e-9d0a-5f2b8e6a1c33"
SID2 = "7d1e2f3a-4b5c-4d6e-8f70-112233445566"


def ago(minutes):
    return (datetime.now(timezone.utc) - timedelta(minutes=minutes)).strftime("%Y-%m-%dT%H:%M:%SZ")


def dead_pid():
    p = subprocess.Popen(["true"])
    p.wait()
    return p.pid


class QueenRestart(HiveCase):
    def setUp(self):
        super().setUp()
        self.sdir = self.home / "state/demo"
        self.sdir.mkdir(parents=True, exist_ok=True)

    def queen_json(self, **kv):
        q = {"terminal": "t7", "started_at": ago(60), **kv}
        (self.sdir / "queen.json").write_text(json.dumps(q))

    def q(self):
        return json.loads((self.sdir / "queen.json").read_text())

    def live(self, *terms):
        """hc stub: these terminals are live; `run` returns t99."""
        listing = json.dumps({"terminals": [{"address": t} for t in terms]})
        test = " || ".join(f'[ "$2" = {t} ]' for t in terms)
        (self.bin / "hc").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.hc_log}
            case "$1" in
              ls) echo '{listing}' ;;
              get) if {test}; then echo '{{"state":"live"}}'; else exit 1; fi ;;
              run) echo '{{"address":"t99"}}' ;;
            esac
        """))

    def restarts_started(self):
        log = self.hc_log.read_text() if self.hc_log.exists() else ""
        return [l for l in log.splitlines() if l.startswith("run ") and "queen --restarted" in l]

    def events(self):
        f = self.sdir / "events.log"
        return f.read_text() if f.exists() else ""

    # -- detection

    def test_a_gone_queen_tab_is_restarted_in_a_new_tab(self):
        self.queen_json(session=SID)
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        runs = self.restarts_started()
        self.assertEqual(len(runs), 1, self.hc_log.read_text())
        self.assertIn("hive.role=queen", runs[0])
        self.assertIn("--no-parent", runs[0])  # the watcher is not her parent: she outlives it
        q = self.q()
        self.assertEqual(q["terminal"], "t99")
        self.assertEqual(len(q["restarts"]), 1)
        self.assertEqual(q["session"], SID)
        self.assertIn("queen restarted", self.events())

    def test_a_live_queen_is_left_alone(self):
        self.live("t7")
        self.queen_json()
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_a_dead_queen_process_in_a_live_tab_is_restarted(self):
        self.live("t7")
        self.queen_json(pid=dead_pid(), host=socket.gethostname())
        self.hive("watch", "--once")
        self.assertEqual(len(self.restarts_started()), 1)

    def test_a_pid_from_another_machine_is_not_checked(self):
        self.live("t7")
        self.queen_json(pid=dead_pid(), host="some-other-box")
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_no_restart_when_herdr_cannot_be_asked(self):
        (self.bin / "hc").write_text(f"#!/bin/sh\necho \"$@\" >> {self.hc_log}\nexit 1\n")
        self.queen_json()
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_no_queen_registered_no_restart(self):
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_the_restart_is_counted_before_the_new_queen_starts(self):
        snap = self.tmp / "queen-at-run.json"
        (self.bin / "hc").write_text(textwrap.dedent(f"""\
            #!/bin/sh
            echo "$@" >> {self.hc_log}
            case "$1" in
              ls) echo '{{"terminals":[]}}' ;;
              get) exit 1 ;;
              run) cp {self.sdir}/queen.json {snap}; echo '{{"address":"t99"}}' ;;
            esac
        """))
        self.queen_json()
        self.hive("watch", "--once")
        self.assertEqual(len(json.loads(snap.read_text())["restarts"]), 1)

    def test_a_running_process_is_alive_even_when_herdr_misses_the_tab(self):
        self.queen_json(pid=os.getpid(), host=socket.gethostname())
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_a_broken_queen_json_does_not_stop_the_watcher(self):
        self.queen_json(restarts=["not a time"], pid="x")
        r = self.hive("watch", "--once")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("Traceback", r.stderr)

    # -- deliberate stops

    def test_queen_stop_means_no_restart(self):
        self.queen_json()
        r = self.hive("queen", "--stop")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("will not restart", r.stdout)
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])
        self.assertEqual(self.q()["state"], "stopped")
        self.assertIn("stopped", self.hive("status").stdout)

    def test_hive_stop_ends_the_round_and_no_restart(self):
        self.queen_json()
        r = self.hive("stop")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])
        self.assertIn("round ended", self.q()["stop_reason"])

    def test_clearing_the_board_finishes_the_round(self):
        self.queen_json()
        self.hive("board", "clear")
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])

    def test_a_worker_cannot_stop_the_queen(self):
        self.queen_json()
        for args in (["queen", "--stop"], ["stop"]):
            r = self.hive(*args, env={"HIVE_SLICE": "s1", "HIVE_ROLE": "worker"})
            self.assertNotEqual(r.returncode, 0)
        self.assertNotIn("state", self.q())

    def test_empty_slice_env_still_counts_as_a_slice(self):
        self.queen_json()
        for args in (["--stop"], ["stop"], ["board", "clear"]):
            r = self.hive(*args, env={"HIVE_SLICE": ""})
            self.assertNotEqual(r.returncode, 0, args)
        self.assertNotIn("state", self.q())

    def test_the_hook_stops_a_worker_from_stopping_the_queen(self):
        for cmd in ("hive stop", "hive queen --stop", "cd x && hive  queen -x --stop", "hive --stop",
                    "hive board clear", "HIVE_SLICE= hive board  clear"):
            payload = json.dumps({"tool_name": "Bash", "tool_input": {"command": cmd}})
            r = self.hive("hook", "pretool", env={"HIVE_MAIN": str(self.main), "HIVE_ROLE": "guard"}, stdin=payload)
            self.assertEqual(r.returncode, 2, cmd)
            self.assertIn("stops the queen", r.stderr)

    # -- backoff and cap

    def test_backoff_waits_after_a_recent_restart(self):
        self.queen_json(restarts=[ago(0.5)])
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])
        self.queen_json(restarts=[ago(3)])
        self.hive("watch", "--once")
        self.assertEqual(len(self.restarts_started()), 1)

    def test_old_restarts_do_not_count(self):
        self.queen_json(restarts=[ago(40), ago(30), ago(20)])
        self.hive("watch", "--once")
        self.assertEqual(len(self.restarts_started()), 1)

    def test_gives_up_after_three_restarts_in_fifteen_minutes(self):
        self.queen_json(restarts=[ago(14), ago(12), ago(8)])
        self.hive("watch", "--once")
        self.hive("watch", "--once")
        self.assertEqual(self.restarts_started(), [])
        self.assertEqual(self.q()["state"], "gave_up")
        board = (self.sdir / "board.jsonl").read_text().splitlines()
        blocked = [json.loads(l) for l in board if json.loads(l)["type"] == "blocked"]
        self.assertEqual(len(blocked), 1)
        self.assertEqual(blocked[0]["slice"], "queen")
        gave_up = [l for l in self.events().splitlines() if "queen gave up" in l and "board:" not in l]
        self.assertEqual(len(gave_up), 1)
        out = self.hive("status").stdout
        self.assertIn("GAVE UP after 3 restarts", out)
        self.assertEqual(json.loads(self.hive("status", "--json").stdout)["queen_state"], "gave_up")

    def test_starting_the_queen_again_clears_gave_up(self):
        self.queen_json(restarts=[ago(14), ago(12), ago(8)], state="gave_up")
        (self.bin / "claude").write_text("#!/bin/sh\nexit 0\n")
        (self.bin / "claude").chmod(0o755)
        r = self.hive("queen", env={"HC_TERMINAL_ID": "t8"})
        self.assertEqual(r.returncode, 0, r.stderr)
        q = self.q()
        self.assertEqual(q.get("state"), "running")
        self.assertEqual(q.get("restarts", []), [])

    # -- the restarted queen

    def claude_stub(self):
        argv = self.tmp / "claude.argv"
        (self.bin / "claude").write_text(f'#!/bin/sh\nfor a in "$@"; do echo "$a"; done > {argv}\n')
        (self.bin / "claude").chmod(0o755)
        return argv

    def test_restarted_queen_resumes_the_recorded_session(self):
        argv = self.claude_stub()
        self.queen_json(session=SID, restarts=[ago(0)])
        r = self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        self.assertEqual(r.returncode, 0, r.stderr)
        got = argv.read_text().splitlines()
        self.assertIn("--append-system-prompt-file", got)
        self.assertIn("--settings", got)
        self.assertEqual(got[got.index("-r") + 1], SID)
        self.assertNotIn("--session-id", got)
        self.assertIn("restarted", got[-1])
        q = self.q()
        self.assertEqual(q["terminal"], "t99")
        self.assertEqual(len(q["restarts"]), 1)  # kept across the restart
        self.assertEqual(q["state"], "running")

    def test_restarted_queen_without_a_session_starts_fresh_with_the_preamble(self):
        argv = self.claude_stub()
        self.queen_json()
        self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        got = argv.read_text().splitlines()
        self.assertNotIn("-r", got)
        sid = got[got.index("--session-id") + 1]
        self.assertEqual(self.q()["session"], sid)
        self.assertIn("you were restarted", got[-1])
        for cmd in ("hive status", "hive inbox", "hive board"):
            self.assertIn(cmd, got[-1])

    def test_pending_inbox_messages_are_delivered_after_a_restart(self):
        argv = self.claude_stub()
        self.queen_json(session=SID)
        (self.sdir / "queen-inbox.md").write_text("2026-01-01T00:00:00Z [hive] merged: s3 (#4)\n")
        self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        self.assertIn("[hive] merged: s3 (#4)", argv.read_text())
        self.assertEqual((self.sdir / "queen-inbox.md").read_text(), "")

    def test_a_long_inbox_stays_in_the_file(self):
        argv = self.claude_stub()
        self.queen_json(session=SID)
        lines = "".join(f"2026-01-01T00:00:00Z [hive] note {i}\n" for i in range(60))
        (self.sdir / "queen-inbox.md").write_text(lines)
        self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        self.assertIn("60 missed message", argv.read_text())
        self.assertNotIn("note 59", argv.read_text())
        self.assertEqual((self.sdir / "queen-inbox.md").read_text(), lines)

    def test_a_fresh_queen_records_its_session_and_pid(self):
        argv = self.claude_stub()
        r = self.hive("queen", env={"HC_TERMINAL_ID": "t7"})
        self.assertEqual(r.returncode, 0, r.stderr)
        got = argv.read_text().splitlines()
        q = self.q()
        self.assertEqual(got[got.index("--session-id") + 1], q["session"])
        self.assertIsInstance(q["pid"], int)
        self.assertEqual(q["host"], socket.gethostname())

    def test_resume_with_an_id_records_that_id(self):
        argv = self.claude_stub()
        self.hive("queen", "-r", SID2, env={"HC_TERMINAL_ID": "t7"})
        self.assertNotIn("--session-id", argv.read_text().splitlines())
        self.assertEqual(self.q()["session"], SID2)

    def test_a_resume_search_term_is_not_a_session(self):
        self.claude_stub()
        self.hive("-r", "auth work", env={"HC_TERMINAL_ID": "t7"})
        self.assertIsNone(self.q().get("session"))

    def test_a_session_that_is_not_a_uuid_is_never_passed_to_claude(self):
        argv = self.claude_stub()
        self.queen_json(session="--dangerously-skip-permissions")
        self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        got = argv.read_text().splitlines()
        self.assertNotIn("--dangerously-skip-permissions", got)
        self.assertNotIn("-r", got)
        self.assertIn("--session-id", got)

    def test_queen_here_keeps_the_recorded_session(self):
        self.queen_json(session=SID)
        self.hive("queen", "--here", env={"HC_TERMINAL_ID": "t7"})
        self.assertEqual(self.q()["session"], SID)

    def test_delivered_inbox_messages_keep_a_copy(self):
        self.claude_stub()
        self.queen_json(session=SID)
        (self.sdir / "queen-inbox.md").write_text("2026-01-01T00:00:00Z [hive] merged: s3 (#4)\n")
        self.hive("queen", "--restarted", env={"HC_TERMINAL_ID": "t99"})
        self.assertIn("merged: s3", (self.sdir / "queen-inbox-delivered.md").read_text())

    def test_resume_from_the_picker_records_no_session(self):
        argv = self.claude_stub()
        self.hive("-r", env={"HC_TERMINAL_ID": "t7"})
        self.assertNotIn("--session-id", argv.read_text().splitlines())
        self.assertIsNone(self.q().get("session"))

    # -- status

    def test_status_shows_running_and_restart_count(self):
        self.live("t7")
        self.queen_json(restarts=[ago(5), ago(2)], state="running")
        out = self.hive("status").stdout
        self.assertIn("running (restarted 2 times)", out)
        js = json.loads(self.hive("status", "--json").stdout)
        self.assertEqual(js["queen_state"], "running")
        self.assertEqual(js["queen_restarts"], 2)


if __name__ == "__main__":
    unittest.main()
