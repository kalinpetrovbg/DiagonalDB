"""Exercise Studio over HTTP with a private instance of the real local server."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
from threading import Thread
from unittest import TestCase

from studio import ASSETS, Demo, Handler

check = TestCase()


def exercise(http):
    host, port = http.server_address
    origin = f"http://{host}:{port}"

    def request(path, data=None, expected=200, **headers):
        if data is not None:
            headers.setdefault("Origin", origin)
            headers.setdefault("Content-Type", "application/json")
        conn = HTTPConnection(host, port, timeout=10)
        try:
            conn.request("GET" if data is None else "POST", path,
                         None if data is None else json.dumps(data), headers)
            reply = conn.getresponse()
            check.assertEqual(reply.status, expected)
            raw = reply.read()
            if raw and reply.getheader("Content-Type").startswith("application/json"):
                return json.loads(raw)
            return raw
        finally:
            conn.close()

    for asset in ASSETS:
        check.assertTrue(request(asset))
    request("/keys", expected=404)
    request("/state", expected=403, Host="other.invalid")
    request("/state?at=10", expected=400)
    initial = request("/state")
    check.assertEqual(initial["revision"], 11)
    check.assertEqual(request("/cursor"), initial["cursor"])
    check.assertFalse(any(key in json.dumps(initial) for key in http.demo.tokens.values()))
    body = dict(action="stock", value=100, cursor=initial["cursor"])
    request("/change", body, 403, Origin="http://other.invalid")
    request("/change", body, 403, **{"Content-Type": "text/plain"})
    for bad in (True, -1, 10000, "100", None):
        request("/change", dict(body, value=bad), 400)
    request("/change", dict(body, action="arbitrary"), 400)
    check.assertEqual(request("/state"), initial)

    # Two tabs submit the same revision. Only one can advance the book.
    def compete(_):
        conn = HTTPConnection(host, port, timeout=10)
        try:
            conn.request("POST", "/change", json.dumps(body),
                         {"Content-Type": "application/json", "Origin": origin})
            reply = conn.getresponse()
            reply.read()
            return reply.status
        finally:
            conn.close()

    with ThreadPoolExecutor(max_workers=2) as pool:
        check.assertEqual(sorted(pool.map(compete, range(2))), [200, 409])
    state = request("/state")
    check.assertEqual(state["revision"], 12)
    check.assertEqual(state["diagonals"]["sales"]["rows"], [])
    check.assertEqual(state["diagonals"]["inventory"]["peers"], 1)
    check.assertEqual(state["contracts"]["stock"]["reported"], "i:100")

    for action in ("invoice", "supply"):
        state = request("/change", dict(action=action, cursor=state["cursor"], value=None))
    check.assertEqual(state["revision"], 14)
    check.assertEqual(state["contracts"]["invoice"]["status"], "WITHDRAWN")
    check.assertTrue(all(not d["rows"] for d in state["diagonals"].values()))
    past = request("/state?at=11")
    for field in ("contracts", "diagonals"):
        check.assertEqual(past[field], initial[field])
    state = request("/change", dict(body, cursor=state["cursor"], value=97))
    check.assertEqual(state["contracts"]["stock"]["reason"], "VALUE")
    reset = request("/change", dict(action="reset", cursor=state["cursor"], value=None))
    check.assertEqual(reset["revision"], 11)
    check.assertNotEqual(reset["cursor"], body["cursor"])
    request("/change", body, 409)
    print("Studio assets, request checks, concurrent changes, recovery of revision 11 and reset passed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", required=True, type=Path)
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as http:
        http.demo = Demo(parser.parse_args().server.resolve())
        worker = Thread(target=http.serve_forever)
        worker.start()
        try:
            exercise(http)
        finally:
            http.shutdown()
            worker.join()
            http.demo.stack.close()
