# Rally local main integration plan

**Use the [canonical North Star](../../NORTH_STAR.md) as the acceptance standard for each change.** The owner-confirmed v1 baseline landed in `cf9d6a2` on both Macs. Consult [change history](../NORTH-STAR-HISTORY.md) for the wording and rationale. Record any explicitly approved revision there, even for an incremental edit. Keep implementation and dogfooding preferences in [the operating process](../PREFERRED-PROCESS.md).

This is the December 19 integration baseline. Check the current Git history before acting on any remaining item. A reachable commit and equivalent behavior are different kinds of evidence.

## Sequence and acceptance

1. **Establish the baseline.** Land the headline, three pillars, ten supporting statements and creator credits. Match the README and roadmap to the canonical statement. Check that an unrecorded edit fails.
2. **Protect direct coordination.** Verify a ledger-only wake points to its actual queued directive. Distinguish daemon refusal from timeout. Test a single expired lease without closing another agent’s claim. These changes landed in `d6cbd95`, `7e6cae8` and `10a6303`.
3. **Control cleanup.** Review repository-scoped disposable paths and dry-run explanations. Protect active owners, nested repositories, uncommitted files and symlink targets. The first integration landed in `20631f8`. Preview cleanup before applying it.
4. **Resolve divergent work by behavior.** Compare the branches below against current contracts. Carry forward new behavior in small commits. Verify the combined result on local main after each group.
5. **Install and dogfood.** Build a revision-identifiable CLI. Back up the existing binary. Check both Macs and run a real assignment on each. Across machines, validate correlation, status, handoff and combined output. Retain evidence of failed attempts as well as the rerun. Compare concurrency on matched tasks before changing worker defaults.

## Branch review queue

| Work | Disposition and proof needed |
|---|---|
| Wake sequence variants, socket diagnostic, expired lease, configured disposables | Keep integrated changes. Verify the alternate wake tree has no further effect. |
| Inbox batching, daemon paging, Antigravity aliases, portability | Compare with newer main implementations. Keep newer behavior where equivalent, test any remaining differences. |
| Session handoff, handoff liveness, short calls | Preserve isolated proposals. Verify delivery, failed routing, caller identity, acknowledgments and compatibility before combining. |
| Communications lanes A, B and C and the A integration branch | Collapse duplicate A proposals. Check machine schemas, hook delivery, message framing and consumer compatibility separately. |
| Batched reaping and activity renewal | Verify durable renewal, liveness, retraction and bounded lock time together. A polling client must not keep abandoned work alive. |
| Before-write verdict | Preserve watchdog failure semantics and validate against current schemas. |

## Closeout

For every checkout, verify its common Git directory, revision, branch, ownership, local changes and ignored assets. Back up unique work and verify recoverability. Release only inactive checkouts with proven integration or an explicit archive disposition. Retain active work, unresolved source and unique evidence with a reason. Do not force-delete branches or overwrite local edits.

Report the takeaway first. Separate committed source, installed version, observed agent behavior and remaining uncertainty. Roll back a failed install from its backup. Revert a faulty integration with a new commit that preserves later work. Keep publication separate from local integration.
