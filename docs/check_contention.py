"""Verify the paired contention data and reproduce the tables in commit-contention.md."""

import argparse
import csv
from itertools import product
from math import isfinite
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent
PATTERNS = ("independent", "strided", "hot")
LAYOUTS = ("diagonal", "pair hash", "by row")
CASES = list(product(range(1, 4), PATTERNS, (7, 8), LAYOUTS))
GROUPS = list(product((1, 2, 4), (0, 1024)))
STAGES = ("lanes_us", "append_us", "flush_us", "publish_us", "wait_us")
RATE = "commits_per_s"
COMMIT = "commit_p99_us"
READ = "read_p99_us"


def load(path):
    remaining = set(product(GROUPS, (False, True), CASES))
    data = {}
    with path.open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.DictReader(stream):
            group = int(row["writers"]), int(row["reads"])
            case = int(row["run"]), row["pattern"], int(row["lanes"]), row["placement"]
            timed = row["timed"] == "true"
            key = group, timed, case
            if (key not in remaining or row["commits"] != "8192"
                    or row["timed"] not in ("true", "false")
                    or bool(row[READ]) != bool(group[1])):
                raise ValueError(f"Unexpected or duplicate case {row}")
            remaining.remove(key)
            required = [RATE, COMMIT, "commit_mean_us"] + ([READ] if group[1] else [])
            sample = {k: float(row[k]) for k in (*required, *STAGES)}
            total = sum(sample[k] for k in STAGES)
            if (not all(isfinite(x) and x >= 0 for x in sample.values())
                    or any(sample[k] == 0 for k in required)
                    or timed != (total > 0) or total > sample["commit_mean_us"] + 0.0003):
                raise ValueError(f"Invalid timing {row}")
            data[key] = sample
    if remaining:
        raise ValueError(f"Missing {len(remaining)} cases in {path}")
    return data


def stages(label, data):
    for group in GROUPS:
        writers, reads = group
        columns = [median(data[group, True, c][k] for c in CASES)
                   for k in ("commit_mean_us", *STAGES)]
        overhead = median(data[group, True, c][RATE] / data[group, False, c][RATE] for c in CASES)
        values = " | ".join(f"{v:.2f}" for v in columns)
        yield f"| {label} | {writers} | {reads:,} | {values} | {overhead:.3f} |"


def compare(before, after):
    passes = True
    for group in GROUPS:
        writers, reads = group
        pairs = [(before[group, False, c], after[group, False, c]) for c in CASES]
        old, new = (median(pair[i][RATE] for pair in pairs) for i in (0, 1))

        def ratio(field):
            return median(b[field] / a[field] for a, b in pairs)

        rate = ratio(RATE)
        tail = ratio(COMMIT)
        read = f"{ratio(READ):.3f}" if reads else "—"
        wins = sum(b[RATE] > a[RATE] for a, b in pairs)
        passes &= (rate >= 1.15 and tail < 1) if writers == 4 else (rate >= 0.95)
        yield (f"| {writers} | {reads:,} | {old:,.0f} | {new:,.0f} | {rate:.3f} | "
               f"{tail:.3f} | {read} | {wins}/{len(pairs)} |")
    yield "Performance criteria met" if passes else "Performance criteria missed"


def layouts(before, after):
    for pattern, layout in product(PATTERNS, LAYOUTS):
        keys = [((4, 1024), False, c) for c in CASES if c[1] == pattern and c[3] == layout]
        rate, commit, read = (median(after[k][f] / before[k][f] for k in keys)
                              for f in (RATE, COMMIT, READ))
        wins = sum(after[k][RATE] > before[k][RATE] for k in keys)
        yield f"| {pattern} | {layout} | {rate:.3f} | {commit:.3f} | {read:.3f} | {wins}/6 |"


def repeat(path):
    remaining = set(product(range(1, 13), (0, 1024)))
    ratios = {0: [], 1024: []}
    with path.open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.DictReader(stream):
            trial, reads = int(row["trial"]), int(row["reads"])
            old, new = float(row["before_commits_per_s"]), float(row["after_commits_per_s"])
            if ((trial, reads) not in remaining
                    or row["first"] != ("before" if trial % 2 else "after")
                    or not all(isfinite(x) and x > 0 for x in (old, new))):
                raise ValueError(f"Invalid repeat {row}")
            remaining.remove((trial, reads))
            ratios[reads].append(new / old)
    if remaining:
        raise ValueError(f"Missing {len(remaining)} repeats")
    for reads, values in ratios.items():
        wins = sum(r > 1 for r in values)
        yield (f"| {reads:,} | {median(values):.3f} | {min(values):.3f} | "
               f"{max(values):.3f} | {wins}/12 |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Verify the published table rows")
    args = parser.parse_args()
    base = load(DOCS / "data/contention-before.csv")
    change = load(DOCS / "data/contention-after.csv")
    lines = [*stages("Before", base), *stages("After", change), *compare(base, change),
             *layouts(base, change), *repeat(DOCS / "data/contention-repeat.csv")]
    if args.check:
        report = (DOCS / "commit-contention.md").read_text(encoding="utf-8").splitlines()
        for line in lines:
            if line.startswith("|") and report.count(line) != 1:
                raise ValueError(f"Expected one report row matching {line}")
        print("Verified the contention datasets, repeat trials and published tables.")
    else:
        print(*lines, sep="\n")
