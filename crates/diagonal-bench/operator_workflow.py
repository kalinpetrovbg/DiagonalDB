"""Replay the normalized EIA hour with a write followed by one complete operator read."""

import argparse
import csv
from contextlib import contextmanager
from pathlib import Path
import re
import subprocess as sp
import sys
import time
from threading import Timer

HERE = Path(__file__).resolve().parent
ENGINES = ("DiagonalDB", "PostgreSQL", "ClickHouse")

# The database represents one fixed hour. Each SQL row is an arrival.
PG_SCHEMA = """
CREATE TABLE reports (a text, b text, side smallint, mwh bigint, seq bigint);
CREATE INDEX ON reports (a,b,side,seq DESC);
CREATE INDEX ON reports (b,a,side,seq DESC)
"""
PG_LIST = """
WITH latest AS (
  SELECT DISTINCT ON (a,b,side) a,b,side,mwh
  FROM reports WHERE a='{site}' OR b='{site}'
  ORDER BY a,b,side,seq DESC
), pairs AS (
  SELECT a,b,max(mwh) FILTER (WHERE side=0) AS x,
             max(mwh) FILTER (WHERE side=1) AS y
  FROM latest GROUP BY a,b
)
SELECT CASE WHEN a='{site}' THEN b ELSE a END AS peer,
  coalesce(x::text,'NA'),coalesce(y::text,'NA')
FROM pairs WHERE x IS DISTINCT FROM y ORDER BY peer
"""
CH_SCHEMA = """
CREATE TABLE reports (a String, b String, side UInt8, mwh Int64, seq UInt64)
ENGINE=MergeTree ORDER BY (a,b,side,seq) SETTINGS fsync_after_insert=1
"""
CH_LIST = """
SELECT if(a='{site}',b,a) AS peer,x,y FROM (
  SELECT a,b,
    if(countIf(side=0)=0,'NA',toString(argMaxIf(mwh,seq,side=0))) AS x,
    if(countIf(side=1)=0,'NA',toString(argMaxIf(mwh,seq,side=1))) AS y
  FROM reports WHERE a='{site}' OR b='{site}' GROUP BY a,b
) WHERE x!=y ORDER BY peer FORMAT TabSeparated
"""
# Keep the client in the server's isolated network namespace. No host ports.
HTTP = """
import http.client, sys, time
for attempt in range(120):
    conn = http.client.HTTPConnection('127.0.0.1',8123,timeout=30)
    try:
        conn.request('GET','/ping')
        if conn.getresponse().read().strip() == b'Ok.':
            break
    except OSError:
        pass
    conn.close()
    time.sleep(.25)
else:
    raise RuntimeError('ClickHouse did not start')
for sql in sys.stdin:
    conn.request('POST','/?wait_end_of_query=1&async_insert=0',sql.encode())
    r = conn.getresponse()
    data = r.read().decode()
    if r.status != 200:
        raise RuntimeError(data)
    print(data, end='')
    print('END',flush=True)
"""


@contextmanager
def container(*args):
    cid = sp.check_output([
        "docker", "run", "--rm", "-d", "--network=none", "--memory=2g",
        "--memory-swap=2g", "--cpus=2", *args,
    ], text=True).strip()
    try:
        yield cid
    finally:
        sp.run(["docker", "stop", "-t", "3", cid], check=True, stdout=sp.DEVNULL)


@contextmanager
def client(engine, cmd):
    with sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, text=True, encoding="utf-8") as p:
        # Bound a stuck startup, missing delimiter or stalled replay.
        timer = Timer(180, p.kill)
        timer.start()

        def call(statement):
            line = " ".join(statement.split())
            suffix = ";\n\\echo END\n" if engine == "PostgreSQL" else "\n"
            p.stdin.write(line + suffix)
            p.stdin.flush()
            rows = []
            for row in p.stdout:
                if row == "END\n":
                    return rows
                rows.append(row.rstrip("\n"))
            raise RuntimeError(f"{engine} stopped during {line}")

        try:
            yield call
            p.stdin.close()
            if p.wait(timeout=10):
                raise RuntimeError(f"{engine} client exited with {p.returncode}")
        finally:
            timer.cancel()
            if p.poll() is None:
                p.kill()


