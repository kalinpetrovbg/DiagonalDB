"""Validate the full paired experiment CSVs and recompute the report tables."""

import argparse
import csv
import io
from contextlib import redirect_stdout
from itertools import product
from math import isfinite
from pathlib import Path
from statistics import median

DOCS = Path(__file__).resolve().parent
STATES = ("recent", "layered", "compact")
WIDTHS = (4, 9, 18, 128, 2048, 8192)
LEVELS = (0, 1, 10, 50, *range(65, 101, 5))
CASES = sorted({(w, (w * pct + 50) // 100) for w, pct in product(WIDTHS, LEVELS)})
PATTERNS = ("independent", "strided", "hot")
LAYOUTS = ("diagonal", "pair hash", "by row")
TRIALS = (1, 2, 3)


def records(name):
    with (DOCS / "data" / name).open(encoding="utf-8-sig", newline="") as stream:
        yield from csv.DictReader(stream)


def positive_metrics(row, fields):
    values = tuple(float(row[f]) for f in fields)
    if not all(isfinite(x) and x > 0 for x in values):
        raise ValueError(f"Invalid measurement in {row}")
    return values


def policy():
    remaining = set(product(range(1, 5), STATES, CASES, ("index", "scan", "policy")))
    timings = {}
    for row in records("paired-policy.csv"):
        n, w, k = (int(row[f]) for f in ("run", "peers", "differences"))
        method = row["method"]
        key = (n, row["state"], (w, k), method)
        scan = method == "scan" or (method == "policy" and k >= 1024 and 5 * k >= 4 * (w + 3))
        if (key not in remaining or row["sample"] != ("complete" if n == 1 else "held_out")
                or int(row["scanned_hubs"]) != 4 * scan or row["hubs"] != "4"
                or row["reads"] != "128"):
            raise ValueError(f"Unexpected or duplicate read case {row}")
        remaining.remove(key)
        timings[key] = positive_metrics(row, ("p50_us", "p99_us"))
        if timings[key][0] > timings[key][1]:
            raise ValueError(f"Inverted percentiles in {row}")
    if remaining:
        raise ValueError(f"Missing {len(remaining)} read cases")

    groups = {
        "dense": [(w, k) for w, k in CASES if w >= 2048 and k * 100 >= 85 * w],
        "sparse": [(w, k) for w, k in CASES if k * 10 <= w],
        "small": [(w, k) for w, k in CASES if w <= 18],
    }
    enable = True
    for label, cases in groups.items():
        for state in STATES:
            ratios = []
            for n in (2, 3, 4):
                ratios.append(tuple(median(
                    timings[n, state, c, "policy"][i] / timings[n, state, c, "index"][i]
                    for c in cases) for i in (0, 1)))
            decision = "—"
            if label == "dense":
                count = sum(p <= 0.95 and q <= 1.05 for p, q in ratios)
                enable &= count >= 2
                decision = f"{count}/3 pass"
            elif label == "sparse":
                count = sum(max(p, q) > 1.05 for p, q in ratios)
                enable &= count < 2
                decision = f"{count}/3 regress"
            values = " | ".join(f"{p:.3f} / {q:.3f}" for p, q in ratios)
            print(f"| {label} ({len(cases)}) | {state} | {values} | {decision} |")
    print("Enable policy" if enable else "Keep explicit reads")


def placement():
    configs = list(product(PATTERNS, (1, 2, 4), (7, 8)))
    remaining = set(product(configs, LAYOUTS, TRIALS))
    samples = {}
    for row in records("paired-placement.csv"):
        config = (row["pattern"], int(row["writers"]), int(row["lanes"]))
        key = (config, row["placement"], int(row["run"]))
        metrics = positive_metrics(row, ("commits_per_s", "commit_p99_us", "read_p99_us",
                                         "busiest_write_share"))
        if (key not in remaining or row["commits"] != "8192" or row["reads"] != "1024"
                or not 1 / config[2] - 0.000001 <= metrics[3] <= 1):
            raise ValueError(f"Unexpected or duplicate placement case {row}")
        remaining.remove(key)
        samples[key] = metrics
    if remaining:
        raise ValueError(f"Missing {len(remaining)} placement cases")

    winners = dict.fromkeys(LAYOUTS, 0)
    repeat = winners.copy()
    for config in configs:
        rates = {}
        for layout in LAYOUTS:
            trials = [samples[config, layout, n] for n in TRIALS]
            rate, write, read, share = map(median, zip(*trials))
            rates[layout] = rate
            if config[1] == 4:
                print(f"| {config[0]} | {config[2]} | {layout} | {rate:,.0f} | "
                      f"{write:.1f} | {read:.1f} | {share:.1%} |")
        for layout in LAYOUTS:
            others = [other for other in LAYOUTS if other != layout]
            winners[layout] += all(rates[layout] > rates[o] for o in others)
            repeat[layout] += all(samples[config, layout, n][0] > samples[config, o, n][0]
                                  for o in others for n in TRIALS)
    print("Highest median throughput", winners)
    print("Highest throughput in all three trials", repeat)


def controls():
    engines = ("DiagonalDB", "SQLite", "PostgreSQL")
    counts = (0, 82, 8192)
    configs = [(engines[0], layout, "index") for layout in LAYOUTS]
    configs.extend((engines[0], layout, "scan") for layout in ("diagonal", "by row"))
    configs.extend((name, "-", "indexed SQL") for name in engines[1:])
    remaining = set(product(TRIALS, counts, configs))
    samples = {}
    for row in records("paired-controls.csv"):
        config = row["engine"], row["placement"], row["query"]
        key = (int(row["run"]), int(row["differences"]), config)
        measurements = positive_metrics(row, ("read_p50_us", "read_p99_us", "commit_p50_us",
                                               "commit_p99_us", "bytes"))
        if (key not in remaining or row["hubs"] != "24" or row["peers"] != "8192"
                or measurements[0] > measurements[1] or measurements[2] > measurements[3]):
            raise ValueError(f"Unexpected or duplicate control case {row}")
        remaining.remove(key)
        samples[key] = measurements
    if remaining:
        raise ValueError(f"Missing {len(remaining)} control cases")
    for count in counts:
        for config in (configs[0], *configs[-2:]):
            trials = [samples[n, count, config] for n in TRIALS]
            r50, r99, w50, w99, size = map(median, zip(*trials))
            print(f"| {count:,} | {config[0]} | {r50:,.2f} | {r99:,.2f} | "
                  f"{w50:.2f} | {w99:.2f} | {size:,.0f} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check the published table rows")
    args = parser.parse_args()
    with redirect_stdout(io.StringIO()) as table:
        policy()
        placement()
        controls()
    if args.check:
        report = (DOCS / "paired-experiments.md").read_text(encoding="utf-8").splitlines()
        for line in table.getvalue().splitlines():
            if line.startswith("|") and report.count(line) != 1:
                raise ValueError(f"Expected one report row matching {line}")
        print("Checked all three paired experiments and the published tables.")
    else:
        print(table.getvalue(), end="")
