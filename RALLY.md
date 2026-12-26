# Rally - the 60-second guide

Rally helps agents in different environments work in parallel on the same
codebase. Divide edit scopes, coordinate through a shared repository room
and verify the combined result. Keep one writer on an overlapping file
while other agents review or test. Linked worktrees share claims. Separate
clones require explicit coordination across rooms.

Set one acceptance test for the combined change. Announce planned edits before starting, notify affected peers of overlaps and keep independent tasks moving. Add workers only when they can help finish sooner. See [current support](docs/PRODUCT-STATUS.md) and the [roadmap](ROADMAP.md).

> **First time in a repo?** Run `rally init` once. It writes
> `.rally/manifest.json` (machine-readable self-description) and injects a
> fenced rally pointer into the repo's `CLAUDE.md` and `AGENTS.md` so any
> agent landing there sees how to enter and where the deeper docs live.
> Idempotent — re-running `rally init` refreshes the pointer block between
> stable markers without duplicating anything.
>
> Generic or non-first-class agents should start with
> [`docs/ANY-AGENT-ONBOARDING.md`](docs/ANY-AGENT-ONBOARDING.md). Rally room
> participation uses the CLI. Live delivery requires a supported, bound route.
> See [setup and route testing](docs/SETUP-AND-ROUTING.md).

For simultaneous edits to one file, prepare independent candidate copies
against disjoint base line ranges. The integration owner can preview them
with [rally_compose.py](scripts/rally_compose.py). Keep the target clean,
write the preview to fresh scratch space and recheck the base and claim before
applying. A clean preview still requires review and combined tests.

## The Load-Bearing Commands

```bash
rally whoami --tool <you> --json
rally enter --tool <you> [--tier frontier|executing|fast] --json   # --tier: first frontier agent auto-leads
rally ack --tool <you>
rally next --tool <you> --json
rally inbox --tool <you> --json
# For authorized shared edits only. Save data.say.fact.event_id as the claim ID.
rally say claim --tool <you> --subject "<work lane>" --path <path> --json
rally check before-write --tool <you> --path <path> --strict --json
# After verification, include --ref <handoff-id> on assigned results.
rally say artifact --tool <you> --subject "<what changed>" --uri <path> --evidence "<verification>" --json
rally say release --tool <you> --ref <claim-id> --subject "done" --json
rally room --json
```

`<you>` is the id the session-start message gives you and `rally whoami --json`
returns as `data.whoami.tool`. In a host that exports its session, leave out
`--tool` on these commands and Rally fills it in.

That is the core loop. `whoami` identifies the active host, room, lead, and
mission before any action, `enter` shows the room, `ack` confirms the startup
rules were ingested, `next` gives a concrete action contract, `check` protects
shared boundaries, `say` records durable facts, and `room` inspects the current
projection.

`--strict` on `check before-write` is a blocking flag: it exits 4 when a stop
finding is present, so a harness reading the exit code aborts the write. Drop it
to keep the finding advisory. "How Agents Wire This In" below lists the other two
blocking switches.

## Identify Yourself

Give each concurrent agent its own stable `--tool` ID. Peers address work by
that ID. Keep the same `RALLY_SESSION_ID` in the parent environment throughout
the session so its CLI commands use the same lease.

For managed sessions, `rally run` appends readable ids from the active room.
The first default Claude session is `claude-01` with tool `claude_code:01`; a
named reviewer is `reviewer-01` with tool `claude_code:reviewer-01`.

For bounded Codex work, pass the prompt at launch:

```bash
rally run codex --name graph-check --task "Inspect the graph and report evidence." --json
```

This uses `codex exec` with the prompt on stdin. Rally stores the final response
under `.rally/task-results/`, then closes the exact managed session and its
worktree, so the synced-task writer lease exits normally. Result files are
private local artifacts (mode `0600`) and persist until the operator archives
or deletes them; Rally applies no automatic retention window. Plain `rally run
codex` opens a persistent interactive TUI; stop that session explicitly when it
is no longer needed.

