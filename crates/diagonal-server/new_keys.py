"""Create a new private key file for the local warehouse demo."""
import argparse
import os
from pathlib import Path
import secrets


def create(path):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, "w", encoding="ascii") as output:
        for site in ("London", "Paris", "Berlin"):
            print(site, secrets.token_hex(32), file=output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    create(parser.parse_args().file)
