# Rehearse a five-agent workflow

[Documentation](README.md) · [Local contracts](agent-contracts.md) · [Restore and permissions](agent-history.md)

For Windows or Linux binaries, [run the packaged example](../README.md#run-five-agents).
To build locally, run the [rehearsal](../drivers/erp.py) from a source checkout with Python
3.10+ and stable Rust. It creates private temporary data and starts its
own loopback listener. It never uses an existing server or ERP account.

```sh
cargo build --locked -p diagonal-server
python -B drivers/erp.py
```

Five distinct credentials open five connections in one Python program.
The fixed input models a handoff between departments. Each actor sees
only its own open work. All records are synthetic.

| Requester | Executor | Expected | What happened | Resolution |
|---|---|---|---|---|
| Finance | Accounting | Invoice posted | The executor reported `FAILED`. | Finance withdraws the request for human review. The invoice remains unposted. |
| Sales | Inventory | Issue 100 units | Inventory reported 98. | Inventory corrects its statement to 100 using the original version. |
| Inventory | Procurement | Acknowledge supply | No report by the deadline. | Procurement sends a late acknowledgement. |

The five registrations and six changes leave three exceptions at
revision 11. Inventory sees two tasks with two peers. A read of the
invoice by sales is rejected. The clock processes an already expired
deadline on the next command, so the example needs no sleeps.

The rehearsal closes all clients, stops the server, copies the closed
book and saves its credentials separately. It restores into a different
directory and verifies every list before resubmitting any command.
The saved receipt survives. Three further edits clear the lists at
revision 14. Both participants receive each resolution, old snapshots
still show the original exceptions, and the original directory still
opens at revision 11.

## Local observations

The indexed PostgreSQL implementation finished the active portion of
each [calibration](agentbench.md#calibration-for-the-first-comparisons)
first. The [control](../crates/diagonal-bench/agentbench/erp_control.py)
runs the same fixed business assertions on that schema in a disposable
PostgreSQL 17 container. The application does not require PostgreSQL.

```sh
python -B crates/diagonal-bench/agentbench/erp_control.py
```

| One local run | Registration through exception checks | Resolution through receipt checks |
|---|---:|---:|
| DiagonalDB over authenticated loopback TCP | 179.83 ms | 25.64 ms |
| Indexed PostgreSQL through Docker exec and psql | 337.33 ms | 325.19 ms |

Both paths verified the same exceptions, final state and retry receipts.
Times include client work and validation. They exclude process startup,
restart, restore and the additional DiagonalDB historical checks. The
PostgreSQL path restarts its container and passes actor names to a
trusted function. DiagonalDB restores a separate copy and authenticates
per connection. The different transports and recovery procedures make
these single observations unsuitable for ranking.

No language model was called. There were no model tokens or external
business operations. A real integration must authenticate external
systems and require human approval before an irreversible or financial
action. Database agreement alone cannot establish that an invoice was
posted or stock was moved. A live enterprise pilot remains open.
