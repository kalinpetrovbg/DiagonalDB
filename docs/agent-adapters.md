# Connect agents from Python, Node.js, MCP and A2A

[Documentation](README.md) · [Contract rules](agent-contracts.md#transition-rules) · [Credentials and permissions](agent-history.md#change-credentials-and-permissions)

The [agent server](agent-contracts.md#register-a-principal) owns the
contract, comparison and retry receipts. Each client authenticates as
one principal. The database records a statement about an external action.
A task reporting success does not prove that the external action occurred.

The [1.1 client guide](client-packages.md) covers installable alpha
packages and the agent CLI. The examples below run from the source tree.

## Run the two-process check

With stable Rust, Python 3.10+ and Node.js 20+ available, run the commands
from the repository root. The clients and bridge need no extra packages.

```sh
cargo build --locked -p diagonal-server
python -B drivers/check_agents.py
```

The [test](../drivers/check_agents.py) generates temporary credentials,
uses a fresh book and binds the server to an ephemeral loopback port.
Sales runs as an MCP process backed by Python. Inventory runs as a
separate Node.js process importing A2A task results.

1. Sales delegates a request for 100 units and disconnects at revision 3.
2. Inventory imports a completed task reporting 98. A duplicate import
   returns the same receipt. An unexpected task or context is rejected.
3. Sales restarts the bridge and reads the missed event. Both clients
   see one open contract with the same two values.
4. Inventory explicitly corrects its recorded quantity at version 4.
   Sales receives the resolution at revision 5.
5. A second task fails and its requester withdraws it. Another tenant
   using the same agent name sees neither task.

These processes run deterministic examples. No model or ERP is called.
The service authenticates each participant. The [AgentBench tests](agentbench.md#live-delivery)
exercise the same state transitions with a separate trusted subscriber
to compare delivery across databases.

## Client API

For a separate interactive example, start the [local agent service](agent-contracts.md#register-a-principal).
Use one demo token per process. Register both agents before creating the
contract. All values in a request are strings. Revisions and typed integers
retain their decimal precision through JSON. The shared [protocol file](../drivers/agent-protocol.json)
defines operations, field order, lexical patterns, row fields and errors.

Use a fresh agent book and the example keys for `demo`. Set
`ACCOUNTING_KEY` in the accounting shell and `FINANCE_KEY` in the
finance shell. Use the corresponding tokens from the generated key
file. Give each process only its own credential.

First register accounting so it can accept the assignment.

```js
import { AgentClient } from './drivers/javascript/agents.mjs';

const client = await new AgentClient('demo', 'accounting', process.env.ACCOUNTING_KEY).connect();
try {
  await client.request('register');
} finally {
  client.close();
}
```

Next register finance and request the posting. The pending request does
not appear in the initial `diagonal` response.

```python
# Run with drivers/python on the module search path.
import os
from diagonal_agents import AgentClient

with AgentClient("demo", "finance", os.environ["FINANCE_KEY"]) as finance:
    finance.request("register")
    finance.request("expect", id="invoice-123", executor="accounting",
                    key="req1", expected="s:posted")
    print(finance.request("diagonal"))
```

Finally reconnect accounting and report the failure. Run both Node.js
snippets as separate ES modules from the repository root.

```js
import { AgentClient } from './drivers/javascript/agents.mjs';

const accounting = await new AgentClient('demo', 'accounting', process.env.ACCOUNTING_KEY).connect();
try {
  await accounting.request('register');
  const result = await accounting.request('report', {
    id: 'invoice-123', key: 'attempt1', outcome: 'FAILED'
  });
  console.log(result.revision);
} finally {
  accounting.close();
}
```

Run the finance snippet again. The same key returns the original
receipt, and the new list includes the failure. The second accounting
registration is also idempotent. Responses have `revision`, `peers`
and `rows`. Catch `ServerError` and inspect `code` for a server
rejection. Validate names
before use. The server checks signed and unsigned numeric ranges.

| Operation | Arguments | Scope |
|---|---|---|
| `register` | None | Connected identity |
| `resolve` | `agent` | Same tenant |
| `expect` | `key, id, executor, expected`, optional `deadline` | Requester |
| `report` | `key, id, outcome` | First executor statement |
| `correct` | `key, id, version, outcome` | Executor, matching version |
| `withdraw` | `key, id` | Requester |
| `contract` | `id`, optional `at` | Either participant |
| `diagonal` | Optional `at` | Own view |
| `watch` | `after, wait_ms` | Own changes after a saved revision |

Use one outstanding request per connection. Reconnect after transport
failure. Reuse the original key and the same arguments when the outcome
of a write is uncertain. Save a watch revision only after the entire
batch is handled. See [cursor recovery](agent-contracts.md#follow-one-agents-changes)
and [historical access](agent-history.md).

## MCP tools

The [stdio adapter](../drivers/agent_mcp.py) targets
[MCP 2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/server/tools).
Use a private file with exactly one line containing tenant, agent and
token. The file is provisioned outside tool arguments. Point an MCP
client's stdio server configuration at a command like the following.

```sh
python drivers/agent_mcp.py --credential /private/finance.key --port 7655
```

After [initialization](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle),
`tools/list` returns the nine operations prefixed with `agent_`, including
JSON input and result schemas. A tool call uses named arguments.

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"agent_diagonal","arguments":{}}}
```

Each reply has structured content and the same JSON serialized as text.
Tool failures return `isError` and a structured error such as
`{"error":{"code":"STALE"}}`. Unknown methods and tools use JSON-RPC
errors. The adapter limits input lines to 65,536 bytes including LF.
It never retries a write. The original Rust MCP service still operates
on base matrices.

## A2A task imports

The [Node adapter](../drivers/javascript/a2a.mjs) accepts a narrow subset
of [A2A 0.3.0 Task objects](https://a2a-protocol.org/v0.3.0/specification/).
The caller authenticates the upstream service and supplies a trusted
contract ID, context ID and stable receipt key. The task cannot name
the reporting principal or trigger a correction.

```js
import { reportTask } from './drivers/javascript/a2a.mjs';

await reportTask(inventory, task, {
  id: 'issue-456', contextId: 'orders', key: 'answer1'
});
```

- Submitted, working, input-required and auth-required tasks keep the
  contract awaiting a report. The adapter returns JavaScript `null`.
- A completed task must supply one artifact with one data part containing
  only `outcome`, for example `{"outcome":"i:98"}`. Free text and ambiguous
  artifacts are rejected.
- This workflow maps failed, rejected and canceled tasks to `FAILED`.
  Preserve the original upstream state separately when the distinction
  matters. The requester retains control over withdrawal.
- A later correction edits the database statement. It does not restart
  a terminal A2A task. This import helper implements no A2A transport,
  discovery, orchestration or authentication service.

## Verify the pinned schemas

In a separate Python environment install `jsonschema==4.25.1` for validation.
The [checker](../drivers/check_agent_schemas.py) downloads the
[A2A schema](https://raw.githubusercontent.com/a2aproject/A2A/v0.3.0/specification/json/a2a.json)
and [MCP schema](https://raw.githubusercontent.com/modelcontextprotocol/modelcontextprotocol/2025-06-18/schema/2025-06-18/schema.json)
and checks their SHA-256 digests. For offline use pass local copies via
`--a2a FILE --mcp FILE`.

```sh
python -B drivers/check_agent_schemas.py
```

The check covers three [task fixtures](../drivers/agent-tasks.json),
initialization, tool discovery, nine input schemas, response shapes and
20 error codes. Schema checks cover this subset of the protocols.

## Trust boundaries

Keep the database on loopback. Restrict key files to the relevant local
account and run each bridge with only its own credential. Do not record
tokens in prompts, source code or tool calls. Follow the [key rotation
and suspension procedure](agent-history.md#change-credentials-and-permissions).
Use an authenticated, encrypted channel with peer verification for
remote agent communication. The demo has no remote listener for agents.
Additional transport and deployment work is required before public use.
