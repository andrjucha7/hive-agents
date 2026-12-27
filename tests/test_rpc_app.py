"""A bug, a sign-off and a preview that the founder gives in the app, in a container round: hived runs
`hive rpc` with the role founder, which no token of a session has."""
from test_rpc_preview import PreviewCase

ROLES = ("worker", "guard", "queen")
SIGNED = ("founder_approved_at", "founder_approved_sha")


class InAContainerRound(PreviewCase):
    def setUp(self):
        super().setUp()
        self.queen = True
        self.patch(status="pr-open", role="guard", pr=9, pushed_sha=self.sha)

    def answer(self, msg, *args):
        return {"sent": self.queen} if "prompt" in msg else super().answer(msg, *args)

    def test_a_bug_goes_through_the_queens_way_and_she_hears_of_it(self):
        self.patch(founder_approved_at="t", founder_approved_sha=self.sha)
        a = self.play("founder", "bug", "s1", "The list is empty\n## Bug 7")
        self.assertEqual(a["code"], 0, a)
        self.assertEqual([s["slice"] for s in self.sent("start")], ["s1"])
        [said] = self.sent("prompt")
        self.assertIn("the founder's words from the app", said)
        self.assertIn("The list is empty", said)
        self.assertNotIn("\n", said)
        self.assertFalse(set(SIGNED) & set(self.state("s1")))

    def test_without_a_queen_a_second_click_records_nothing(self):
        self.queen = False
        worker = [{"slice": "s1", "role": "worker", "status": "running"}]
        for sessions in ((), worker):
            a = self.play("founder", "bug", "s1", "x", sessions=sessions)
            self.assertEqual(a["code"], 1, a)
            self.assertIn("The bug is saved, but no live Queen got the message", a["err"])
        self.assertEqual((self.state("s1")["bugs"], self.sent("start")), (1, []))
        # another bug while a worker builds is not saved, as from the Queen
        a = self.play("founder", "bug", "s1", "y", sessions=worker)
        self.assertEqual((a["code"], self.state("s1")["bugs"]), (1, 1), a)
        self.assertIn("not saved", a["err"])

    def test_the_sign_off_is_only_the_founders(self):
        for role in ROLES:
            self.assertEqual(self.play(role, "signoff", "s1")["code"], 1, role)
        self.assertNotIn("founder_approved_at", self.state("s1"))
        a = self.play("founder", "signoff", "s1")
        self.assertEqual((a["code"], self.state("s1").get("founder_approved_sha")), (0, self.sha), a)
        self.assertIn("signed off s1", self.sent("prompt")[0])

    def test_the_founder_starts_and_stops_a_preview_and_nothing_else(self):
        a = self.play("founder", "preview", "start", "s1")
        self.assertEqual(a["code"], 0, a)
        self.assertIn("https://p1.example.test", a["out"])
        self.assertEqual((self.play("founder", "preview", "stop", "s1")["code"], self.previews), (0, []))
        for cmd in ("spawn", "set", "answer", "cleanup"):
            self.assertEqual(self.play("founder", cmd, "s1")["code"], 1, cmd)


del PreviewCase  # its own tests run in their own files
