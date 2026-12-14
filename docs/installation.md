# Install DiagonalDB 1.0.0

Run the database on one trusted host. The server needs no separate
database, Rust toolchain or model service. The examples below use Python
3.10+ and the two-process check also needs Node.js 20+. Read the included
proprietary LICENSE before use. Commercial or production use requires
prior written permission.

Download the archive for your system and [SHA256SUMS](https://github.com/kalinpetrovbg/DiagonalDB/releases/download/v1.0.0/SHA256SUMS)
from the [GitHub release](https://github.com/kalinpetrovbg/DiagonalDB/releases/tag/v1.0.0).
Run these commands in a new directory containing both files. Stop if
verification fails.

## Windows x64

**Windows signing.** The published Windows executables in 1.0.0 are unsigned. Windows
Application Control may block them even when the SHA-256 checksum
matches. Use an environment where your policy permits the binaries. Keep
application controls enabled.

Use PowerShell with Python on PATH.

```powershell
$file = 'diagonaldb-1.0.0-windows-x86_64.zip'
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
if ((Get-Content SHA256SUMS) -cnotcontains "$hash  $file") { throw 'Checksum mismatch' }
Expand-Archive -LiteralPath $file -DestinationPath .
Set-Location diagonaldb-1.0.0-windows-x86_64
.\bin\diagonal-server.exe --version
python -B drivers/erp.py --server bin/diagonal-server.exe
python -B drivers/check_agents.py --server bin/diagonal-server.exe
```

## Linux x86-64

Use a glibc system such as Debian 13 with GNU coreutils.

```sh
grep '  diagonaldb-1\.0\.0-linux-x86_64\.tar\.gz$' SHA256SUMS | sha256sum --check - &&
tar xzf diagonaldb-1.0.0-linux-x86_64.tar.gz &&
cd diagonaldb-1.0.0-linux-x86_64 &&
./bin/diagonal-server --version &&
python3 -B drivers/erp.py --server ./bin/diagonal-server &&
python3 -B drivers/check_agents.py --server ./bin/diagonal-server
```

## What success looks like

The server prints `diagonal-server 1.0.0`. Each example starts its own
temporary server and generates temporary credentials. Five scripted
agents see three exceptions at revision 11. The restored copy reaches
zero at revision 14. The original still has three. The second check
exercises the Python MCP adapter and a JavaScript A2A task result,
including a retry and a reconnect. Neither exercise posts a real invoice.

## Keep a local agent database

From the extracted directory, generate the demonstration credentials
**once** in a private directory. On Windows restrict the directory to
the server account. The commands below start a foreground server.

```powershell
$store = Join-Path $env:LOCALAPPDATA 'DiagonalDB'
python new_keys.py --agents "$store\keys"
.\bin\diagonal-server.exe --agents --keys "$store\keys" --data "$store\db" --listen 127.0.0.1:7655
```

```sh
umask 077
store="$HOME/.local/share/diagonaldb"
python3 new_keys.py --agents "$store/keys"
./bin/diagonal-server --agents --keys "$store/keys" --data "$store/db" --listen 127.0.0.1:7655
```

On subsequent starts, set the same directory variable and repeat the
server command. The key generator refuses to overwrite an existing file.
It provisions finance, accounting and inventory in tenant `demo`. Give
each client only its own token. Use a separate TCP connection per
identity. Send `AUTH demo finance <token>`, then `REGISTER` for finance.
Follow the [two-session example](https://github.com/kalinpetrovbg/DiagonalDB/blob/v1.0.0/docs/agent-contracts.md#try-two-sessions)
to create a contract with accounting and query `DIAGONAL`.

The agent service uses plaintext loopback TCP. Keep it on a trusted
machine. The agent MCP adapter is `drivers/agent_mcp.py`. The separate
`diagonaldb-mcp` binary serves the numeric paired store over stdio.
Give each store a separate data directory with one writer.

## Compatibility and recovery

- The 1.0 agent API uses the [documented line protocol](https://github.com/kalinpetrovbg/DiagonalDB/blob/v1.0.0/docs/agent-contracts.md)
  and the typed `exact-v1` rule. The server allows 32 simultaneous
  connections, 1,024 bytes per command including LF and 8 MiB per reply body.
- Replay covers the last 64 changes per agent. On `ERR RESYNC`, fetch
  `DIAGONAL` again and resume `WATCH` at that revision. History and retry
  receipts have no expiry. Plan for increasing disk, memory and startup costs.
- Before an upgrade, stop the writer, copy the entire data directory to
  a fresh backup location and preserve the matching keys separately.
  Restore into a new directory. Start the server against that copy and
  compare the latest and historical lists before switching clients.
  Keep the original backup untouched.
- The store reads DGM2. Use the previous binary for DGM1. Earlier
  `agents-v1` journals are readable, but a permission change writes an
  `ACCESS` record older readers may reject. Roll back with the old
  executable, pre-upgrade copy and corresponding keys. This omits later edits.
- [Recovery tests](https://github.com/kalinpetrovbg/DiagonalDB/blob/v1.0.0/docs/agent-history.md)
  cover process termination. Power failure, media failure and automatic
  failover are outside that evidence.

`SOURCE_TREE` identifies the Git tree used to build the package.
