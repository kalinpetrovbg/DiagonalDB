"""Create a new private key file for the local delivery or agent demo."""
import argparse
import os
from pathlib import Path
import secrets


def create(path, agents=False):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, "w", encoding="ascii") as output:
        names = ("demo finance", "demo accounting", "demo inventory") if agents else (
            "London", "Paris", "Berlin")
        for name in names:
            print(name, secrets.token_hex(32), file=output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    parser.add_argument("--agents", action="store_true")
    args = parser.parse_args()
    create(args.file, args.agents)
