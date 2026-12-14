"""Build and test standalone archives from one committed Git tree."""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import subprocess as sp
import sys
import tarfile
import tempfile
import tomllib
from urllib.parse import urlsplit
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ("diagonal-server", "diagonaldb-mcp")
INCLUDE = (
    "LICENSE", "drivers/agent-protocol.json", "drivers/agent-tasks.json", "drivers/agent_mcp.py",
    "drivers/check_agents.py", "drivers/erp.py", "drivers/python/diagonal_agents.py",
    "drivers/studio.py", "drivers/check_studio.py", "drivers/studio/index.html",
    "drivers/studio/style.css", "drivers/studio/studio.js",
    "drivers/python/diagonaldb.py", "drivers/javascript/a2a.mjs", "drivers/javascript/agents.mjs",
    "drivers/javascript/check_agents.mjs", "drivers/javascript/diagonaldb.mjs",
)
RUNTIME = b"""FROM debian:stable-slim
COPY --from=ghcr.io/astral-sh/uv:python3.14-bookworm-slim /usr/local/lib/ /usr/local/lib/
COPY --from=ghcr.io/astral-sh/uv:python3.14-bookworm-slim /usr/local/bin/python3.14 /usr/local/bin/python3
COPY --from=node:24-bookworm-slim /usr/local/bin/node /usr/local/bin/node
ENV LD_LIBRARY_PATH=/usr/local/lib
USER 10001:10001
WORKDIR /tmp
"""


def git(*args):
    return sp.check_output(["git", *args], cwd=ROOT)


def docker(*args, data=None, timeout=600):
    return sp.check_output(["docker", *args], input=data, timeout=timeout)


def binaries(rev):
    source = git("archive", rev, "--", "crates", "Cargo.toml", "Cargo.lock", "LICENSE")
    build = """tar xf -
cargo build --offline --locked --release -p diagonal-server -p diagonal-mcp >&2
cd target/release
tar cf - diagonal-server diagonaldb-mcp"""
    output = docker("run", "--rm", "-i", "--network=none", "--platform=linux/amd64",
                    "--cpus=2", "--memory=2g", "-w", "/src", "rust:1-slim",
                    "sh", "-ec", build, data=source)
    with tarfile.open(fileobj=io.BytesIO(output)) as src:
        return {"bin/" + name: src.extractfile(name).read() for name in TOOLS}


def resources(rev):
    files = {}
    files["README.md"] = git("show", rev + ":docs/installation.md")
    files["new_keys.py"] = git("show", rev + ":crates/diagonal-server/new_keys.py")
    files["SOURCE_TREE"] = git("rev-parse", rev + "^{tree}")
    for name in INCLUDE:
        files[name] = git("show", rev + ":" + name)
    return files


def package(files, prefix):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w") as archive:
        for path, content in sorted(files.items()):
            item = tarfile.TarInfo(f"{prefix}/{path}")
            item.size = len(content)
            item.mode = 0o755 if path.startswith("bin/") else 0o644
            archive.addfile(item, io.BytesIO(content))
    return gzip.compress(out.getvalue(), mtime=0)


def verify(blob, prefix, version):
    runtime = "diagonal-verify-" + secrets.token_hex(8)
    docker("build", "--network=none", "--platform=linux/amd64", "-t", runtime, "-", data=RUNTIME)
    try:
        verify_script = """tar xzf -
cd "$1"
test "$(bin/diagonal-server --version)" = "diagonal-server $2"
test "$(bin/diagonaldb-mcp --version)" = "diagonaldb-mcp $2"
python3 -B new_keys.py --agents /tmp/credentials/keys
test -s /tmp/credentials/keys
python3 -B drivers/erp.py --server ./bin/diagonal-server
python3 -B drivers/check_agents.py --server ./bin/diagonal-server
python3 -B drivers/check_studio.py --server ./bin/diagonal-server
"""
        log = docker("run", "--rm", "-i", "--network=none", "--platform=linux/amd64",
                     "--cpus=2", "--memory=1g", runtime, "sh", "-ec", verify_script,
                     "check", prefix, version, data=blob, timeout=120)
        print(log.decode().strip())
    finally:
        docker("image", "rm", runtime)


