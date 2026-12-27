"""A broken line or entry in the round's state files does not stop hive."""
import json
import unittest
from datetime import datetime, timedelta, timezone

from test_hive import HiveCase

BOARD = {"at": "x", "slice": "queen", "type": "decision", "text": "D-1 blue"}
RULE = {"at": "x", "slice": "s1", "id": "F1", "severity": "H", "issue": "bug", "kind": "path", "rule": "tests/a.py::t"}


def day(n):
    return (datetime.now(timezone.utc) + timedelta(days=n)).strftime("%Y-%m-%dT%H:%M:%SZ")


class BrokenState(HiveCase):
    def put(self, name, data):
        f = self.home / "state/demo" / name
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_bytes(data)

    def ok(self, name, *cmd, skipped):
        r = self.hive(*cmd)
        self.assertEqual(r.returncode, 0, r.stderr[-600:])
        said = [line for line in r.stderr.splitlines() if name in line]
        self.assertEqual(len(said), 1 if skipped else 0, r.stderr)
        if skipped:
            self.assertIn(f"skipped {skipped} broken", said[0])
        return r.stdout

    def lines(self, name, good, broken):
        self.put(name, b"\n".join([*broken, json.dumps(good).encode(), b""]))

    def test_broken_board_lines_are_skipped(self):
        broken = [b"not json", b"5", b"\xff\xfe", b"[" * 100_000, b'{"slice": "s1"}',
                  *(json.dumps(dict(BOARD, **x)).encode() for x in (
                      {"text": ""}, {"type": 5}, {"slice": None}, {"files": 5}, {"files": [1]}, {"told": 1}, {"told": {"s1": 2}}))]
        self.lines("board.jsonl", BOARD, broken)
        self.assertEqual(self.ok("board.jsonl", "board", skipped=len(broken)), "decision · queen · D-1 blue\n")
        for cmd in ("status", "digest"):
            self.ok("board.jsonl", cmd, skipped=0)
        self.ok("board.jsonl", "board", "decision", "D-2 red", skipped=len(broken))
        self.assertEqual(self.ok("board.jsonl", "board", skipped=0).count("decision"), 2)

    def test_broken_rules_are_skipped(self):
        broken = [b"not json", b"\xff", b"{}", *(json.dumps(dict(RULE, **x)).encode() for x in (
            {"id": [1]}, {"slice": None}, {"rule": 5}, {"rule": None}, {"reason": 5}))]
        self.lines("rules.jsonl", RULE, broken)
        out = self.ok("rules.jsonl", "rules", skipped=len(broken))
        self.assertIn("tests/a.py (1×, path)", out)
        self.assertEqual(len(out.splitlines()), 2)

    def test_a_broken_quarantine_puts_no_test_in_quarantine(self):
        good = {"test": "good", "slice": "s1", "at": day(-1), "expires": day(3)}
        for raw in (b"{", b"{}", json.dumps(good).encode(), b"5", b'["x"]', b"\xff", b"[" * 100_000):
            self.put("quarantine.json", raw)
            self.assertEqual(json.loads(self.ok("quarantine.json", "status", "--json", skipped=1))["quarantine"], [], raw[:9])
        broken = [{}, "x", *(dict(good, test="bad", **x) for x in (
            {"expires": "zzz"}, {"expires": "2999-99-99T00:00:00Z"}, {"expires": 5}, {"at": None}, {"slice": ""})), dict(good, test=5)]
        self.put("quarantine.json", json.dumps([*broken, good]).encode())
        for cmd in ("status", "quarantine"):
            out = self.ok("quarantine.json", cmd, skipped=len(broken))
            self.assertIn("quarantine: good", out)
            self.assertNotIn("bad", out)


if __name__ == "__main__":
    unittest.main()
