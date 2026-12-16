"""P03 full-size AgentBench diagnostic on a newly calibrated host.

The original AgentBench scoring protocol and committed calibration remain
unchanged. This entry point collects hosted-runner evidence, never a release
score. The host may vary between cells, but calibration and all four engines
of each cell run sequentially on that cell's host.
"""
import argparse
import csv
import json
from pathlib import Path

import calibrate
import score


def verify_calibration(root, graph):
    source = root / "calibration" / graph
    details = json.loads((source / "summary.json").read_text())
    for engine in calibrate.ENGINES:
        with (source / (engine + ".csv")).open(newline="", encoding="ascii") as f:
            times = [int(row["task_ns"]) for row in csv.DictReader(f)]
        if len(times) != calibrate.PREFIX or min(times) <= 0:
            raise ValueError(f"{engine}: incomplete calibration samples")
        if sum(times) != details["elapsed_ns"][engine]:
            raise ValueError(f"{engine}: calibration sum mismatch")
    if calibrate.offered_rate(details["elapsed_ns"]) != details["tasks_per_second"]:
        raise ValueError("calibration rate mismatch")
    return details


def configure(root, graph):
    details = verify_calibration(root, graph)
    # Pass a per-run calibration to the existing runner in this process only.
    # score.compare still enforces the CPU, Docker, image and limit checks.
    score.DATA = root / "calibration.json"
    payload = {graph: details}
    if score.DATA.exists():
        if json.loads(score.DATA.read_text()) != payload:
            raise ValueError("calibration provenance mismatch")
    else:
        score.save(score.DATA, payload)
    return details


def run(root, graph, seed):
    root.mkdir(parents=True, exist_ok=False)
    score.save(root / "diagnostic.json", {
        "scope": "hosted-runner diagnostic, not eligible for release scoring",
        "graph": graph, "seed": seed, "agents": 100,
        "tasks_per_engine": 100000, "final_conflict_basis_points": 1000,
        "offline_pct": 5, "engines": [*score.ENGINES, "scan"],
        "controlled_decision_gate": False,
    })
    calibrate.calibrate(root / "calibration", graph, calibrate.metadata())
    details = configure(root, graph)
    print(f"DIAGNOSTIC {graph}/{seed}: {details['tasks_per_second']} offered tasks/s",
          flush=True)
    score.compare(root / "trial", graph, seed, smoke=False)
    report = json.loads((root / "trial" / "comparison.json").read_text())
    summaries = {}
    for engine in report["order"]:
        result = json.loads((root / "trial" / engine / "result.json").read_text())
        summaries[engine] = {key: result[key] for key in (
            "tasks_per_second", "target", "within_5_percent",
            "commands_per_second", "cpu_ns_per_task", "latency_ns",
        )}
    score.save(root / "hosted-summary.json", {
        "scope": "diagnostic only", "release_score_eligible": False,
        "graph": graph, "seed": seed, "rate_check": report,
        "engines": summaries,
    })
    print(json.dumps(json.loads((root / "hosted-summary.json").read_text())),
          flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--graph", choices=score.GRAPHS, required=True)
    parser.add_argument("--seed", type=int, choices=score.SEEDS, required=True)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    root = args.destination.resolve()
    if args.verify:
        marker = json.loads((root / "diagnostic.json").read_text())
        if (marker["graph"], marker["seed"]) != (args.graph, args.seed):
            raise ValueError("diagnostic cell mismatch")
        configure(root, args.graph)
        score.verify(root / "trial")
    else:
        run(root, args.graph, args.seed)
