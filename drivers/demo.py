"""Submit a fresh demo delivery to the local Compose service and resolve it."""
from contextlib import ExitStack
import os
from pathlib import Path
import secrets
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).parent / "python"))
from diagonaldb import Client


def credentials():
    data = subprocess.check_output(
        ["docker", "compose", "exec", "-T", "db", "cat", "/data/demo.keys"],
        text=True, cwd=Path(__file__).resolve().parents[1],
    )
    return dict(row.split() for row in data.splitlines())


def main():
    keys = credentials()
    port = int(os.environ.get("DIAGONALDB_PORT", "7654"))
    route = ("demo", "A-" + secrets.token_hex(8), "London", "Paris")
    with ExitStack() as stack:
        london, paris = (stack.enter_context(Client(site, keys[site], port=port))
                         for site in route[2:])
        london.report(*route, 120)
        first = paris.report(*route, 118).revision
        for c in (london, paris):
            item = next(row for row in c.diagonal(first).rows
                        if (row.period, row.id) == route[:2])
            print(f"{c.site} sees {item.id} with {item.sent} sent and {item.received} received.")
        revision = paris.report(*route, 120).revision
        for c in (london, paris):
            if any((r.period, r.id) == route[:2] for r in c.diagonal(revision).rows):
                raise ValueError(f"{c.site} did not clear the corrected delivery")
        print(f"Cleared at revision {revision}. Inspect the original with PAIR demo {route[1]} AT {first}.")


if __name__ == "__main__":
    main()
