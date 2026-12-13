# Should synchronized commits form larger groups?

## Decision rule

The [previous study](sync-commits.md) measured 2.32 records per
synchronization with four writers. Test one change. When a writer has
waited for an active group and becomes the next leader, reserve leadership,
release the log mutex and allow 100 µs for other writers to join before
taking the buffer. A lone writer starts immediately. Keep `Sync` and
the check on each transaction's own record.

Use fresh seeds 301–304 with the same independent, strided and hot edits,
one or four writers, eight diagonal lanes, 1,024 commits and 128 reads.
Use a Docker volume for the store. Run the ordinary baseline twice and
the candidate once per case. Rotate execution order. Profile groups
separately with seed 305. Keep all internal timers off for the decision.

For each workload divide the candidate result by the mean of the two
controls. Estimate variation as the absolute difference between controls
divided by their mean. Evaluate these criteria before changing the default.

- With four writers require a median rate ratio of at least 1.15 and a
  median commit p99 ratio of at most 0.90. Both improvements must exceed
  the respective median control variation. At least eight of twelve
  cases must improve p99.
- With one writer require median rate of at least 0.95 of the control and
  a median p99 ratio of at most 1.05.
- Require fewer synchronization calls for four writers, the same answers
  at every endpoint and successful log coverage and recovery checks.
  Keep the existing implementation if any requirement fails.
