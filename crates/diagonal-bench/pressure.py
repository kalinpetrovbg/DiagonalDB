"""Replay the same edits on pinned CPUs. Run from the repository root with Docker."""

import argparse
import io
import subprocess
import tarfile

# Keep the original CLI compatible with all three historical storage APIs.
DRIVER = "0f320496f342b2cdad3c265449c36998902803ca"
STORES = {
    "before": "ded551a3f2b2f5060c42dcd04697020e5047ebe0",
    "retry": "7e1feabdc06562286994379a94dd3cace4bc3601",
    "current": "b054960eaf4e3a03fee132883bcda9e6c265a9b4",
}
MASKS = {1: "0", 2: "0,2", 4: "0-3"}
PATTERNS = ("independent", "strided", "hot")
HEADER = ("version,seed,pattern,durability,cpus,writers,lanes,trace,commits,reads,"
          "elapsed_us,cpu_us,commit_p99_us,read_p99_us")


def schedule(quick=False):
    for trial in range(1 if quick else 4):
        for i, pattern in enumerate(PATTERNS):
            for j, cpus in enumerate(MASKS):
                if quick and (cpus != 2 or i != 0):
                    continue
                for mode in ("write", "sync"):
                    versions = ["before", "current"]
                    if (trial + i + j) % 2:
                        versions.reverse()
                    if mode == "write":
                        versions.insert((trial + i + j) % 3, "retry")
                    for version in versions:
                        yield version, 101 + trial, pattern, mode, cpus


def archive(revision, *paths):
    return subprocess.check_output(["git", "archive", "--format=tar", revision, "--", *paths])


def inputs(quick):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as tar:
        def add(name, payload):
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tar.addfile(info, io.BytesIO(payload))

        add("driver.tar", archive(DRIVER, "Cargo.toml", "Cargo.lock", "LICENSE",
                                  "crates/diagonal-core", "crates/diagonal-bench", "crates/diagonal-mcp"))
        for name, revision in STORES.items():
            add(f"{name}.tar", archive(revision, "crates/diagonal-store"))
        plan = "".join(f"{version} {seed} {pattern} {mode} {MASKS[cpus]} {cpus}\n"
                       for version, seed, pattern, mode, cpus in schedule(quick))
        add("plan", plan.encode())
    return data.getvalue()


# The shell and one trial process are the only active members of this cgroup.
# No other benchmark or build runs during the measured intervals.
SCRIPT = r"""
tar xf -
rustc --version >&2
test -r /sys/fs/cgroup/cpu.stat
for v in before retry current; do
    mkdir "$v"
    tar xf driver.tar -C "$v"
    tar xf "$v.tar" -C "$v"
    (cd "$v"; cargo build --locked --release -p diagonal-bench)
done
echo "$HEADER"
while read -r version seed pattern mode mask cpus; do
    test "$(taskset -c "$mask" nproc)" -eq "$cpus"
    result=$(taskset -c "$mask" "$version/target/release/diagonal-bench" \
        paired-pressure "$seed" "$pattern" "$mode" $QUICK)
    printf '%s,%s\n' "$version" "$result"
done < plan
"""


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true", help="Run five short validation cases")
    args = parser.parse_args()
    subprocess.run([
        "docker", "run", "--rm", "-i", "--network", "none", "--workdir", "/tmp/pressure",
        "-e", f"HEADER={HEADER}", "-e", "QUICK=" + ("--quick" if args.quick else ""),
        "rust:1-slim", "sh", "-euc", SCRIPT,
    ], input=inputs(args.quick), check=True)
