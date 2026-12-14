# DiagonalDB Studio

[Overview](../README.md) · [Agent protocol](agent-contracts.md) · [Five-agent workflow](erp.md)

Explore a five-agent database in your browser. The demo uses a temporary
directory, fresh keys and a real local Rust server. Each tab sees the same
sandbox. No connection to an existing book, ERP or language model is required.

## Start the sandbox

From the repository root on the main branch, use stable Rust and Python 3.10+.

```sh
cargo build --locked -p diagonal-server
python -B drivers/studio.py
```

Open [Studio on this machine](http://127.0.0.1:7656/). Use `--port 0` for a
free port and open the address printed by the launcher. If you have the
1.0.0 server, pass its path via `--server PATH` from the current source
checkout. The original 1.0.0 archives predate the Studio interface.

## Follow one correction

1. Read the **Sales** row under **Inventory**. Sales expects 100 units.
   Read the opposite cell. Inventory reported 98. Amber cells show both
   statements of the same open contract.
2. Select the green **Inventory** count. It has two open tasks across two
   partners. Select **Stock transfer**, keep 100 and press **Update count**.
3. At revision 12, Sales has zero open tasks. Inventory still has one.
   Select **Previous revision** to inspect revision 11, then **Live**.
4. Select **Invoice posting** and **Withdraw for review**. Select
   **Supply request** and **Acknowledge supply**. The diagonal reaches
   zero at revision 14. Withdrawing the invoice leaves it unposted.
5. Enter another inventory count to open a fresh difference, or use
   **Reset demo** to replace this temporary book for all connected tabs.

## How it works

The diagonal counts come from each agent's own `DIAGONAL` query.
The two cells across the diagonal come from the requester and executor
fields of a single `CONTRACT` result. The demo uses one task per pair.
Historical views use `AT` and disable writes. Both affected lists change
in the same database transaction.

The Python bridge holds all five demo identities. It accepts a fixed
set of edits on loopback. Treat the host as trusted. Anyone on the same
host can interact with this disposable demo. Keep it off public networks.
Tabs check for changes about every two seconds. An outdated edit reloads
the latest state and requires a fresh decision. Use Ctrl+C to shut down
the launcher, stop its child server and discard the temporary directory.

Run the integration check from the repository root. Supply the executable
with the `.exe` suffix on Windows.

```sh
python -B drivers/check_studio.py --server target/debug/diagonal-server
```

The check starts a separate sandbox, races two edits at one revision
and compares historical rows and counts with the original snapshot.
It also checks access to static files, cross-origin rejection and reset.