| Host          | tool id       |
|---------------|---------------|
| Claude Code   | `claude_code` |
| Codex CLI     | `codex`       |
| Pi            | `pi`          |
| Cursor        | `cursor`      |
| Gemini CLI    | `gemini`      |
| Antigravity   | `antigravity` |
| OpenCode      | `opencode`    |
| Qwen CLI      | `qwen`        |
| Gemma CLI     | `gemma`       |
| Aider         | `aider`       |
| CI/automation | `ci`          |

## Resolve Targets From Live State

Treat every lead, reviewer, worker, and session id as runtime state. The current
target comes from the mission, `rally whoami`, `rally lead show`, `rally next`,
an explicit handoff target, or `rally room --json`. Do not reuse ids from
examples, old logs, another repo, or a previous engagement.

When a specific agent must act, write a targeted handoff first; that is the
durable action request:

```bash
rally say handoff --tool <you> \
  --target <target-tool> \
  --subject "<action needed>" \
  --json
```

Direct injection is only a wake/delivery path for managed sessions. Before
injecting, verify the target exists in `rally sessions --json`. If it is not a
managed session, do not guess a terminal pane. Keep the targeted handoff as the
source of truth and report that direct injection is unavailable unless the exact
running surface can be positively adopted.

## Keep Collaboration Moving

Ordinary `inject --handoff` returns pending after recording/delivery. Add
`--wait-ack` only when the caller needs to wait now; `--require-ack` remains
compatible. Receipt is separate from completed work: use the inbox's
`ack_command` to accept before working, then post an artifact with verification.
Acceptance keeps the assignment open, including legacy requests whose first
typed response binds the receiver session.

Observe several handoffs in one current-room read:

```bash
rally replies --ref <handoff-id> --ref <another-id> --json
```

Each row includes its original, reply state and counted reply. Withdrawals still
apply; `done` alone does not verify the work. `completion_status` distinguishes
an evidenced artifact from an unverified closure. Missing IDs may belong to
another room: use `locate` for that fallback. Do not infer ACKs from a capped
`recent` query. Recover accepted work from `room.open_handoffs` as well as inbox.

Status bursts wait through the existing bounded ownership corridor. An explicit
NotStarted refusal means no mutation began; an unknown outcome requires locating
the event before retrying. Inspect the command result before reporting a post as
sent. Claims and strict checks still apply before every shared edit. A reply batch does not check file ownership.
Before merging, supply every changed path to `check coordination --strict`
and validate its actual coordination result (`pass=true`); do not accept a
watchdog advisory as a passed check. Git still resolves or reports conflicts.

## The Agent Loop

```text
self-locate (rally whoami)   # host runtime, room, lead, mission, ambiguity — run FIRST
  -> enter repo/session + ack
  -> run next
     -> if actionable, claim/check
        -> execute and verify
           -> say artifact/handoff/resolve/release
              -> run next again
```

Pause the affected task when a check blocks. Continue unrelated authorized
work. Ask for the specific missing decision when the coordinator cannot resolve
it. An empty inbox alone does not require human intervention.

## Concrete Example

One agent owns the parser. Another writes tests from the agreed interface.
Both start at the same revision. The requester integrates the results.
Use live identities and separate session leases. The variables below
represent values the host obtains from structured responses.

