<!-- SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr | SPDX-License-Identifier: Apache-2.0 -->
# What Rally can do today

**Rally can coordinate parallel work and protect a shared destination.** A lead still chooses how many agents to use, reconciles separate rooms and verifies the integrated result. The December 19 integration record covers source through `64ce5da`. The two Macs ran the standalone CLI built at `e59b60c`. The [roadmap](../ROADMAP.md) defines the next acceptance tests.

**December 19, 2026.** Two assignments produced the expected combined file in 7.5 seconds using four model responses. The harness transferred assignments over SSH and mapped IDs between rooms. See [integration evidence](plans/2026-12-19-local-main.md) and [what to test next](DECISIONS.md).

## December 23, 2026 · Recovery and worker lifecycle

The [continuation helper](ANY-AGENT-ONBOARDING.md#reconcile-work-after-an-interruption) at `625a72d` uses CLI `e83fd9fa`. Both installed helpers ran scripted clients with Qwen2.5 Coder 7B on MacBook Pro and Qwen3 4B on Mac Studio in disposable rooms. Each successful repair returned one result under the original ID and passed 125 independent clamp checks.

| Test | Observed outcome |
|---|---|
| Acknowledged on MacBook and overdue on Studio | Each client reviewed the open assignment, posted evidence and exited with an error. The host found the result without repeating inference. |
| Silent client, 20-second test budget | Each host marked the stalled request uncertain and progressed to the repair. The focused test also exercised progress renewal. |
| Rename during a claim conflict | Both hosts resumed from the saved claim and removed their enrollment from outside the checkout. A MacBook room with Studio inference over SSH also passed. |

Two failures changed the implementation. Stopping the old job could return before the journal lock cleared. A watcher could recreate a cache under the vacated path. The final runs waited for lock release and checked checkout identity, including a deliberately recreated cache. These tests used one room per run. The host leaves ambiguous effects for inspection and does not decide whether a repair is correct.

## December 21, 2026 · macOS host recovery

An [opt-in login worker](ANY-AGENT-ONBOARDING.md#restart-a-worker-at-login-on-macos) recovered on both Macs after the host was killed while waiting for a claim. A scripted lead released the claim during the outage. Each replacement process resumed the same ID, returned one result, passed 125 independent checks and left no claims. A separate interruption after a client recorded a side effect produced an uncertain ID, zero replays and successful pickup of another assignment.

The tests removed their temporary LaunchAgents. Startup after user login is configured. Neither Mac was rebooted. Verify the next real login before claiming reboot recovery.

## December 21, 2026 · Automatic continuation

The [optional host](ANY-AGENT-ONBOARDING.md#resume-work-when-a-claim-clears) restarted a terminated inbox watcher and invoked a custom client when the original claim cleared. A separate verifier passed 125 clamp cases in each successful run. Each returned evidence under the original ID with no claims left open.

| Room | Model location | Result |
|---|---|---|
| MacBook Pro | Local Qwen2.5 Coder 7B | Passed |
| MacBook Pro | Mac Studio Qwen2.5 Coder 1.5B over SSH | Reconnected, then rejected an incorrect candidate before writing. Operator released the remaining claim. |
| MacBook Pro | Mac Studio Qwen3 4B over SSH | Passed in a fresh room |
| Mac Studio | Local Qwen3 4B | Passed with CLI source `dda68e3`. Earlier `3271edc` lacked the linked blocker template and the client stopped. |

The scripted lead released a claim during the outage. The host handled reconnect and redispatch. The fixture checked proposed source against a reviewed implementation or allowed syntax before execution. This tests a single room per run and a specific client. It does not demonstrate autonomous recovery of a crashed host, arbitrary agent compatibility or synchronization of independent rooms. The [integration test](../tests/scripts/test_rally_continue.py) also covers a client failure, a second assignment and duplicate suppression after host restart.

## December 21, 2026 · Decision engine pilot

Three clients returned a correct repair under the original handoff ID. Each left the file unchanged while another actor held it. A separate verifier checked 125 combinations of values and bounds, including reversed bounds, per result. The fixture used one worker and a scripted lead per room.

| Client | Observed outcome | Reported uncached input tokens |
|---|---|---:|
| Direct Codex on MacBook Pro with user config ignored | Reported a blocker first, accepted after release and returned evidence | 55,622 |
| Codex with Build Loop on Mac Studio | Accepted before blocking, posted progress and returned evidence | 84,009 |
| Custom Python client with local Qwen on MacBook Pro | Resumed accepted work and resolved its own blocker through the new CLI templates | Not comparable |

The Codex runs used installed Rally `3271edc` and ordinary generated guidance. A script launched a fresh turn after release. Counts sum reported input less cached input across two turns. Hosts and configurations differed. One trial cannot isolate Build Loop cost. The custom client used the development build, a fixed repair policy and an exact reviewed source check.

**Failures that changed the test.** A short-lived lead lost release authority. We reran with stable per-actor sessions. The first plugin missed accepted work in an empty pending list, then posted a duplicate blocker because its own earlier blocker still stopped writes. The [onboarding guide](ANY-AGENT-ONBOARDING.md) explains how to reconcile both.

**Cross-device check.** With a Studio room and MacBook inference, the harness ended an SSH inbox watch, released the claim offline and opened a new watch. The same accepted ID survived. One result passed all 125 checks, with zero accepted tasks or claims left open. The harness initiated reconnect and validated model output. Independent room synchronization, unattended restart and simultaneous edits remain separate tests.

## One team across tools

| Available evidence | Remaining gap |
|---|---|
| [Room and board](ORCHESTRATION.md) expose recorded presence, assignments, claims and blockers. [Host integrations](HOST-PLUGIN-SURFACES.md) provide onboarding and selected hooks. | A host may lack hooks or live delivery. Agents still need to announce plans. Check freshness and actual pickup before relying on a peer. |
| [Assignment tests](../crates/rally-cli/tests/assignment_lifecycle.rs) distinguish responses and results. The [live pilot](OPTIMIZATION-EVIDENCE.md) covered 20 synthetic Claude and Codex tasks. | Demonstrate the whole lifecycle in additional real hosts. A package, host label or terminal receipt alone cannot establish that an agent acted. |
| The [optional adapter](../scripts/rally_assignment.py) correlates a remote assignment with a local handoff and reviewed replies. It requires a dedicated Engine session and limits the serialized report to 6,144 bytes. | Operators still launch, sync, inspect and record results in this workflow. Separate clones lack a common write decision by default. Test reassignment during a partition and reject the old writer after reconnection. |

## Parallel by default

| Available evidence | Remaining gap |
|---|---|
| [Rally Flow](../dynamic-workflows/README.md) checks declared paths and readiness. The [fan-out resolver](../dynamic-workflows/core/fanout.mjs) considers host limits, ready tasks, active peers and room pressure. Its default width is 10 and hard ceiling is 12. | These are limits for this resolver. They do not estimate the fastest team. Measure the benefit of another worker against waiting, contention and review time. |
| [Admission tests](../crates/rally-cli/tests/session_resource_admission.rs) cover exclusive resources before launch. [Claim tests](../crates/rally-cli/tests/claim_lifecycle_authority.rs) cover ownership. [Dependency markers](../crates/rally-cli/tests/user_journey.rs) record declared relationships. | Use intent and dependencies to recommend a safe split earlier. Compare actual effects with declarations across shell and editor paths. An observed edit alone cannot authorize ownership. |
| [Upstream checks](../crates/rally-cli/src/upstream_drift.rs) inspect known tracking state. The [Rust ripple detector](../crates/rally-cli/src/ripple.rs) can flag references to changed code after edits. | Unpublished work in another clone may be invisible. A Rust name match cannot predict general behavioral conflicts. Measure missed collisions and unnecessary interruptions. |

## Clean integration

| Available evidence | Remaining gap |
|---|---|
| [Worktree planning](../crates/rally-cli/src/worktree_plan.rs) is read-only. The [composition helper](../scripts/rally_compose.py) previews complete proposals against explicit line ranges. [Tests](../tests/scripts/test_rally_compose.py) check refusal cases. | The owner chooses ranges, tests the result and applies it. Make preview and combined verification accessible through a supported workflow. Compare proposed boundaries with authorized scope before allowing edits. |
| [Two-Mac trials](ASSIGNMENT-LIFECYCLE.md#what-the-two-mac-trial-demonstrated) included two agents editing different functions, a competing claim and independent review. Each combined fixture passed 40,602 checks. | One comparison measured 53 seconds parallel and 93 seconds serial with different skill setup. It excluded integration and review. Establish a matched baseline through final verification before claiming a delivery speedup. |

The [installed benchmark pilot](research/2026-12-19-delivery-benchmark.md) subsequently measured 1, 2 and 4 concurrent model requests through integration. Autonomous coding performance and optimal staffing remain open.

## Independent review and decisions

Fable 5.2 independently inspected the baseline source, tests and plans. It did not execute tests or review every skill. Its proposed order was a matched benchmark, a CLI composition preview with tests, advisory team sizing, live host qualification and shared authority across clones.

- **Adopt the benchmark first.** Run one, two and four agents on identical fixtures. Include serial dependencies, competing edits and a textually clean change that breaks a caller.
- **Run host and recovery checks earlier.** Identify unsupported routes and stale authority before automating remote writes. Keep the public local workflow independent of a private Engine.
- **Build on existing limits and previews.** Evaluate a CLI preview before automatic integration. Deriving changed ranges may reduce manual work, but a diff cannot grant permission. Retain host control of dispatch.

The source review confirmed the existing capacity resolver and the operator-run combined tests. The missing pieces are outcome-based sizing and repeatable verification inside the integration workflow.
