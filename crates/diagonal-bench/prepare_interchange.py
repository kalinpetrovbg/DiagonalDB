"""Reproduce the de-identified one-hour EIA-930 interchange sample (Python 3)."""

import argparse
import csv
import json
import sys
import urllib.request
from pathlib import Path

PERIOD = "2024-01-17T14"
URL = (
    "https://api.eia.gov/v2/electricity/rto/interchange-data/data/"
    "?api_key=DEMO_KEY&frequency=hourly&data%5B0%5D=value"
    f"&start={PERIOD}&end={PERIOD}&length=5000"
)
SAMPLE = Path(__file__).parent / "data" / "interchange.csv"


def normalize(response):
    rows = response["data"]
    if (response["frequency"] != "hourly" or not rows
            or int(response["total"]) != len(rows)):
        raise ValueError("Expected one complete page of hourly reports")
    pairs = {}
    sites = set()
    for row in rows:
        a, b = row["fromba"], row["toba"]
        if not a or not b or a == b or (a, b) in pairs:
            raise ValueError("Expected a single statement per distinct directed pair")
        if row["period"] != PERIOD or row["value-units"] != "megawatthours":
            raise ValueError("Unexpected period or unit")
        # EIA reports positive outflows and negative inflows. Orient both
        # statements from the smaller site code to the larger one. Preserve
        # the sign so reversing the physical direction remains detectable.
        value = int(str(row["value"]))
        pairs[a, b] = value if a < b else -value
        sites.update((a, b))

    labels = {site: f"P{i:03}" for i, site in enumerate(sorted(sites), 1)}
    yield ["reporter", "peer", "mwh"]
    for (a, b), value in sorted(pairs.items()):
        yield [labels[a], labels[b], str(value)]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="Use a saved EIA API response offline")
    parser.add_argument("--check", action="store_true", help="Compare with the packaged sample")
    args = parser.parse_args()
    if args.source:
        raw = args.source.read_bytes()
    else:
        with urllib.request.urlopen(URL, timeout=30) as r:
            raw = r.read()
    rows = list(normalize(json.loads(raw)["response"]))
    if args.check:
        with SAMPLE.open(encoding="utf-8", newline="") as stream:
            if list(csv.reader(stream)) != rows:
                raise SystemExit("Data differs from the packaged sample. Check source revisions.")
        print(f"Verified {len(rows) - 1} directed reports for {PERIOD}.")
    else:
        csv.writer(sys.stdout, lineterminator="\n").writerows(rows)
