"""Minimal blocking clients for the isolated AgentBench containers only.

Accept the benchmark's one-column, one-row ASCII results. Do not use
these clients with external servers or arbitrary SQL/commands.
"""
import re
import socket
import struct
import time


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


class Connection:
    def __init__(self, resources, port, role, sha):
        self.sha = sha
        for attempt in range(120):
            try:
                sock = socket.create_connection(("127.0.0.1", port), timeout=30)
                break
            except ConnectionRefusedError:
                if attempt == 119:
                    raise
                time.sleep(0.1)
        self.socket = resources.enter_context(sock)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        if role == "SUBSCRIBE":
            sock.settimeout(None)
        self.reader = resources.enter_context(sock.makefile("rb"))
        self.start(role)

    def start(self, role):
        require(self.call(role) == "READY", "handshake failed")

    def read(self, n):
        block = self.reader.read(n)
        require(len(block) == n, "short frame")
        return block

    def notice(self):
        line = self.reader.readline()
        require(line.endswith(b"\n"), "closed connection")
        return line[:-1].decode("ascii")

    def call(self, cmd):
        self.socket.sendall((cmd + "\n").encode("ascii"))
        return self.notice()

    def barrier(self):
        require(self.call("BARRIER") == "OK", "barrier rejected")


class Redis(Connection):
    def start(self, role):
        if role == "SUBSCRIBE":
            reply = self.send("SUBSCRIBE", "ab_events")
            require(reply == ["subscribe", "ab_events", 1], reply)

    def receive(self):
        line = self.reader.readline()
        require(line.endswith(b"\r\n"), "invalid RESP line")
        tag, value = line[:1], line[1:-2]
        if tag == b":":
            return int(value)
        if tag == b"*":
            return [self.receive() for _ in range(int(value))]
        if tag == b"$" and int(value) >= 0:
            data = self.read(int(value))
            require(self.read(2) == b"\r\n", "invalid bulk string")
            return data.decode("ascii")
        raise RuntimeError(line[:256])

    def send(self, *args):
        parts = [f"*{len(args)}\r\n"]
        parts.extend(f"${len(arg)}\r\n{arg}\r\n" for arg in args)
        self.socket.sendall("".join(parts).encode("ascii"))
        return self.receive()

    def call(self, cmd):
        return self.send("EVALSHA", self.sha, "0", cmd)

    def notice(self):
        reply = self.receive()
        require(reply[:2] == ["message", "ab_events"], reply)
        return reply[2]

    def barrier(self):
        require(self.send("PUBLISH", "ab_events", "END") == 1, "subscriber missing")


def number(n):
    return struct.pack("!I", n)


class Postgres(Connection):
    def start(self, role):
        data = number(196608) + b"user\0postgres\0database\0postgres\0\0"
        self.socket.sendall(number(len(data) + 4) + data)
        self.result()
        if role == "SUBSCRIBE":
            self.query("LISTEN ab_events")

    def frame(self):
        tag = self.read(1)
        size = int.from_bytes(self.read(4), "big")
        require(4 <= size <= 1 << 30, "invalid response length")
        payload = self.read(size - 4)
        if tag == b"E":
            raise RuntimeError(payload[:512])
        return tag, payload

    def result(self):
        row = None
        while True:
            tag, payload = self.frame()
            if tag == b"Z":
                require(payload == b"I", "unexpected transaction state")
                return row
            if tag == b"D":
                require(row is None and payload[:2] == b"\0\1"
                        and int.from_bytes(payload[2:6], "big") == len(payload) - 6,
                        "expected one non-null text column")
                row = payload[6:].decode("ascii")
            elif tag == b"R":
                require(payload == number(0), "unexpected authentication request")
            else:
                require(tag in (b"S", b"K", b"T", b"C", b"N"), tag)

    def query(self, text):
        data = text.encode("ascii") + b"\0"
        self.socket.sendall(b"Q" + number(len(data) + 4) + data)
        return self.result()

    def call(self, cmd):
        require(re.fullmatch(r"[a-zA-Z0-9: ._-]+", cmd), "non-canonical command")
        return self.query(f"SELECT ab('{cmd}')")

    def notice(self):
        tag, payload = self.frame()
        require(tag == b"A" and payload[4:].startswith(b"ab_events\0")
                and payload.endswith(b"\0"), "unexpected async message")
        return payload[4:].split(b"\0")[1].decode("ascii")

    def barrier(self):
        self.query("NOTIFY ab_events, 'END'")


def connect(resources, engine, role, sha):
    kind, port = {
        "diagonal": (Connection, 7658),
        "postgres": (Postgres, 5432),
        "scan": (Postgres, 5432),
        "redis": (Redis, 6379),
    }[engine]
    return kind(resources, port, role, sha)
