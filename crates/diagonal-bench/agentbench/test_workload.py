"""Offline checks for the reference model and frozen trace."""
from collections import Counter
import hashlib
import unittest

from oracle import Reference
from workload import Case, trace


class ContractTest(unittest.TestCase):
    def setUp(self):
        self.book = Reference()
        self.command = self.book.answer
        for name in "ABC":
            self.command(f"REGISTER {name}")

    def test_deadline_and_typed_outcome(self):
        self.assertEqual(self.command("EDIT B r REPORT task s:0"), "ERR NOT_FOUND")
        self.assertEqual(self.command("EDIT A e EXPECT task B i:0 12 exact-v1"), "OK 4")
        self.command("TICK 11")
        self.assertEqual(self.command("READ A"), "OK 4 0")
        self.command("TICK 12")
        self.assertEqual(self.command("READ B"),
                         "OK 5 1|5 task A B i:0 MISSING 12 exact-v1 OVERDUE DEADLINE")
        self.assertEqual(self.command("EDIT B r REPORT task s:0"), "OK 6")
        self.assertEqual(self.command("EDIT B c CORRECT task 5 i:0"), "ERR STALE")
        self.assertEqual(self.command("EDIT B c CORRECT task 6 i:0"), "OK 7")
        self.assertEqual(self.command("EDIT B r REPORT task s:0"), "OK 6")
        self.assertEqual(self.command("EDIT B r REPORT task i:0"), "ERR KEY_REUSE")
        self.assertEqual(self.command("WATCH B 4"),
                         "OK 7|OVERDUE 5 task A B i:0 MISSING 12 exact-v1 OVERDUE DEADLINE"
                         "|CHANGED 6 task A B i:0 s:0 12 exact-v1 MISMATCHED TYPE"
                         "|RESOLVED 7 task A B i:0 i:0 12 exact-v1 RESOLVED -")
        self.assertEqual(self.command("WATCH C 4"), "OK 7")
        self.assertEqual(self.command("GET C task"), "ERR NOT_FOUND")
        self.assertEqual(self.command("LOG 5 6"), "OK|5 DUE task 12|6 EDIT B r REPORT task s:0")

    def test_last_evicted_cursor_and_peer_multiplicity(self):
        for i in range(65):
            self.command(f"EDIT A e{i} EXPECT t{i} B NULL - exact-v1")
            self.command(f"EDIT B r{i} REPORT t{i} FAILED")
        self.assertEqual(self.command("WATCH A 4"), "ERR RESYNC")
        self.assertEqual(self.command("WATCH A 5").count("|"), 64)
        self.assertEqual(self.command("WATCH B 134"), "ERR RESYNC")
        self.assertEqual(self.command("EDIT B w WITHDRAW t0"), "ERR ACCESS")
        self.assertEqual(self.command("EDIT A w WITHDRAW t0"), "OK 134")
        view = self.command("READ B").split("|")
        self.assertEqual(view[0], "OK 134 1")
        self.assertEqual(len(view), 65)
        self.assertNotIn(" t0 ", self.command("READ A"))
        self.assertEqual(self.command("EDIT B c CORRECT t0 5 NULL"), "ERR WITHDRAWN")


class TraceTest(unittest.TestCase):
    def test_frozen_smoke_case(self):
        rows = list(trace(Case()))
        checksum = hashlib.sha256()
        for row in rows:
            checksum.update(f"{row.group}\t{row.command}\t{row.reply}\n".encode("ascii"))
        self.assertEqual(checksum.hexdigest(),
                         "2a1b91f183155b3c781dc1bf5ef835d0c8865f920c2cc1c0c55f80a061aafb0d")
        self.assertEqual(len(rows), 4475)
        self.assertEqual(sum(bool(r.notice) for r in rows), 255)
        self.assertEqual(sum(r.reply == "ERR RESYNC" for r in rows), 1)
        self.assertEqual(Counter(r.reply.split("|")[1].split()[0] for r in rows
                                 if r.group == "notification"),
                         {"OPENED": 232, "OVERDUE": 19, "RESOLVED": 20, "CHANGED": 21})

    def test_all_topologies_and_density_targets(self):
        for topology in ("ring", "uniform", "hub"):
            for bp in (10, 100, 1000, 5000):
                checks = trace(Case(tasks=1000, basis_points=bp, topology=topology))
                final = [r for r in checks if r.group == "snapshot"][-100:]
                self.assertEqual(sum(r.reply.count("|") for r in final), 2 * (bp // 10))
                self.assertTrue(all(r.reply.startswith("OK ") for r in final))


if __name__ == "__main__":
    unittest.main()
