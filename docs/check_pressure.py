"""Validate all pinned CPU trials and reproduce the tables in cpu-pressure.md."""

import argparse
import csv
from itertools import product
from math import isfinite
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent
CPUS = (1, 2, 4)
SEEDS = range(101, 105)
PATTERNS = ("independent", "strided", "hot")
CASES = list(product(SEEDS, PATTERNS))
VERSIONS = {"write": ("before", "retry", "current"), "sync": ("before", "current")}


def load(path):
    remaining = {(mode, n, version, case) for mode, versions in VERSIONS.items()
                 for n, version, case in product(CPUS, versions, CASES)}
    data, traces, order = {}, {}, {}
    previous = None
    with path.open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.DictReader(stream):
            mode, n, version = row["durability"], int(row["cpus"]), row["version"]
            case = int(row["seed"]), row["pattern"]
            key = mode, n, version, case
            count = 4096 if mode == "write" else 1024
            if (key not in remaining or row["writers"] != "4" or row["lanes"] != "8"
                    or int(row["commits"]) != count or int(row["reads"]) != count // 8):
                raise ValueError(f"Unexpected or duplicate workload {row}")
            remaining.remove(key)

            trace = row["trace"]
            if (len(trace) != 16 or int(trace, 16) <= 0
                    or traces.setdefault((mode, case), trace) != trace):
                raise ValueError(f"Unmatched edit trace {row}")
            group = mode, n, case
            if group != previous and group in order:
                raise ValueError(f"Versions were not run together for {group}")
            order.setdefault(group, []).append(version)
            previous = group

            elapsed, cpu, commit, read = (float(row[f]) for f in (
                "elapsed_us", "cpu_us", "commit_p99_us", "read_p99_us"))
            if (not all(isfinite(x) and x > 0 for x in (elapsed, cpu, commit, read))
                    or max(commit, read) > elapsed + 1):
                raise ValueError(f"Invalid timing {row}")
            data[key] = (count * 1e6 / elapsed, cpu / count, commit, read)

    if remaining:
        raise ValueError(f"Missing {len(remaining)} pressure trials")
    if len(set(traces.values())) != len(traces):
        raise ValueError("Distinct workloads unexpectedly share a trace")
    for mode, n, pattern in product(VERSIONS, CPUS, PATTERNS):
        groups = [order[mode, n, (seed, pattern)] for seed in SEEDS]
        first = [g.index("before") < g.index("current") for g in groups]
        if any(a == b for a, b in zip(first, first[1:])):
            raise ValueError(f"Version order did not alternate for {mode}, {n}, {pattern}")
    return data


def absolute(data, mode):
    for n, version in product(CPUS, VERSIONS[mode]):
        rows = [data[mode, n, version, case] for case in CASES]
        rate, cpu, commit, read = map(median, zip(*rows))
        yield f"| {n} | {version} | {rate:,.0f} | {cpu:.2f} | {commit:,.1f} | {read:,.1f} |"


def comparisons(data):
    for mode, n in product(VERSIONS, CPUS):
        for version in VERSIONS[mode][1:]:
            ratios = []
            for case in CASES:
                old = data[mode, n, "before", case]
                new = data[mode, n, version, case]
                ratios.append([b / a for a, b in zip(old, new)])
            values = " | ".join(f"{r:.3f}" for r in map(median, zip(*ratios)))
            faster = sum(r[0] > 1 for r in ratios)
            cheaper = sum(r[1] < 1 for r in ratios)
            yield f"| {mode} | {n} | {version} | {values} | {faster}/12 | {cheaper}/12 |"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check all published measurement rows")
    args = parser.parse_args()
    samples = load(DOCS / "data/cpu-pressure.csv")
    lines = [*absolute(samples, "write"), *absolute(samples, "sync"), *comparisons(samples)]
    if args.check:
        report = (DOCS / "cpu-pressure.md").read_text(encoding="utf-8").splitlines()
        for line in lines:
            if report.count(line) != 1:
                raise ValueError(f"Expected exactly one report row matching {line}")
        print(f"Verified {len(samples)} trials and {len(lines)} table rows.")
    else:
        print(*lines, sep="\n")
