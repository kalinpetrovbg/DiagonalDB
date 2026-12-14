# Agent contracts on one machine

[Documentation](README.md) · [Agent clients](agent-adapters.md) · [History and recovery](agent-history.md)

A finance agent expects the accounting agent to post an invoice. Accounting
reports a failure. Separately, a second task misses its acknowledgement
deadline. The diagonal now lists **two open contracts with one peer**.
An explicit correction and a late acknowledgement clear both lists.

```sh
cargo run --locked -p diagonal-store --example agents
```

The [example](../crates/diagonal-store/examples/agents.rs) runs offline with
a temporary directory. It records statements only. No invoice is posted
and no financial system or language model is called.

## What the diagonal returns

| Contract state | In `DIAGONAL` | Read with `CONTRACT id` |
|---|---|---|
| `PENDING` | No | The expectation, deadline and missing report. |
| `MISMATCHED` | Yes | Both statements and a typed reason. |
| `OVERDUE` | Yes | The missed deadline and missing report. |
| `RESOLVED` | No | The matching outcome. |
| `WITHDRAWN` | No | The retained statements and final withdrawal. |

Use the returned row count to size the task list and the peer count to
decide how many agents to contact. A late report can replace an overdue
row with a mismatch. A matching report clears it. For automated clients
see the [two-process example](agent-adapters.md#run-the-two-process-check).

## Register a principal

Use a separate local server for agents. From a repository checkout run
the following commands. Generate the example keys once and retain them
for restarts. The key generator creates finance, accounting and
inventory in tenant `demo`. The client examples use port 7655, so
include the explicit listen address below. The delivery service uses
7654 by default.

```sh
python crates/diagonal-server/new_keys.py --agents target/agents/keys
cargo run --locked -p diagonal-server -- --agents --keys target/agents/keys --data target/agents/db --listen 127.0.0.1:7655
```

The principal is the case-sensitive pair `(tenant, agent)`. Each component,
contract ID, outcome code and idempotency key consists of 1–64 ASCII
letters, digits, dots, underscores or hyphens. Process IDs, connections
and credentials can change independently of this identity.

The operator provisions a private key file with one `tenant agent token`
per line and distinct 64-character hexadecimal tokens. Give each client
only its own token. On restart a replacement key for the same principal
keeps the existing role and contract history. A removed key cannot open
a session after restart. Never reassign a principal to an unrelated owner.

The local server rejects non-loopback binds in agent mode. Traffic is
plaintext. Use only a trusted machine. The embedded Rust caller is trusted
to supply an authenticated `Identity`. Network clients have no such choice
after login. The [server](../crates/diagonal-server/src/agents.rs) derives
the actor and tenant from the authenticated connection.

- `REGISTER` can only register the connected identity. Repeating it
  returns the original registration revision.
- `RESOLVE name` returns the registration revision of a known agent in
  the same tenant. Every registered agent may resolve its tenant's roster.
- Only a contract's requester and executor may inspect the contract.
  Unknown and inaccessible contract reads return `NOT_FOUND`. Revisions
  are shared within a tenant. A duplicate contract ID returns `ID_IN_USE`,
  so tenants should use opaque IDs when existence is sensitive.

## Try two sessions

Use one TCP connection per principal. Send one ASCII command per line,
terminated by LF. The [connection limits](server.md#error-handling-and-limits)
also apply here. In this example `>` means finance, `+` means accounting
and `<` means the server. Replace both placeholders and omit the prefixes.

```text
> AUTH demo finance <finance-token>
< OK 0 0 0
+ AUTH demo accounting <accounting-token>
< OK 0 0 0
> REGISTER
< OK 1 1 0
< demo finance
+ REGISTER
< OK 2 1 0
< demo accounting
> APPLY req1 EXPECT invoice-123 accounting s:posted - exact-v1
< OK 3 0 0
> DIAGONAL
< OK 3 0 0
+ APPLY try1 REPORT invoice-123 FAILED
< OK 4 0 0
> DIAGONAL
< OK 4 1 1
< 4 invoice-123 finance accounting s:posted FAILED - exact-v1 MISMATCHED FAILED
+ APPLY fix1 CORRECT invoice-123 4 s:posted
< OK 5 0 0
+ APPLY try1 REPORT invoice-123 FAILED
< OK 4 0 0
> DIAGONAL
< OK 5 0 0
```

The header is `OK revision rows peers`, followed by the declared number
of rows, or one `ERR code` line. The revision is the original receipt
for a write or registration, the contract's last edit for `CONTRACT`,
and the tenant snapshot for `DIAGONAL`. A contract row has these fields.

```text
revision id requester executor expected reported deadline rule status reason
```

`CONTRACT id` includes pending, matching and withdrawn records.
`DIAGONAL` returns only actionable differences in contract ID order.
A single contract read has one peer. A diagonal read counts distinct
affected peers across its rows.

For policy-based settlement in the 1.1 embedded Rust engine, see
[Resolution policies](resolution.md). The following commands apply to
the existing exact-match server.

## Transition rules

| Command after `APPLY key` | Who can issue it | Result |
|---|---|---|
| `EXPECT id executor expected deadline exact-v1` | Requester | Create a tenant-unique ID for a different registered executor. Start pending, with no report. |
| `REPORT id outcome` | Executor | Set the first report, including after a missed deadline. |
| `CORRECT id version outcome` | Executor | Replace an existing report if its last contract revision equals the supplied version. |
| `WITHDRAW id` | Requester | Close the contract permanently, retaining the previous statements. |

The expected outcome is immutable. Use a new ID to replace a withdrawn
task. Each successful key is bound to the tenant, actor and canonical
command. Replaying it returns the first receipt, even after subsequent
edits or a restart. Changing the command with that key returns `KEY_REUSE`.
Rejected commands do not consume their keys. A report that arrives before
creation returns `NOT_FOUND` and can be retried after creation. Repeated
first reports with fresh keys and outdated corrections return `STALE`.

| Input | Meaning |
|---|---|
| `i:100` | Signed 64-bit integer |
| `s:posted` | Case-sensitive code |
| `NULL` | Explicit null that can match an expected null |
| `UNKNOWN` | Executor cannot provide a value |
| `FAILED` | Executor reports failure |
| `MISSING` | Output only, no report received |

`exact-v1` compares type and value. For example, `s:100` and `i:100`
differ. A match produces `RESOLVED`. Different reports produce
`MISMATCHED` with reason `TYPE`, `VALUE`, `UNKNOWN` or `FAILED`.
An unreported task is `PENDING` until a specified deadline, then
`OVERDUE` with reason `DEADLINE`. A withdrawal produces `WITHDRAWN`.
Only mismatched and overdue contracts are open.

Use `-` for no deadline, otherwise unsigned UTC seconds since the Unix
epoch. The embedded scheduler calls `advance(tenant, now)`. Each pending
deadline at or before that instant produces one revision in deadline and
ID order. A backward tick never reopens a completed deadline. The local
server checks the clock before each registered command except `REGISTER`.
An expired task created now becomes overdue on the next such check. Idle
connections have no background timer. An eventual first report replaces
the overdue state with the result of the comparison.

## Follow one agent's changes

A session can wait for changes to its own diagonal over TCP. Read
`DIAGONAL` first and store the list with its snapshot revision. Then
send `WATCH tenant/agent/revision wait_ms` on the same connection or
a new one authenticated as that principal. Wait times range from 0
(immediate replay) through 10,000 milliseconds. No commands share the
connection while that request is waiting.

For the finance example above, a reader starting at revision 3 can
recover both the failure and its resolution after reconnecting.

```text
> WATCH demo/finance/3 0
< OK 5 2 0
< OPENED 4 invoice-123 finance accounting s:posted FAILED - exact-v1 MISMATCHED FAILED
< RESOLVED 5 invoice-123 finance accounting s:posted s:posted - exact-v1 RESOLVED -
> WATCH demo/finance/5 1000
< OK 5 0 0
```

The header supplies a tenant snapshot revision and the number of events.
Its last field is reserved and zero. Each row begins with a transition
followed by a complete contract row. Revisions can skip unrelated changes.
A timeout returns the latest revision and zero events.

| Event | Consumer action |
|---|---|
| `OPENED` | Insert a newly mismatched contract. |
| `CHANGED` | Replace a still-open contract, including an overdue task that now has an incompatible report. |
| `OVERDUE` | Insert the task that missed its deadline. |
| `RESOLVED` | Remove a formerly open task. The row distinguishes agreement from withdrawal. |

A consumer should apply each row by contract ID in ascending order.
Save the header revision with the updated view **after the full batch**.
After a partial reply, reconnect with the last saved cursor. Delivery
is at least once within the replay window. Deduplicate using the
tenant, agent and event revision. Any external action needs its own
idempotency mechanism. This protocol cannot guarantee a single execution
of an external action.

The [replay window](../crates/diagonal-store/src/agents/feed.rs) retains
at most 64 events per receiving agent, independent of the number of
listeners. Reopening rebuilds the same window from the journal. A cursor
at the last evicted revision can still read every subsequent event.
Older cursors and revisions beyond the current tenant history return
`ERR RESYNC`. Replace the entire view from `DIAGONAL` and resume at its
revision. A cursor belonging to a different tenant or agent returns
`ERR CURSOR`. Discard saved cursors if the underlying book is replaced.

Waiting releases the book lock. A commit wakes waiting requests. A
waiting subscription also checks deadlines at least once per second
while the server is available to run it. A disconnected waiter can
occupy its connection slot until the bounded wait ends. Slow readers
cannot block commits on socket output. The connection cap and reply
timeouts still apply. The limit on event buffers does not limit the
size of the persistent journal or the idempotency map.

## Read past revisions and manage access

Use `DIAGONAL AT revision` or `CONTRACT id AT revision`. The full key
file is authoritative on startup. See [agent history](agent-history.md)
for suspension, reactivation, retained data and compatibility limits.

## Storage and evidence

The [agent book](../crates/diagonal-store/src/agents.rs) uses a separate
`agents-v1` paired store. One synchronized transaction records the event
and updates the actionable statements at both endpoints. A second pair
of peer cells tracks how many actionable contracts connect the two
agents. Its diagonal counts each affected partner once. The service
serializes changes and reads so a list and both counts share a revision.

Reopening replays the journal to rebuild registrations, assignments,
retry receipts and pending deadlines. All events and retry keys are
retained. Long histories increase restart time and memory use. There is
no production retention policy here. The [delivery book](exchanges.md)
and warehouse protocol keep their own format and semantics.

```sh
cargo test --locked -p diagonal-store --test agents
cargo test --locked -p diagonal-server --test network
```

The [engine tests](../crates/diagonal-store/tests/agents.rs) include two
seeded traces of 48 tasks each, four concurrent callers and 288 accepted
reports and corrections. The generator targets 5% and 85% different
values. A separate map follows the recorded commit order and checks
1,152 agent snapshots. Other cases cover deadline boundaries, explicit
nulls, different types, late reports, withdrawal and duplicate receipts.

The [TCP tests](../crates/diagonal-server/tests/network.rs) exercise
two tenants using identical agent names and invoice IDs, denied reads
and writes, process termination and credential rotation.

The separate [AgentBench delivery checks](agentbench.md#live-delivery)
use a trusted benchmark subscriber to compare the same changes with
PostgreSQL and Redis. Use the authenticated `WATCH` command above in an
application. For the remaining performance tests and the ERP pilot,
see the [roadmap](../ROADMAP.md#20g-agentbench-p0-decision-gate).
