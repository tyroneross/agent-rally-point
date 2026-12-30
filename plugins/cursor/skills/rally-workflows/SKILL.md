---
name: rally-workflows
description: Use when fanning out work across multiple agents, running a dynamic workflow, or splitting a workstream across hosts, terminals, or machines through Agent Rally Point. NOT for one session's own coordination loop (use `agent-rally-point`), and NOT the per-task quality gate (use `mini-loop`). Defines the workstream descriptor + task-packet protocol and the per-task rally coordination loop; host-neutral.
user-invocable: false
---

<!--
SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
SPDX-License-Identifier: Apache-2.0
-->

# Rally Flow — host-neutral skill

The host chooses what to dispatch, and agent harnesses execute the work. Rally records claims,
checks write boundaries, routes handoffs, and can start managed sessions on request. This skill turns a
goal into a *workstream descriptor*, lints its structure and write boundaries, then fans out agents that
coordinate through `rally`. The same protocol runs on any coding host; the host supplies the few
runtime values below. Canonical wire spec: [`../../dynamic-workflows/PROTOCOL.md`](../../dynamic-workflows/PROTOCOL.md).

For parallel edits across environments, record the same starting revision,
one integration owner and disjoint write scopes. Keep one writer per shared
file and assign concurrent readers or tests. Linked worktrees share the
room. Independent clones need explicit coordination across rooms. A local
claim cannot exclude a writer on another machine.

When agents need the same file, keep the shared path in one task’s write
scope. Other agents can prepare full candidate copies outside the checkout
from disjoint, inclusive base line ranges. The owner previews changes using
`scripts/rally_compose.py` when available, then reviews the diff, rechecks the
base and ownership, and tests the combined edit. Keep this distinct from
read-only tasks, which cannot produce candidate edits.

## RossLabs project continuity

Every work transfer includes the full project record. Before handing off, refresh private `continuity.md` beside the session or run handoff. Preserve the original plan and purpose, changes and reasons, creative and technical decisions, constraints, dated evidence, completed and in-flight work, unstarted priorities, unknowns and why, and the next authorized action with checks and stop conditions. Separate validation, commit, push and deployment. Exclude secrets.

Link the exact record and SHA-256 in the short packet or use Bookmark's paired seal. Use the verified parent record plus a scoped update for worker returns. When storage differs, include the authorized content inline or use an accessible private copy. Never publish it automatically. The receiver verifies both records and current ownership before acting. Mark missing or mismatched context incomplete. Never substitute a different session.

## Automatic continuation

For an authorized session handoff, continue without asking for another prompt. Save and seal both files in the exact task checkout. Respect save-only requests, disabled handoffs and existing successors. A snapshot, worker return or review alone never triggers a launch.

Prefer the host's verified in-place fresh session when it can safely clear the right conversation and restore both files. Otherwise create one fresh same-provider session with the verified kickoff, preserving model and working directory. In Codex Desktop use the native new-thread tool when authorized. In a CLI use `bookmark handoff transfer --session SOURCE_ID --provider PROVIDER` (codex, claude, cursor, muse, antigravity or gemini). Use the source session ID, never the newest session. Easy Terminal owns panes where it drives handoffs. Do not type reset commands into an active editor.

Record the new identity. Verify receiver pickup and the first authorized step separately. Never retry uncertain delivery, launch a duplicate, change providers silently or close a predecessor on a launch receipt. A reset replaces the prior context, so use a separate successor if independent predecessor review is required.

## Host adapter (resolve these for your runtime)

This skill names no specific agent. Before running, resolve three host values:

| Knob | How to resolve |
|------|----------------|
| `<TOOL>` | Your host's rally tool id — the value you pass to `rally enter --tool …`. Use one stable id per terminal/role, e.g. `<host>:<role>:<n>`. The model belongs in the id, not in a separate registration. |
| Fan-out authorization | Tier-1 in-process fan-out is allowed when the work is parallelizable **and** the descriptor lints clean — **unless your host requires explicit user authorization before spawning subagents/delegating**. If it does, gate Tier-1 on that explicit request; otherwise fan out by default. The rally loop is always active either way; only fan-out is conditional. |
| Flag conventions | If your host parses structured output, pass `--json` on every `rally` command. Add `--severity` on `rally say blocker` when your host distinguishes severities. |
| Fan-out width | Your own resource ceiling, passed to `resolveFanout({ hostCap })` (§2). Rally Flow supplies the hard ceiling and ready-task count. The host supplies model, token, or CPU constraints. A host with no resource picture omits `hostCap` and takes the default. |

