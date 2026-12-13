"""Verify capacity run dimensions, timing bounds and the published tables."""

import argparse
import csv
from math import isfinite
from pathlib import Path

DOCS = Path(__file__).resolve().parent


def tables(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.DictReader(stream))
    if not rows:
        raise ValueError("Missing capacity trials")
    previous = 0
    for r in rows:
        if not all(isfinite(float(v)) and float(v) > 0 for v in r.values()):
            raise ValueError(f"Invalid value in {r}")
        reports = int(r["reports"])
        batches, updates = int(r["batches"]), int(r["updates"])
        if (reports % 1_000_000 or reports <= previous or batches * 1000 != reports
                or updates != 1024):
            raise ValueError(f"Unexpected workload {r}")
        previous = reports
        rss, peak = int(r["rss_kib"]), int(r["peak_kib"])
        # The two /proc readings are separate. The earlier RSS sample
        # can slightly exceed the later high-water counter.
        if int(r["min_bytes"]) != reports * 40 or int(r["min_bytes"]) > max(rss, peak) * 1024:
            raise ValueError(f"Invalid memory counters {r}")
        load, edit = float(r["load_us"]), float(r["edit_us"])
        batch, commit, read = (float(r[key + "_p99_us"]) for key in ("batch", "commit", "read"))
        if batch > load or max(commit, read) > edit:
            raise ValueError(f"Invalid latency {r}")
        disk = int(r["bytes"]) / 2**20
        reopen = float(r["reopen_us"]) / 1000
        yield (f"| {reports:,} | {reports * 1e6 / load:,.0f} | {batch/1000:.2f} | "
               f"{updates * 1e6 / edit:.1f} | {commit/1000:.2f} | {read:.1f} |")
        yield (f"| {reports:,} | {disk:,.1f} | {rss/1024:,.1f} | "
               f"{max(rss, peak)/1024:,.1f} | {reopen:,.1f} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    lines = list(tables(DOCS / "data/capacity.csv"))
    if parser.parse_args().check:
        report = (DOCS / "capacity.md").read_text(encoding="utf-8").splitlines()
        for line in lines:
            if report.count(line) != 1:
                raise ValueError(f"Expected one occurrence of {line}")
        print(f"Verified {len(lines) // 2} capacity trials and {len(lines)} table rows.")
    else:
        print(*lines, sep="\n")
