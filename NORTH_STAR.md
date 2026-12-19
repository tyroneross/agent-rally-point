<!-- SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com> -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Agent Rally Point North Star

**Rally helps teams ship faster by letting agents coordinate and work in parallel on the same codebase across any LLM, editor or environment.**

## How Rally helps agents work as one team

1. **Coordinate across tools.** Every agent can see who is working on what, which revision they started from and what will change next. Agents can ask each other for help, report blockers and hand off work without a person relaying messages.
2. **Work in parallel by default.** Start independent work immediately. Warn affected agents as soon as their plans overlap so they can split the work or agree on an order. Keep unrelated work moving.
3. **Integrate cleanly.** Let agents change different parts of the same file in isolation. Preserve each intended edit and test the combined behavior before shipping.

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

1. **Surface overlap early.** Before an edit, show the relevant owner, scope and base revision. Keep independent work moving while an overlap is resolved.
2. **Make same-file work practical.** Support isolated proposals and a [checked integration preview](docs/ASSIGNMENT-LIFECYCLE.md). Expand beyond line ranges only when language-aware checks improve combined results.
3. **Carry coordination across environments.** Return scoped progress, proposed changes and evidence to a common room. Separate clones need an explicit shared authority. Test disconnections and changed ownership before expanding to automatic routing.
4. **Learn when to add an agent.** Compare one, two and more agents on comparable tasks. Track task dependencies, complexity, overlap, available CPU and memory, build queues, model limits and cost. Use those observations to recommend when to split work, hold steady or reduce concurrency. Reassess as constraints change.

## Operating boundaries

A busy room should surface the work and decisions relevant to the current agent while keeping the complete record available for revalidation. Coordination should survive restarts and handoffs, and operators should be able to establish what happened from the record when a route or agent fails.

Broader host support and larger rooms are design targets. Claims about a given host, delivery route, or fleet size depend on evidence from that setup. The current trust model covers trusted local agents under one operator. Easy Terminal is one host for managed sessions and delivery. Other hosts can use the same room protocol.

[Current product and setup](README.md) · [Architecture](docs/RALLY_ARCHITECTURE.md) · [Protocol design](docs/PROTOCOL-NORTH-STAR.md) · [Trust model](docs/security/TRUST-MODEL.md)
