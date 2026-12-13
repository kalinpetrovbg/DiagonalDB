"""Check clock boundaries, prefix identity and the matched load formula."""
import unittest

from calibrate import offered_rate
from subscriber import calibration_rows
from workload import Case, trace


class CalibrationTest(unittest.TestCase):
    def test_exact_input_before_cleanup(self):
        for graph in ("ring", "uniform", "hub"):
            case = Case(100, 400, 1000, 5, graph, 13)
            sample = list(trace(case, prefix=100))
            stop = next(i for i, r in enumerate(sample) if r.group == "reconnect")
            self.assertEqual(sample[:stop], list(trace(case))[:stop])
            self.assertEqual(sum(r.group == "contract" for r in sample), 100)
            self.assertEqual(sum(r.group == "snapshot" for r in sample), 100)
            self.assertFalse(any(r.group == "restart" for r in sample))
            self.assertTrue(any(r.group == "journal" for r in sample))
        with self.assertRaises(ValueError):
            list(trace(case, prefix=201))

    def test_one_interval_per_task(self):
        rows = list(trace(Case(tasks=200), prefix=100))
        data = [f"{r.group}\t{r.command}\t{r.reply}\t{r.notice}\n" for r in rows]
        ticks = iter(range(0, 1010, 10))
        times = []
        self.assertEqual(list(calibration_rows(data, times, ticks.__next__)), data)
        self.assertEqual(times, [10] * 100)
        self.assertEqual(list(ticks), [])

    def test_rounded_minimum_rate(self):
        values = {"diagonal": 20_000_000_001, "redis": 12_000_000_000, "postgres": 1}
        self.assertEqual(offered_rate(values), 399)
        values["postgres"] = 20_000_000_000_000
        self.assertEqual(offered_rate(values), 1)
        del values["redis"]
        with self.assertRaises(ValueError):
            offered_rate(values)


if __name__ == "__main__":
    unittest.main()
