# Run the warehouse with Docker, Python and Node.js

[Documentation](README.md) · [Delivery protocol](server.md) · [Agent clients](agent-adapters.md)

This guide uses site credentials and delivery IDs. To delegate typed
tasks, use the [agent clients](agent-adapters.md) and the separate
[agent server](agent-contracts.md#register-a-principal).

| Client | Warehouse service | Agent service |
|---|---|---|
| Python | `diagonaldb.Client` | `diagonal_agents.AgentClient` |
| Node.js | `diagonaldb.mjs` | `agents.mjs` |
| Example endpoint | `127.0.0.1:7654` | `127.0.0.1:7655` |
| Example command | `python drivers/demo.py` | `python -B drivers/check_agents.py` after building the server |

## One-command server

Run from the repository root with Docker Compose v2 or later.

```sh
docker compose up --build --wait
```

This builds the [server image](../Dockerfile.server), starts a local
service on `127.0.0.1:7654` and waits for an authenticated health check.
The [Compose project](../compose.yaml) uses an unprivileged user, a
read-only root filesystem and a named volume for the exchange book and
three randomly generated site keys. The first launch initializes London,
Paris and Berlin. The [MCP image](../Dockerfile) still uses standard input.

Run this example with Python 3.10+ and no extra packages.

```sh
python drivers/demo.py
```

Both sites see 120 sent and 118 received. The example creates a fresh
delivery ID, corrects the receipt, verifies both lists and prints the
historical query. It reads the local demo keys through Docker without
printing them. Run `docker compose stop` to stop the service. Start it
again with the original command. The named volume stays in place across
container replacements. Deleting the volume would delete the book and keys.

Set `DIAGONALDB_PORT` in the shell before both commands to choose a
different local port. Keep this plaintext service on a trusted machine.
Anyone with Docker access to this demo can read all three keys. For
separate clients give each one only its own key. See the [connection
guide](server.md) for running the server with a private key file.

## Use the clients

The [Python module](../drivers/python/diagonaldb.py) and
[Node.js module](../drivers/javascript/diagonaldb.mjs) use only standard
libraries. The examples below assume the default port and a Paris token
provided in the application's environment. Set the import path to the
module location in your checkout.

```python
# Run with drivers/python on the module search path.
import os
from diagonaldb import Client, MISSING

with Client("Paris", os.environ["PARIS_KEY"]) as paris:
    result = paris.diagonal()
    for row in result.rows:
        print(row.id, row.sent, row.received)
    earlier = paris.pair("day", "A", at=result.revision)
```

```js
// Run as an ES module from the repository root with Node.js 20+.
import { Client, MISSING } from './drivers/javascript/diagonaldb.mjs';

const paris = await new Client('Paris', process.env.PARIS_KEY).connect();
try {
  const result = await paris.diagonal();
  for (const row of result.rows) console.log(row.id, row.sent, row.received);
  const earlier = await paris.pair('day', 'A', result.revision);
} finally {
  paris.close();
}
```

Both clients expose `report(period, id, sender, receiver, quantity)`,
`pair(period, id, at)`, `history(period, id, at)` and `diagonal(at)`.
Omit the last argument on reads for the latest snapshot. Writes affect
the authenticated side. Results have a revision, a partner count and
ordered rows. See the [protocol](server.md#read-the-replies) for row
fields and revision semantics.

| Statement | Python | Node.js |
|---|---|---|
| Report 120 cases | `120` | `120n` |
| Explicitly unknown quantity | `None` | `null` |
| Withdraw the statement | `MISSING` | `MISSING` |

Node.js returns quantities and revisions as `bigint`. Inputs may also be
safe integer numbers. Both modules reject out-of-range quantities and
invalid identifiers before writing. A server rejection raises
`ServerError` with a `code` property. Use one outstanding operation per
client. To reconnect, call `connect()` again and await it in Node.js.
Neither client retries a write. If the reply was lost, inspect the pair
and its history after reconnecting.

## Verify the same behavior in both languages

```sh
python -B drivers/check.py
```

The [test](../drivers/check.py) runs 31 [shared steps](../drivers/warehouse.json)
per language, including both signed 64-bit limits, equal daily totals,
corrections, duplicate reports, nulls, missing values, errors and a
reconnection. It uses a random Compose project and a temporary loopback
port. It then recreates the container with its original volume and
credentials. Each client reads the other client's historical delivery.
The test removes its own project, local image and volume on exit.
