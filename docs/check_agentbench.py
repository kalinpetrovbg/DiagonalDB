"""Check published AgentBench evidence against the saved runs and reference model."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sys


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT / "crates/diagonal-bench/agentbench"))

from count_logic import report
from workload import Case, trace


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read(path):
    return (HERE / path).read_text(encoding="utf-8")


def live_checks(guide):
    blocks = read("data/agentbench-live.txt").strip().split("\n\n")
    require(len(blocks) == 4 and blocks[0].startswith("Git "), "unexpected live log format")
    require(f"/commit/{blocks[0][4:]}" in guide, "live log and guide reference different builds")
    totals = Counter()
    engines = ["diagonal", "postgres", "redis", "scan"]
    for topology, block in zip(("hub", "ring", "uniform"), blocks[1:]):
        case = Case(topology=topology)
        rows = list(trace(case))
        cut, = (i for i, row in enumerate(rows) if row.group == "restart")
        counts = dict(requests=len(rows)-1, batches=sum(r.group == "notification" for r in rows),
                      wakeups=sum(bool(r.notice) for r in rows))
        expected = [f"{case} {counts}"]
        expected.extend(f"{engine} verified both phases and every wakeup" for engine in engines)
        require(block.splitlines() == expected, f"incomplete or inconsistent {topology} run")
        totals.update(counts)
        snapshots = [int(r.reply.split()[1]) for r in rows[cut+1:] if r.group == "snapshot"]
        before, final = snapshots[0], snapshots[-1]
        require(snapshots == [before] * case.agents + [final] * case.agents,
                f"inconsistent {topology} audit revisions")
        gaps = sum(r.group == "resync" for r in rows)
        table = (f"| {topology.title()} | {counts['requests']:,} | {counts['wakeups']:,} | "
                 f"{counts['batches']:,} | {before:,} | {final:,} | {gaps} |")
        require(table in guide, f"incorrect {topology} evidence table")
    return totals


def line_counts(guide):
    saved = json.loads(read("data/agentbench-code.json"))
    actual = json.loads(json.dumps(report()))
    require(saved == actual, "the archived ranges or source counts have changed")
    require(f"/commit/{saved['revision']}" in guide, "source revision differs from the count")
    portions, totals = saved["subtotals"], saved["totals"]
    for key, name in (("diagonal", "DiagonalDB"), ("postgres", "Indexed PostgreSQL"),
                      ("redis", "Redis")):
        reduction = 1 - totals["diagonal"] / totals[key]
        label = "Reference" if key == "diagonal" else f"{reduction:.1%}"
        table = (f"| {name} | {portions['shared']} | {portions[key]} | "
                 f"{totals[key]} | {label} |")
        require(table in guide, f"incorrect {name} source count table")
        require(reduction < 0.5, "revisit the documented target assessment")
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", required=True)
    parser.parse_args()
    guide = read("agentbench.md")
    evidence = live_checks(guide)
    counts = line_counts(guide)
    for name in ("README.md", "ROADMAP.md"):
        summary = " ".join((ROOT / name).read_text(encoding="utf-8").split())
        for key, word in (("requests", "replies"), ("wakeups", "wakeups"),
                          ("batches", "live recipient batches")):
            require(f"{evidence[key]:,} {word}" in summary, f"missing {key} total in {name}")
        for key, title in (("diagonal", "DiagonalDB"), ("postgres", "PostgreSQL"),
                           ("redis", "Redis")):
            require(re.search(rf"\b{counts[key]} (?:lines )?for (?:indexed )?{title}\b", summary),
                    f"missing {title} code count in {name}")
    print(f"Checked stored logs and reference traces for {evidence['requests']:,} replies, "
          f"{evidence['wakeups']:,} wakeups and {evidence['batches']:,} live batches "
          "per implementation, plus all pinned source counts.")


if __name__ == "__main__":
    main()
