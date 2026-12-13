"""Run both clients on one private Compose project, then recreate the server."""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "python"))
from diagonaldb import Client, MISSING, Result, Row, ServerError


def value(n):
    if n == "MISSING":
        return MISSING
    return None if n is None else int(n)


def warehouse(port, keys):
    test = unittest.TestCase()
    period = "python"
    with test.assertRaises(ServerError) as error:
        Client("Paris", keys["London"], port=port).connect()
    test.assertEqual(error.exception.code, "AUTH")
    with ExitStack() as stack:
        clients = {s: stack.enter_context(Client(s, k, port=port)) for s, k in keys.items()}
        with test.assertRaises(ValueError):
            clients["London"].pair(period, "A\nDIAGONAL")
        for invalid in [True, 1.5, 2**63, -(2**63) - 1]:
            with test.assertRaises(ValueError):
                clients["London"].report(period, "A", "London", "Paris", invalid)
        steps = json.loads((HERE / "warehouse.json").read_text())
        for site, op, args, expected in steps:
            client = clients[site]
            if op == "reconnect":
                client.close()
                client.connect()
                continue
            if op == "report":
                args[3] = value(args[3])
            if op != "diagonal":
                args.insert(0, period)
            if isinstance(expected, str):
                with test.assertRaises(ServerError) as error:
                    getattr(client, op)(*args)
                test.assertEqual(error.exception.code, expected)
                continue
            rev, partners, *items = expected
            rows = tuple(Row(r, period, id_, "London", "Paris", value(a), value(b))
                         for r, id_, a, b in items)
            test.assertEqual(getattr(client, op)(*args), Result(rev, partners, rows))
    return rev


def node(port, keys, period, offset, check_only):
    conf = dict(port=port, keys=keys, period=period, offset=offset, checkOnly=check_only)
    sp.run(["node", str(HERE / "javascript/check.mjs")], check=True,
           input=json.dumps(conf), text=True)


def main():
    project = "diagonal-check-" + secrets.token_hex(8)
    env = dict(os.environ, DIAGONALDB_PORT="0")
    cmd = ["docker", "compose", "-f", str(HERE.parent / "compose.yaml"), "-p", project]

    def compose(*args):
        return sp.check_output([*cmd, *args], env=env, text=True, cwd=HERE.parent).strip()

    def port():
        addr = compose("port", "db", "7654")
        host, number = addr.rsplit(":", 1)
        if host != "127.0.0.1":
            raise ValueError("Expected loopback-only publication")
        return int(number)

    try:
        compose("up", "--build", "--wait", "--wait-timeout", "60")
        original = compose("ps", "-q", "db")
        keys = dict(line.split() for line in compose("exec", "-T", "db", "cat",
                                                    "/data/demo.keys").splitlines())
        offset = warehouse(port(), keys)
        print("Python passed the warehouse scenario.", flush=True)
        node(port(), keys, "javascript", offset, False)
        print("Node.js passed the same scenario.", flush=True)
        compose("up", "--force-recreate", "--wait", "--wait-timeout", "60")
        if not original or original == compose("ps", "-q", "db"):
            raise RuntimeError("The server container was not replaced")
        # Each client reads the other client's history using the original keys.
        node(port(), keys, "python", 0, True)
        with Client("London", keys["London"], port=port()) as client:
            pair = client.pair("javascript", "A", offset + 2)
            unittest.TestCase().assertEqual(pair.rows, (
                Row(offset + 2, "javascript", "A", "London", "Paris", 120, 118),))
            unittest.TestCase().assertEqual(client.diagonal().rows, ())
        print("Recreated server passed both cross-client history checks.")
    finally:
        # Only the random project created for this invocation owns these resources.
        compose("down", "--volumes", "--rmi", "local")


if __name__ == "__main__":
    main()
