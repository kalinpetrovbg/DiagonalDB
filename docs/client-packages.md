# DiagonalDB client packages

The 1.1 development clients connect to the local DiagonalDB 1.0.0 server.
Build them from the repository root. They include the protocol schema and
require no runtime libraries beyond Python 3.10+ or Node.js 20+. The server
is installed separately. These local builds have not been published to a
package registry. See the proprietary LICENSE for distribution terms.

## Build and install

Use uv and npm. Install into a fresh Python virtual environment and a
separate Node project. Replace the paths with the actual archive locations.

```sh
uv build --wheel --out-dir target/clients
npm pack --ignore-scripts --pack-destination target/clients
```

```sh
python -m pip install /path/to/diagonaldb-1.1.0a1-py3-none-any.whl
npm install --ignore-scripts /path/to/diagonaldb-1.1.0-alpha.1.tgz
```

Use a private credential file per identity. Each file contains a single
line with the tenant, agent and 64 hexadecimal token characters separated
by spaces. Keep the full server roster private. The following example
uses two identities in the same tenant on port 7655. For setup see the
[agent server guide](https://github.com/kalinpetrovbg/DiagonalDB/blob/main/docs/agent-contracts.md#register-a-principal).

The example assumes sales and inventory credentials. The example key
generator in 1.0.0 provisions finance, accounting and inventory. With
those credentials, use finance's single-principal file for the requester
and keep inventory as the executor. Never pass the complete roster.

## Run the CLI

```sh
diagonaldb --credential sales.key register
diagonaldb --credential inventory.key register
diagonaldb --credential sales.key expect --id stock --executor inventory --expected i:100 --key send1
diagonaldb --credential inventory.key report --id stock --outcome i:98 --key count1
diagonaldb --credential sales.key diagonal
```

In a new book, the report creates revision 4. In an existing book use
the revision from the contract row for the correction. Use the snapshot
revision for the historical read.

```sh
diagonaldb --credential inventory.key correct --id stock --version 4 --outcome i:100 --key fix1
diagonaldb --credential sales.key diagonal --at 4
diagonaldb --credential sales.key diagonal
```

The snapshot still reports a difference of two units. The live list is
empty. A retry of the same write must reuse the original idempotency key
and arguments. Use `diagonaldb --help` for operations and
`diagonaldb correct --help` for arguments. Successful commands print JSON.
Server errors include the protocol code on stderr and exit with status 1.
Invalid arguments exit with status 2.

## Python

```python
from pathlib import Path
from diagonaldb import AgentClient

identity = Path("sales.key").read_text(encoding="ascii").split()
with AgentClient(*identity) as client:
    print(client.request("diagonal"))
```

## Node.js

```js
import { readFileSync } from 'node:fs';
import { AgentClient } from 'diagonaldb';

const identity = readFileSync('inventory.key', 'ascii').trim().split(/\s+/);
const client = new AgentClient(...identity);
try {
  await client.connect();
  console.log(await client.request('diagonal'));
} finally {
  client.close();
}
```

Both packages expose `Client` for numeric deliveries on the separate
delivery server. The JavaScript package also exports `reportTask` for
the supported A2A outcomes. The agent clients preserve revisions as
decimal strings and use one authenticated connection per identity.

## Verify the installed packages

After building both archives, run the following command on Linux with
the local Rust server available. The [integration test](https://github.com/kalinpetrovbg/DiagonalDB/blob/main/drivers/check_packages.py)
uses uv and npm in temporary directories, installs both packages offline
and launches a fresh local server.

```sh
python -B drivers/check_packages.py --server target/debug/diagonal-server target/clients/*.whl target/clients/*.tgz
```

The test checks delegation from Python, an A2A report from Node.js,
duplicate receipts, denied edits, correction through the CLI and the
original historical view. Keep only one archive of each type in the
output directory when using these wildcards.

Both packages installed on the Windows test host. Windows Application
Control blocked the generated CLI launcher there. The complete installed
workflow passed on Linux. Follow local application control policy.
