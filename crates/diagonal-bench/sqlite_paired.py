"""SQLite control for the integer workload in src/paired.rs. Standard library only."""

import argparse
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path
from time import perf_counter_ns

# All pairs in this benchmark have two integer statements. Canonicalize the
# names at write time. Either side can query its differences by peer name.
SCHEMA = """
CREATE TABLE pairs (
    a TEXT NOT NULL, b TEXT NOT NULL,
    ab INTEGER NOT NULL, ba INTEGER NOT NULL,
    PRIMARY KEY (a, b), CHECK (a < b)
) WITHOUT ROWID;
CREATE INDEX by_a ON pairs(a, b, ab, ba) WHERE ab <> ba;
CREATE INDEX by_b ON pairs(b, a, ba, ab) WHERE ab <> ba;
"""
READ = """
SELECT b AS peer, ab, ba FROM pairs WHERE a = ?1 AND ab <> ba
UNION ALL
SELECT a AS peer, ba, ab FROM pairs WHERE b = ?1 AND ab <> ba
ORDER BY peer
"""


def connect(path):
    db = sqlite3.connect(path, isolation_level=None)
    if db.execute("PRAGMA journal_mode=WAL").fetchone()[0] != "wal":
        raise RuntimeError("SQLite WAL mode unavailable")
    db.execute("PRAGMA synchronous=NORMAL")
    db.execute("PRAGMA wal_autocheckpoint=0")
    db.execute("PRAGMA cache_size=-65536")
    return db


def latency(n, f):
    samples = []
    for i in range(n):
        start = perf_counter_ns()
        f(i)
        samples.append((perf_counter_ns() - start) / 1000)
    samples.sort()
    return (samples[int(p * (n - 1) + 0.5)] for p in (0.50, 0.99))


def measure(path, hubs, peers, every):
    def mismatch(j):
        return every != 0 and j % every == 0

    with closing(connect(path)) as db:
        db.executescript(SCHEMA)
        for hub in hubs:
            db.execute("BEGIN")
            db.executemany("INSERT INTO pairs VALUES (?, ?, 0, ?)",
                           ((hub, p, int(mismatch(j))) for j, p in enumerate(peers)))
            db.execute("COMMIT")
    size = path.stat().st_size
    with closing(connect(path)) as db:
        plan = list(db.execute("EXPLAIN QUERY PLAN " + READ, (hubs[0],)))
        if not all(any(idx in step[3] for step in plan) for idx in ("by_a", "by_b")):
            raise RuntimeError(f"Expected both partial indexes in {plan}")

        def read(name):
            return db.execute(READ, (name,)).fetchall()

        def toggle(i):
            hub = hubs[(i // 2) % len(hubs)]
            j = (i // (2 * len(hubs))) * 31 % len(peers)
            value = int(mismatch(j) ^ (i % 2 == 0))
            db.execute("UPDATE pairs SET ba = ? WHERE a = ? AND b = ?", (value, hub, peers[j]))

        expected = [(p, 0, 1) for j, p in enumerate(peers) if mismatch(j)]
        for hub in hubs:
            assert read(hub) == expected
        assert read(peers[0]) == ([(h, 1, 0) for h in hubs] if every else [])
        r50, r99 = latency(len(hubs) * 16, lambda i: read(hubs[i % len(hubs)]))
        w50, w99 = latency(len(hubs) * 128, toggle)
        for hub in hubs:
            assert read(hub) == expected
    print(f"| {len(expected)} | {r50:.2f} | {r99:.2f} | {w50:.2f} | {w99:.2f} | {size} |")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    count, width = (8, 2048) if args.quick else (24, 8192)
    print(f"SQLite {sqlite3.sqlite_version}, {count} rows, {width} peers, WAL NORMAL")
    print("| differences/row | read p50 us | read p99 us | write p50 us | write p99 us | bytes |")
    print("|---:|---:|---:|---:|---:|---:|")
    with tempfile.TemporaryDirectory() as tmp:
        for step in (0, 100, 1):
            measure(Path(tmp) / f"{step}.sqlite", [f"h{i:03}" for i in range(count)],
                    [f"p{i:05}" for i in range(width)], step)
