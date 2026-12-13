"""Run one paced comparison trial on an isolated local Docker host."""
import argparse
from collections import Counter
from contextlib import contextmanager
import csv
import gzip
import io
import json
from pathlib import Path
import re
import subprocess as sp
import tarfile
from tempfile import TemporaryDirectory
from shutil import copyfileobj
from time import perf_counter_ns
from threading import Timer

from calibrate import ENGINES, GRAPHS, metadata
from live import PYTHON
from preflight import ROOT, HERE, connect, docker, isolated, prepare
from workload import Case, trace


DATA = ROOT / "docs/data/agentbench-calibration/summary.json"
SEEDS = (41, 73, 107)
LIMIT = 4 * 60 * 60


def check(condition, message):
    if not condition:
        raise ValueError(message)


def make_inputs(case, dest):
    """Stream each half to disk, avoiding a list of the entire scored trace."""
    counts = Counter()
    half = 0
    with (dest / "before.tsv").open("x", encoding="ascii", newline="\n") as first, (
          dest / "after.tsv").open("x", encoding="ascii", newline="\n") as second:
        for row in trace(case):
            if row.group == "restart":
                half += 1
                continue
            counts["requests"] += 1
            counts["batches"] += int(row.group == "notification")
            counts["wakeups"] += int(bool(row.notice))
            line = f"{row.group}\t{row.command}\t{row.reply}\t{row.notice}\n"
            (second if half else first).write(line)
    check(half == 1, "one process restart required")
    return counts


@contextmanager
def sidecar(cid, path, config):
    worker = docker("run", "-d", "--network=container:" + cid, "--cpus=1", "--memory=1g",
                    "--memory-swap=1g", "-w", "/tmp/driver", PYTHON, "sleep", "infinity")
    check(re.fullmatch("[a-f0-9]{64}", worker), "invalid driver container ID")
    try:
        # Keep fixture transfer outside the measured interval.
        docker("cp", str(path.resolve()), worker + ":/tmp/driver/checks.tsv", timeout=600)
        script = io.BytesIO()
        with tarfile.open(fileobj=script, mode="w") as archive:
            for name in ("wire.py", "subscriber.py", "measured.py"):
                archive.add(HERE / name, arcname=name)
            config_bytes = json.dumps(config).encode("ascii")
            header = tarfile.TarInfo("config.json")
            header.size = len(config_bytes)
            archive.addfile(header, io.BytesIO(config_bytes))
        docker("exec", "-i", worker, "tar", "xf", "-", data=script.getvalue())
        yield worker
    finally:
        docker("rm", "-f", "-v", worker)


def resources(cid, engine):
    path = {"diagonal": "/tmp/db", "redis": "/tmp/appendonlydir"}.get(engine, "/tmp/cluster")
    probe = """set -eu
cat /sys/fs/cgroup/cpu.stat
echo "peak $(cat /sys/fs/cgroup/memory.peak)"
echo "disk $(du -sk "$1" | cut -f1)"
for p in /proc/[0-9]*/status; do
    awk '/^Name:/{name=$2} /^Pid:/{pid=$2} /^VmHWM:/{print "process_"pid"_"name,$2}' "$p" 2>/dev/null || true
done"""
    raw = docker("exec", cid, "sh", "-ec", probe, "probe", path)
    return {key: int(n) for key, n in (line.split() for line in raw.splitlines())}


def drive(worker, cid, engine, restart_ns):
    """Collect cgroup counters at client-controlled boundaries."""
    cmd = ["docker", "exec", "-i", worker, "python3", "-uB", "measured.py"]
    info = {}
    with sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, text=True, encoding="ascii") as child:
        timer = Timer(LIMIT, child.kill)
        timer.start()
        try:
            for line in child.stdout:
                event = line.strip()
                if event == "SNAPSHOT":
                    if restart_ns is not None:
                        info["recovery_ns"] = perf_counter_ns() - restart_ns
                elif event in ("START", "STOP"):
                    info[event] = resources(cid, engine)
                    child.stdin.write("OK\n")
                    child.stdin.flush()
                else:
                    info.update(json.loads(event))
            check(child.wait(timeout=10) == 0, "client failed")
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()
    info["server_cpu_ns"] = (info["STOP"]["usage_usec"] - info["START"]["usage_usec"]) * 1000
    return info


