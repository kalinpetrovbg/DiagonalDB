"""Check the nine operator replays and reproduce latency and storage tables."""

import argparse
import csv
from math import ceil
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent


def ms(samples, percentile):
    return sorted(samples)[ceil(len(samples) * percentile / 100) - 1] / 1e6


def tables(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        samples = iter(csv.DictReader(stream))
        reference = None
        for engine in ("DiagonalDB", "PostgreSQL", "ClickHouse"):
            trials = []
            for trial in range(1, 4):
                def take(kind, seq):
                    r = next(samples, None)
                    if not r or (r["engine"], int(r["trial"]), r["kind"], int(r["seq"])) != (
                            engine, trial, kind, seq):
                        raise ValueError(f"Expected {engine} trial {trial} {kind} {seq}, got {r}")
                    return tuple(int(r[key]) for key in ("write_ns", "total_ns", "result"))

                pings = [take("ping", i) for i in range(1, 32)]
                if any(w or t <= 0 or n != 1 for w, t, n in pings):
                    raise ValueError("Invalid client round trip")
                cycles = [take("cycle", i) for i in range(1, 343)]
                if any(not (0 < w < t and 0 <= n < 85) for w, t, n in cycles):
                    raise ValueError("Invalid operator cycle")
                write, total, counts = zip(*cycles)
                if reference is None:
                    reference = counts
                if counts != reference:
                    raise ValueError("Different operator list lengths across trials")
                w, t, size = take("bytes", 0)
                if w or t or size <= 0:
                    raise ValueError("Invalid storage sample")
                trial_stats = [ms([v for _, v, _ in pings], 50), ms(write, 50), ms(write, 99),
                               ms(total, 50), ms(total, 99), size / 1024]
                trials.append(trial_stats)
                yield line(engine, trial, trial_stats)
            yield line(engine, "Median", [median(col) for col in zip(*trials)])
        if next(samples, None) is not None:
            raise ValueError("Unexpected additional samples")


def line(engine, trial, stats):
    return f"| {engine} | {trial} | " + " | ".join(f"{n:.2f}" for n in stats) + " |"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--input", type=Path, default=DOCS / "data/operator.csv")
    args = parser.parse_args()
    lines = list(tables(args.input))
    if args.check:
        report = (DOCS / "operator-workflow.md").read_text(encoding="utf-8").splitlines()
        for row in lines:
            if report.count(row) != 1:
                raise ValueError(f"Expected one occurrence of {row}")
        print("Verified 3,078 operator cycles, 279 round trips and nine storage samples.")
    else:
        print(*lines, sep="\n")
