"""PostgreSQL control for src/paired.rs. Requires Docker and Python 3.10+."""

import argparse
import subprocess
import sys
from contextlib import contextmanager


# pgbench sends one prepared statement per transaction over a local socket.
# The same query text is used for the untimed checks and the timed reads.
READ = """
SELECT b AS peer, ab, ba FROM pairs WHERE a = {site} AND ab <> ba
UNION ALL
SELECT a AS peer, ba, ab FROM pairs WHERE b = {site} AND ab <> ba
ORDER BY peer;
"""
SITE = "('h' || lpad(:h::text, 3, '0'))"


@contextmanager
def temporary_server():
    """Create a private cluster with no network, published ports or host data."""
    container = subprocess.check_output([
        "docker", "run", "--rm", "--detach", "--network", "none", "--user", "postgres",
        "-e", "PGHOST=/tmp", "-e", "PGDATABASE=postgres", "postgres:17", "sleep", "infinity",
    ], text=True).strip()

    def run(*command, script=""):
        return subprocess.check_output(
            ["docker", "exec", "-i", container, *command], input=script.encode()
        ).decode().strip()

    try:
        run("initdb", "-D", "/tmp/cluster", "--no-locale", "-E", "UTF8",
            "--auth-local=trust", "--auth-host=reject")
        run("pg_ctl", "-D", "/tmp/cluster", "-l", "/tmp/server.log", "-w", "-o",
            "-c listen_addresses='' -k /tmp -c synchronous_commit=off", "start")
        yield run
    finally:
        subprocess.run(["docker", "rm", "-f", "-v", container], check=True,
                       stdout=subprocess.DEVNULL)


def latency(run, n, script):
    # pgbench's transaction log has one row per sample, latency in µs in column 3.
    command = (f'cd "$(mktemp -d)" && pgbench -n -t {n} -M prepared -D i=-1 '
               '-l --log-prefix=sample -f - postgres >/dev/null && cat sample.*')
    log = run("sh", "-ec", command, script=script)
    times = sorted(int(line.split()[2]) for line in log.splitlines())
    if len(times) != n:
        raise ValueError(f"Expected {n} transactions, received {len(times)}")
    return (times[int(p * (n - 1) + 0.5)] for p in (0.50, 0.99))


def measure(run, hubs, peers, every):
    def sql(script):
        return run("psql", "-XqAt", "-F", ",", "-v", "ON_ERROR_STOP=1", script=script)

    mismatch = f"(j % {every} = 0)::int" if every else "0"
    sql(f"""
        SET synchronous_commit = on;
        CREATE TABLE pairs (
            a text NOT NULL, b text NOT NULL,
            ab bigint NOT NULL, ba bigint NOT NULL,
            PRIMARY KEY (a, b), CHECK (a < b)
        );
        CREATE INDEX by_a ON pairs(a, b) INCLUDE (ab, ba) WHERE ab <> ba;
        CREATE INDEX by_b ON pairs(b, a) INCLUDE (ba, ab) WHERE ab <> ba;
        INSERT INTO pairs
        SELECT 'h' || lpad(i::text, 3, '0'), 'p' || lpad(j::text, 5, '0'), 0, {mismatch}
        FROM generate_series(0, {hubs - 1}) i CROSS JOIN generate_series(0, {peers - 1}) j;
        VACUUM (FREEZE, ANALYZE) pairs;
    """)
    size = int(sql("SELECT pg_total_relation_size('pairs');"))
    # Inspect the parameterized query without forcing a particular index.
    # With all pairs differing, PostgreSQL can prefer the primary key.
    plan = sql("EXPLAIN (COSTS OFF, GENERIC_PLAN) " + READ.format(site=SITE.replace(":h", "$1")))
    print(plan, file=sys.stderr)
    if "Seq Scan" in plan or sum(plan.count(i) for i in ("by_a", "by_b", "pairs_pkey")) < 2:
        raise ValueError("Expected indexed reads in both directions")

    names = [f"h{i:03}" for i in range(hubs)]
    differences = [f"p{j:05},0,1" for j in range(peers) if every and j % every == 0]
    checks = []
    expected = []
    for name in names + ["p00000"]:
        checks.append(f"SELECT '{name}';" + READ.format(site=f"'{name}'"))
        expected.append(name)
        if name != "p00000":
            expected.extend(differences)
        elif every:
            expected.extend(f"{hub},1,0" for hub in names)

    def verify():
        if sql("\n".join(checks)).splitlines() != expected:
            raise ValueError("Unexpected peer order or statement values")

    verify()
    r50, r99 = latency(run, hubs * 16, rf"""
\set i :i + 1
\set h :i % {hubs}
{READ.format(site=SITE)}
""")
    # Change one statement, then restore it. Stride and order match paired.rs.
    value = (f"CASE WHEN :j % {every} = 0 THEN :i % 2 ELSE 1 - :i % 2 END"
             if every else "1 - :i % 2")
    w50, w99 = latency(run, hubs * 128, rf"""
\set i :i + 1
\set h (:i / 2) % {hubs}
\set j (:i / {2 * hubs}) * 31 % {peers}
\set v {value}
UPDATE pairs SET ba = :v
WHERE a = {SITE} AND b = ('p' || lpad(:j::text, 5, '0')) AND ba <> :v;
""")
    verify()
    if int(sql("SELECT n_tup_upd FROM pg_stat_user_tables WHERE relname = 'pairs';")) != hubs * 128:
        raise ValueError("Expected one changed row per commit")
    sql("DROP TABLE pairs;")
    print(f"| {len(differences)} | {r50:.2f} | {r99:.2f} | {w50:.2f} | {w99:.2f} | {size} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    count, width = (8, 2048) if args.quick else (24, 8192)
    with temporary_server() as execute:
        if execute("psql", "-XqAtc", "SHOW synchronous_commit") != "off":
            raise RuntimeError("Unexpected commit settings")
        print(execute("postgres", "--version"), f"{count} rows, {width} peers, synchronous_commit off")
        print("| differences/row | read p50 us | read p99 us | write p50 us | write p99 us | bytes |")
        print("|---:|---:|---:|---:|---:|---:|")
        for step in (0, 100, 1):
            measure(execute, count, width, step)