def phase(cid, engine, folder, inputs, config, first):
    # Stage a fresh client after each restart. Recovery includes host startup,
    # client staging, handshake and the complete journal read before snapshot.
    restart = None
    if not first:
        restart = perf_counter_ns()
        docker("start", cid)
    config["sha"] = connect(engine, cid, first, loopback=True)
    name = "before" if first else "after"
    with sidecar(cid, inputs / f"{name}.tsv", config) as worker:
        result = drive(worker, cid, engine, restart)
        config["cursors"] = result.pop("cursors")
        sample = folder / f"{name}.csv"
        docker("cp", worker + ":/tmp/driver/samples.csv", str(sample.resolve()))
        with sample.open("rb") as src, gzip.open(str(sample) + ".gz", "wb") as out:
            copyfileobj(src, out)
        sample.unlink()
    return result


def percentile(values, pct):
    check(values, "empty sample")
    return sorted(values)[(len(values) * pct + 99) // 100 - 1]


def summarize(folder, parts, expected, tasks, rate):
    check(sum((Counter(p["counts"]) for p in parts), Counter()) == expected, "reply totals")
    check(sum(p["tasks"] for p in parts) == tasks, "task count")
    check("recovery_ns" in parts[1], "recovery not recorded")
    elapsed = sum(p["active_ns"] for p in parts)
    check(all(p["server_cpu_ns"] > 0 and p["client_cpu_ns"] > 0 for p in parts),
          "missing CPU measurements")
    cpu = sum(p["server_cpu_ns"] + p["client_cpu_ns"] for p in parts)
    metrics = {key: [] for key in ("visible", "notification", "query")}
    for label, part in zip(("before", "after"), parts):
        counts = Counter()
        with gzip.open(folder / f"{label}.csv.gz", "rt", encoding="ascii") as source:
            for row in csv.DictReader(source):
                key = row["metric"]
                check(key in ("lag", "visible", "notification", "submit", "query"), "unknown metric")
                check(0 <= int(row["offset_ns"]) <= part["active_ns"], "sample outside phase")
                check(0 <= int(row["duration_ns"]) <= part["active_ns"], "invalid duration")
                counts[key] += 1
                if key in metrics:
                    metrics[key].append(int(row["duration_ns"]))
        check(counts == part["samples"], f"raw sample count mismatch in {label}")
    check(len(metrics["notification"]) == expected["batches"], "missing live samples")
    check(len(metrics["visible"]) >= 2 * tasks, "missing visibility samples")
    check(len(metrics["query"]) == (tasks+99)//100, "missing queries")
    tps = tasks * 1e9 / elapsed
    return {
        "tasks_per_second": tps, "target": rate, "within_5_percent": abs(tps / rate - 1) <= 0.05,
        "commands_per_second": sum(sum(p["samples"].get(k, 0) for k in
            ("visible", "notification", "query", "submit")) for p in parts) * 1e9 / elapsed,
        "cpu_ns_per_task": cpu / tasks,
        "latency_ns": {key: {"n": len(values), **{f"p{q}": percentile(values, q)
                         for q in (50, 95, 99)}} for key, values in metrics.items()},
        "phases": parts,
    }


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="ascii")


def setup(engine, cid):
    if engine != "diagonal":
        prepare(engine, cid, loopback=True)
        return
    # Compile outside the measured cgroup. Copy the executable only.
    with isolated(engine) as build, TemporaryDirectory() as work:
        prepare(engine, build)
        relative = "target/release/examples/agentbench"
        binary = str(Path(work) / "agentbench")
        docker("cp", build + ":/tmp/bench/" + relative, binary)
        docker("exec", cid, "mkdir", "-p", "target/release/examples")
        docker("cp", binary, cid + ":/tmp/bench/" + relative)
        docker("exec", cid, "chmod", "755", relative)


def trial(folder, case, engine, rate, inputs, expected, environment, smoke):
    dest = folder / engine
    dest.mkdir(exist_ok=False)
    parameters = dict(environment=environment, case=vars(case), engine=engine,
                      rate=rate, smoke=smoke, expected=dict(expected))
    save(dest / "trial.json", parameters)
    config = {"engine": engine, "rate": rate, "cursors": {},
              "offline": [f"a{i:05d}" for i in range(case.agents * case.offline_pct // 100)]}
    print(f"{engine} starting at {rate} tasks/s", flush=True)
    try:
        with isolated(engine) as cid:
            setup(engine, cid)
            first = phase(cid, engine, dest, inputs, config, True)
            docker("kill", "-s", "KILL", cid)
            second = phase(cid, engine, dest, inputs, config, False)
        result = summarize(dest, [first, second], expected, case.tasks, rate)
        save(dest / "result.json", result)
    except Exception as exc:
        save(dest / "failure.json", {"error": str(exc)[:600]})
        raise
    print(f"{engine} verified {case.tasks} tasks, {expected['requests']} replies "
          f"and {expected['batches']} live batches", flush=True)
    return result


def comparison(results, order, rate, smoke):
    rates = [results[name]["tasks_per_second"] for name in ENGINES]
    eligible = (not smoke and all(results[name]["within_5_percent"] for name in ENGINES)
                and max(rates) <= 1.05 * min(rates))
    return {"order": list(order), "matched_rates": eligible, "target": rate, "smoke": smoke}


def verify(directory):
    """Recompute all metrics and rate eligibility from the saved evidence."""
    meta = json.loads((directory / "comparison.json").read_text())
    calibration = json.loads(DATA.read_text(encoding="ascii"))
    results = {}
    common = None
    for engine in meta["order"]:
        folder = directory / engine
        params = json.loads((folder / "trial.json").read_text())
        check(params.pop("engine") == engine, "unexpected engine")
        if common is None:
            common = params
        check(params == common, "unmatched trial inputs")
        case = Case(**params["case"])
        check(params["rate"] == calibration[case.topology]["tasks_per_second"], "wrong target")
        stored = json.loads((folder / "result.json").read_text())
        actual = summarize(folder, stored["phases"], Counter(params["expected"]),
                           case.tasks, params["rate"])
        check(stored == actual, "summary does not match raw samples")
        results[engine] = actual
    check(len(results) == 4 and set(results) == {*ENGINES, "scan"}, "missing implementation")
    index = SEEDS.index(case.seed)
    order = ENGINES[index:] + ENGINES[:index] + ("scan",)
    check(meta == comparison(results, order, params["rate"], params["smoke"]), "rate decision")
    print("Verified raw samples and matched-rate decision.")


def compare(directory, graph, seed, smoke):
    current = metadata()
    calibration = json.loads(DATA.read_text(encoding="ascii"))[graph]
    if not smoke:
        for key in ("images", "limits", "cpu", "docker"):
            check(current[key] == calibration["environment"][key],
                  f"calibration environment differs in {key}")
    rate = calibration["tasks_per_second"]
    case = Case(100, 400 if smoke else 100_000, 1000, 5, graph, seed)
    start = SEEDS.index(seed)
    order = ENGINES[start:] + ENGINES[:start] + ("scan",)
    directory.mkdir(parents=True, exist_ok=False)
    with TemporaryDirectory(dir=directory) as tmp:
        inputs = Path(tmp)
        expected = make_inputs(case, inputs)
        results = {engine: trial(directory, case, engine, rate, inputs, expected, current, smoke)
                   for engine in order}
    meta = comparison(results, order, rate, smoke)
    save(directory / "comparison.json", meta)
    verify(directory)
    print("Smoke checks complete" if smoke else f"Matched rates: {meta['matched_rates']}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--graph", choices=GRAPHS, default="ring")
    parser.add_argument("--seed", type=int, choices=SEEDS, default=SEEDS[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--smoke", action="store_true", help="400 tasks, never scored")
    mode.add_argument("--full", action="store_true", help="100,000 tasks per engine")
    mode.add_argument("--verify", action="store_true", help="read existing results offline")
    args = parser.parse_args()
    if args.verify:
        verify(args.directory.resolve())
    else:
        compare(args.directory.resolve(), args.graph, args.seed, args.smoke)