@contextmanager
def server(engine):
    if engine == "DiagonalDB":
        with container("-w", "/tmp/bench", "rust:1-slim", "sleep", "infinity") as cid:
            exe = ["docker", "exec", "-i", cid]
            source = sp.check_output(["git", "archive", "HEAD", "--", "crates", "Cargo.*",
                                      "LICENSE"], cwd=HERE.parents[1])
            sp.run([*exe, "tar", "xf", "-"], input=source, check=True)
            sp.run([*exe, "cargo", "build", "--release", "--locked", "-p", "diagonal-bench"],
                   check=True)
            yield [*exe, "target/release/diagonal-bench", "operator-workflow"]
    elif engine == "PostgreSQL":
        with container("--user", "postgres", "-e", "PGHOST=/tmp", "-e", "PGDATABASE=postgres",
                       "postgres:17", "sleep", "infinity") as cid:
            exe = ["docker", "exec", "-i", cid]
            sp.check_call([*exe, "initdb", "-D", "/tmp/cluster", "--no-locale", "-E", "UTF8",
                           "--auth-local=trust", "--auth-host=reject"], stdout=sp.DEVNULL)
            sp.check_call([*exe, "pg_ctl", "-D", "/tmp/cluster", "-l", "/tmp/log", "-w", "-o",
                           "-c listen_addresses='' -k /tmp -c synchronous_commit=on -c fsync=on",
                           "start"], stdout=sp.DEVNULL)
            yield [*exe, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-F", "\t", "-f", "-"]
    else:
        with container("clickhouse/clickhouse-server:25.8.12-alpine") as cid:
            yield ["docker", "run", "--rm", "-i", "--network=container:" + cid,
                   "--entrypoint", "python3", "ghcr.io/astral-sh/uv:python3.14-bookworm-slim",
                   "-u", "-c", HTTP]


def scenario():
    """Only validated codes and integers from the local fixture enter SQL."""
    with (HERE / "data/interchange.csv").open(newline="", encoding="utf-8") as f:
        raw = [(r["reporter"], r["peer"], int(r["mwh"])) for r in csv.DictReader(f)]
    source = {(a, b): n for a, b, n in raw}
    sites = sorted({s for pair in source for s in pair})
    if (len(raw) != 340 or len(source) != 340 or len(sites) != 85
            or any(a == b for a, b in source)
            or not all(re.fullmatch("P[0-9]{3}", s) for s in sites)):
        raise ValueError("Unexpected EIA sample")
    matches = [r for r in raw if r[0] < r[1] and source.get((r[1], r[0])) == r[2]]
    late, correction, duplicate = matches[:3]
    arrivals = [(a, b, n + int((a, b, n) == correction))
                for a, b, n in raw if (a, b, n) != late]
    arrivals.extend([duplicate, late, correction])
    return sites, source, arrivals


def expected(current, sites, site):
    rows = []
    for peer in sites:
        x = current.get((min(site, peer), max(site, peer)), "NA")
        y = current.get((max(site, peer), min(site, peer)), "NA")
        if x != y:
            rows.append(f"{peer}\t{x}\t{y}")
    return rows


def check(actual, target, context):
    if actual != target:
        raise ValueError(f"{context} expected {target}, got {actual}")


def requests(engine, seq, reporter, peer, mwh):
    a, b = sorted([reporter, peer])
    side = int(reporter == b)
    if engine == "DiagonalDB":
        return f"put {a} {b} {side} {mwh}", f"list {reporter}"
    return (f"INSERT INTO reports VALUES ('{a}','{b}',{side},{mwh},{seq})",
            (PG_LIST if engine == "PostgreSQL" else CH_LIST).format(site=reporter))


def replay(engine, trial, call):
    sites, source, arrivals = scenario()
    if engine == "PostgreSQL":
        check(call(PG_SCHEMA), [], "create PostgreSQL schema")
    elif engine == "ClickHouse":
        check(call(CH_SCHEMA), [], "create ClickHouse schema")
    ping = "ping" if engine == "DiagonalDB" else "SELECT 1"
    check(call(ping), ["1"], "start")
    rows = []
    for i in range(31):
        start = time.perf_counter_ns()
        pong = call(ping)
        elapsed = time.perf_counter_ns() - start
        check(pong, ["1"], "ping")
        rows.append((engine, trial, "ping", i + 1, 0, elapsed, 1))
    current = {}
    for seq, (reporter, peer, mwh) in enumerate(arrivals, 1):
        start = time.perf_counter_ns()
        put, read = requests(engine, seq, reporter, peer, mwh)
        ack = call(put)
        written = time.perf_counter_ns()
        actual = call(read)
        end = time.perf_counter_ns()
        check(ack, [], "write")
        current[reporter, peer] = mwh
        check(actual, expected(current, sites, reporter), (engine, trial, seq, reporter))
        rows.append((engine, trial, "cycle", seq, written - start, end - start, len(actual)))
        if seq in (340, 342):
            count = 0
            for site in sites:
                _, query = requests(engine, seq, site, peer, mwh)
                observed = call(query)
                check(observed, expected(current, sites, site), (engine, trial, seq, site))
                count += len(observed)
            check(count, 148 if seq == 340 else 144, "endpoint counts")
    check(current, source, "final reports")
    size = {
        "DiagonalDB": "size",
        "PostgreSQL": "SELECT pg_total_relation_size('reports')",
        "ClickHouse": """SELECT sum(bytes_on_disk) FROM system.parts WHERE active
                         AND database=currentDatabase() AND table='reports'""",
    }[engine]
    size_bytes = int(call(size)[0])
    rows.append((engine, trial, "bytes", 0, 0, 0, size_bytes))
    if engine != "DiagonalDB":
        check(call("DROP TABLE reports" + (" SYNC" if engine == "ClickHouse" else "")),
              [], "clean up table")
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", choices=ENGINES)
    args = parser.parse_args()
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["engine", "trial", "kind", "seq", "write_ns", "total_ns", "result"])
    for engine in ([args.engine] if args.engine else ENGINES):
        with server(engine) as command:
            for trial in range(1, 4):
                print(engine, trial, file=sys.stderr, flush=True)
                with client(engine, command) as call:
                    rows = replay(engine, trial, call)
                writer.writerows(rows)
                sys.stdout.flush()
