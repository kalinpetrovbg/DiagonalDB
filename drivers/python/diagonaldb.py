"""Synchronous client for the DiagonalDB site protocol, Python 3.10+."""

from dataclasses import dataclass
from enum import Enum
import re
import socket


class _Missing(Enum):
    VALUE = "MISSING"


MISSING = _Missing.VALUE


class ServerError(Exception):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


@dataclass(frozen=True)
class Row:
    revision: int
    period: str
    id: str
    sender: str
    receiver: str
    sent: int | None | _Missing
    received: int | None | _Missing


@dataclass(frozen=True)
class Result:
    revision: int
    partners: int
    rows: tuple[Row, ...]


def _name(value):
    if not isinstance(value, str) or not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", value):
        raise ValueError("Invalid identifier")
    return value


def _integer(value, low, high):
    if type(value) is not int or not low <= value <= high:
        raise ValueError("Integer outside protocol range")
    return str(value)


def _quantity(value):
    if value is MISSING:
        return "MISSING"
    if value is None:
        return "NULL"
    return _integer(value, -(2**63), 2**63 - 1)


def _decode(value):
    if value == "MISSING":
        return MISSING
    if value == "NULL":
        return None
    return int(value)


class _Session:
    """One site and one blocking command at a time. Writes are never retried."""

    def __init__(self, site, key, host="127.0.0.1", port=7654, timeout=10, *, tenant=None):
        self.site = _name(site)
        self._identity = (self.site,) if tenant is None else (_name(tenant), self.site)
        if not isinstance(key, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", key):
            raise ValueError("Invalid key")
        self._key = key
        self._address = (host, port)
        self._timeout = timeout
        self._socket = self._file = None

    def connect(self):
        self.close()
        self._socket = socket.create_connection(self._address, self._timeout)
        try:
            self._file = self._socket.makefile("rb")
            self._call("AUTH", *self._identity, self._key)
        except Exception:
            self.close()
            raise
        return self

    def close(self):
        if self._file is not None:
            self._file.close()
            self._file = None
        if self._socket is not None:
            self._socket.close()
            self._socket = None

    def __enter__(self):
        return self.connect()

    def __exit__(self, *_):
        self.close()

    def _line(self):
        line = self._file.readline(1025)
        if not line.endswith(b"\n") or len(line) > 1024:
            raise ConnectionError("Incomplete DiagonalDB reply")
        return line.decode("ascii").split()

    def _call(self, *fields, at=None):
        if at is not None:
            fields += ("AT", _integer(at, 0, 2**64 - 1))
        if self._socket is None:
            raise ConnectionError("Call connect() first")
        try:
            self._socket.sendall((" ".join(fields) + "\n").encode("ascii"))
            header = self._line()
            if len(header) == 2 and header[0] == "ERR":
                raise ServerError(header[1])
            if len(header) != 4 or header[0] != "OK":
                raise ConnectionError("Malformed DiagonalDB reply")
            revision, count, partners = map(int, header[1:])
            if not 0 <= count <= 2**20 or not 0 <= partners <= count:
                raise ConnectionError("Invalid row or partner count")
            return revision, partners, [self._line() for _ in range(count)]
        except ServerError:
            raise
        except Exception:
            self.close()
            raise


class Client(_Session):
    """Synchronous client for numeric deliveries."""

    def _call(self, *fields, at=None):
        revision, partners, replies = super()._call(*fields, at=at)
        rows = [Row(int(rev), period, id_, sender, receiver, _decode(sent), _decode(received))
                for rev, period, id_, sender, receiver, sent, received in replies]
        return Result(revision, partners, tuple(rows))

    def report(self, period, id, sender, receiver, quantity):
        return self._call("REPORT", _name(period), _name(id), _name(sender), _name(receiver),
                          _quantity(quantity))

    def pair(self, period, id, at=None):
        return self._call("PAIR", _name(period), _name(id), at=at)

    def history(self, period, id, at=None):
        return self._call("HISTORY", _name(period), _name(id), at=at)

    def diagonal(self, at=None):
        return self._call("DIAGONAL", at=at)