Do not hard-code another agent's identity in a descriptor or command — each host supplies its own
`<TOOL>` at runtime. Substitute `<TOOL>` wherever it appears below.

Resolve the Rally Flow module directory once, before running any command in this skill, and export
its absolute path as `RALLY_FLOW_CORE`:

- Repository checkout: `<repo-root>/dynamic-workflows/core`.
- Generated Codex plugin: `<directory-containing-this-SKILL.md>/core`. Resolve this from the
  loaded skill file, not from the consumer repository's current working directory.

The linter, fan-out resolver, limiter, and packet generator below all use that same absolute path.

## Joining a team

When your launch instructions name a shared team memory directory, you are a team member (any agent, any provider):

1. Read `team-memory.json` there first. If it is missing, its `digest` differs from the digest in your instructions, or a file it lists is missing, write an `abstain` receipt and do not start work. Never fill a gap by guessing.
2. Otherwise read `CHARTER.md` (if listed) and `project.md`, then write your receipt JSON to the exact `receipts/<token>.json` path you were given, using the capability ids listed in the instructions. You get team tasks only after the coordinator scores that receipt as an exact match.
3. Use your own `rally say receipt --tool <you> --ref <event>` only for receipt obligations. Keep assigned work open until you report its outcome.
4. Reply to a directive with `rally say handoff --tool <you> --target <sender> --ref <directive> --handoff-state accepted --subject "<scope and next step>" --json`. Use `acked` for receipt alone or `rejected` with a reason for declined work. The first typed response binds an unbound directive to your session. For separate new work send a new handoff with `--evidence directive:<event>`. Escalate blockers with `rally say blocker --tool <you> --target <coordinator> --subject "<decision needed>" --severity high`.
5. On rally 0.2.7 or older a `--ref` reply to an unbound directive fails with `handoff_reply_unbound_legacy`; use the NEW-handoff form from step 4 instead.

## 1 · Decompose — author the descriptor

Write a JSON workstream descriptor per `../../dynamic-workflows/PROTOCOL.md` (§1). Required
top-level fields: `workstream` (objective), `description` (drop-in context), `tasks` (non-empty).
Each task needs `id` (unique), `intent`, `owns`, `validation`, `output`.

