"""Reproduce the Sync grouping decision from ordinary trials and separate profiles."""

import argparse
import csv
from itertools import product
from statistics import median, mean

from check_sync import DOCS, PATTERNS, PROFILE, validate

CASES = list(product(range(301, 305), PATTERNS))
METRICS = ("rate", "commit_p50_us", "commit_p99_us")


def load(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.DictReader(stream))
    data = {}
    for seed, pattern, writers in product(range(301, 306), PATTERNS, (1, 4)):
        timed = seed == 305
        labels = ["baseline", "candidate"] if timed else ["baseline", "candidate", "repeat"]
        shift = (seed + PATTERNS.index(pattern) + (writers == 4)) % len(labels)
        for label in labels[shift:] + labels[:shift]:
            if not rows:
                raise ValueError("Missing trials")
            source = rows.pop(0)
            if (source["version"] != label or int(source["seed"]) != seed
                    or source["pattern"] != pattern or int(source["writers"]) != writers
                    or source["timed"] != str(timed).lower()
                    or source["commits"] != "1024" or source["reads"] != "128"):
                raise ValueError(f"Unexpected trial or execution order {source}")
            row = {k: float(source[k]) for k in ("elapsed_us", *METRICS[1:], *PROFILE)}
            validate(row, writers, timed)
            row["rate"] = 1024e6 / row["elapsed_us"]
            data[writers, seed, pattern, label] = row
    if rows:
        raise ValueError("Unexpected extra trials")
    return data


def tables(data):
    passes = True
    lines = []
    for writers in (1, 4):
        baseline, candidate, ratios, variation = [], [], [], []
        for seed, pattern in CASES:
            a, b, test = (data[writers, seed, pattern, label]
                          for label in ("baseline", "repeat", "candidate"))
            control = [mean([a[k], b[k]]) for k in METRICS]
            baseline.append(control)
            candidate.append([test[k] for k in METRICS])
            ratios.append([test[k] / ref for k, ref in zip(METRICS, control)])
            variation.append([abs(a[k] - b[k]) / ref for k, ref in zip(METRICS, control)])
        for name, group in (("Control", baseline), ("Candidate", candidate)):
            rate, p50, p99 = map(median, zip(*group))
            lines.append(f"| {writers} | {name} | {rate:.1f} | {p50/1000:.2f} | {p99/1000:.2f} |")
        rate, p50, p99 = map(median, zip(*ratios))
        dr, _, dp = map(median, zip(*variation))
        wins = sum(r[2] < 1 for r in ratios)
        lines.append(f"| {writers} | {rate:.3f} | {p50:.3f} | {p99:.3f} | {dr:.1%} | {dp:.1%} | {wins}/12 |")
        calls = [sum(int(data[writers, 305, pattern, v]["sync_calls"]) for pattern in PATTERNS)
                 for v in ("baseline", "candidate")]
        a, b = calls
        lines.append(f"| {writers} | {a:,} | {b:,} | {3072/a:.2f} | {3072/b:.2f} |")
        if writers == 1:
            passes &= rate >= 0.95 and p99 <= 1.05
        else:
            passes &= (rate >= 1.15 and p99 <= 0.90 and rate - 1 > dr
                       and 1 - p99 > dp and wins >= 8 and b < a)
    lines.append(f"**Performance criteria {'passed' if passes else 'failed'}.**")
    return lines


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    samples = load(DOCS / "data/sync-groups.csv")
    lines = tables(samples)
    if args.check:
        report = (DOCS / "sync-groups.md").read_text(encoding="utf-8").splitlines()
        for line in lines:
            if report.count(line) != 1:
                raise ValueError(f"Expected one occurrence of {line}")
        print(f"Verified {len(samples)} grouping trials and the performance decision.")
    else:
        print(*lines, sep="\n")
