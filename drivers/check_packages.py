"""Install local archives offline and run a cross-language round trip."""
import argparse
import json
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
from unittest import TestCase

from erp import running_server

CHECK = TestCase()
NODE = r"""
import { readFileSync } from 'node:fs';
import { AgentClient, Client, ServerError, reportTask } from 'diagonaldb';
const [tenant, actor, token] = readFileSync('inventory.key', 'ascii').trim().split(/\s+/);
const client = new AgentClient(tenant, actor, token, {port: Number(process.argv[2])});
try {
  await client.connect();
  const task = JSON.parse(readFileSync('task.json', 'utf8'));
  const mapping = {id: task.id, contextId: task.contextId, key: 'short'};
  const first = await reportTask(client, task, mapping);
  const retry = await reportTask(client, task, mapping);
  console.log(JSON.stringify([first, retry, await client.request('diagonal')]));
} finally {
  client.close();
}
"""
PYTHON = """
from diagonaldb import AgentClient, Client, MISSING, ServerError, schema
from pathlib import Path
import sys, json
parts = Path('sales.key').read_text(encoding='ascii').split()
with AgentClient(*parts, port=int(sys.argv[1])) as sales:
    print(json.dumps(sales.request('expect', id='issue-456', executor='inventory',
                                  key='ship', expected='i:100')))
"""


def exercise(root, server, python, cli):
    lines = []
    for actor in ("sales", "inventory"):
        line = f"demo {actor} {secrets.token_hex(32)}\n"
        (root / f"{actor}.key").write_text(line, encoding="ascii")
        lines.append(line)
    (root / "keys").write_text("".join(lines), encoding="ascii")
    task = json.loads(Path(__file__).with_name("agent-tasks.json").read_text(encoding="utf-8"))[1]
    (root / "task.json").write_text(json.dumps(task), encoding="utf-8")
    (root / "inventory.mjs").write_text(NODE, encoding="utf-8")
    with running_server(server, root / "data", root / "keys") as port:
        def command(actor, *args, status=0):
            proc = sp.run([cli, "--credential", actor + ".key", "--port", str(port), *args],
                          cwd=root, capture_output=True, text=True, timeout=20)
            CHECK.assertEqual(proc.returncode, status, proc.stderr)
            return json.loads(proc.stderr if status else proc.stdout)

        CHECK.assertEqual(command("sales", "register")["revision"], "1")
        CHECK.assertEqual(command("inventory", "register")["revision"], "2")
        sale = sp.check_output([python, "-I", "-c", PYTHON, str(port)], cwd=root, timeout=20)
        CHECK.assertEqual(json.loads(sale)["revision"], "3")
        output = sp.check_output(["node", "inventory.mjs", str(port)], cwd=root, timeout=20)
        first, retry, view = json.loads(output)
        CHECK.assertEqual(first, retry)
        CHECK.assertEqual(first["revision"], "4")
        CHECK.assertEqual(command("sales", "diagonal"), view)
        CHECK.assertEqual(view["rows"][0]["reason"], "VALUE")
        correction = ("correct", "--id", task["id"], "--version", "4", "--outcome", "i:100", "--key", "fix")
        CHECK.assertEqual(command("sales", *correction, status=1), {"error": "ACCESS"})
        CHECK.assertEqual(command("inventory", *correction)["revision"], "5")
        CHECK.assertEqual(command("sales", "diagonal", "--at", "4"), view)
        CHECK.assertEqual(command("inventory", "diagonal")["rows"], [])
        CHECK.assertEqual(command("sales", "watch", "--after", "4", "--wait-ms", "0")["rows"][0]["event"],
                          "RESOLVED")
        invalid = sp.run([cli, "--credential", "keys", "--port", str(port), "diagonal"],
                         cwd=root, capture_output=True, text=True, timeout=10)
        CHECK.assertEqual(invalid.returncode, 2)
        for line in lines:
            CHECK.assertNotIn(line.split()[2], invalid.stderr + invalid.stdout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", required=True, type=Path)
    parser.add_argument("wheel", type=Path)
    parser.add_argument("tarball", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        windows = sys.platform == "win32"
        scripts = root / "env" / ("Scripts" if windows else "bin")
        python = scripts / ("python.exe" if windows else "python")
        cli = scripts / ("diagonaldb.exe" if windows else "diagonaldb")
        sp.run(["uv", "venv", "--offline", "--python", sys.executable, "env"],
               cwd=root, check=True, timeout=60)
        sp.run(["uv", "pip", "install", "--offline", "--python", python, args.wheel.resolve(strict=True)],
               cwd=root, check=True, timeout=60)
        (root / "package.json").write_text('{"private":true}', encoding="ascii")
        shutil.copyfile(args.tarball, root / "client.tgz")
        npm = shutil.which("npm.cmd" if windows else "npm")
        sp.run([npm, "install", "--offline", "--ignore-scripts", "--no-audit", "--no-fund", "./client.tgz"],
               cwd=root, check=True, timeout=90)
        exercise(root, args.server.resolve(strict=True), python, cli)
    print("Installed Python, CLI and Node.js passed delegation, A2A retry, correction, access and history.")


if __name__ == "__main__":
    main()