To go from a *vague goal* to this descriptor host-neutrally (pick the partition axis, derive
disjoint `owns` from each task's output path, write deterministic `validation`, defer to the
target repo's domain skill for task content), follow [`references/decomposition.md`](references/decomposition.md)
— it ends with a copy-pasteable worked example.

- `owns` — either `"read-only"` or a non-empty array of path strings. Paths across write-tasks must
  be **disjoint** (no prefix overlap). That MECE guarantee is what lets agents run in parallel.
- `validation` — a plain-language description of how to verify the task. **Descriptive prose, not
  a command.** It renders into the packet as non-executable text; the agent translates it into a
  command it takes responsibility for, under its own host's approval policy.
- `validation_recipe` — optional. Names an entry in the local recipe registry
  (`cargo-test`, `cargo-clippy`, `npm-test`, `node-test`, `pytest`, `go-test`, `shellcheck`,
  `none`). When present, the renderer emits that recipe's fixed argv — command text comes from
  this repo, never from the descriptor. Use this when you want a real command in the packet.
- `output` — the expected artifact shape (what a reviewer would confirm).
- `depends_on` — optional; ids must resolve; no cycles permitted.

**Pick one `run_id` per workstream** (any stable string — e.g. the descriptor filename or a UUID
minted at batch start). It is the lineage handle: every fact a fanned-out agent emits carries
`--run <run_id>`, each task's `id` becomes its `--step`, and each `depends_on` entry becomes a
`--parent-step`. That is what lets the orchestrator reconstruct the whole fan-out with
`rally dag --run <run_id>` (see §7). The `run_id` is not a descriptor field — it is generated/chosen
at fan-out time and threaded through the loop below.

**Lint before any fan-out.** The linter enforces all four rules (structure, MECE, determinism,
dependency integrity):

```bash
node "$RALLY_FLOW_CORE/workstream-lint.mjs" my.workstream.json
# exit 0 → valid · 1 → violations · 2 → parse error
```

Do not dispatch agents until the linter exits 0.

### Decide how much work to run together

Identify the dependency chain that determines finish time. Start authorized independent work when it can shorten that time. Use the resolved width as a ceiling. Consider other active agents, memory, build queues, model limits and review capacity. Reassess after a blocker clears or resource pressure changes. The host makes this decision.

Name an integration owner and a combined test before dispatch. Keep unrelated tasks running if two plans overlap. At closeout, check the actual combined revision. When evaluating speed, include launch, waiting, rework, review and verification. Report failed or missing work even when individual tasks passed.

## 2 · Tier 1 (default) — host-native fan-out

Use the host's native subagent/delegation tool. One agent per task packet. Prompt each subagent with
its `owns`, `validation`, and `output` only — minimal context.

**Resolve the width; do not assume a number.** `fanout.mjs` returns both the count and the
constraint that produced it, so a host nowhere near its ceiling can say so. With the absolute
`RALLY_FLOW_CORE` resolved above, these imports execute in either layout:

```js
import { pathToFileURL } from "node:url";

const flowCore = process.env.RALLY_FLOW_CORE;
if (!flowCore) throw new Error("RALLY_FLOW_CORE must name the Rally Flow core directory");
const { resolveFanout, liveAgentsFromRoom } = await import(
  pathToFileURL(`${flowCore}/fanout.mjs`).href,
);
const { createLimiter } = await import(pathToFileURL(`${flowCore}/limiter.mjs`).href);

// `rally room --json` — peers already working hold capacity you cannot use.
const live = liveAgentsFromRoom(roomSnapshot, { excludeTools: [myTool, ...myTaskTools] });

const { effective_max, limiting_factors } = resolveFanout({
  hostCap: <your CPU- or token-derived ceiling>,  // omit if you have no resource picture
  readyTasks: tasks.filter(dispatchable).length,
  liveAgents: live.count,
  roomOverBudget: live.over_budget,
});
const run = createLimiter(effective_max);
```

`liveAgentsFromRoom` counts squads that are `fresh` **and** `active` — a stale squad is a session
that ended without stopping, and an idle one holds nothing. **Pass your own tool ids in
`excludeTools`**: the orchestrator and every id it fans out under are fresh+active squads too, so
omitting them makes a fan-out subtract itself. This is the one input the host cannot supply — your
process cannot see the two peers another terminal started ten minutes ago.

`live.over_budget` is true only when the typed `room.composition.over_budget` boolean is true. In
that state the resolver adds the `room_output_pressure` limiting factor and serializes new work at
one task until the pressure clears. Missing, false, or malformed pressure data fails open to the
other caps, so older room envelopes retain their previous behavior.

Default width is **10**, hard ceiling **12** — the ceiling exists for coordination overhead (each
hook fire writes ledger lines back into the ledger), not for write safety. The linter checks declared `owns` for path overlap. Actual edits still need ownership checks and combined tests. Report `limiting_factors`
alongside the count when you log a fan-out; "we ran 4 because the host capped us" and "we ran 4
because there were only 4 tasks" are different facts.

**Subagent prompt discipline:** the subagent's final action is ONE structured result:

```
{ "task": "<id>", "changed_files": [...], "validation_result": "<verbatim output>" }
```

No prose after that block. The orchestrating agent collects results; it does not trust them
without re-running validation for any shared-impact change.

## 2.5 · Generate packets — descriptor → ready-to-paste prompts

Don't hand-write each subagent prompt. Once the descriptor lints clean, render one packet per task
mechanically:

```bash
node "$RALLY_FLOW_CORE/packet.mjs" my.workstream.json --run <run_id>            # all tasks → stdout
node "$RALLY_FLOW_CORE/packet.mjs" my.workstream.json --run <run_id> --task p01 # one task
node "$RALLY_FLOW_CORE/packet.mjs" my.workstream.json --run <run_id> --out ./packets --tool-prefix <prefix>
```

Each packet embeds the task intent, its `owns` boundary, the per-task rally loop with
`--run`/`--step`/`--parent-step` already filled in, the `validation` command, the output contract,
and the one-JSON-result discipline (§2) — the mechanical version of what an orchestrator did by hand.
The packet is **host-agnostic text**: your host's own spawn mechanism (subagent tool, a new
terminal, or a paste to a human) consumes it. `packet.mjs` re-lints and refuses a descriptor that
isn't clean, so it is also a second guardrail. The rally `<TOOL>` id per task is `<prefix>:<task-id>`
(`--tool-prefix`, default `agent`).

