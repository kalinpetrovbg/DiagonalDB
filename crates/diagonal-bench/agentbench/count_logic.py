"""Count the frozen single-tenant workload implementation, excluding verification."""
import json
from pathlib import Path
import subprocess as sp


ROOT = Path(__file__).resolve().parents[3]
VERSION = "dd135f8ce51a79436dda317a11e0d29abb1364dc"
BENCH = "crates/diagonal-bench/"
AGENTS = "crates/diagonal-store/src/agents/"
# Inclusive ranges at VERSION. Use Git blobs so later changes cannot move them.
SOURCES = {
    "shared": {
        BENCH + "agentbench/subscriber.py": [
            (12, 17), (19, 19), (22, 26), (32, 48), (64, 65), (70, 71),
            (73, 75), (80, 82), (84, 88), (91, 93), (111, 115), (120, 120),
        ],
    },
    "diagonal": {
        BENCH + "examples/agentbench.rs": [(8, 62), (74, 77), (102, 106),
                                           (111, 111), (119, 133)],
        AGENTS + "feed.rs": [(60, 67), (83, 88)],
        AGENTS + "model.rs": [(202, 203)],
    },
    "postgres": {
        BENCH + "agentbench/postgres.sql": [(3, 17), (28, 80), (85, 99), (106, 200)],
    },
    "redis": {
        BENCH + "agentbench/redis.lua": [(3, 45), (48, 158)],
    },
}


def count_file(path, ranges):
    data = sp.check_output(["git", "show", f"{VERSION}:{path}"], cwd=ROOT)
    lines = data.decode("utf-8").splitlines()
    comment = {".rs": "//", ".py": "#", ".sql": "--", ".lua": "--"}[Path(path).suffix]
    prev = total = 0
    for start, end in ranges:
        if not prev < start <= end <= len(lines):
            raise ValueError((path, start, end))
        prev = end
        for line in lines[start-1:end]:
            if line.strip() and not line.lstrip().startswith(comment):
                total += 1
    return {"lines": total, "ranges": ranges}


def report():
    files = {name: {p: count_file(p, r) for p, r in parts.items()}
             for name, parts in SOURCES.items()}
    parts = {name: sum(file["lines"] for file in paths.values()) for name, paths in files.items()}
    totals = {name: parts["shared"] + n for name, n in parts.items() if name != "shared"}
    return {"revision": VERSION, "files": files, "subtotals": parts, "totals": totals}


if __name__ == "__main__":
    print(json.dumps(report(), indent=2))