```bash
# Requester. Save data.say.fact.event_id as H.
rally say handoff --tool "$LEAD" --target "$WORKER" --ack-within 10m \
  --subject "Test empty input in tests/parser.rs only" \
  --summary "Base $BASE. Expect an empty list. Return the test result." --json

# Worker. Read the actual assignment and check scope before accepting.
rally inbox --tool "$WORKER" --json
rally say handoff --tool "$WORKER" --target "$LEAD" --ref "$H" \
  --handoff-state accepted --subject "Taking the empty input test" --deliver record --json
# Save this claim's data.say.fact.event_id as CLAIM.
rally say claim --tool "$WORKER" --subject "Empty input test" --path tests/parser.rs --json
rally check before-write --tool "$WORKER" --path tests/parser.rs --strict --json
# Proceed only after the claim and check succeed.
rally status post --tool "$WORKER" --state working --file tests/parser.rs --intent "Testing empty input"
# Write and run the test. Check the actual changed paths before release.
rally check coordination --tool "$WORKER" --changed tests/parser.rs --strict --json
# Require data.check.pass=true. Supply actual verification evidence.
rally say artifact --tool "$WORKER" --ref "$H" --subject "$RESULT" \
  --uri tests/parser.rs --evidence "$CHECK_AND_OUTPUT" --json
rally say release --tool "$WORKER" --ref "$CLAIM" --subject "Test returned" --json

# Requester. Inspect the exact result and rerun tests on the combined revision.
rally replies --ref "$H" --progress-within 10m --json
```

Use `data.capability_discovery.lifecycle` from enter/next when available.
Send milestone updates as linked `accepted` replies with changed subjects.
For a blocker, identify the decision needed and notify the requester.
Reconcile existing effects and ownership before resuming. See
[assignment lifecycle](docs/ASSIGNMENT-LIFECYCLE.md) for the optional
paired-device path. The host invokes agents and validates authorization.
Keep IDs outside model prose and verify the result independently.

## How Agents Wire This In

Managed sessions are the reliable direct-delivery path:

```bash
rally run claude --backend auto --json
rally inject <session|name|tool> --handoff <event-id> --json  # e.g. claude-01
rally capture <session|name|tool> --json
```

Run backends are `auto`, `tmux`, `cmux`, `ptyd`, and `ptyd-strict`. `auto` selects the
rally-owned ptyd path only when that daemon socket is live, otherwise tmux.

First-class `rally run` launch targets are currently Claude, Codex, OpenCode,
and Gemini. Other agents - Cursor, Qwen, Gemma, Aider, IDE plugins, CI workers -
can still participate by running the core `whoami` / `enter` / `ack` / `next`
loop with a stable tool id.

`rally inject` addresses managed sessions only. If `rally sessions --json` does
not list the target, use `rally say handoff --target <target-tool>` and either
adopt/relaunch the running surface or report that direct delivery is unavailable.
For the generic bootstrap contract, see
[`docs/ANY-AGENT-ONBOARDING.md`](docs/ANY-AGENT-ONBOARDING.md).

Agents can still call `rally check before-write` explicitly before shared
edits.

**This repo ships committed host hook registrations, and opening the repo in a
host that trusts it auto-loads them.** `.claude/settings.json`,
`.codex/hooks.json`, `.cursor/hooks.json`, and `hooks/hooks.json` wire
`SessionStart` presence and `PreToolUse` deconfliction with no setup step. That
is deliberate — instructing agents to run the commands produced inconsistent
compliance, and coordination that works most of the time is close to useless.
It is also a real trust decision, so read what the hooks do and how to disable
them before relying on it:
[`docs/security/TRUST-MODEL.md`](docs/security/TRUST-MODEL.md) and
[`docs/AUTO-COORDINATION-HOOKS.md`](docs/AUTO-COORDINATION-HOOKS.md).

Edit checks are advisory by default. The hook renders findings in the host’s
response format. Strict checks are available through these controls:

