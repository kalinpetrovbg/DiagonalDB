"""Archive or verify the calibration inputs, task intervals and offered rates."""
import argparse
import csv
import gzip
import io
import json
from pathlib import Path
import sys


HERE = Path(__file__).resolve().parent
DATA = HERE / "data/agentbench-calibration"
sys.path.insert(0, str(HERE.parent / "crates/diagonal-bench/agentbench"))

from calibrate import ENGINES, GRAPHS, PREFIX, fixture, offered_rate


def require(condition, message):
    if not condition:
        raise ValueError(message)


def pack(directory):
    """Preserve the exact task order. Each column is one independent run."""
    archive = {}
    files = {}
    for graph in GRAPHS:
        root = directory / graph
        archive[graph] = json.loads((root / "summary.json").read_text(encoding="ascii"))
        columns = []
        for engine in ENGINES:
            with (root / f"{engine}.csv").open(encoding="ascii") as source:
                columns.append([int(r["task_ns"]) for r in csv.DictReader(source)])
        data = io.StringIO()
        writer = csv.writer(data, lineterminator="\n")
        writer.writerow(ENGINES)
        writer.writerows(zip(*columns, strict=True))
        files[graph] = gzip.compress(data.getvalue().encode("ascii"), mtime=0)
    DATA.mkdir(exist_ok=False)
    for graph, data in files.items():
        (DATA / f"{graph}.csv.gz").write_bytes(data)
    (DATA / "summary.json").write_text(json.dumps(archive, indent=2) + "\n", encoding="ascii")


def verify(check):
    archive = json.loads((DATA / "summary.json").read_text(encoding="ascii"))
    guide = (HERE / "agentbench.md").read_text(encoding="utf-8")
    require(set(archive) == set(GRAPHS), "missing calibration graph")
    for graph in GRAPHS:
        record = archive[graph]
        require(record["environment"] == archive["ring"]["environment"], "different environments")
        _, fields = fixture(graph)
        for key, value in fields.items():
            require(record[key] == value, f"{graph} {key} mismatch")
        with gzip.open(DATA / f"{graph}.csv.gz", "rt", encoding="ascii") as stream:
            rows = list(csv.DictReader(stream))
        require(len(rows) == PREFIX, "incomplete task intervals")
        elapsed = {}
        for engine in ENGINES:
            samples = [int(row[engine]) for row in rows]
            require(min(samples) > 0, "nonpositive sample")
            elapsed[engine] = sum(samples)
        require(record["elapsed_ns"] == elapsed, "inconsistent elapsed time")
        rate = offered_rate(elapsed)
        require(rate == record["tasks_per_second"], "inconsistent rate")
        seconds = " | ".join(f"{n / 1e9:.3f}" for n in elapsed.values())
        row = f"| {graph.title()} | {fields['counts']['requests']:,} | {seconds} | {rate} |"
        print(row)
        if check:
            require(row in guide, f"{graph} guide table is stale")
            require(record["environment"]["git"] in guide, "missing revision in guide")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--archive", type=Path)
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    if args.archive:
        pack(args.archive)
    verify(args.check)
