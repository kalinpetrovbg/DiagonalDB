"""Rehearse the local agent workflow and a cold restore with synthetic records."""
import argparse
from contextlib import contextmanager, ExitStack
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).parent / "python"))
from diagonal_agents import AgentClient, ServerError


ROLES = ("finance", "accounting", "sales", "inventory", "procurement")
EXPECTED = {
    "finance": {"invoice": "FAILED"},
    "accounting": {"invoice": "FAILED"},
    "sales": {"stock": "VALUE"},
    "inventory": {"stock": "VALUE", "supply": "DEADLINE"},
    "procurement": {"supply": "DEADLINE"},
}


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def verify_lists(call, expected):
    for name in ROLES:
        result = call(name, "diagonal")
        rows = result["rows"]
        actual = {r["id"]: r["reason"] for r in rows}
        check(actual == expected.get(name, {}) and len(rows) == len(actual), (name, rows))
        # Each open contract in this fixture has a different counterparty.
        check(result["peers"] == len(rows), result)


def open_work(call):
    for name in ROLES:
        call(name, "register")
    call("finance", "expect", id="invoice", executor="accounting",
         key="post", expected="s:posted")
    call("sales", "expect", id="stock", executor="inventory",
         key="ship", expected="i:100")
    verify_lists(call, {})
    invoice = call("accounting", "report", id="invoice", key="failed", outcome="FAILED")
    stock = call("inventory", "report", id="stock", key="short", outcome="i:98")
    # Use an expired epoch second so the next command processes the deadline.
    call("inventory", "expect", id="supply", executor="procurement",
         key="supply", expected="s:ack", deadline="1")
    verify_lists(call, EXPECTED)
    try:
        call("sales", "contract", id="invoice")
    except ServerError as error:
        check(error.code == "NOT_FOUND", error)
    else:
        raise AssertionError("unrelated contract was visible")
    snapshot = call("inventory", "diagonal")
    return invoice["revision"], stock["revision"], snapshot["revision"]


def resolve_work(call, saved):
    invoice, stock, after = saved
    verify_lists(call, EXPECTED)
    retry = call("accounting", "report", id="invoice", key="failed", outcome="FAILED")
    check(retry["revision"] == invoice, "lost original receipt")

    # A human must approve any real posting. Close this sandbox request
    # without asserting that the invoice was posted or moving money.
    call("finance", "withdraw", id="invoice", key="review")
    call("inventory", "correct", id="stock", version=stock, key="recount", outcome="i:100")
    call("procurement", "report", id="supply", key="ack", outcome="s:ack")
    verify_lists(call, {})
    for name in ROLES:
        changes = call(name, "watch", after=after, wait_ms="0")
        events = changes["rows"]
        check(sorted(row["id"] for row in events) == sorted(EXPECTED[name]), events)
        for row in events:
            status = "WITHDRAWN" if row["id"] == "invoice" else "RESOLVED"
            check(row["event"] == "RESOLVED" and row["status"] == status, row)
    retry = call("inventory", "report", id="stock", key="short", outcome="i:98")
    check(retry["revision"] == stock, "retry changed corrected stock")
    verify_lists(call, {})
    return changes["revision"]


@contextmanager
def running_server(server, folder, keys):
    with sp.Popen([server, "--agents", "--listen", "127.0.0.1:0", "--keys", keys,
                   "--data", folder], stdout=sp.PIPE, text=True) as db:
        try:
            greeting = db.stdout.readline().strip()
            check(greeting.startswith("LISTEN 127.0.0.1:"), "server failed to start")
            yield int(greeting.rsplit(":", 1)[1])
        finally:
            if db.poll() is None:
                db.terminate()
                try:
                    db.wait(timeout=10)
                except sp.TimeoutExpired:
                    db.kill()
                    db.wait()


@contextmanager
def sessions(port, tokens):
    with ExitStack() as stack:
        clients = {name: stack.enter_context(AgentClient("demo", name, token, port=port))
                   for name, token in tokens.items()}
        yield lambda actor, operation, **args: clients[actor].request(operation, **args)


@contextmanager
def local(server, folder, keys, tokens):
    with running_server(server, folder, keys) as port, sessions(port, tokens) as call:
        yield call


def rehearsal(server):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        tokens = {name: secrets.token_hex(32) for name in ROLES}
        keys = root / "keys"
        keys.write_text("".join(f"demo {actor} {token}\n" for actor, token in tokens.items()),
                        encoding="ascii")
        with local(server, root / "original", keys, tokens) as call:
            start = perf_counter_ns()
            saved = open_work(call)
            opened = perf_counter_ns() - start
        # Both backup and restore run with the server stopped. Keep credentials separate.
        shutil.copytree(root / "original", root / "backup")
        shutil.copy2(keys, root / "backup-keys")
        shutil.copytree(root / "backup", root / "restored")
        with local(server, root / "restored", root / "backup-keys", tokens) as call:
            start = perf_counter_ns()
            final = resolve_work(call, saved)
            resolved = perf_counter_ns() - start
            for actor in ROLES:
                before = call(actor, "diagonal", at=saved[2])
                check({r["id"]: r["reason"] for r in before["rows"]} == EXPECTED[actor],
                      "historical view changed")
        # No writes to the original data or the backup during the restore test.
        with local(server, root / "original", keys, tokens) as call:
            verify_lists(call, EXPECTED)
        print(f"Five agents, three exceptions at revision {saved[2]}, zero at {final}.")
        print(f"Open and inspect {opened/1e6:.2f} ms. Resolve and verify {resolved/1e6:.2f} ms.")
        print("Cold restore, historical reads, replay, permissions and retries passed.")
        print("Invoice withdrawn for human review. No external actions or model calls.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path,
                        default=Path(__file__).resolve().parents[1] / "target/debug/diagonal-server")
    rehearsal(parser.parse_args().server.resolve())
