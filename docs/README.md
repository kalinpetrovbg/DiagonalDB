# DiagonalDB documentation

[Project overview](../README.md) · [Roadmap](../ROADMAP.md) · [First steps](first-steps.md) · [AgentBench results](agentbench.md#live-delivery)

Start with a decision your application needs to make. A requester can
ask which tasks failed or went overdue. A warehouse can ask which
shipments have a short receipt. Both use a computed diagonal. The unit
of comparison determines which API to use.

## Choose a starting point

| I want to | Guide | What to look for |
|---|---|---|
| Install the development clients | [Python, Node.js and the CLI](client-packages.md) | Build and test both local packages against the 1.0 server. |
| Try the website without installing anything | [Interactive playground](https://kalinpetrovbg.github.io/DiagonalDB/#playground) | Explore a browser simulation of three tasks shared by five agents. |
| Decide which value to accept | [Resolution policies](resolution.md) | Compare six methods for 100 versus 98 in the embedded Rust engine. |
| Explore the agent matrix | [DiagonalDB Studio](studio.md) | Correct a report and inspect both agents at the current and previous revisions. |
| Install 1.0.0 | [Windows and Linux packages](installation.md) | Verify the checksum, restore a book and start a persistent agent server. |
| Prepare a Windows release | [Code signing](windows-signing.md) | Check certificate availability, sign both executables and verify the extracted ZIP. |
| Run an example without a server | [First steps](first-steps.md#run-two-agent-contracts) | Two open tasks with one partner, then zero after a restart. |
| Connect two independent agents | [Python, Node.js, MCP and A2A](agent-adapters.md#run-the-two-process-check) | Sales reconnects and finds a report of 98 against a request for 100. |
| Write a contract and listen for changes | [Local agent protocol](agent-contracts.md) | Register, delegate, report, correct and resume a subscription. |
| Recover history or rotate credentials | [Agent history](agent-history.md) | Read earlier revisions, suspend a principal and handle a replay gap. |
| Compare the implementations | [AgentBench](agentbench.md) | Reproduce deterministic answers, live subscriptions and the code count. |
| Track several shipments between the same sites | [Exchange book](exchanges.md) | Retrieve both short and excess receipts even when the totals agree. |
| Run a warehouse service | [Docker and drivers](clients.md) and [TCP commands](server.md) | London and Paris each control one statement. |
| Build a custom comparison | [Paired matrix](paired-matrix.md) and [Rust storage API](phase1-engine.md) | Inspect a mirror pair, a computed count and a consistent list of differences. |

## Three ways to read the diagonal

| Interface | One item represents | When it needs attention | History and delivery |
|---|---|---|---|
| `AgentBook` | A tenant-scoped task ID | An incompatible outcome or a committed missed deadline | Revisions and a 64-event window per agent. A gap requires a fresh snapshot. |
| `ExchangeBook` | A delivery ID within a reporting period | Different reports or one missing side | Revisions and an embedded Rust subscription. Network clients can query history. |
| `Store::open_paired` | One pair of names with one current value per direction | Different values or one missing side | Current snapshot. The application supplies any business history. |

Use separate directories and credentials for the agent and warehouse
services. The [agent MCP adapter](agent-adapters.md#mcp-tools) signs in
as one agent. The [Rust MCP server](../README.md#mcp-server) exposes
matrix operations to a trusted caller. Both local TCP services use
plaintext. Keep them on a trusted machine.

## What has been tested

| Question | Evidence |
|---|---|
| Do recipients get the correct events after reconnecting? | [AgentBench live delivery](agentbench.md#live-delivery) and [the authenticated protocol](agent-contracts.md#storage-and-evidence) |
| How much custom code does the agent workflow take? | [Source ranges and measured totals](agentbench.md#source-count-results) |
| How are the agent trial rates chosen? | [Calibration data and limits](agentbench.md#calibration-for-the-first-comparisons) |
| How can I run and inspect a paced comparison? | [Short checks and full trials](agentbench.md#paced-trials) |
| What survives a process crash? | [Agent journal recovery](agent-history.md#process-termination-and-compatibility) and [paired store recovery](process-recovery.md) |
| What happens with published electricity reports? | [EIA-930 replay](phase2-reconciliation.md) and [operator workflow comparison](operator-workflow.md) |
| How do the read index and storage layout affect costs? | [Read policy, lane placement and SQL](paired-experiments.md) |
| What limits writes? | [Contention](commit-contention.md), [CPU pressure](cpu-pressure.md), [synchronized commits](sync-commits.md) and [grouping policy](sync-groups.md) |
| How many raw reports fit on one machine? | [Single-machine capacity](capacity.md) |

The [five-role rehearsal](erp.md) verifies a stopped backup and
restored client sessions. The [paced comparison](agentbench.md#partial-ring-run)
remains incomplete. The [roadmap](../ROADMAP.md) separates the local
release from a live ERP pilot and distributed storage.

## Earlier layout studies

[Diagonal storage](diagonal-storage.md) explains how the engine assigns
a cell to a lane. The original studies below investigated placement,
queueing and redundancy. Their simulated clusters and failure policies
describe design options. The running database uses local storage.

| Study | Question |
|---|---|
| [Phase 0](phase0-results.md) | What happens when reads alternate between rows and columns? |
| [Phase 0b](phase0b-results.md) | How does band width change the trade-off? |
| [Phase 0c](phase0c-results.md) | How does simulated device queue depth affect reads? |
| [Phase 0d](phase0d-results.md) | How do replication and per-row parity behave after a simulated failure? |
| [Phase 0e](phase0e-results.md) | How does column parity change the cost of rebuilding a lane? |
| [Phase 0f](phase0f-results.md) | What write amplification does a hypothetical replicated log introduce? |
| [Phase 0g](phase0g-results.md) | What does a skewed adjacency workload do to the lanes? |
| [Phase 1f](phase1f-placement.md) | How do independent lanes behave in the placement simulator? |
