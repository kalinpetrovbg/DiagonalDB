# Connect two sites to one DiagonalDB server

[Documentation](README.md) · [Warehouse clients](clients.md) · [Agent protocol](agent-contracts.md)

London and Paris can report on the same delivery from separate processes.
The server owns one [exchange book](exchanges.md), authenticates each
connection as a site and accepts a statement only for that site. Both
sides read the same sender and receiver values.

## Choose a server mode

| Mode | Login | Record | Reading changes |
|---|---|---|---|
| Deliveries, the default below | `AUTH site token` | Reporting period and delivery ID | `HISTORY` and snapshots at a revision |
| [Agents](agent-contracts.md#register-a-principal), with `--agents` | `AUTH tenant agent token` | Typed task contract | `WATCH` and snapshots at a revision |

Start separate processes with distinct directories, key files and
listen addresses to use both. The Compose example starts the delivery
service. The agent guide explicitly selects port 7655.

## Start locally

Use stable Rust with Cargo and Python 3.10+ for the demo key generator.
Run these commands from the repository root. The first command creates
new local demo keys for London, Paris and Berlin. Keep that file private.
The second command listens on `127.0.0.1:7654`.

```sh
python crates/diagonal-server/new_keys.py target/demo/keys
cargo run --locked -p diagonal-server -- --data target/demo/db --keys target/demo/keys
```

For a restart repeat just the second command. For data you intend to
keep, choose a directory outside Cargo's `target` tree. Only one server
may own the directory. A file lock excludes other instances of this
server. Do not open the same book through an embedded writer at the same
time. Stop the service before copying the directory or replacing keys.

Each key file line contains a site, a space and a distinct random token
of 64 hexadecimal characters. Tokens are case sensitive. Give a client
only its site's token. The key file is read at startup. There is no
transport encryption. Keep the listener on a trusted local machine.
`--listen` takes a literal IP address and port. Binding a public interface
would send reports and credentials in clear text.

## Query language

Send one ASCII line per command, terminated by LF. Each connection starts
with `AUTH`. Identifiers are case sensitive, 1 to 64 characters, using
letters, digits, dot, underscore and hyphen. Keywords are uppercase.
Each command has its own reply. Wait for the entire reply before sending
the next command.

```text
AUTH site token
REPORT period id sender receiver quantity
PAIR period id [AT revision]
DIAGONAL [AT revision]
HISTORY period id [AT revision]
```

- **REPORT** assigns the authenticated site's side. It takes an absolute
  signed 64-bit integer, `NULL` for an explicitly unknown quantity, or
  `MISSING` to withdraw that side. Zero is a reported number. Two identical
  statements agree, including two nulls. The pair of period and ID fixes
  the route. Repeating the current value creates no new revision.
- **PAIR** returns the delivery even if it matches. Unknown IDs and
  deliveries outside the authenticated site's routes return no rows.
- **DIAGONAL** lists that site's open deliveries in period and ID order.
  It also returns the number of distinct affected partners.
- **HISTORY** lists every committed change for that delivery in revision
  order. The optional `AT` on any read uses a snapshot up to and including
  that revision. Revision zero is empty. Omitting `AT` reads current state.

The server serializes commands. One successful write waits for the
exchange book's synchronized commit. Each read observes one revision.
Other clients can write between commands. Use `AT` for consistent follow-up
reads. If a connection drops before acknowledgement, reconnect and inspect
the pair and history before deciding whether to submit another edit.

## Read the replies

A successful response starts with `OK revision rows partners` followed
by exactly that many rows. Authentication replies with three zeros.
Writes return the current global revision with zero rows and partners.
Each data row has seven space-separated fields.

```text
revision period id sender receiver sent received
```

The first field is the snapshot revision for a diagonal row and the
version that last changed the delivery for a pair or history row.
Quantities use the same markers as writes. The global revision can
advance when another site writes. Treat sites as collaborators in one
trusted network. A route conflict can reveal that an ID is in use.

## Example with two connections

Use the London token in one connection and the Paris token in another.
Here `>` marks London, `+` marks Paris and `<` marks the server.
Omit those prefixes and replace each token placeholder.

```text
> AUTH London <London-token>
< OK 0 0 0
+ AUTH Paris <Paris-token>
< OK 0 0 0
> REPORT day A London Paris 120
< OK 1 0 0
+ DIAGONAL
< OK 1 1 1
< 1 day A London Paris 120 MISSING
+ REPORT day A London Paris 118
< OK 2 0 0
> PAIR day A
< OK 2 1 1
< 2 day A London Paris 120 118
+ REPORT day A London Paris 120
< OK 3 0 0
> DIAGONAL
< OK 3 0 0
+ DIAGONAL AT 2
< OK 2 1 1
< 2 day A London Paris 120 118
+ HISTORY day A
< OK 3 3 1
< 1 day A London Paris 120 MISSING
< 2 day A London Paris 120 118
< 3 day A London Paris 120 120
```

The [network suite](../crates/diagonal-server/tests/network.rs) checks
the same answers on real sockets. It stops the server after revision 2,
opens the directory through Rust to verify both lists, then restarts
the service and runs the correction.

```sh
cargo test --locked -p diagonal-server
```

## Error handling and limits

A failed command returns one `ERR code` line. `AUTH` closes the connection.
`ACCESS` means the authenticated site is neither endpoint. `SYNTAX`,
`CONFLICT` and `REVISION` indicate invalid input, a conflicting route or
an unavailable revision. `DATA` indicates an unsupported stored identifier
or value. `LIMIT` means the reply body exceeded 8 MiB. On `STORAGE`,
inspect the store and check the committed state before retrying.

At most 32 connections are served at once. The server closes connections
on incomplete lines, non-ASCII input, lines over 1,024 bytes including LF
or socket timeout. Timeouts are 10 seconds on authentication reads and
writes, and 60 seconds on subsequent reads. These limits apply per socket
operation. This delivery protocol has no pagination or subscription
command. Use [embedded subscriptions](exchanges.md#follow-an-operators-list)
to follow a delivery list. Agent mode supports [WATCH](agent-contracts.md#follow-one-agents-changes).
Both modes use local storage and plaintext connections.
