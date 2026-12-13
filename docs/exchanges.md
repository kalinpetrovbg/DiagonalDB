# Track deliveries, corrections and subscriptions

[Documentation](README.md) · [Warehouse service](server.md) · [Agent contracts](agent-contracts.md)

London and Paris both report **200 cases** for the day. Their totals
agree. Which deliveries still need attention?

| Delivery | London sent | Paris received | Difference |
|---|---:|---:|---:|
| A | 120 | 118 | −2 |
| B | 80 | 82 | +2 |

Use an `ExchangeBook` when two parties can have several exchanges in
one period. The current Paris view has **two deliveries and one partner**.
The [executable example](../crates/diagonal-store/examples/deliveries.rs)
runs the corrections, a restart and a reconnect in a temporary directory.

```sh
cargo run --locked -p diagonal-store --example deliveries
```

## Deliveries and agent contracts

Use a delivery record when sender and receiver own independent quantities.
A single missing side makes that delivery actionable. A Rust subscription
can replay the history of the list. The [warehouse clients](clients.md)
read it using the local delivery protocol.

For a request that may legitimately wait for an answer, use the
[agent book](agent-contracts.md). The requester sets a typed expectation
and can supply a deadline. Its own list stays clear while a task is
pending. Each agent can resume a bounded feed over the agent protocol.

## Write reports and read a revision

```rust
use diagonal_store::exchanges::{Exchange, ExchangeBook};

let mut book = ExchangeBook::open("warehouse")?;
let a = Exchange::new("2026-12-13", "A", "London", "Paris");
let b = Exchange::new("2026-12-13", "B", "London", "Paris");
let first = book.commit([
    a.sent(Some(120)), a.received(Some(118)),
    b.sent(Some(80)), b.received(Some(82)),
])?;
let initial = book.diagonal("Paris")?;
assert_eq!((initial.deliveries.len(), initial.partners), (2, 1));
book.commit([a.received(Some(120))])?;
assert_eq!(book.diagonal("Paris")?.deliveries[0].exchange.id, "B");
assert_eq!(book.at("Paris", first)?, initial);
```

Start with a fresh book for these examples. The pair of **period and ID**
identifies an exchange. Reusing an ID in a later period is valid. Changing
the route of an existing ID in the same period rejects the whole batch.
The sender and receiver must be distinct. Names, periods and IDs are
nonempty, case-sensitive strings. Agree on a unit and a direction before
writing. Both applications must use the same route.

Each side reports an absolute signed 64-bit integer. `Some(0)` means a
reported zero. `None` withdraws a report. Use `sent_null()` or
`received_null()` to explicitly report an unknown quantity. A delivery
is open when the two statements differ. Two null reports agree with one
another. A null and a missing report differ. A separate schedule is
needed to detect a delivery that nobody reported.

Use `sent_value()` and `received_value()` for all three states. They return
`Some(Value::Int(n))`, `Some(Value::Null)` or `None`. The existing numeric
fields project both nonnumeric states to `None`. The added private flags
mean that clients constructing `Delivery` with a struct literal must use
the book's returned deliveries instead.

One successful batch with a net change creates one revision. The last
edit per side wins. An identical retry returns the existing revision.
Revision zero is empty. `history(period, id)` lists the versions of one
exchange. Each version has a revision number and a UTC timestamp in
microseconds sampled before submitting the transaction. Use the revision
to order corrections. A late report can refer to an older business period
and the system clock can move backwards.

## Follow an operator's list

The following code continues the first example. A subscriber reconnects
after missing the correction to A. The correction to B arrives live.

```rust
let mut feed = book.subscribe("Paris", first)?;
book.commit([b.received(Some(80))])?;
let missed = feed.try_recv()?;
let live = feed.try_recv()?;
assert!(missed.revision < live.revision);
assert!(book.diagonal("Paris")?.deliveries.is_empty());
```

| Previous state | Final state | Change |
|---|---|---|
| Absent or matching | Different or one-sided | `Opened` |
| Open | Still open with different quantities | `Changed` |
| Open | Equal or both withdrawn | `Cleared` |
| Unchanged or closed throughout | Closed or unchanged | No event |

Each batch contains the changes visible to the requested site in period
and delivery ID order. Both endpoints see quantities in sender and
receiver order. An unrelated delivery is omitted. Consequently revision
numbers can have gaps. `changes_since(site, revision)` returns a finite
replay. `subscribe` registers under the same mutable borrow as replay
and delivers later batches through an in-process channel. `recv()` waits
for an event and `try_recv()` returns immediately.

1. Load a snapshot and keep its revision with the list of open deliveries.
2. Subscribe from that revision. Apply each batch as a unit. Upsert on
   `Opened` or `Changed`, and remove on `Cleared`. Save the revision only
   after applying all its changes.
3. If delivery repeats after a retry, ignore revisions already applied.
   The live queue holds 64 batches. A full queue disconnects its sender
   so a slow reader cannot stall writers. Drain pending batches, then
   reconnect from the last applied revision. The same procedure works
   after a process restart.

Use a cursor only with the same book and site. This version retains
all revisions. A future revision is rejected. If the book is replaced
or the consumer loses its cursor, start from a new snapshot.

## How the diagonal and history stay together

The [implementation](../crates/diagonal-store/src/exchanges.rs) stores a
paired matrix in the dedicated `exchanges-v1` subdirectory. One process
owns a book. A mutable borrow serializes writes. Each delivery has a
distinct node. Both sites have a mirrored pair with that node, so each
site's native diagonal counts unresolved deliveries. The view also counts
distinct partners among the results.

The same transaction writes the current reports, an immutable revision
row containing the final quantities of each changed delivery and a journal
entry for that revision. Internal nulls in the history represent withdrawn
quantities. An explicit unknown uses a separate journal tag. Earlier
books remain readable. Older readers cannot read a journal containing
the new tag. Sealing and compaction preserve the revision rows. The
[change feed](../crates/diagonal-store/src/exchanges/changes.rs) uses the
same transition logic after a successful commit and when replaying on
open. The caller supplies the reporter's identity and authorization.

The current list uses the sparse difference index. A historical query
searches the versions of each delivery. Opening the book rebuilds version
and event indexes in memory. Long histories increase storage, memory and
startup time. The [single-machine capacity measurements](capacity.md)
cover the base paired matrix. They do not measure exchange histories.
