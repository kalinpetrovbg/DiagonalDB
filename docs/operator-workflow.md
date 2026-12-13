# From a new report to an operator's list

## Decision rule

Set before timing the three systems. A local operator needs to see every
unresolved pair for the reporting site, including the two signed values
and any missing side, in peer order. After one acknowledged write, allow
one read and no application-maintained table of differences. Require an
exact answer on **every** check. The latency target is **100 ms** at
p99, evaluated as the median of three fresh trials' p99 values. This is
a design target for interactive use on this machine, not a customer SLA.

Use the [published hour](phase2-reconciliation.md#published-reports).
The fixture already expresses both sides in the smaller code's direction.
Reuse the [simulated arrival sequence](../crates/diagonal-bench/src/interchange.rs)
in file order. Delay one report, change another by 1 MWh and duplicate
a third. Finish with the late report and the correction. Check the
reporter's list after each of 342 submissions and all 85 endpoints at
submissions 340 and 342. Expect 74 and 72 open pairs respectively.
Only the 342 write and read cycles enter the latency distribution.

Report client round trips, write acknowledgement, time to receive the
whole list and storage for each implementation. Publish query and index
definitions and the application work needed to maintain current results.
A shared pass establishes feasibility. Only claim a speed lead if the
slowest trial p99 beats both alternatives' best trial p99 under comparable
conditions. Separately assess whether a native API removes reconciliation
logic from the application and what that costs.
