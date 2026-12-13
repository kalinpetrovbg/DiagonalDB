"""Verify the synchronized commit trials and reproduce the tables in sync-commits.md."""

import argparse
import csv
from itertools import product
from math import isfinite
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent
PATTERNS = ("independent", "strided", "hot")
CASES = list(product(range(201, 205), PATTERNS))
SIZES = [f"groups_{n}" for n in range(1, 5)]
PARTS = ("total_us", "wait_us", "write_us", "sync_us", "overlap_us")
PROFILE = ["sync_calls", *SIZES, "sync_p50_us", "sync_p99_us", *PARTS,
           *("tail_" + key for key in PARTS)]


def validate(row, writers, timed):
    wall = row["elapsed_us"]
    if not all(isfinite(x) and x >= 0 for x in row.values()):
        raise ValueError(f"Invalid value in {row}")
    if not 0 < row["commit_p50_us"] <= row["commit_p99_us"] <= wall:
        raise ValueError("Invalid commit percentiles")
    if not timed:
        if any(row[key] for key in PROFILE):
            raise ValueError("Unexpected internal timing in control")
        return

    groups = [row[key] for key in SIZES]
    if (any(not n.is_integer() for n in groups) or any(groups[writers:])
            or sum(groups) != row["sync_calls"]
            or sum(n * count for n, count in enumerate(groups, 1)) != 1024):
        raise ValueError("Groups must cover all 1,024 records exactly once")
    if not 0 < row["sync_p50_us"] <= row["sync_p99_us"] <= row["sync_us"] <= wall:
        raise ValueError("Invalid sync timings")
    if (row["total_us"] > writers * wall + 0.01
            or any(row["tail_" + key] > row[key] for key in PARTS)
            or row["tail_total_us"] + 0.01 < 11 * row["commit_p99_us"]):
        raise ValueError("Inconsistent totals or slowest 11 commits")
    for prefix in ("", "tail_"):
        total, wait, write, sync, overlap = (row[prefix + key] for key in PARTS)
        if (not sync <= overlap <= total or wait + write + sync > total + 0.01
                or overlap > writers * row["sync_us"] + 0.01
                or (writers == 1 and (wait or overlap != sync))):
            raise ValueError(f"Inconsistent {prefix}stage totals")


def load(path):
    data = {}
    with path.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.DictReader(stream))
    expected = []
    for case, writers in product(CASES, (1, 4)):
        seed, pattern = case
        first = (seed + PATTERNS.index(pattern) + writers) % 2 == 0
        expected.extend((writers, timed, case) for timed in (first, not first))
    if len(rows) != len(expected):
        raise ValueError(f"Expected {len(expected)} trials")
    for source, key in zip(rows, expected):
        writers, timed, (seed, pattern) = key
        if (int(source["seed"]) != seed or source["pattern"] != pattern
                or int(source["writers"]) != writers or source["timed"] != str(timed).lower()
                or source["commits"] != "1024" or source["reads"] != "128"):
            raise ValueError(f"Unexpected trial or execution order for {key}")
        row = {k: float(source[k]) for k in ("elapsed_us", "commit_p50_us", "commit_p99_us", *PROFILE)}
        validate(row, writers, timed)
        row["rate"] = 1024e6 / row["elapsed_us"]
        data[key] = row
    return data


def tables(data):
    for writers in (1, 4):
        off, on = ([data[writers, flag, case] for case in CASES] for flag in (False, True))
        metrics = ("rate", "commit_p50_us", "commit_p99_us")
        for label, rows in (("Off", off), ("On", on)):
            rate, p50, p99 = (median(r[k] for r in rows) for k in metrics)
            yield f"| {writers} | {label} | {rate:,.1f} | {p50 / 1000:.2f} | {p99 / 1000:.2f} |"
        ratios = [[b[k] / a[k] for a, b in zip(off, on)] for k in metrics]
        text = " | ".join(f"{median(r):.3f}" for r in ratios)
        yield f"| {writers} | {text} | {min(ratios[0]):.3f}–{max(ratios[0]):.3f} |"
        groups = [sum(int(r[k]) for r in on) for k in SIZES]
        calls = sum(groups)
        counts = " | ".join(f"{x:,}" for x in groups)
        p50, p99 = (median(r[k] for r in on) / 1000 for k in ("sync_p50_us", "sync_p99_us"))
        yield (f"| {writers} | {counts} | {calls:,} | {1024 * len(on) / calls:.2f} | "
               f"{p50:.2f} | {p99:.2f} |")
        for label, prefix in (("All", ""), ("Slowest 1%", "tail_")):
            total, wait, write, sync, overlap = (sum(r[prefix + k] for r in on) for k in PARTS)
            columns = (wait, write, sync, total - wait - write - sync, overlap)
            shares = " | ".join(f"{x / total:.2%}" for x in columns)
            yield f"| {writers} | {label} | {shares} |"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check all published measurement rows")
    args = parser.parse_args()
    samples = load(DOCS / "data/sync-commits.csv")
    lines = list(tables(samples))
    if args.check:
        report = (DOCS / "sync-commits.md").read_text(encoding="utf-8").splitlines()
        for line in lines:
            if report.count(line) != 1:
                raise ValueError(f"Expected exactly one report row matching {line}")
        print(f"Verified {len(samples)} trials and {len(lines)} table rows.")
    else:
        print(*lines, sep="\n")
