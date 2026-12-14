"""Explore a disposable five-agent DiagonalDB database in a local browser."""
import argparse
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import secrets
import sys
import tempfile
from threading import Lock

from erp import ROLES, ServerError, open_work, running_server, sessions

HERE = Path(__file__).resolve().parent
ASSETS = {"/": ("index.html", "text/html"), "/style.css": ("style.css", "text/css"),
          "/studio.js": ("studio.js", "text/javascript")}
REQUESTERS = {"stock": "sales", "invoice": "finance", "supply": "inventory"}


class Stale(Exception):
    pass


class Demo:
    """One writer for a disposable database. Browser tabs share its revision."""

    def __init__(self, server):
        self.server = server
        self.lock = Lock()
        self.stack = ExitStack()
        self.reset()

    def reset(self):
        with ExitStack() as stack:
            root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            tokens = {name: secrets.token_hex(32) for name in ROLES}
            keys = root / "keys"
            keys.write_text("".join(f"demo {actor} {token}\n" for actor, token in tokens.items()),
                            encoding="ascii")
            port = stack.enter_context(running_server(self.server, root / "db", keys))
            with sessions(port, tokens) as call:
                _, _, start = open_work(call)
            self.stack.close()
            self.stack = stack.pop_all()
            self.tokens, self.port = tokens, port
            self.start = self.latest = int(start)
            self.epoch = secrets.token_hex(8)

    @property
    def cursor(self):
        return f"{self.epoch}-{self.latest}"

    def snapshot(self, at=None):
        with self.lock:
            if at is not None and not self.start <= at <= self.latest:
                raise ValueError
            # Reopen sessions so an idle tab never holds server connections.
            with sessions(self.port, self.tokens) as call:
                return self.read(call, at)

    def read(self, call, at=None):
        options = {} if at is None else {"at": str(at)}
        diagonals = {name: call(name, "diagonal", **options) for name in ROLES}
        revision = int(diagonals["finance"]["revision"])
        if at is None:
            self.latest = revision
        contracts = {task: call(actor, "contract", id=task, **options)["rows"][0]
                     for task, actor in REQUESTERS.items()}
        return dict(cursor=self.cursor, revision=revision, latest=self.latest, start=self.start,
                    diagonals=diagonals, contracts=contracts)

    def apply(self, body):
        if not isinstance(body, dict) or set(body) != {"cursor", "action", "value"}:
            raise ValueError
        with self.lock:
            if body["cursor"] != self.cursor:
                raise Stale
            action, value = body["action"], body["value"]
            if action == "reset" and value is None:
                self.reset()
            with sessions(self.port, self.tokens) as call:
                key = f"studio-{self.latest}"
                if action == "stock" and type(value) is int and 0 <= value <= 9999:
                    stock = call("inventory", "contract", id="stock")["rows"][0]
                    result = call("inventory", "correct", id="stock", version=stock["revision"],
                                  outcome=f"i:{value}", key=key)
                elif action == "invoice" and value is None:
                    result = call("finance", "withdraw", id="invoice", key=key)
                elif action == "supply" and value is None:
                    result = call("procurement", "report", id="supply", outcome="s:ack", key=key)
                elif action == "reset" and value is None:
                    return self.read(call)
                else:
                    raise ValueError
                self.latest = int(result["revision"])
                return self.read(call)


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def log_message(self, *args):
        pass

    def reply(self, status, data=b"", mime="application/json"):
        self.send_response(status)
        self.send_header("Content-Type", mime + "; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'; "
                         "object-src 'none'; base-uri 'none'; form-action 'none'")
        self.end_headers()
        if data:
            self.wfile.write(data)

    def do_GET(self):
        self.route(False)

    def do_POST(self):
        self.route(True)

    def route(self, write):
        demo = self.server.demo
        host = f"127.0.0.1:{self.server.server_port}"
        if self.headers.get("Host") != host or self.headers.get("Origin", "http://" + host) != "http://" + host:
            return self.reply(403)
        try:
            if write:
                if (self.path != "/change" or self.headers.get("Origin") != "http://" + host
                        or self.headers.get_content_type() != "application/json"):
                    return self.reply(403)
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= 512:
                    return self.reply(400)
                data = demo.apply(json.loads(self.rfile.read(length)))
            elif self.path in ASSETS:
                name, mime = ASSETS[self.path]
                return self.reply(200, (HERE / "studio" / name).read_bytes(), mime)
            elif self.path == "/state":
                data = demo.snapshot()
            elif match := re.fullmatch(r"/state\?at=([0-9]{1,16})", self.path):
                data = demo.snapshot(int(match[1]))
            elif self.path == "/cursor":
                with demo.lock:
                    data = demo.cursor
            else:
                return self.reply(404)
        except (ValueError, RecursionError):
            return self.reply(400)
        except (Stale, ServerError):
            return self.reply(409)
        except OSError:
            return self.reply(503)
        self.reply(200, json.dumps(data).encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    binary = "diagonal-server.exe" if sys.platform == "win32" else "diagonal-server"
    parser.add_argument("--server", type=Path, default=HERE.parent / "target/debug" / binary)
    parser.add_argument("--port", type=int, default=7656)
    args = parser.parse_args()
    if not args.server.is_file():
        parser.error("build diagonal-server or supply --server PATH")
    with ThreadingHTTPServer(("127.0.0.1", args.port), Handler) as http:
        http.demo = Demo(args.server.resolve())
        print(f"Studio at http://127.0.0.1:{http.server_port}/  (Ctrl+C to stop)", flush=True)
        try:
            http.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            with http.demo.lock:
                http.demo.stack.close()


if __name__ == "__main__":
    main()
