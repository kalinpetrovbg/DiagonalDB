"""Deterministic tests for pacing and sample eligibility."""
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from measured import Schedule, ReceiptClock, boundary
from score import comparison, percentile


class PlanningTest(unittest.TestCase):
    def test_windows_host_can_release_the_linux_driver(self):
        with patch("builtins.input", side_effect=["OK\r", "OK", "ERROR"]), patch("builtins.print"):
            boundary("START")
            boundary("STOP")
            with self.assertRaises(RuntimeError):
                boundary("START")

    def test_schedule_includes_backlog(self):
        ticks = [1_000_000_000]

        def advance(seconds):
            ticks[0] += round(seconds * 1e9)

        plan = Schedule(10, lambda: ticks[0], advance)
        self.assertEqual(plan.before("EDIT a k EXPECT t1 b i:1 - exact-v1"),
                         (1_000_000_000, 1_000_000_000))
        advance(.02)
        self.assertEqual(plan.before("EDIT b r REPORT t1 i:2"), (1_020_000_000, 1_020_000_000))
        self.assertEqual(plan.before("EDIT a k EXPECT t2 b i:1 - exact-v1"),
                         (1_100_000_000, 1_100_000_000))
        advance(.12)
        self.assertEqual(plan.before("EDIT a k EXPECT t3 b i:1 - exact-v1"),
                         (1_200_000_000, 1_220_000_000))
        self.assertEqual(plan.before("TICK 1"), (1_220_000_000, 1_220_000_000))
        self.assertEqual((plan.tasks, plan.misses), (3, 1))

    def test_one_timestamp_per_recipient(self):
        ticks = iter((1, 2, 3))
        feeds = SimpleNamespace(socket=None, call=lambda _: "OK 100|OPENED 100")
        meter = ReceiptClock(feeds, ticks.__next__)
        meter.call("WATCH a 4")
        meter.call("WATCH b 20")
        self.assertEqual(meter.arrivals, {("100", "a"): 1, ("100", "b"): 2})
        with self.assertRaises(RuntimeError):
            meter.call("WATCH b 20")

    def test_nearest_rank(self):
        self.assertEqual(percentile(list(range(100, 0, -1)), 99), 99)
        self.assertEqual(percentile([3, 5, 1, 4], 50), 3)
        with self.assertRaises(ValueError):
            percentile([], 99)

    def test_pairwise_rates_and_smoke_exclusion(self):
        names = ("diagonal", "postgres", "redis", "scan")
        results = {name: {"tasks_per_second": 100, "within_5_percent": True} for name in names}
        results["scan"]["tasks_per_second"] = 20
        self.assertTrue(comparison(results, names, 100, False)["matched_rates"])
        self.assertFalse(comparison(results, names, 100, True)["matched_rates"])
        results["diagonal"]["tasks_per_second"] = 96
        results["redis"]["tasks_per_second"] = 104
        self.assertFalse(comparison(results, names, 100, False)["matched_rates"])


if __name__ == "__main__":
    unittest.main()
