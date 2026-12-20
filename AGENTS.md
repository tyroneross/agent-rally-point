# AGENTS.md

Read [the canonical North Star](NORTH_STAR.md) and [preferred process](docs/PREFERRED-PROCESS.md). The owner-approved wording takes precedence over older project summaries. Record even incremental changes in [the version history](docs/NORTH-STAR-HISTORY.md) with explicit owner approval.

This file is read by coding agents on entry. The rally pointer below tells agents where to coordinate and which deeper docs to load.

<!-- rally:start -->
## Agent Rally Point

This repo coordinates parallel coding agents via **agent-rally-point** (per-repo, no external service).

- **Self-locate FIRST:** `rally whoami --tool <you> --json` — host runtime, room, lead, mission, ack status. Stop only if `host_runtime.actionable` is false (live ptyd sockets conflict and this process has no pin); never guess. Stale socket files alone are not a stop.
- **Enter + acknowledge:** `rally enter --tool <host-llm-role-number> --json` (e.g. `claude_code:01`), then `rally ack --tool <you>` to confirm you ingested the rules/guardrails/lead/mission.
- **Resolve targets from live state:** Treat lead/tool ids as runtime data, not constants. Use `whoami`, `lead show`, `room`, `next`, and explicit handoff targets; do not copy ids from examples, old logs, or another repo.
- **What to do next:** `rally next --tool <you> --json`
- Follow the [assignment lifecycle](docs/ASSIGNMENT-LIFECYCLE.md) to accept work, report blockers and return evidence against the original handoff.
- **Current state:** `rally room --json`
- **History (durable, per-engagement):** `.rally/log/`
- **Self-description (machine-readable pointers):** `.rally/manifest.json`

### Deeper docs

- **Guide (60-second):** [RALLY.md](RALLY.md)
- **Doctrine (Rally Flow):** [dynamic-workflows/COORDINATION.md](dynamic-workflows/COORDINATION.md)
- **Wire protocol:** [dynamic-workflows/PROTOCOL.md](dynamic-workflows/PROTOCOL.md)
- **Room and board projections:** [docs/ORCHESTRATION.md](docs/ORCHESTRATION.md)
- **Any-agent onboarding contract:** [docs/ANY-AGENT-ONBOARDING.md](docs/ANY-AGENT-ONBOARDING.md)
- **Handoffs & managed agents:** [docs/HANDOFFS-AND-LAUNCHING-AGENTS.md](docs/HANDOFFS-AND-LAUNCHING-AGENTS.md)
<!-- rally:end -->

## Build task routing

This repository's lead policy is to enter Build Loop for each new code task before editing: use the `build-loop:build-loop` skill in Codex or `/build-loop:run <goal>` in Claude Code. Its scope check sends clearly small edits through quick verification and runs the full loop for multi-step builds, fixes, refactors, and migrations.

Workers assigned within an active Build Loop run follow the parent plan instead of starting nested runs. A host without the entrypoint uses Rally's structured plan → execute → review → verify minimum and reports that limitation in its handoff.

## Status heartbeats (working agreement)

During any operation expected to exceed ~10 minutes (long implementations, renders, big test runs, orchestration waits), post a brief status to the room every ~10 minutes:

    rally say artifact --tool <you> --subject "STATUS: <task> — <progress marker>" --json

Silence longer than ~15 minutes while working is a coordination bug: peers and the director cannot tell "working" from "hung". Always post a final status when the operation completes or blocks.
