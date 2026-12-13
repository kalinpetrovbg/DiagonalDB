"""Replay the two fixed Sync policies on a temporary Docker volume."""

import argparse
import io
import subprocess
import tarfile

REVISIONS = {
    "baseline": "82fb44f24418b9df6d1310edd8de3179d4c3338f",
    "candidate": "158dbf0a71eb643a52ca0ea7d1718a083e1e025e",
}


def schedule(quick):
    for seed in ([301, 305] if quick else range(301, 306)):
        for i, pattern in enumerate(("independent", "strided", "hot")):
            if quick and i:
                continue
            for writers in (1, 4):
                versions = ["baseline", "candidate"]
                if seed != 305:
                    versions.append("repeat")
                shift = (seed + i + (writers == 4)) % len(versions)
                for version in versions[shift:] + versions[:shift]:
                    yield version, seed, pattern, writers, "profile" if seed == 305 else "control"


def inputs(quick):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as tar:
        def add(name, payload):
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tar.addfile(info, io.BytesIO(payload))

        for name, revision in REVISIONS.items():
            add(name + ".tar", subprocess.check_output(
                ["git", "archive", "--format=tar", revision, "--", "crates", "Cargo.*", "LICENSE"]))
        add("plan", "".join(" ".join(map(str, row)) + "\n" for row in schedule(quick)).encode())
    return data.getvalue()


SCRIPT = r"""
tar xf -
rustc --version >&2
stat -f -c %T /stores >&2
for v in baseline candidate; do
    mkdir "$v"
    tar xf "$v.tar" -C "$v"
    (cd "$v"; cargo build --release --locked -p diagonal-bench)
done
export TMPDIR=/stores
first=1
while read -r label seed pattern writers mode; do
    v="$label"
    if [ "$v" = repeat ]; then v=baseline; fi
    "$v/target/release/diagonal-bench" paired-sync --trial "$seed" "$pattern" "$writers" "$mode" $QUICK > row
    if [ "$first" = 1 ]; then
        printf 'version,%s\n' "$(head -1 row)"
        first=0
    fi
    printf '%s,%s\n' "$label" "$(tail -1 row)"
done < plan
"""

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true", help="Run ten short trials")
    args = parser.parse_args()
    subprocess.run([
        "docker", "run", "--rm", "-i", "--network", "none", "-v", "/stores",
        "--workdir", "/tmp/groups", "-e", "QUICK=" + ("--quick" if args.quick else ""),
        "rust:1-slim", "sh", "-euc", SCRIPT,
    ], input=inputs(args.quick), check=True)
