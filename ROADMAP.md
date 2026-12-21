<!-- SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr | SPDX-License-Identifier: Apache-2.0 -->
# Rally product roadmap

[Product decisions](docs/DECISIONS.md) · [Integration evidence and open work](docs/plans/2026-12-19-local-main.md) · [Preferred process](docs/PREFERRED-PROCESS.md) · [North Star history](docs/NORTH-STAR-HISTORY.md)

**Ship faster by enabling multiple agents to coordinate and work in parallel on the same codebase, across any LLM, any editor, and any environment.**

The [North Star](NORTH_STAR.md) sets the goal. This plan defines what to build and how to decide whether it helps. The [implementation assessment](docs/PRODUCT-STATUS.md) separates available behavior from gaps. Priorities describe the order of investment. They carry no release dates.

## P0 · One team across tools

**Outcome.** An agent joining a busy repository can find its assignment, coordinate with peers and return a verifiable result without a person relaying messages.

1. **Establish the baseline.** Run one, two and four agents on the same fixture from assignment to verified integration. Include a fully serial dependency chain as a control. Record which hosts support registration, notification, actual agent activation and result delivery. Report missing or stale capabilities explicitly.
2. **Share intent before edits.** Show active owners, planned changes, dependencies, revision and freshness to affected peers. Reconcile identity, scope and authority across independent clones before permitting a shared write. Keep the public local workflow usable without a private service or model account. Offer a reversible two-identity exercise covering a claim conflict, release and evidenced handoff.
3. **Close the delivery loop.** Let authorized adapters forward acceptance, progress, blockers and evidence under the original assignment. Recover after disconnection, duplicate delivery, session replacement and changed ownership. Preserve post-quantum protection, batching, persistent notifications, health reporting and polling fallback where supported. Check idle cost and time from a recorded change to a peer response separately.

4. **Verify user choice of decision engine.** Run the same assignment with Build Loop and with an independent agent or plugin in an environment without Build Loop. Both must be able to accept work, report a blocker, resume and return verified evidence through the same public contract. Check direct peer coordination without a central planner.

**Acceptance.** Run fresh agents on one machine and across two, including two distinct host or model families. Give them the goal, constraints and ordinary onboarding. Supply no procedural hints. Disconnect one peer and change ownership during the interruption. The returning worker must reconcile before editing. The lead must see one correlated outcome, with no duplicate effects or human message relay. Record any operator intervention and distinguish an idle process from an agent that actually acted.

## P1 · Parallel by default

**Outcome.** Independent work starts promptly. Only the work affected by a collision waits.

- Extend the existing ready-task and capacity checks with early warnings for overlapping intent, stale revisions and dependent changes. Separate predicted risk from enforceable ownership. Compare actual file changes with declared scope across editor and shell edits without retroactively granting a claim.
- Suggest a split, a handoff or an order for competing changes. Give each affected agent a reason and an action. Recompute readiness when the obstacle clears.

**Acceptance.** Run a conflicting pair alongside an unrelated task. Warn the pair before conflicting writes, keep the third moving and resume the deferred task once. Include a harmless overlap to measure unnecessary interruptions. Compare elapsed time and rework against the same tasks run serially.

## P1 · Clean integration

**Outcome.** Agents can work on different parts of a shared file and preserve every intended change.

- Keep one writer at the destination. Connect isolated proposals to the agreed revision, contributor, tests and current owner. Rehearse the combined change before applying it.
- Evaluate a CLI preview with tests in an isolated checkout. Test function-aware boundaries against the existing line-range preview. Fall back to explicit review when ownership, parsing or the base is uncertain. Detect incompatible behavior across files with combined tests.
- Automate reconciliation only for cases where current authorization and all required checks can be revalidated immediately before applying the result.

**Acceptance.** Preserve both valid edits to one file. Refuse stale, overlapping or out-of-scope proposals without modifying the destination. Include a clean textual merge that breaks a caller in another file. The combined test must catch it. Recheck the applied revision and retain a recovery path.

Both P1 efforts can proceed together once the P0 measurements and identity contract are usable. Neither requires waiting for every host to support automation.

## P2 · Adaptive concurrency

**Outcome.** Explain when another worker would improve delivery, when to hold steady and when fewer workers would help.

Start with recommendations to the lead. Compare work remaining on the critical path with launch time, communication, review, build queues and expected rework. Include task complexity, active peers, CPU, memory, software limits, model quotas and cost. Stay within host policy and operator limits. If evidence is sparse, report uncertainty and retain the configured limits.

**Acceptance.** Recommend one worker for a fully serial chain. Test on unseen tasks with independent work, tightly coupled changes and constrained hardware. Compare recommendations against serial and fixed-width runs. Require repeatable time savings within quality and cost limits. Demonstrate at least one case where fewer workers finish sooner. Reassess after a dependency clears or resources change. Automatic changes to staffing require a separate policy decision.

The [first delivery benchmark](docs/research/2026-12-19-delivery-benchmark.md) covers four proposals for one file with scripted coordination. Extend it to independent coding sessions, dependent changes, retries and cross-device recovery.

## How to measure success

Use **elapsed time from assignment to a tested, integrated change**. For comparable runs, divide serial elapsed time by parallel elapsed time to report speedup. For independent tasks also report completed, accepted work per hour.

- Pin the starting revision, task scope, acceptance tests, model versions, host setup and resource limits. Vary one factor at a time. Alternate run order, repeat and publish sample count, median, spread and failures.
- Include setup, waiting, retries, review, integration and final verification. Break down where time went. Record agent time, cost, contention, unnecessary alerts, duplicate work, lost edits, regressions and human intervention.
- A missing required edit, unauthorized write or failed acceptance test fails the run. Report failures alongside timings. Prefer the smallest team with comparable delivery time and quality when it costs less.

## Investment boundaries

Keep the host in control of execution and the operator in control of permissions. Prioritize changes that reduce delivery time or protect the integrated result. Defer general chat, extra dashboards, fleet-size targets and broader locks unless a measured collaboration problem justifies them.