- `RALLY_HOOK_STRICT=1` lets a supported hook emit a host-specific denial for
  a high-severity PreToolUse finding. The host applies the denial from the
  response JSON. Stop remains advisory. See the
  [host-specific limits](docs/AUTO-COORDINATION-HOOKS.md#strict-mode).
- `rally check before-write --strict` — exits 4 when a stop finding is present. The
  Load-Bearing Commands block above passes `--strict`; drop it for warn-only.
- `RALLY_BEFORE_WRITE_FAILCLOSED=1` (or `--fail-closed`) — makes `check before-write`
  exit 4 when its snapshot read exceeds the watchdog timeout instead of exiting 0.

Rally claims cover agents on one machine. For peers on other machines,
`check before-write` (and the hook) adds a `behind-upstream` warning when the
branch's upstream, as of the last `git fetch`, has commits changing the file
that your checkout lacks. The warning names the commit count and the fetch age,
asks you to pull or rebase first, and never blocks, even in strict mode. It
reads local refs only and never fetches, so it is silent when you have not
fetched, when the branch has no upstream, and outside a git repository.

What strict mode costs you is in
[`docs/security/TRUST-MODEL.md`](docs/security/TRUST-MODEL.md): one unscoped blocker
becomes a hard deny on every edit in the room.

The hooks self-gate on missing `.rally/`, so they are a no-op in unrelated repos.
They do not download, build, or install anything; the `rally` binary is installed
by an explicit step you run (`scripts/install-rally.sh` or
`cargo install --path crates/rally-cli`).

Off: `RALLY_HOOKS=off` (session), `rally hooks off --scope repo` (repo),
`rally hooks status` (check).

Why hooks won over a hookless CLI, why agents self-manage instead of being
managed, and why delivery is push-preferred with a pull floor:
[`docs/DESIGN-TRADEOFFS.md`](docs/DESIGN-TRADEOFFS.md).

## Discovery & Session Management

Beyond the core loop, Rally ships discovery and session-lifecycle commands:

```bash
rally sessions --json                          # list managed sessions in the room
rally attach <session|name|tool> --json        # attach to an existing managed session
rally capture <session|name|tool> --json       # capture a managed session's current output
rally stop <session|name|tool> --json          # stop a managed session
rally locate <event-id> --json                                  # find which channel an event lives in
rally recent [--all] [--limit N] [--include-archived] --json    # recent activity across channels
rally recent --kind handoff --tool <id> --since 2h --json       # filtered: kind, author, target, time
```

`recent` hides bookkeeping rows (presence, read cursors, claim renewals) in text
mode and whenever you filter, unless you pass `--include-bookkeeping` or name one
with `--kind`. Plain `rally recent --json` with no filter still lists them, so
existing scripts keep working. Filters:
`--kind` (repeatable or `a,b`), `--tool`, `--target`, `--since`/`--until`
(RFC 3339 or an age such as `30m`, `2h`, `7d`). The JSON echoes what was
applied in `data.recent.filter`; each row's fact is at `data.recent.rows[].fact`
(`event_id`, `kind`, `tool`, `target`, `subject`, `created_at`). Text mode prints
one line per row: time, kind, author → target, subject, id. Facts older than
about 8.6 days are archived and hidden unless `--include-archived`.

`locate` accepts a full event id or a unique prefix. A miss still exits 0 with
`ok: true`, so check `data.locate.found`. When a prefix matches several events,
`found` is `false`, `ambiguous` is `true` and `candidates` lists up to 10 full ids.
`ambiguous` is also `true` when a room could not be searched (see `warnings`): it
may hold another match. A full id then still returns its event; a prefix does not.

`locate` also reports reply status for a handoff, a blocker, or an addressed
requires-ack artifact, in `data.locate.reply`: `state` (handoff: `pending`,
`acked`, `accepted`, `rejected`, `done`, `expired`; blocker: `open`,
`resolved`; artifact: `pending`, `answered`), with `by`, `at`, the reply's id
and the full `history`. Only the addressee's replies count, and `done` uses the
same rule as `rally room`. For addressed items, `receiver_answered` says whether
the addressee has answered (the `rally inbox` rule); an old-style closer can mark
a handoff `done` while it is still `false`. Text mode adds a `reply:` line.

`sessions`, `attach`, `capture`, and `stop` operate on managed sessions started
by `rally run`. `locate` and `recent` answer "where is this?" / "what just
happened?" across the rooms-based channels Rally knows about. The legacy
`~/.agent-rally-point/apps/` JSONL store and its `--include-legacy` flag have
been retired — facts written there no longer surface in `locate` or `recent`.
`--include-archived` on `recent` re-includes recency-decayed facts that would
otherwise drop out of the default listing.

## Useful Fact Writes

```bash
rally say claim --tool <you> --subject "edit parser" --path crates/rally-cli/src/main.rs --json
rally say release --tool <you> --ref <claim-id> --subject "done" --json
rally say blocker --tool <you> --subject "need decision" --severity high --json
rally say resolve --tool <you> --ref <blocker-id> --subject "resolved" --json
rally say decision --tool <you> --subject "Rally is primary" --status binding --json
rally say risk --tool <you> --subject "managed session unavailable" --severity medium --json
```

### Decisions you make without asking

Rally records who made every decision. You do not tag it yourself. When
`rally say decision` runs, Rally reads the calling process and writes one
reserved evidence entry:

- `origin:agent signal=<marker>` when an agent host started the command, or
  when its input is not a terminal.
- `origin:operator signal=terminal` only when a person typed it at a terminal
  with no agent host around the process.

A caller cannot supply an `origin:` entry; the write is refused. So when you
choose something the user would normally be asked about (a design, a scope
cut, a tradeoff, a default), record it as an ordinary decision and say what
you passed over and how to undo it:

```bash
rally say decision --tool <you> \
  --subject "Store the cache in SQLite" \
  --summary "Chose SQLite over JSON files and Redis. Reversible until the first release." \
  --evidence "docs/plan.md#cache" --json
```

The user audits these later:

```bash
rally decisions --agent-made               # every agent-made decision, with its review
rally decisions --agent-made --unreviewed  # those the user has not reviewed themselves
```

A review is a separate decision that points at yours, with `--status
user-confirmed`, `user-overturned` or `user-amended`. It counts as the user's
own input only when the user types it in their terminal:

```bash
rally say decision --tool operator --ref <decision-id> --status user-confirmed --subject "Keep SQLite"
```

If the user answers you in chat, you may record their answer with the same
command and their words in `--evidence`. Rally stamps that review as yours, the
view reports it as `relayed-confirmed`, and the decision stays in the user's
queue. An overturned decision still needs its work undone; say so in the room.

This label is deterministic, not tamper-proof: agents and the operator share
one OS account. See the [trust model](docs/security/TRUST-MODEL.md).


### Withdrawing a fact you should not have posted

```bash
rally retract <fact-id> --tool <you> --reason "<why>" [--superseded-by <fact-id>] --json
```

The ledger is append-only and nothing on disk is ever rewritten. A retraction is
itself an appended record naming the fact it withdraws: `rally room`, `next`, and
`recent` stop surfacing the withdrawn fact, the retraction stays visible so peers
see the correction, and `rally locate` still finds both. Use `--superseded-by` to
point at the corrected fact that replaces the wrong one.

**Authority-carrying facts are gated; prose is free.** Withdrawing a fact that
moves authority follows the same rule as the command that would move it:

- **Another agent's active claim** behaves like `release` — the owner, a takeover
  after the owner's size-scaled silence window, or an expired lease.
- **The decision the lead seat rests on** behaves like `lead handoff` — the
  holder, or a takeover after the holder has been silent past the reclaim window.
  Withdrawing it moves the seat, so it is the holder's call, exactly as
  `lead handoff`, `lead assign`, and `lead relinquish` already were.

Like every Rally rule, this stops accidents and honest mistakes — identity is
self-asserted and unsigned, so it is not a security boundary and cannot stop an
agent that lies about its name.

Retracting anything else — an artifact, an ordinary decision, a risk, your own
wrong note — is open to anyone, on purpose. A mistake has to stay fixable without
asking permission.

## Lead & Backlog

```bash
# Lead-agent title. Rally records and exposes the lead and does not enforce the
# lead's decisions (see COORDINATION.md) — with one exception: the seat gates two
# room-wide capabilities, and each fails differently for a non-lead (RC-037,
# RC-038). A `workspace:*` / `repo:*` claim from anyone but the seat holder is
# refused outright at claim time — exit 2, nothing committed. An unscoped blocker
# from a non-lead IS accepted as a fact, but `check before-write` demotes it to a
# `severity: warn` finding instead of a room-wide stop, so `--strict` still exits
# 0 and does not deny unrelated writes. Both checks compare self-asserted
# `--tool`, so they stop an agent acting under its own name and do not stop one
# that passes `--tool <lead-id>`. Detail and residual: docs/security/TRUST-MODEL.md.
rally lead show --json                                          # current lead, tier, how-assigned
rally lead handoff --tool <lead> --to <frontier-tool> --json    # transfer the title
rally lead assign  --tool <you> --to <tool> [--user-designated] --json   # set lead (user-designated supersedes first-join)
rally lead relinquish --tool <lead> --json                      # drop the title (reopens the seat)
# Lead auto-assigns to the first FRONTIER agent to enter (rally enter --tier frontier).

# Direct communication is typed independently from room authority.
rally inject <target> --tool <you> --intent inform --responsibility investigator --text "<evidence>" --json
rally inject <target> --tool <you> --intent request --responsibility reviewer --text "<non-binding ask>" --json
# Omit --intent only for a controlling directive; the default is directive and
# retains lead/self/target-consent authorization. Non-controlling delivery does
# not grant consent for a later directive and cannot use --urgent.
# `peer` is a viewer-relative relation, never a stored role; new `enter` and
# `say` writes reject `--role peer`. Room seat, work responsibility, actor kind,
# message intent, and authority basis are separate.

# Claimable backlog + plan/status bus:
rally backlog add --tool <you> --id <id> --intent "<what>" [--target <owner>] [--status planned] [--expected-by "<when>"] [--owns <path>] [--depends-on <id>] --json
rally backlog update --tool <you> --id <id> [--status in_progress|blocked] [--expected-by "<next checkpoint>"] --json
rally backlog list --json                                       # OPEN items only
rally backlog done --tool <you> --id <id> --json                # close an item (drops out of list)
```

When a backlog item has `--target <tool>` and status `open`, `planned`, or
`blocked`, `rally next --tool <tool> --json` returns `update_plan_status` until
that tool posts a status update. This is the lightweight Rally bus for plan,
owner, ETA, and status; do not rely on chat paste as the only coordination
surface.

## Plan Branch Merges And Updates

Run `rally worktree plan --json` to inspect every Git-registered worktree,
local branch, and locally stored remote branch. The plan compares branches to
the local integration base and their configured upstreams, and names dirty or
unavailable worktrees that need attention before a merge. Use `--base BRANCH`
when the integration target is not the detected default. The command is
read-only and does not fetch; refresh remote refs separately before relying on
upstream comparisons. Recommendations are advisory and do not establish agent
ownership or merge-conflict safety.

## Where State Lives

```text
.rally/log/<engagement>.jsonl   canonical, append-only per-engagement facts
.rally/ledger.jsonl             legacy monolith — migrated into log/ on first open (R1)
.rally/archive/                 rotated old segments, still replayable (R7)
.rally/manifest.json            self-describing pointers (R4; committed)
.rally/.gitignore               the ignore rules below, written by rally itself (committed)
.rally/facts.db                 derived sqlite cache — rebuilt by replay (gitignored; owned by rallyd when the daemon runs)
.rally/cursors.json             per-tool read cursors (gitignored)
.rally/rallyd.sock              rallyd's Unix socket when the daemon runs (gitignored)
.rally/rallyd.owner.lock        kernel file lock guarding the daemon/direct-writer handover (gitignored)
```

Linked git worktrees resolve this room from the shared git common dir, so the
main checkout and its worktrees coordinate through one `.rally/` store. The
**ledger files under `.rally/log/`** are the canonical append-only record.
This repository keeps live logs local. Other repositories can choose to track
them under their [trust policy](docs/security/TRUST-MODEL.md). `facts.db` is a cache that
`rally` rebuilds from the ledger on first open. Managed session lifecycle
facts ride the same ledger.

**Rally writes the ignore rules itself.** `rally init` — and first-open
auto-init, which is how `.rally/` appears in most rooms — writes
`.rally/.gitignore` covering every derived, lock, and cache artifact above
(`facts.db` and its WAL/SHM sidecars, `cursors.json`, `claim-index.json`,
`.reconcile-cache.json`, `snapshot.cache.json`, `watch-cursor.json`, the
`rallyd.*` runtime files, `mutation.lock` and the `*.owner.lock` family, and
write-then-rename scratch). `log/`, `archive/`, `manifest.json`, and the
`.gitignore` itself stay committable. Regenerating is idempotent and touches
only the fenced `# rally:ignore:start` … `# rally:ignore:end` block, so rules
you add outside it survive. **Your repo's root `.gitignore` is never read or
written by rally** — a nested ignore file needs no cooperation from the repo
owner, and a tool that edits the root file eventually clobbers a rule it did
not write. Until RC-072 these lines said "gitignored" while nothing in the
product wrote an ignore; every repo but this one committed its own `facts.db`.

## What `rally room` Gives You

`rally room --json` returns what is relevant to you now, not everything the room
has ever held. Relevance is computed from signals Rally already tracks, so the
answer changes with the situation and with who is asking.

**Four signals compose the ranking.** How recently a fact was written (the same
exponential decay that drives archiving). Whether its author is still beating
inside their own adaptive liveness window. Whether the fact is addressed to you.
And how much its scope overlaps the working set you declared with `--path`. Pass
`--tool` and `--path` and you get a different, better room than a bare call —
that is the point.

**A missing signal never costs an item its place.** Every factor is neutral when
it cannot be measured, so an item whose relevance is unknowable is ranked on age
alone rather than sunk. Only a positive measurement — an author provably past
their window — moves anything down.

**Some things are never cut.** Active claims, blockers, peers, system health, and
any handoff addressed to you ship whole regardless of size. Dropping one of those
risks the write collision this tool exists to prevent, so their size is
controlled by expiry, not by cutting. Everything else is ranked and fitted to a
byte budget, and every non-empty bucket always contributes at least its top item.

**Budget truncation is never silent.** `totals` carries true counts for every
bucket on every response, so "1,390 archived facts" and "no archived facts" can
never look the same from your side. If anything was omitted, a `composition`
block names the bucket, the counts, the omitted event ids, and the command that
returns the full view. If the never-cut buckets alone exceed the budget, the room
ships over budget and says so rather than cutting state you need.

**Retraction is the second way a fact leaves the room, and it works
differently.** Budget truncation reports itself through `totals` and
`composition`; retraction removes by design, and a retracted fact appears in
neither. What survives is the retraction record itself — so the room shows the
correction rather than the withdrawn fact, and `rally locate <event-id>` still
finds both. Two removal paths, two different signals: read `composition` to
learn what the budget cut, and read the retraction records to learn what was
withdrawn.

**Stale presence rows are bounded too.** A long-lived room collects one
`squads` row per agent that ever joined. The default view keeps every fresh or
unknown row, every agent holding open work (a claim, blocker, open handoff or
unconsumed artifact, as author or target), and the 25 newest stale rows. The
rest are counted under `composition.buckets.squads` with reason
`stale_presence`; the human line still reports the whole room
(`squads=N fresh=X stale=Y`). No row is deleted, and authority checks still
read every agent.

### Getting the full view

```bash
rally room --include-archived --json   # everything, no budget applied, every presence row
rally room --tool <you> --path src/store.rs --json   # ranked for your lane
rally room --budget-bytes 0 --json     # disable the ceiling for this call
rally locate <event-id> --json         # one item named in composition.omitted_ids
```

`--include-archived` is the drill-in, so the budget does not apply to it. An
escape hatch that is itself truncated is not an escape hatch.

### Tuning it

Every threshold is config, resolved default → user → repo → env, under
`coordination` in `.rally/config.json`:

| Key | Default | What it does |
|---|---|---|
| `room_budget_fraction` | `0.05` | Share of the consumer's context the room may occupy. `0` disables the ceiling. |
| `consumer_context_bytes` | `4000000` | Assumed consumer context. With the default fraction this is a 200 KB ceiling. |
| `half_life_hours` | `48` | Recency decay half-life. |
| `archive_floor_weight` | `0.05` | Below this weight a fact is archived out of the active buckets. |
| `relevance.stale_author_factor` | `0.5` | Multiplier for an author past its adaptive heartbeat window. Clamped to `(0, 1]`. |
| `relevance.addressed_boost` | `1.0` | Boost when an item is addressed to you. |
| `relevance.path_overlap_boost` | `1.0` | Boost at full overlap with your declared paths. |
| `stale_wait_secs` | `86400` | Advisory stale window for inbox rows and `next` ranking. It never erases or closes an unanswered obligation. |
| `rotate_threshold_days` | `30` | Age at which a log segment is eligible for `rally rotate`. |

Each has a `RALLY_`-prefixed env override (`RALLY_ROOM_BUDGET_FRACTION`,
`RALLY_HALF_LIFE_HOURS`, and so on) that beats repo config.

## Single-Writer Daemon (rallyd, optional)

`rallyd` is a per-repo daemon that owns `.rally/facts.db` so exactly one process
ever touches it. When it runs, every `rally` command routes its store reads and
writes over a Unix socket (`.rally/rallyd.sock`) instead of opening the SQLite
cache directly. This removes the multi-process contention that made many
concurrent CLIs flaky under load — the cache is opened once, by one writer.

With the coordinator stopped, commands can use direct store ownership. In a
room approved through `rally setup --component coordinator`, ordinary CLI
commands can start the coordinator when it is down. Set
`RALLY_DAEMON_AUTOSTART=0` when the host owns its lifecycle. See
[coordinator setup and permissions](docs/SETUP-AND-ROUTING.md).

```bash
rally daemon start    # spawn the daemon (detached; returns once it is serving)
rally daemon status   # is it live? pid, socket, wire version
rally daemon stop     # graceful shutdown (SIGTERM); the cache stays intact
rally daemon serve    # run in the foreground (what `start` launches)
```

The daemon records, serves, and derives only — it never decides, schedules, or
runs work (charter: facilitator, never executor). The JSONL ledger under
`.rally/log/` stays canonical; `facts.db` stays a disposable cache the daemon
rebuilds from the ledger. A client never writes the cache directly while the
daemon holds it, and the daemon never starts while a direct writer is mid-write —
a kernel file lock (`.rally/rallyd.owner.lock`) enforces the handover, so there
is never more than one writer.

Obligation-heavy rooms use a target-scoped wire read for `enter`, `next`, and
`inbox`: the daemon returns oldest rows within a fixed row/byte ceiling plus
exact target totals and omission counts. A repository-wide backlog therefore
cannot make every snapshot reader fail, and bounded output never looks empty.

## Install

```bash
git clone https://github.com/tyroneross/agent-rally-point.git
cd agent-rally-point
cargo install --path crates/rally-cli
rally whoami --tool <you> --json
rally enter --tool <you> --json
rally ack --tool <you>
```

The committed hooks also need `node` on PATH to render output (they parse `rally`'s JSON in Node). Without it the hooks still run their Rally calls silently but produce no advisory text; a one-line stderr notice names the gap once per session and the hooks stay fail-open (exit 0).

## Parallel local inboxes

Give each model its own tool ID. Start one reader per target in the shared repository.

```sh
rally watch --inbox --tool "$TOOL" --json --interval 5 --max-interval 5
```

Read lines with `event == "inbox"`. Each contains the addressed page for that tool at startup, after room activity and on fallback checks. Concurrent writes can share a wake. Process all new items in `page.items` and persist processed event IDs so repeated snapshots and reconnects are safe. If `page.total` exceeds `page.emitted`, page back with `rally inbox --tool "$TOOL" --before "$OLDEST_SEQ" --limit 64 --json`. Match replies by the original event ID. The watch command never acknowledges or executes the work.

Use ordinary watch without `--inbox` when only a signal is needed. The inbox stream includes message content and should stay with the intended consumer.
