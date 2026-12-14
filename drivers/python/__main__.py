"""Send one authenticated contract operation to a local DiagonalDB server."""
import argparse
from importlib.metadata import version
import json
from pathlib import Path
import sys

from .diagonal_agents import AgentClient, PROTOCOL, ServerError, validate


def main():
    parser = argparse.ArgumentParser(prog="diagonaldb", description=__doc__, allow_abbrev=False)
    parser.add_argument("--version", action="version", version=version("diagonaldb"))
    parser.add_argument("--credential", type=Path, required=True, help="private file for one tenant and agent")
    parser.add_argument("--port", type=int, default=7655, help="local agent port (default 7655)")
    commands = parser.add_subparsers(dest="operation", required=True)
    for name, (description, fields) in PROTOCOL["operations"].items():
        sub = commands.add_parser(name, help=description, description=description, allow_abbrev=False)
        for field, kind in fields.items():
            sub.add_argument("--" + field.replace("_", "-"), required=not kind.endswith("?"),
                             help="idempotency key for this write" if field == "key" else kind.rstrip("?"))

    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("port must be between 1 and 65535")
    params = {name: getattr(args, name) for name in PROTOCOL["operations"][args.operation][1]
              if getattr(args, name) is not None}
    try:
        validate(args.operation, params)
        parts = args.credential.read_text(encoding="ascii").split()
        if len(parts) != 3:
            raise ValueError
        with AgentClient(*parts, port=args.port) as client:
            response = client.request(args.operation, **params)
    except ServerError as error:
        print(json.dumps({"error": error.code}), file=sys.stderr)
        return 1
    except ValueError:
        parser.error("check operation arguments and supply one tenant, agent and token in the credential file")
    except OSError:
        print("Cannot read credentials or communicate with the local agent server.", file=sys.stderr)
        return 1
    print(json.dumps(response))
    return 0


if __name__ == "__main__":
    sys.exit(main())