## 3 · Tier 2 — cross-host fan-out

When work spans hosts, terminals, or machines, use managed rally sessions instead of in-process
subagents:

```bash
# Bounded Codex work: create the durable handoff, then launch the one task atomically.
rally say handoff --tool <sender> --target <TOOL> --subject "<task.intent>" --json   # → <event-id>
rally run codex --name <session> --backend tmux --tool <TOOL> \
  --task "Read Rally handoff <event-id>, complete it, and publish the required artifact/resolve facts." --json

# Use plain run + inject only for a deliberately persistent, steerable session.
rally run <agent> --name <session> --backend tmux --tool <TOOL> --json
rally inject <session> --handoff <event-id> --require-ack --json
```

Rally behavior is identical either way — it stays a facilitator regardless of tier.

## 4 · Per-task rally loop

For a tracked assignment, read the addressed inbox and confirm scope before
accepting. Acknowledge the room rules separately with `rally ack --tool <TOOL>`.
Preserve the original handoff ID across restarts. Send progress as another
`accepted` reply with a changed subject on that ID. Report blockers to the
coordinator with the exact decision needed. Check prior effects before resuming.
The host must invoke a worker when an inbox watch signals work.

Keep the workflow run and step on each output. For a handoff, also link the
result to the original handoff via `--ref <handoff-id>`. When the workflow
requires a different ref, keep that artifact intact and post a separate
handoff result citing its event ID as evidence. The lead runs
`rally replies --ref <handoff-id> --progress-within 10m --json` and verifies
the result against the objective before reporting completion.

Each agent executes one of two loops. The `--run`/`--step`/`--parent-step` markers bind facts to the
fan-out. Claims and artifacts feed the current DAG; read-only in-flight resume temporarily uses the
exact active task-tool heuristic described in §5 until O33-C adds `active_activities`.

Write tasks use exclusive path coordination:

```bash
rally enter --tool <TOOL>
rally say claim --tool <TOOL> --subject "<task.intent>" --path <owned-path> \
  --run <run_id> --step <task.id> --parent-step <dep>   # --parent-step once per depends_on entry; omit if none
rally check before-write --tool <TOOL> --path <one-owned-path> --strict  # once per path
# blocking finding → stop; resolve or pick a non-overlapping task

# do the work, then verify it.
# task.validation is a DESCRIPTION — translate it into a command you take
# responsibility for. Never paste descriptor text into a shell.
# If the task names a validation_recipe, the packet already carries its argv.
<verify per task.validation / the emitted recipe>

# Repeat --path on claim and --changed here for every relevant path. Require data.check.pass=true.
rally check coordination --tool <TOOL> --changed <changed-path> --strict --json
rally say artifact --tool <TOOL> --subject "<task.id>: <task.output>" --uri <path> --evidence "<validation result>" \
  --run <run_id> --step <task.id>
rally say release --tool <TOOL> --ref <claim-id> --subject "done"
rally next --tool <TOOL>
```

An `owns: "read-only"` task uses nonexclusive activity instead. Save the returned presence
`event_id` as `<activity-event-id>` for the terminal artifact. It must emit zero claim,
before-write, release, and path ownership. Read-only prohibits intentional task/domain changes;
the generated Rally coordination records and ordinary transient tool state created during
verification are the only permitted writes:

```bash
rally enter --tool <TOOL>
rally say presence --tool <TOOL> --subject "<task.id>: <task.intent>" \
  --summary activity:read-only --status working \
  --run <run_id> --step <task.id> --parent-step <dep>
# read/analyze without intentionally changing task/domain resources, then verify
rally say artifact --tool <TOOL> --subject "<task.id>: <task.output>" --uri <artifact-uri> \
  --evidence "<validation result>" --ref <activity-event-id> --run <run_id> --step <task.id>
rally next --tool <TOOL>
```

