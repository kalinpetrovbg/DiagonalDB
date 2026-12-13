# Recovering a paired store after a process stops

[Documentation](README.md) · [Agent recovery](agent-history.md#process-termination-and-compatibility) · [Live subscription checks](agentbench.md#live-delivery)

**All eight checkpoints passed in three consecutive runs** on Linux
x86-64 in Docker with Rust 1.100.1 on 2026-12-13. Each run checked
464 acknowledged batches across eight fresh stores. No acknowledged
batch was lost and no partial batch was visible after reopening.

The [process recovery test](../crates/diagonal-store/src/recovery.rs)
starts a dedicated copy of the Rust test binary with its own temporary
directory. A parent process captures acknowledgements outside the store.
When the writer reaches the selected checkpoint, it signals the parent
and parks. The parent terminates that child without running the store's
destructor and opens the directory in a new process context.

The checkpoints are compiled only into unit tests. Ordinary applications
and benchmark builds have no process control hooks.

## What survives

Four threads submit 16 transactions per round. Each transaction creates
a unique delivery, writes both sides of one pair, adds a one-sided report
and changes a second pair that the same writer owns. Corrections alternate
between setting a partner's report and removing it. All writers update
shared diagonal counters.

After each successful `Sync` commit the child prints its transaction ID.
The first three rounds produce 48 acknowledgements, with a seal after
each of the first two rounds. Maintenance checkpoints allow another 16
commits on the active log while the maintenance thread is suspended.

| Interrupted operation | Checkpoint | Expected recovery |
|---|---|---|
| Commit | Before writing the buffer | All 48 acknowledged batches. The extra in-memory batch is absent. |
| Commit | After writing and before synchronization | All 48. The pending batch may be wholly present or wholly absent. |
| Commit | After successful synchronization and before publication of the synchronized offset | All 48 plus the entire pending batch. |
| Seal | After log rotation | All 64. Replay includes the previous and current logs. |
| Seal | After building the catalog and tiles, before publishing the manifest | All 64. The previous manifest still selects the files. |
| Seal | After publishing the manifest, before retiring old logs | All 64. Replaying a covered record must preserve the stored counts. |
| Compaction | After building merged tiles, before publishing the manifest | All 64. The old tiles still describe the sealed state. |
| Compaction | After publishing the manifest, before deleting old tiles | All 64. The new tiles and active log must agree. |

The parent reconstructs both sides of every pair from the transaction IDs
using an independent map. The unique delivery in each batch makes a lost
earlier write visible even when a later correction has overwritten another
cell. The test compares every report, every count and the ordered list of
differences at every endpoint. It also compares the index to a full scan.
Then it adds one transaction, seals, compacts, reopens and repeats the
checks. This final pass tests whether the recovered store remains writable.

## Reproduce the test

```sh
cargo test --locked -p diagonal-store --lib recovery::process_recovery -- --exact
```

This tests abrupt process termination on a live operating system. A
successful write can remain in the operating system cache after the
process dies. Testing power loss requires a separate environment. See
the [storage guide](phase1-engine.md#files-and-recovery) for the guarantees
of each durability mode.
