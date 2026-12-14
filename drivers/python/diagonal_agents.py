"""A local authenticated DiagonalDB contract client and its tool schemas."""
import json
from pathlib import Path
import re

if __package__:
    from .diagonaldb import _Session, ServerError
else:
    from diagonaldb import _Session, ServerError

HERE = Path(__file__).resolve().parent
ROOT = HERE if __package__ == "diagonaldb" else HERE.parent
PROTOCOL = json.loads((ROOT / "agent-protocol.json").read_text(encoding="utf-8"))
FIELDS = PROTOCOL["fields"]


def schema(operation):
    _, fields = PROTOCOL["operations"][operation]
    return {
        "type": "object", "additionalProperties": False,
        "properties": {k: {"type": "string", "pattern": PROTOCOL["patterns"][kind.rstrip("?")]}
                       for k, kind in fields.items()},
        "required": [k for k, kind in fields.items() if not kind.endswith("?")],
    }


def validate(op, args):
    if (not isinstance(op, str) or op not in PROTOCOL["operations"]
            or not isinstance(args, dict)):
        raise ValueError("Invalid agent operation")
    spec = schema(op)
    if (set(args) - spec["properties"].keys() or set(spec["required"]) - args.keys()
            or any(not isinstance(value, str)
                   or not re.fullmatch(spec["properties"][k]["pattern"], value)
                   for k, value in args.items())):
        raise ValueError("Invalid agent arguments")


def parse_row(op, fields):
    if op in ("resolve", "register") and len(fields) == 2:
        return dict(zip(["tenant", "agent"], fields))
    if op == "watch" and len(fields) == len(FIELDS) + 1:
        return dict(zip(["event", *FIELDS], fields))
    if op in ("contract", "diagonal") and len(fields) == len(FIELDS):
        return dict(zip(FIELDS, fields))
    raise ConnectionError("Unexpected contract response")


class AgentClient(_Session):
    """One loopback connection per identity. Decimal values stay strings in JSON."""

    def __init__(self, tenant, agent, key, *, port=7655):
        super().__init__(agent, key, port=port, timeout=15, tenant=tenant)

    def request(self, operation, **args):
        validate(operation, args)
        fields = [operation.upper()]
        if "key" in args:
            fields = ["APPLY", args["key"], *fields]
        if operation == "watch":
            fields += ["/".join((*self._identity, args["after"])), args["wait_ms"]]
        else:
            fields += [args[k] for k in PROTOCOL["operations"][operation][1]
                       if k not in ("key", "deadline", "at")]
            if operation == "expect":
                fields += [args.get("deadline", "-"), "exact-v1"]
            if "at" in args:
                fields += ["AT", args["at"]]
        revision, peers, rows = self._call(*fields)
        return dict(revision=str(revision), peers=peers,
                    rows=[parse_row(operation, row) for row in rows])