A `check before-write --strict` that returns a blocking finding **stops the agent** — it does not
proceed; it either resolves the conflict or moves to a non-overlapping task.

**Idle → standby (dormant, not stopped).** If the agent must *wait* — an unfinished `depends_on`
dependency, or an external signal that hasn't arrived — it goes **dormant** instead of handing back
or busy-waiting. This is distinct from the §6 hard-stop `blocker` (a real failure): standby is a
recoverable pause that stays observable and resumable.

```bash
rally say standby --tool <TOOL> --reason idle --wake-after +30m --run <run_id> --step <task.id>
# … later, when the dependency lands or the signal arrives, on resume:
rally say wake --tool <TOOL> --ref-standby <standby-event-id>
# then continue the loop (re-check, do the work, artifact, release)
```

A standby surfaces the agent in `rally wake-due` once `--wake-after` passes; the external runner
(`rally watch`, §7) is what fires the resume. Rally signals; it never wakes the agent itself.

**Quality wrapper (recommended):** run each task's *do the work* step through
[`mini-loop`](../mini-loop/SKILL.md) — a zero-dependency assess → plan → execute → mini-judge loop
that checks the result against the task's own `validation` and `output` contract before it posts an
artifact. It catches a wrong-but-plausible result at the task instead of at integration.

## 5 · Aggregate

```bash
rally room --tool <TOOL> --json
```

Confirm every task posted an artifact **with evidence** before declaring the workstream done.
Check branch bases, reconcile all changed paths and rerun validation on the combined revision. Never auto-trust a subagent result.

For resume, run `workstream-status.mjs` with the same `--tool-prefix` used to generate packets.
Before O33-C exposes run-scoped `active_activities`, its `active` state is only a transitional
exact `<tool-prefix>:<task.id>` plus fresh-squad heuristic. It never becomes `claimed`; A+B remain
branch-held and inactive until the combined A+B+C gate passes.

## 6 · Stop conditions

**Pause the affected task** and notify the coordinator when any of:

- `rally next` returns `requires_human: true`
- `rally check before-write --strict` blocks and cannot be resolved
- A task hits a real blocker → `rally say blocker --tool <TOOL> --subject "<reason>"`

Escalate to the user only if the coordinator lacks authority or information to resolve the blocker. A recoverable wait
(unmet dependency, pending external signal) is a `standby` (§4), not a `blocker`.

## 7 · Observe & resume

The orchestrator watches a running fan-out and resumes idle agents through three read-only views.
The hard rule holds throughout: **Rally observes and signals; the external runner fires the work.**

```bash
# Progress: every step as landed | in-flight | stalled, edges from parent-step/ref lineage.
rally dag --run <run_id> --json

# Resumable agents: standby facts whose --wake-after has passed (trust-gated to room squads).
# Each entry carries a `suggested_command` STRING — Rally never runs it.
rally wake-due --json

# The runner that actually fires: polls wake-due / new activity and invokes the suggestion.
rally watch --on-activity 'rally next --tool <TOOL> --json'
```

Split of responsibility, never blurred:
- `rally dag` / `rally wake-due` — **Rally**: read-only projections over the ledger. They report and
  suggest; they start nothing.
- `rally watch` — the **runner**: the only piece that executes a `suggested_command`. Substitute a
  LaunchAgent / cron / Build Loop here if you prefer; Rally's contract is unchanged.

Full event vocabulary, lineage encoding, and the runner contract:
[`../../docs/ORCHESTRATOR_SEAM.md`](../../docs/ORCHESTRATOR_SEAM.md).

Reference: canonical spec [`../../dynamic-workflows/PROTOCOL.md`](../../dynamic-workflows/PROTOCOL.md) ·
coordination doctrine [`../../dynamic-workflows/COORDINATION.md`](../../dynamic-workflows/COORDINATION.md) ·
model tiers [`../../dynamic-workflows/MODEL-TIERS.md`](../../dynamic-workflows/MODEL-TIERS.md)
