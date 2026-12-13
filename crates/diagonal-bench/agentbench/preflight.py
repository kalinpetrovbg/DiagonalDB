"""Untimed semantic checks in disposable, isolated containers. Run from HEAD."""
import argparse
from collections import Counter
from contextlib import contextmanager
import hashlib
from pathlib import Path
import re
import subprocess as sp
from threading import Timer
import time

from workload import Case, trace


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
ENGINES = ("diagonal", "postgres", "redis", "scan")
PSQL = ["psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-f", "-"]


def docker(*args, data=None, timeout=180):
    return sp.check_output(["docker", *args], input=data, timeout=timeout).decode().strip()


@contextmanager
def isolated(engine):
    args = {
        "diagonal": ["-w", "/tmp/bench", "rust:1-slim"],
        "postgres": ["--user", "postgres", "-e", "PGHOST=/tmp", "-e", "PGDATABASE=postgres",
                     "postgres:17"],
        "redis": ["--user", "redis", "redis:7.4-alpine"],
    }
    cid = docker("run", "-d", "--network=none", "--memory=2g", "--memory-swap=2g",
                 "--cpus=2", *args["postgres" if engine == "scan" else engine], "sleep", "infinity")
    if not re.fullmatch("[a-f0-9]{64}", cid):
        raise RuntimeError(f"Unexpected container ID {cid!r}")
    try:
        yield cid
    finally:
        docker("rm", "-f", "-v", cid)


def prepare(engine, cid, *, loopback=False):
    exe = ["exec", "-i", cid]
    if engine == "diagonal":
        source = sp.check_output(["git", "archive", "HEAD", "--", "crates", "Cargo.*",
                                  "LICENSE"], cwd=ROOT)
        docker(*exe, "tar", "xf", "-", data=source)
        docker(*exe, "cargo", "build", "--release", "--locked", "-p", "diagonal-bench",
               "--example", "agentbench", timeout=600)
    elif engine in ("postgres", "scan"):
        docker(*exe, "initdb", "-D", "/tmp/cluster", "--no-locale", "-E", "UTF8",
               "--auth-local=trust", "--auth-host=trust" if loopback else "--auth-host=reject")


def connect(engine, cid, first, *, loopback=False):
    exe = ["exec", "-i", cid]
    if engine == "diagonal":
        if loopback:
            docker("exec", "-d", cid, "target/release/examples/agentbench", "/tmp/db",
                   "--isolated-loopback")
            return ""
        return [*exe, "target/release/examples/agentbench", "/tmp/db"], "{}"
    if engine in ("postgres", "scan"):
        address = "127.0.0.1" if loopback else "''"
        docker(*exe, "pg_ctl", "-D", "/tmp/cluster", "-l", "/tmp/log", "-w", "-o",
               f"-c listen_addresses={address} -k /tmp -c synchronous_commit=on -c fsync=on",
               "start")
        if first:
            docker(*exe, *PSQL, "-v", f"indexed={engine == 'postgres'}",
                   data=(HERE / "postgres.sql").read_bytes())
        return "" if loopback else ([*exe, *PSQL], "SELECT ab('{}');")
    docker(*exe, "redis-server", "--bind", "127.0.0.1", "--dir", "/tmp",
           "--appendonly", "yes", "--appendfsync", "always", "--save", "",
           "--auto-aof-rewrite-percentage", "0", "--daemonize", "yes",
           "--logfile", "/tmp/redis.log")
    cli = [*exe, "redis-cli", "--raw"]
    for _ in range(60):
        if docker(*cli, "PING") == "PONG":
            break
        time.sleep(0.25)
    else:
        raise RuntimeError("Redis did not become ready")
    sha = docker(*cli, "-x", "SCRIPT", "LOAD", data=(HERE / "redis.lua").read_bytes())
    if not re.fullmatch("[a-f0-9]{40}", sha):
        raise RuntimeError(sha)
    return sha if loopback else (cli, 'EVALSHA ' + sha + ' 0 "{}"')


def compare(engine, cid, checks, first):
    args, template = connect(engine, cid, first)
    with sp.Popen(["docker", *args], stdin=sp.PIPE, stdout=sp.PIPE, text=True,
                  encoding="ascii") as pipe:
        timer = Timer(240, pipe.kill)
        timer.start()
        try:
            for index, item in checks:
                if item.group == "restart":
                    # Kill only our isolated server after reading its last reply.
                    # Keep its writable layer, journal and volumes for recovery.
                    docker("kill", "-s", "KILL", cid)
                    pipe.wait(timeout=20)
                    return True
                if not re.fullmatch(r"[a-zA-Z0-9: ._-]+", item.command):
                    raise ValueError(item.command)
                pipe.stdin.write(template.format(item.command) + "\n")
                pipe.stdin.flush()
                answer = pipe.stdout.readline().rstrip("\n")
                if answer != item.reply:
                    raise AssertionError(f"{engine} #{index} {item.command} returned "
                                         f"{answer[:300]!r}, expected {item.reply[:300]!r}")
            pipe.stdin.close()
            if pipe.wait(timeout=10):
                raise RuntimeError(f"{engine} client exited with {pipe.returncode}")
            return False
        finally:
            timer.cancel()
            if pipe.poll() is None:
                pipe.kill()


def verify(case, engines):
    checks = list(trace(case))
    digest = hashlib.sha256()
    for c in checks:
        digest.update(f"{c.group}\t{c.command}\t{c.reply}\n".encode("ascii"))
    print(case, digest.hexdigest(), flush=True)
    print(dict(Counter(c.group for c in checks)), flush=True)
    for engine in engines:
        with isolated(engine) as cid:
            prepare(engine, cid)
            rows = enumerate(checks, 1)
            if not compare(engine, cid, rows, True):
                raise AssertionError("missing restart checkpoint")
            docker("start", cid)
            if compare(engine, cid, rows, False):
                raise AssertionError("unexpected second restart")
        print(f"{engine} matched {len(checks)-1} replies across a process restart", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engines", nargs="+", choices=ENGINES, default=ENGINES)
    parser.add_argument("--topology", choices=("ring", "uniform", "hub"), default="hub")
    args = parser.parse_args()
    verify(Case(topology=args.topology), args.engines)
