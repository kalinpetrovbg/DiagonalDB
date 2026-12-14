# Agent history and process recovery

[Documentation](README.md) · [Agent protocol](agent-contracts.md) · [Delivery checks](agentbench.md#live-delivery)

Use a snapshot to inspect a decision at a past revision. Use the
[change feed](agent-contracts.md#follow-one-agents-changes) to bring
a local view up to date. The two mechanisms have different retention
rules.

| Need | Operation | Recovery boundary |
|---|---|---|
| Reconstruct a past discrepancy | `DIAGONAL AT revision` | Retained journal and historical permissions |
| Catch up after reconnecting | `WATCH tenant/agent/revision wait_ms` | Last 64 events per recipient |
| Recover after `ERR RESYNC` | `DIAGONAL`, then `WATCH` | Replace the local view and resume at the new snapshot revision |
| Retry a write with an uncertain result | Repeat the original `APPLY` and key | Original receipt retained for the same actor and command |

## Read a historical snapshot

The agent journal retains every revision from registration onward. In
[agent mode](agent-contracts.md) use `CONTRACT id AT revision` for one
task or `DIAGONAL AT revision` for the whole actionable list. The Rust
methods are `contract_at` and `at`. The current state still uses the
native conflict index. Historical reads replay only the selected tenant
through the requested revision into a temporary view.

After the [two-session example](agent-contracts.md#try-two-sessions),
the invoice resolved at revision 5. At revision 4 it was still open.

```text
> DIAGONAL AT 4
< OK 4 1 1
< 4 invoice-123 finance accounting s:posted FAILED - exact-v1 MISMATCHED FAILED
> CONTRACT invoice-123 AT 5
< OK 5 1 1
< 5 invoice-123 finance accounting s:posted s:posted - exact-v1 RESOLVED -
```

A snapshot reflects committed deadline transitions. Reading the past
does not recalculate deadlines from today's clock. An unavailable future
revision returns `REVISION`. Revision zero predates every registration.
A principal must have access now and at the requested revision. A
contract read also checks that the principal is one of its endpoints.

## Change credentials and permissions

The agent server treats the entire supplied key file as the roster
for this book. Keep a complete file across tenants. On startup it
reconciles permissions before accepting sessions. Each changed grant
takes one synchronized tenant revision. An interrupted startup resumes
the remaining changes on the next launch with the same file. The
embedded operator can call `reconcile_access` with the full set of
enabled identities and audit a registration with `access_at`.

- Replace the token for a principal and restart to rotate credentials.
  The identity, access interval and notification cursor remain valid.
- Omit a registered principal and restart to suspend it. The principal
  cannot log in, receive notifications or take new assignments. Existing
  contracts retain both statements and their original participants.
- Restore the same principal and restart to resume access. Load a new
  `DIAGONAL` before using `WATCH`. Cursors predating reactivation return
  `RESYNC`. Snapshots from the suspended interval return `ACCESS`.
  Earlier authorized snapshots are readable again.

The key file is external to the database. Do not assign an existing
identity to a different owner. Registry lookup still shows that a
suspended principal was registered. The server requires at least one key.
Stop the service to deny all network access.

## What is retained

The [history example](../crates/diagonal-store/examples/agent_history.rs)
creates a fresh book per row with two agents and one contract. Sales
expects 100 units. Inventory reports 98 and alternates between 99 and
98 during corrections. Every run ends on 98 and has one open contract.
The example seals and compacts each store, measures the files after
closing, reopens and checks the initial and final reports.

```sh
cargo run --locked -p diagonal-store --example agent_history
```

| Corrections | Contracts | Open | Retained revisions | Event payload bytes | File bytes |
|---:|---:|---:|---:|---:|---:|
| 0 | 1 | 1 | 4 | 126 | 728 |
| 32 | 1 | 1 | 36 | 1,486 | 4,705 |
| 256 | 1 | 1 | 260 | 11,434 | 33,678 |

The [raw run](data/agent-history.csv) used [revision 3df7ca7](https://github.com/kalinpetrovbg/DiagonalDB/commit/3df7ca7c8086925e7632488d1ea38297f2bc9658)
in a clean Linux container with Rust 1.100.1 on 2026-12-13.
`history_stats` counts one canonical event payload per revision.
Logical file lengths also include the mirror, names, live projections,
indexes and metadata. This small, fixed example measures storage only.

The replay window retains 64 notifications per endpoint. Contract
history and idempotency receipts have **no expiry**. Sealing and
compaction preserve every logical event. Older revisions take time to
reconstruct proportional to the replayed prefix. Startup, memory and
disk use grow with retained edits. A configurable retention policy and
bounded archive strategy remain future work. See the [1.0 backup instructions](installation.md#compatibility-and-recovery).

## Process termination and compatibility

```sh
cargo test --locked -p diagonal-store --lib agent_process_recovery
cargo test --locked -p diagonal-server --test network historical_reads
```

At each of the [eight process checkpoints](process-recovery.md),
a parent terminates its own isolated child after nine synchronized
acknowledgements. These include two registrations, two contracts, a
short count, a missed deadline, suspension, reactivation and a late
report. The [test](../crates/diagonal-store/src/recovery.rs) verifies all
nine revisions, the access boundary, retry receipts and both native
diagonals. It checks them again after a correction, maintenance and
another reopen.

The unacknowledged correction must be absent before the write, may be
fully present before synchronization and must be present after successful
synchronization. All eight cases passed. This exercises process termination
with a running operating system. Power loss and failed storage media
remain untested.

The reader accepts earlier `agents-v1` journals without permission
events. The first suspension or reactivation adds an `ACCESS` record
that earlier releases cannot interpret. Preserve a stopped copy of the
book and matching private key file before upgrading. Use that copy with
the old binary if a rollback is necessary. A rollback to a copy omits
later edits. The numeric delivery store is unchanged.

## Recovery across implementations

The [AgentBench live checks](agentbench.md#live-delivery) include a
second process recovery test. Each of four implementations starts with
the same task schedule. After the engine stops, the harness compares
the ordered journal before replaying any submissions, then checks the
saved receipts and current contracts. This also covers tasks removed
from the live list by a correction or withdrawal. The dedicated tests
above cover authorization changes and storage maintenance.
