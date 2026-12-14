"""Replay delegation across independent MCP and Node.js processes on loopback."""
import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import secrets
import subprocess as sp
import sys
import tempfile
from unittest import TestCase

from agent_mcp import AgentClient, VERSION

HERE = Path(__file__).resolve().parent
SERVER = HERE.parent / "target/debug/diagonal-server"
TEST = TestCase()
TASKS = json.loads((HERE / "agent-tasks.json").read_text())


@contextmanager
def process(*cmd):
    with sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, text=True, encoding="utf-8") as p:
        try:
            yield p
        finally:
            p.stdin.close()
            try:
                status = p.wait(timeout=5)
            except sp.TimeoutExpired:
                p.kill()
                raise
            if status:
                raise RuntimeError(f"Child failed with exit status {status}")


def rpc(p, obj, notify=False):
    p.stdin.write(json.dumps(obj) + "\n")
    p.stdin.flush()
    if not notify:
        line = p.stdout.readline()
        if not line:
            raise ConnectionError("Unexpected EOF")
        return json.loads(line)


def init(p):
    def send(method, params, id_=1):
        obj = {"jsonrpc": "2.0", "method": method, "params": params}
        if id_ is not None:
            obj["id"] = id_
        return rpc(p, obj, id_ is None)

    init = send("initialize", dict(protocolVersion=VERSION, capabilities={},
                                   clientInfo={"name": "agent-check", "version": "1"}))
    TEST.assertEqual(init["result"]["protocolVersion"], VERSION)
    send("notifications/initialized", {}, None)
    listing = send("tools/list", {}, 2)["result"]["tools"]
    TEST.assertEqual(len(listing), 9)
    i = 2

    def request(op, **args):
        nonlocal i
        i += 1
        result = send("tools/call", {"name": "agent_" + op, "arguments": args}, i)["result"]
        data = result["structuredContent"]
        TEST.assertEqual(json.loads(result["content"][0]["text"]), data)
        TEST.assertEqual(result["isError"], "error" in data)
        return data

    return request


def run(root, port):
    mcp = [sys.executable, "-B", HERE / "agent_mcp.py", "--port", str(port),
           "--credential", root / "sales"]
    node = ["node", HERE / "javascript/check_agents.mjs", root / "inventory", str(port)]
    assignment = dict(id="issue-456", executor="inventory", key="send1", expected="i:100")
    mapping = dict(id=assignment["id"], contextId="orders", key="answer1")
    with process(*node) as runner:
        def execute(operation, args=None, task=None):
            return rpc(runner, dict(operation=operation, args=args or {}, task=task))

        with process(*mcp) as p:
            sales = init(p)
            TEST.assertEqual(sales("register")["revision"], "1")
            TEST.assertEqual(execute("register")["revision"], "2")
            TEST.assertEqual(sales("resolve", agent="inventory")["rows"][0]["agent"], "inventory")
            TEST.assertEqual(sales("expect", **assignment)["revision"], "3")
            TEST.assertEqual(sales("expect", **assignment)["revision"], "3")
            TEST.assertEqual(sales("expect", **dict(assignment, expected="i:101"))["error"]["code"],
                             "KEY_REUSE")
            TEST.assertEqual(sales("report", id="issue-456", key="forge", outcome="FAILED")
                             ["error"]["code"], "ACCESS")
            TEST.assertEqual(sales("diagonal", agent="inventory")["error"]["code"], "INVALID_ARGUMENT")
            TEST.assertEqual(execute("contract", {"id": "issue-456"})["rows"][0]["status"], "PENDING")
            TEST.assertIsNone(execute("task", mapping, TASKS[0]))
            saved = sales("diagonal")["revision"]
        # The requester is disconnected during the answer.
        for bad in [dict(TASKS[1], contextId="other"), dict(TASKS[1], id="other"),
                    dict(TASKS[1], artifacts=[]), dict(TASKS[1], artifacts=TASKS[1]["artifacts"]*2)]:
            TEST.assertEqual(execute("task", mapping, bad)["error"]["code"], "INVALID_ARGUMENT")
        TEST.assertEqual(execute("task", mapping, TASKS[1])["revision"], "4")
        TEST.assertEqual(execute("task", mapping, TASKS[1])["revision"], "4")
        with process(*mcp) as p:
            sales = init(p)
            changes = sales("watch", after=saved, wait_ms="0")
            event, = changes["rows"]
            TEST.assertEqual((event["event"], event["expected"], event["reported"]),
                             ("OPENED", "i:100", "i:98"))
            TEST.assertEqual(sales("diagonal"), execute("diagonal"))
            corrected = execute("correct", dict(id=event["id"], version=event["revision"],
                                                outcome="i:100", key="fix"))
            TEST.assertEqual(corrected["revision"], "5")
            TEST.assertEqual(sales("watch", after="4", wait_ms="0")["rows"][0]["event"], "RESOLVED")
            TEST.assertEqual(sales("contract", id=event["id"], at="4")["rows"][0]["reason"], "VALUE")
            TEST.assertEqual(sales("diagonal")["rows"], [])
            sales("expect", **dict(assignment, id="issue-457", key="send2"))
            execute("task", dict(mapping, id="issue-457", key="answer2"), TASKS[2])
            TEST.assertEqual(sales("diagonal")["rows"][0]["reason"], "FAILED")
            TEST.assertEqual(sales("withdraw", key="close", id="issue-457")["revision"], "8")
            TEST.assertEqual(execute("diagonal")["rows"], [])
            TEST.assertEqual(execute("contract", {"id": "a\nDIAGONAL"})["error"]["code"],
                             "INVALID_ARGUMENT")
    with AgentClient("other", "sales", (root / "other").read_text().split()[2], port=port) as twin:
        twin.request("register")
        TEST.assertEqual(twin.request("diagonal")["rows"], [])
        TEST.assertEqual(twin.request("watch", after="0", wait_ms="0")["rows"], [])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, default=SERVER)
    binary = parser.parse_args().server.resolve()
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        records = []
        for tenant, agent in [("demo", "sales"), ("demo", "inventory"), ("other", "sales")]:
            line = f"{tenant} {agent} {secrets.token_hex(32)}\n"
            records.append(line)
            (root / (agent if tenant == "demo" else tenant)).write_text(line)
        (root / "keys").write_text("".join(records))
        with sp.Popen([binary, "--agents", "--listen", "127.0.0.1:0", "--data", root / "db",
                       "--keys", root / "keys"], stdout=sp.PIPE, text=True) as db:
            try:
                port = int(db.stdout.readline().strip().split(":")[-1])
                run(root, port)
            finally:
                db.terminate()
                db.wait(timeout=5)
    print("Agent delegation, scoped MCP tools, A2A outcomes, retries and reconnect passed.")


if __name__ == "__main__":
    main()