def powershell(script, **values):
    # Keep paths and other inputs out of the PowerShell source.
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    # Use Windows PowerShell's own certificate provider even when started from pwsh 7.
    env = {**os.environ, **values, "PSMODULEPATH": str(shell.parent / "Modules")}
    sp.run([shell, "-NoProfile", "-NonInteractive", "-Command", "$ErrorActionPreference='Stop'\n" + script],
           env=env, check=True, timeout=60)


class WindowsSigner:
    def __init__(self, tool, thumbprint, timestamp_url, store):
        if not re.fullmatch(r"[a-fA-F0-9]{40}", thumbprint):
            raise ValueError("expected a 40-digit hexadecimal certificate thumbprint")
        url = urlsplit(timestamp_url)
        if (url.scheme not in ("https", "http") or not url.hostname or url.username is not None
                or url.fragment or any(c.isspace() for c in timestamp_url)):
            raise ValueError("expected an RFC 3161 server URL without credentials or fragments")
        if store not in ("CurrentUser", "LocalMachine"):
            raise ValueError("unsupported signing certificate store")
        if not tool.is_absolute() or tool.name.lower() != "signtool.exe" or not tool.is_file():
            raise ValueError("supply the absolute path to the Windows SDK signtool.exe")
        self.tool = tool
        self.thumbprint = thumbprint.upper()
        self.timestamp_url = timestamp_url
        self.store = store

    def preflight(self):
        powershell(r"""
$now = Get-Date
$certs = @(Get-ChildItem -Path "Cert:\$env:DDB_STORE\My" -CodeSigningCert |
    Where-Object { $_.Thumbprint -eq $env:DDB_SIGNER -and $_.HasPrivateKey -and
                   $_.NotBefore -le $now -and $now -lt $_.NotAfter })
if ($certs.Count -ne 1) { throw 'Expected one current code signing certificate with a private key' }
""", DDB_STORE=self.store, DDB_SIGNER=self.thumbprint)

    def sign(self, exe):
        machine = ["/sm"] if self.store == "LocalMachine" else []
        sp.run([self.tool, "sign", "/s", "My", *machine, "/sha1", self.thumbprint,
                "/fd", "SHA256", "/tr", self.timestamp_url, "/td", "SHA256", exe],
               check=True, timeout=180)

    def verify(self, exe):
        # /tw turns a missing timestamp into a warning. Reject warnings as well as errors.
        sp.run([self.tool, "verify", "/pa", "/all", "/tw", exe], check=True, timeout=120)
        powershell("""
$sig = Get-AuthenticodeSignature -LiteralPath $env:DDB_EXE
if ($sig.Status -ne 'Valid' -or $sig.SignatureType -ne 'Authenticode' -or
    !$sig.TimeStamperCertificate -or $sig.SignerCertificate.Thumbprint -ne $env:DDB_SIGNER) {
    throw 'Expected a valid timestamped Authenticode signature from the selected certificate'
}
""", DDB_EXE=str(exe), DDB_SIGNER=self.thumbprint)


def signing_options(parser, args):
    options = (args.signtool, args.windows_cert, args.timestamp_url)
    if not any(value is not None for value in options) and not args.windows_store and not args.check_signing:
        return None
    if sys.platform != "win32" or not all(options):
        parser.error("signing requires Windows, --signtool, --windows-cert and --timestamp-url")
    try:
        signer = WindowsSigner(*options, args.windows_store or "CurrentUser")
        signer.preflight()
    except sp.SubprocessError:
        parser.error("could not confirm a current code signing certificate with a private key")
    except (ValueError, OSError) as error:
        parser.error(f"Windows signing preflight failed: {error}")
    return signer


