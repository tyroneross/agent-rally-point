<!-- SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com> -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Agent Rally Point North Star

**Ship faster by enabling multiple agents to coordinate and work in parallel on the same codebase, across any LLM, any editor, and any environment.**

This is the product goal. The [implementation assessment](docs/PRODUCT-STATUS.md) shows what works today and where an operator still coordinates the work.

## One team across tools

- **Cross-environment teamwork.** Agents work together across models, applications, devices and locations.
- **Shared awareness.** Each agent can see who owns the work, what changed and what peers plan to change.
- **Direct coordination.** Agents exchange instructions, share progress, resolve blockers and hand off work without a person relaying messages.

## Parallel by default

- **Speed through coordination.** Start independent work as soon as it is ready.
- **Early warning.** Alert affected agents before overlapping plans lead to wasted effort.
- **Adaptive concurrency.** Use as many agents as help the team finish sooner within its quality and resource limits.
- **Minimal interruption.** Let unrelated work continue while agents resolve an overlap.

## Clean integration

- **Same-file collaboration.** Let agents contribute to the same file without losing one another’s work.
- **Conflict resolution.** Agree on boundaries early and recover when unexpected conflicts arise.
- **Combined verification.** Test the complete change against the shared goal.

For example, two agents can work on different functions of a pricing module from the same revision. They test their changes in isolation. One integration owner checks the proposed edits against the agreed boundaries and tests the combined behavior. When both need to change the same lines, they coordinate before either replaces the other’s work.

## How we measure progress

Use as many agents as help the team finish sooner within its quality and resource limits. An extra agent helps when the work it takes off the critical path outweighs the extra setup, coordination, resource contention and integration time. That balance changes as the work progresses.

Compare elapsed time from a common starting revision to a combined change passing the same acceptance tests, with and without parallel work. Include setup, waiting, rework and review. Record lost edits, duplicated work, regressions and human interventions separately. A faster run that drops a required change fails.

## What Rally owns

- **A shared repository room.** Agents share context, communicate, and review in parallel. Linked Git worktrees share a room while keeping edits isolated. The local append-only ledger retains coordination history, and derived indexes can be rebuilt from it.
- **Narrow ownership boundaries.** Each piece of work has one accountable owner. Exclusive claims protect specific resources when an effect needs serialization. Rally refuses conflicting exclusive claims. Edit checks are advisory by default, with strict enforcement where the host or caller supports it.
- **Handoffs that can be followed to a result.** Queuing, transport delivery, receiver acknowledgement, acceptance of ownership, completion, and verification each require their own evidence. A missed delivery remains visible as pending work the recipient can pick up from the room.
- **Host-neutral coordination and explicit runtime controls.** The CLI works independently of a model provider. Host hooks can register sessions and check edits. Rally can launch or adopt managed sessions, route prompts, and serve the local store through an optional coordinator.

The lead or operator sets the goal, decides who does what, and owns convergence, integration, and publication. Agent harnesses perform the work. Rally Flow can validate a plan and report which tasks are ready. Launch, routing, and admission controls act on explicit requests and configured policy.

## Priorities

The [roadmap](ROADMAP.md) starts with shared awareness, reliable handoffs and end-to-end measurement. Early warnings and clean integration can progress together. Use measured outcomes to guide staffing as the work changes.

## Operating boundaries

A busy room should surface the work and decisions relevant to the current agent while keeping the complete record available for revalidation. Coordination should survive restarts and handoffs, and operators should be able to establish what happened from the record when a route or agent fails.

Broader host support and larger rooms are design targets. Claims about a given host, delivery route, or fleet size depend on evidence from that setup. The current trust model covers trusted local agents under one operator. Easy Terminal is one host for managed sessions and delivery. Other hosts can use the same room protocol.

[Current product and setup](README.md) · [Architecture](docs/RALLY_ARCHITECTURE.md) · [Protocol design](docs/PROTOCOL-NORTH-STAR.md) · [Trust model](docs/security/TRUST-MODEL.md)
