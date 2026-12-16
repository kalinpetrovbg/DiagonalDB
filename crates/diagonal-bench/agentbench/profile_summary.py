"""Validate P05 raw CSV and produce descriptive profiling summaries."""
import csv
import json
from pathlib import Path
import sys
from statistics import median

root = Path(sys.argv[1])
density = int(sys.argv[2])

def read(name, n):
    with (root / name).open(newline="") as f:
        rows = [{k: int(v) for k, v in row.items()} for row in csv.DictReader(f)]
    assert len(rows) == n, (name, len(rows), n)
    assert all(v >= 0 for row in rows for v in row.values()), name
    return rows

def metrics(rows):
    result = {}
    for key in rows[0]:
        if key.endswith("_ns"):
            values = sorted(r[key] for r in rows)
            result[key] = {"p50": median(values), "p99": values[(99*len(values)+99)//100-1]}
    return result

r = read("read.csv", 1000)
assert all(row["rows"] == density for row in r)
assert all(row["bytes"] > 0 for row in r)
assert [row["sample"] for row in r] == list(range(1000))
result = {"density_basis_points": density, "scope": "hosted diagnostic only",
          "read": metrics(r), "rows": r[0]["rows"], "bytes": r[0]["bytes"], "locks": {}}
for n in (1, 4, 8):
    rows = read(f"locks-{n}.csv", n*125)
    assert len({(r["worker"], r["sample"]) for r in rows}) == n*125
    result["locks"][str(n)] = metrics(rows)
w = read("write.csv", 1000)
assert all(r["events"] == 1 for r in w)
result["write"] = metrics(w)
result["wal"] = metrics(read("wal.csv", 1000))
alloc = {}
for line in (root/"allocations.txt").read_text().splitlines():
    if line.startswith("ALLOC,"):
        _, mode, n, calls, size = line.split(",")
        assert int(n) == 1000
        alloc[mode] = {"calls_per_op": int(calls)/int(n), "requested_bytes_per_op": int(size)/int(n)}
assert set(alloc) == {"count", "list", "serialize"}
result["allocations"] = alloc
(root/"summary.json").write_text(json.dumps(result, indent=2)+"\n")
print(json.dumps(result))
