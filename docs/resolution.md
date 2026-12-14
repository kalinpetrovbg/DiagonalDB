# Who decides between 100 and 98?

Sales requested 100 units. Inventory counted 98. Both statements can be
accurate. A count of 98 can settle a question about physical stock while
two units are still owed on the order. Use separate contracts for these
two questions. Define the quantity, units, location and observation time
before selecting a policy.

**Available in the 1.1 development tree through the embedded Rust API.**
See the [implementation](../crates/diagonal-store/src/agents/resolution.rs)
and [complete example](../crates/diagonal-store/examples/resolution.rs).

```sh
cargo run --locked -p diagonal-store --example resolution
cargo test --locked -p diagonal-store --test agents resolution::
```

## Choosing a policy

The application owner maps a business operation to an approved policy.
The trusted host supplies it with `Action::Govern` at creation. The engine
stores the policy in the same journal event as the expectation. Reports,
votes and model outputs cannot change it. The host must prevent callers
from substituting a more convenient policy or inventing identities.

For a **mismatch**, the first applicable row wins. Prefer the narrowest
configuration that expresses the business rule. Multiple configured
sources do not compete on response time.

| Priority | Condition | Method | What settles the dispute |
|---|---|---|---|
| 1 | Approvals are mandatory, or the report failed, is unknown or has the wrong type | MANUAL | The named reviewer submits a decision with a reference. |
| 2 | Two integers differ by at most the configured absolute tolerance | TOLERANCE | Accept the reported value immediately and keep the original expectation. |
| 3 | One system owns the record for this operation | AUTHORITY | The named principal attests a value and cites a record. |
| 4 | An independent verifier can examine an artifact | EVIDENCE | The verifier attests the result and supplies the artifact's SHA-256 digest. |
| 5 | A fixed panel of 3 to 31 distinct voters is configured | QUORUM | More than half of the full panel attest the same typed value. |
| 6 | Either outcome is negotiable and both parties can decide | CONSENSUS | Both endpoints explicitly attest the same value after the mismatch. |
| 7 | No automatic rule applies | MANUAL | The named reviewer decides. |

The default with only a reviewer configured is manual. Set
`require_human` for disputes involving high-impact decisions. Enable
tolerance only where the domain permits it, such as a measurement in
whole grams. Leave tolerance unset when every item must be accounted for.
If verification is mandatory, configure a verifier without a higher-priority
automatic rule. A missing authority never silently yields to a vote.

```mermaid
flowchart TD
    A[Reported mismatch] --> B{Mandatory review or unusable report?}
    B -->|Yes| M[Manual review]
    B -->|No| T{Within configured tolerance?}
    T -->|Yes| S[Settled with original statements retained]
    T -->|No| P[Select authority, evidence, quorum or consensus in order]
    P -->|No eligible rule| M
    P -->|Selected| W[Keep both diagonals open]
    W -->|Required attestations received| S
    W -->|Deadlock or explicit escalation| M
    M -->|Reviewer attests a value| S
```

## Six outcomes for the same input

The example uses synthetic principals and records. Every row starts with
100 expected and 98 reported.

| Case | Configuration or input | Accepted | Why |
|---|---|---:|---|
| Regulated task | Required review and tolerance 2 | 99 | The reviewer determines a third value. Required review overrides tolerance. |
| Estimate | Tolerance 2 | 98 | The difference is exactly at the inclusive boundary. |
| Registry | Ledger cites 100 | 100 | The designated system owns this record. |
| Recount | Verifier cites a recount of 98 | 98 | The journal pins the digest of the evidence. |
| Panel | Votes of 98, 100 and 98 | 98 | Two of three agree. |
| Agreement | Sales and Inventory both attest 99 | 99 | The parties explicitly agree on a new value. |

The accepted value answers the contract's question. Settlement alone
neither proves a physical fact nor authorizes payment or shipment.
A human approval requirement for *every* transaction must be enforced
separately. An exact first match still resolves without a dispute.

## Embedded workflow and audit trail

1. Open `AgentBook::open_policy_book(root)` and register every identity.
   This uses `agents-policies-v1`, separate from the `agents-v1` directory
   used by `AgentBook::open`. The two books have independent identities,
   histories and revisions. There is no implicit migration.
2. Submit `Action::Govern` through `apply` as the requester. The reviewer,
   authority, verifier and voters must be active in the same tenant and
   distinct from one another and both endpoints. Independent identities
   alone cannot guarantee independent observations.
3. The executor submits `Action::Report`. A missing report follows the
   ordinary pending and overdue rules. A late report can still arrive.
   A mismatch records the first selected method. Tolerance can settle
   in that same transaction. Otherwise both endpoints see an open row.
4. The host routes the task ID to the selected participants. An eligible
   participant calls `review_request` for the method and contract revision.
   This read hides the other votes. The endpoints can inspect the complete
   record through `contract`. The host supplies any external evidence
   to the verifier, validates its provenance and retains the artifact.
   The engine checks the verifier identity and 64 hexadecimal digest
   characters. It cannot verify the artifact's contents or the human
   identity behind a credential.
5. Submit `Action::Attest` with that revision, a typed value, and a
   reference. References use the normal 1–64 character identifier syntax.
   Each principal has one statement. A new accepted vote advances the
   revision. On `STALE`, refresh the request before submitting again.
   Retry an uncertain write with the original key and arguments.
6. If all votes arrive without a majority, or the parties disagree,
   the method changes to manual. If a source is unavailable, either
   endpoint or the reviewer can submit a revision-checked
   `Action::Escalate` with a reason reference. The dispute stays open
   until the reviewer acts. There is no automatic timeout for votes.

Once review starts, corrections and withdrawals cannot bypass the policy.
Each accepted step updates both participants' views in one commit.
`Status::Settled` preserves `expected`, `reported` and the separate
`review.accepted`. The review retains the policy, initial and current
method, statements by actor, references, revisions and explicit
escalation. `contract_at` reconstructs earlier views. An open task that
settles emits a resolved notification. Immediate tolerance acceptance
creates no intermediate open task.

The [1.0 TCP protocol](agent-contracts.md), Python and Node.js clients,
Studio and the website simulation still use their existing workflows.
Policy actions are unavailable through these interfaces. Rust consumers
with exhaustive matches on `Action` or `Status` or struct literals for
`Contract` must account for the new variants and review field.