def windows(rev, files, prefix, version, signer=None):
    source = git("archive", "--format=zip", rev, "--", "crates", "Cargo.toml", "Cargo.lock", "LICENSE")
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        with zipfile.ZipFile(io.BytesIO(source)) as src:
            src.extractall(root)
        sp.run(["cargo", "build", "--release", "--offline", "--locked", "--target",
                "x86_64-pc-windows-msvc", "-p", "diagonal-server", "-p", "diagonal-mcp"],
               cwd=root, check=True, timeout=600, env={**os.environ, "CARGO_TARGET_DIR": str(root / "target")})
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name in TOOLS:
                exe = root / "target/x86_64-pc-windows-msvc/release" / (name + ".exe")
                if signer:
                    signer.sign(exe)
                archive.write(exe, f"{prefix}/bin/{exe.name}")
            for name, content in sorted(files.items()):
                archive.writestr(f"{prefix}/{name}", content)
    blob = out.getvalue()
    with tempfile.TemporaryDirectory() as work:
        with zipfile.ZipFile(io.BytesIO(blob)) as archive:
            archive.extractall(work)
        root = Path(work) / prefix
        if signer:
            for name in TOOLS:
                signer.verify(root / "bin" / (name + ".exe"))
        for name in TOOLS:
            got = sp.check_output([root / "bin" / (name + ".exe"), "--version"], cwd=root, timeout=10)
            if got.decode().strip() != f"{name} {version}":
                raise ValueError(f"unexpected {name} version")
        keys = Path(work) / "credentials/keys"
        sp.run([sys.executable, "-B", "new_keys.py", "--agents", keys], cwd=root, check=True, timeout=10)
        if not keys.stat().st_size:
            raise ValueError("empty key file")
        for example in ("erp", "check_agents", "check_studio"):
            sp.run([sys.executable, "-B", f"drivers/{example}.py", "--server", "bin/diagonal-server.exe"],
                   cwd=root, check=True, timeout=120)
    return blob


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, nargs="?")
    parser.add_argument("--windows-cert", help="sign both Windows executables with this certificate thumbprint")
    parser.add_argument("--windows-store", choices=("CurrentUser", "LocalMachine"), help="default: CurrentUser")
    parser.add_argument("--signtool", type=Path, help="absolute path to the Windows SDK signtool.exe")
    parser.add_argument("--timestamp-url", help="RFC 3161 timestamp service for signed Windows builds")
    parser.add_argument("--check-signing", action="store_true", help="check the signing configuration and exit")
    args = parser.parse_args()
    if not args.check_signing and args.destination is None:
        parser.error("provide a new output directory")
    if args.check_signing and args.destination is not None:
        parser.error("specify either an output directory or --check-signing")
    signer = signing_options(parser, args)
    if args.check_signing:
        print("Found a current code signing certificate with a private key. No files signed.")
        return
    if sys.platform == "win32" and not signer:
        print("Building unsigned Windows binaries. No signing configuration supplied.", file=sys.stderr)
    rev = git("rev-parse", "HEAD").decode().strip()
    version = tomllib.loads(git("show", rev + ":Cargo.toml").decode())["workspace"]["package"]["version"]
    if version != json.loads(git("show", rev + ":drivers/agent-protocol.json"))["version"]:
        raise ValueError("the advertised agent protocol and workspace versions differ")
    prefix = f"diagonaldb-{version}"
    linux = prefix + "-linux-x86_64"
    win = prefix + "-windows-x86_64"
    if args.destination.exists():
        raise FileExistsError("choose a new output directory")
    files = resources(rev)
    blob = package({**files, **binaries(rev)}, linux)
    verify(blob, linux, version)
    artifacts = {linux + ".tar.gz": blob}
    if sys.platform == "win32":
        artifacts[win + ".zip"] = windows(rev, files, win, version, signer)
    args.destination.mkdir(parents=True)
    with (args.destination / "SHA256SUMS").open("x", encoding="ascii", newline="\n") as out:
        for name, data in artifacts.items():
            (args.destination / name).write_bytes(data)
            line = f"{hashlib.sha256(data).hexdigest()}  {name}"
            print(line)
            out.write(line + "\n")


if __name__ == "__main__":
    main()
