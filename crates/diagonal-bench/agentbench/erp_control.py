"""Run the same five-role sandbox assertions on the indexed PostgreSQL control."""
from contextlib import contextmanager
import re
import subprocess as sp
import sys
from threading import Timer
from time import perf_counter_ns

from preflight import ROOT, connect, docker, isolated, prepare

sys.path.insert(0, str(ROOT / "drivers"))
from erp import ServerError, check, open_work, resolve_work
from diagonal_agents import FIELDS, validate


def request(execute, actor, op, **a):
    validate(op, a)
    if op == "register":
        command = f"REGISTER {actor}"
    elif op == "watch":
        command = f"WATCH {actor} {a['after']}"
    elif op == "diagonal":
        command = f"READ {actor}"
    elif op == "contract":
        command = f"GET {actor} {a['id']}"
    else:
        command = f"EDIT {actor} {a['key']} {op.upper()} {a['id']}"
        if op == "expect":
            command += f" {a['executor']} {a['expected']} {a.get('deadline', '-')} exact-v1"
        elif op == "report":
            command += f" {a['outcome']}"
        elif op == "correct":
            command += f" {a['version']} {a['outcome']}"
        elif op != "withdraw":
            raise ValueError(op)
    answer = execute(command)
    if op == "expect" and "deadline" in a:
        check(execute("TICK 1") == "OK", "deadline failed")
    header, *rows = answer.split("|")
    if header.startswith("ERR "):
        raise ServerError(header.split()[1])
    check(header.startswith("OK "), answer)
    names = ["event", *FIELDS] if op == "watch" else FIELDS
    return dict(revision=header.split()[1], peers=int(header.split()[2]) if op == "diagonal" else 0,
                rows=[dict(zip(names, row.split(), strict=True)) for row in rows])


@contextmanager
def session(cid, first):
    args, template = connect("postgres", cid, first, loopback=False)
    with sp.Popen(["docker", *args], stdin=sp.PIPE, stdout=sp.PIPE, text=True) as p:
        def execute(line):
            check(re.fullmatch(r"[a-zA-Z0-9: ._-]+", line), "invalid fixture")
            p.stdin.write(template.format(line) + "\n")
            p.stdin.flush()
            return p.stdout.readline().strip()

        timer = Timer(60, p.kill)
        timer.start()
        try:
            yield lambda *args, **kw: request(execute, *args, **kw)
        finally:
            p.stdin.close()
            try:
                p.wait(timeout=10)
            except sp.TimeoutExpired:
                p.kill()
                raise
            finally:
                timer.cancel()


def main():
    with isolated("postgres") as cid:
        prepare("postgres", cid)
        with session(cid, True) as call:
            start = perf_counter_ns()
            saved = open_work(call)
            opened = perf_counter_ns() - start
        docker("kill", "-s", "KILL", cid)
        docker("start", cid)
        with session(cid, False) as call:
            start = perf_counter_ns()
            final = resolve_work(call, saved)
            resolved = perf_counter_ns() - start
    print(f"PostgreSQL control, three exceptions at revision {saved[2]}, zero at {final}.")
    print(f"Open and inspect {opened/1e6:.2f} ms. Resolve and verify {resolved/1e6:.2f} ms.")


if __name__ == "__main__":
    main()
