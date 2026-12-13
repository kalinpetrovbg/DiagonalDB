"""Calibrate the first AgentBench cell on three fresh, synchronous stores."""
import argparse
import csv
from dataclasses import asdict
import hashlib
import json
from pathlib import Path
import subprocess as sp

from live import PYTHON, run_client
from preflight import ROOT, docker, isolated, prepare
from workload import Case, trace


ENGINES = ("diagonal", "postgres", "redis")
GRAPHS = ("ring", "uniform", "hub")
PREFIX = 10_000


def fixture(graph):
    case = Case(100, 100_000, 1000, 5, graph, 13)
    rows = list(trace(case, prefix=PREFIX))
    checksum = hashlib.sha256()
    for r in rows:
        checksum.update(f"{r.group}\t{r.command}\t{r.reply}\t{r.notice}\n".encode("ascii"))
    return rows, {
        "case": asdict(case), "prefix": PREFIX, "sha256": checksum.hexdigest(),
        "counts": {"requests": len(rows), "batches": sum(r.group == "notification" for r in rows),
                   "wakeups": sum(bool(r.notice) for r in rows)},
        "journal": max(int(r.command.split()[2]) for r in rows if r.group == "journal"),
    }


def offered_rate(elapsed):
    if set(elapsed) != set(ENGINES) or min(elapsed.values()) <= 0:
        raise ValueError("three complete runs required")
    return max(1, PREFIX * 800_000_000 // max(elapsed.values()))


def metadata():
    def git(*args):
        return sp.check_output(["git", *args], cwd=ROOT, text=True).strip()

    if git("status", "--porcelain", "--", "crates", "Cargo.*"):
        raise ValueError("commit the benchmark sources before calibration")
    images = ("rust:1-slim", "postgres:17", "redis:7.4-alpine", PYTHON)
    return {
        "git": git("rev-parse", "HEAD"),
        "images": {img: docker("image", "inspect", img, "--format", "{{.Id}}") for img in images},
        "docker": docker("info", "--format",
                         "{{.ServerVersion}} {{.KernelVersion}} {{.Architecture}} {{.NCPU}} {{.MemTotal}}"),
        "cpu": docker("run", "--rm", "--network=none", PYTHON, "sh", "-c",
                      "grep -m1 'model name' /proc/cpuinfo | cut -d: -f2"),
        "limits": {"engine": "2 CPUs, 2 GiB", "client": "1 CPU, 1 GiB"},
    }


def calibrate(directory, graph, meta):
    rows, details = fixture(graph)
    details["environment"] = meta
    details["elapsed_ns"] = {}
    out = directory / graph
    out.mkdir(parents=True, exist_ok=False)
    for engine in ENGINES:
        print(f"{graph} {engine} starting", flush=True)
        config = {"engine": engine, "cursors": {}, "calibration": True,
                  "offline": [f"a{i:05d}" for i in range(5)]}
        with isolated(engine) as cid:
            prepare(engine, cid, loopback=True)
            result = run_client(engine, cid, config, rows, first=True, timeout=1800)
        if result["counts"] != details["counts"] or len(result["cursors"]) != 100:
            raise RuntimeError(f"{engine} trace mismatch")
        times = result["ns"]
        if len(times) != PREFIX or min(times) <= 0:
            raise RuntimeError(f"{engine} incomplete calibration")
        details["elapsed_ns"][engine] = sum(times)
        with (out / (engine + ".csv")).open("x", encoding="ascii", newline="") as stream:
            writer = csv.writer(stream, lineterminator="\n")
            writer.writerow(["task_ns"])
            writer.writerows((n,) for n in times)
        print(f"{engine} verified {len(rows)} replies in total, "
              f"{sum(times)/1e9:.3f} active seconds", flush=True)
    details["tasks_per_second"] = offered_rate(details["elapsed_ns"])
    (out / "summary.json").write_text(json.dumps(details, indent=2) + "\n", encoding="ascii")
    print(f"{graph} offer {details['tasks_per_second']} tasks/s", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--graphs", nargs="+", choices=GRAPHS, default=GRAPHS)
    args = parser.parse_args()
    environment = metadata()
    for topology in args.graphs:
        calibrate(args.directory, topology, environment)
