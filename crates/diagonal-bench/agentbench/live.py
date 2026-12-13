"""Verify live wakeups, replay and consumer recovery without measuring latency."""
import argparse
from collections import Counter
import io
import json
import tarfile

from preflight import HERE, ENGINES, connect, docker, isolated, prepare
from workload import Case, trace


PYTHON = "ghcr.io/astral-sh/uv:python3.14-bookworm-slim"


def bundle(config, checks):
    """Provide an isolated client with just its code and one bounded fixture."""
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w") as archive:
        def add(name, data):
            description = tarfile.TarInfo(name)
            description.size = len(data)
            archive.addfile(description, io.BytesIO(data))

        for filename in ("wire.py", "subscriber.py"):
            add(filename, (HERE / filename).read_bytes())
        add("config.json", json.dumps(config).encode("ascii"))
        add("checks.tsv", "".join(f"{r.group}\t{r.command}\t{r.reply}\t{r.notice}\n"
                                   for r in checks).encode("ascii"))
    return out.getvalue()


def run_client(engine, cid, config, checks, first, timeout=300):
    config["sha"] = connect(engine, cid, first, loopback=True)
    raw = docker("run", "--rm", "-i", "--network=container:" + cid, "--cpus=1",
                 "--memory=1g", "--memory-swap=1g", "-w", "/tmp/driver", PYTHON,
                 "sh", "-ec", "tar xf - && python3 -B subscriber.py",
                 data=bundle(config, checks), timeout=timeout)
    return json.loads(raw)


def phase(engine, cid, config, checks, first):
    result = run_client(engine, cid, config, checks, first)
    config["cursors"] = result["cursors"]
    return result["counts"]


def verify(case, engines):
    checks = list(trace(case))
    cut, = (i for i, row in enumerate(checks) if row.group == "restart")
    expected = Counter(requests=len(checks)-1, batches=sum(r.group == "notification" for r in checks),
                       wakeups=sum(bool(r.notice) for r in checks))
    print(case, dict(expected), flush=True)
    for engine in engines:
        config = {"engine": engine, "cursors": {},
                  "offline": [f"a{i:05d}" for i in range(case.agents * case.offline_pct // 100)]}
        with isolated(engine) as cid:
            prepare(engine, cid, loopback=True)
            result = Counter(phase(engine, cid, config, checks[:cut], first=True))
            docker("kill", "-s", "KILL", cid)
            docker("start", cid)
            result.update(phase(engine, cid, config, checks[cut+1:], first=False))
            if result != expected or len(config["cursors"]) != case.agents:
                raise AssertionError((engine, result, expected))
        print(f"{engine} verified both phases and every wakeup", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engines", nargs="+", choices=ENGINES, default=ENGINES)
    parser.add_argument("--topology", choices=("ring", "uniform", "hub"), default="hub")
    args = parser.parse_args()
    verify(Case(topology=args.topology), args.engines)
