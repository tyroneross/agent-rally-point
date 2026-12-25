<!--
SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
SPDX-License-Identifier: Apache-2.0
-->

# Rally Command Semantics

This table is the agent-facing contract for whether a command changes durable
coordination state, local caches, or managed runtime state. It exists so audit
and review agents can choose commands deliberately instead of assuming every
JSON command is read-only.

Definitions:

- **Ledger write:** appends or rotates canonical `.rally/log/**` or legacy
  replay state.
- **Cache write:** may create, rebuild, or update derived local files such as
  `.rally/facts.db`, `.rally/cursors.json`, or room discovery hints.
- **Runtime write:** starts, injects into, adopts, attaches to, captures from,
  stops, or otherwise touches a managed terminal/backend surface.
- **Audit-safe:** safe for review use when small derived cache writes are
  acceptable. It does not mean "no filesystem writes."

## Primary Loop

| Command | Ledger write | Cache write | Runtime write | Audit-safe | Notes |
|---|---:|---:|---:|---:|---|
| `rally whoami` | no | yes | no | yes | Self-locates the caller's Rally id and its source, repo, host runtime, lead, mission, and build id; may open/rebuild the room cache. |
| `rally enter` | yes | yes | no | no | Records presence, lead context, build-id drift, duplicate tool risks, and read cursor advancement. Attention is capped at 128 rows and reports total/emitted/omitted counts. |
| `rally ack` | yes | yes | no | no | Records that the tool ingested current rules, guardrails, lead, and mission. |
| `rally next` | yes | yes | no | no | Projects actionable work and records wake/read state for the calling tool. |
| `rally next --audit` | no | no | no | no | Projects the same actionable work without presence, wake, or read-checkpoint facts; derived caches may still rebuild. |
| `rally room` | no | yes | no | yes | Projects current room state from the ledger; use for ownership/blocker inspection. `--actionable` removes stale roster and closed artifact inventory from this output only, while retaining current system-health alerts. The canonical ledger, default room view, and `locate` history remain unchanged. |
| `rally check before-write` | no | yes | no | yes | Evaluates claim/decision/risk state; hooks may pair it with a separate claim write. |
| `rally check before-complete` | no | yes | no | yes | Reports only claims owned by the exact `--tool` plus current session; a sibling session sharing the tool label is not the owner. Manual CLI workflows must export one stable `RALLY_SESSION_ID` before claiming. The check rejects an invocation whose only identity is its short-lived Rally process, so an unpinned lifecycle cannot silently pass with a stranded claim. |
| `rally check liveness` | optional | yes | no | conditional | Advisory mode may scan all conflicted squads or filter one exact `--tool`. `--enforce` requires both `--tool <exact-target>` and `--actor <release-author>` and can release only that selected target's takeover-eligible claims. |
| `rally session ensure` | yes | yes | no | no | Mints or reuses one parent-exported lease. Repeatable `--resource` scopes are acquired exclusively before presence is recorded, so an outer adapter can refuse a harness launch on conflict. Reports identity, visibility, blocking, atomic-claim, lifecycle-close, and delivery guarantees independently as `enforced`, `advisory`, or `unmanaged`. Adapter flags are attestations, not capability discovery. |
| `rally session close` | yes | yes | no | no | Requires `--session-id` or parent `RALLY_SESSION_ID` plus the parent-exported one-time `RALLY_SESSION_CLOSE_TOKEN`; never guesses authority from the short-lived CLI process. Appends one terminal generation-1 `session` transition with `protocol:session_state=closed` (and still reads legacy `session.closed` rows), releases only claims whose tool and authoring session both exactly match across engagements, and rejects every later fact from that exact identity. |
| `rally session current` | no | yes | no | yes | Returns at most 128 unclosed registered leases, exact freshness counts, omission counts, and the effective adaptive `window_secs`. Stale/unknown leases remain explicit; this view never closes them or changes claim authority. |
| `rally session history` | no | yes | no | yes | Returns the newest explicit active/closed lease transitions with a caller-bounded limit of 1–100. Canonical history remains in `.rally/log/**`. |
| `rally say <kind>` | yes | yes | no | no | Appends durable coordination facts: claim, release, blocker, resolve, decision, artifact, handoff, risk, lesson, standby, wake, backlog-item, mission. |

`rally run --resource <typed-scope>` performs the same exclusive admission
before its runtime write. A conflict may append a stopped reservation record,
but it never starts the child harness. Admission does not choose, schedule,
redirect, or retry a host process.

### Referenced handoff targeting

`rally say handoff --ref <event-id>` uses a fail-closed target contract before
it appends presence or the handoff:

- A referenced artifact or request targets its exact author tool and
  `from_session_id`. Omit `--target`; an explicit different target is rejected.
  Exact unmanaged CLI/terminal identities remain addressable because no runtime
  registry can probe them. A managed identity must resolve to exactly one live
  runtime; stale or unknown managed liveness fails closed.
- A handoff reply must be authored by the exact tool and session bound as the
  original receiver. It targets the original author automatically and must pass
  `--handoff-state acked`, `accepted`, or `rejected`. Delivery,
  receiver-authored ACK, acceptance, rework, and resolution remain separate
  facts; a successful pane or daemon write is not semantic ACK.
  Rework is recorded as `handoff.rejected` with the change evidence, followed
  by a new `handoff.requested`; Rally does not infer it from subject prose.
- An intentional review or reroute of an artifact/request must pass
  `--target-policy third-party` and
  `--target <exact-session-id>`. A tool or name alias is accepted only when it
  resolves to one live managed session. Zero, multiple, stale, and unknown matches
  fail before append with a stable `handoff_target_*` error prefix and a
  corrective `rally sessions --json` command.
  This compatibility policy cannot reply to an existing handoff; only its exact
  bound receiver can do so. A reroute cites the original artifact/request in a
  new handoff.
  A legacy directive with no `protocol:to_session_id` is bound by its first
  status reply (`--ref <directive> --handoff-state acked|accepted|rejected`):
  that reply's tool and session become the receiver, only the directive's
  named `--target` tool may make it, and the author cannot answer its own.

Fact v1 persists the routing bridge in Rally-owned evidence keys:
`protocol:bridge_version=fact-v1`, `protocol:event_kind`,
`protocol:target_policy`, `protocol:to_session_id`,
`protocol:ref_event_id`, `protocol:causation_id`,
`protocol:correlation_id`, `protocol:handoff_id`, and
`protocol:idempotency_key`. Caller-supplied `protocol:*` evidence and duplicate
keys are rejected. The storage boundary requires every key on each new
referenced handoff. Existing markerless facts still replay unchanged.

Retries use a logical operation id derived from the complete semantic request,
including the author session, target session, state/subject, payload, evidence,
and causal identifiers. `--idempotency-key <key>` may supply that operation id.
The same key with the same semantic payload returns the first canonical fact;
the same key with any different semantic field fails with
`handoff_idempotency_conflict`. Distinct ACK, accept, reject, or rework facts
therefore receive distinct operation identities.

## Managed Sessions

| Command | Ledger write | Cache write | Runtime write | Audit-safe | Notes |
|---|---:|---:|---:|---:|---|
| `rally run` | yes | yes | yes | no | Starts Claude/Codex/OpenCode/Gemini in a managed worktree or shared checkout. Backends: `auto`, `tmux`, `cmux`, `ptyd`, `ptyd-strict`; the strict daemon mode reaps and fails instead of changing to a mux backend. |
| `rally sessions` | no | yes | optional | yes | Lists managed sessions; `--reap` tombstones stale sessions and is not audit-safe. |
| `rally inject` | yes | yes | yes | no | Writes a directive and may deliver through ptyd/tmux/cmux; `--handoff` waits for target-authored evidence. |
| `rally attach` | no | yes | yes | no | Attaches to a managed runtime surface when supported by that backend. |
| `rally capture` | no | yes | yes | no | Reads managed session output through the backend. Treat as runtime-touching even though it does not mutate the ledger. |
| `rally stop` | yes | yes | yes | no | Stops/tombstones a managed session and releases its claims. When the target cannot be verified and is not confirmed gone, only the registration closes and the claims stay. |
| `rally adopt` | yes | yes | yes | no | Registers an already-running tmux/cmux target as managed. |

## Inspection And Maintenance

| Command | Ledger write | Cache write | Runtime write | Audit-safe | Notes |
|---|---:|---:|---:|---:|---|
| `rally recent` | no | yes | no | yes | Reads recent room facts; `--all` remains scoped by global-index settings. |
| `rally locate` | no | yes | no | yes | Locates an event id, or a unique prefix of one, in known room segments. A miss exits 0: check `data.locate.found`. `ambiguous` means that several different events match, or that a room could not be searched (see `warnings`); `candidates` lists the matching ids. |
| `rally inbox` | no | yes | no | yes | Open obligations addressed to the tool: targeted handoffs and targeted `requires_ack` artifacts. Cleared only by a receiver-authored ack (`say receipt`/`resolve`/`artifact` referencing the item). Unaffected by age, read cursor, recency decay, or reaper expiry — a reaper-expired handoff leaves `open_handoffs` but stays here, annotated `stale`. `--limit` caps rendered rows only; `count` is exact. |
| `rally status --global` | no | yes | no | yes | Workspace-scoped overview of indexed rooms; does not write facts. |
| `rally hooks status` | no | no | no | yes | Shows effective settings and their sources. Explicit user off prevents repository or environment reactivation. Prompt and room detail use session, repo, user, then default precedence. |
| `rally hooks on/off` | no | no | no | no | Writes `.rally/config.json` or `~/.config/rally/config.json`; hook runtime reads it before room work. |
| `rally hooks reset` | no | no | no | no | Clears enabled, prompt and room detail at the selected scope. Other keys survive. Reset may re-enable installed hooks. |
| `rally hooks prompt` | no | no | no | no | Writes startup prompt mode (`once`, `always`, `off`) for repo or user scope. |
| `rally hooks room-detail` | no | no | no | no | Writes room-detail level (`brief`, `verbose`) for repo or user scope; default `brief`, one-session override via `RALLY_HOOK_ROOM_DETAIL`. |
| `rally board` | no | yes | no | yes | Projects in-flight claims and backlog from facts. |
| `rally dag` | no | yes | no | yes | Read-only causation view for a run id. |
| `rally wake-due` | no | yes | no | yes | Read-only standby projection; emits suggested commands, never executes them. |
| `rally mission` | no | yes | no | yes | GET is read-oriented; `--set`, `--may`, and `--must-check` append mission facts. |
| `rally backlog list` | no | yes | no | yes | Listing is read-oriented; `add` and `done` append facts. |
| `rally check-ci` | no | yes | no | yes | Read-only CI health gate; strict mode changes exit code, not ledger state. |
| `rally doctor` | no | yes | no | yes | Dry inspection by default; `--apply` rewrites the discovery index and is not audit-safe. `--binary-skew` is read-only and never exits non-zero on skew. `--schema-floor` reports the room's recorded event-kind generation; with `--apply` it raises that floor to the running binary's generation, so run it only once every binary participating in the room reads that generation. |
| `rally enter` | yes | yes | no | no | Stale-state reaping is off by default — an audit found it closed a live agent's claim and widened RC-044. Opt in via `coordination.auto_reap_interval_secs` (config) or `RALLY_AUTO_REAP_INTERVAL_SECS` (env); supported cleanup is `rally doctor --reap-stale --apply`. |
| `rally retrospective` | no | yes | no | yes | Writes the requested retrospective output file, not ledger facts. |
| `rally rotate` | yes | yes | no | no | Moves old segments into archive unless `--dry-run` is used. |
| `rally migrate-legacy` | yes | yes | no | no | Replays legacy room data into repo-local ledger segments. |
| `rally init` | yes | yes | no | no | Creates/refreshes manifest and doc pointer blocks. |
| `rally version` | no | no | no | yes | Pure process metadata. |
| `rally watch` | no | yes | optional | conditional | `--once`/projection-only use is audit-friendly; `--on-activity` executes an external command. |
| `rally route-findings` | yes | yes | no | no | Converts verified findings into risks or handoffs. |
| `rally worktree gc` | optional | yes | yes | no | Dry-run is inspection; apply removes worktrees/branches after its safety checks. |
| `rally worktree plan` | no | no | no | yes | Reads Git's registered worktrees, local branches, and locally stored remote refs; never fetches, merges, updates, or writes a Rally fact. |
| `rally worktree closeout` | no | no | no | yes | Joins Git worktree state to exact managed-session ownership; its disposition is advisory. Missing ownership evidence stays unknown. |

### Manual stale-claim reaping

`rally doctor --reap-stale` previews cleanup; add `--apply` to close eligible
claims. Full mode accepts owner staleness, expired leases, and
`no-lease-over-age`: an absent or unparseable effective `lease_expires_at` and
parseable `created_at` older than `RALLY_CLAIM_NO_LEASE_MAX_AGE_DAYS` days.
An unparseable lease intentionally counts as no lease for this manual age rule;
it does not establish lease expiry and cannot authorize LeaseOnly cleanup.
Age counts from claim creation, not owner activity. In a manual reap, any owner
not observed Live loses a claim that qualifies for this age reason, even if
its owner has recent activity.
The default is 14 days; `0` or an invalid value disables this age reason.
The dry-run report includes `reason: "no-lease-over-age"` and `age_days`.
An unparseable creation time never qualifies for this reason. Observed Live
owners still veto cleanup, and the existing budgets and caps still apply.
Before appending an age-based close, the store rechecks eligibility and the
observed-Live veto under its write lock. The close carries
`reaper:max_age_days=<N>`; the locked check requires age greater than both the
stamped threshold and current policy. Missing or invalid stamps are refused.
A claim released, renewed, or otherwise made ineligible after staging is skipped and counted as preserved.
The automatic `rally enter` LeaseOnly path never uses this age reason.

### Worktree merge/update plan

`rally worktree plan --json` reports every registered worktree, local branch,
and locally stored remote branch. `--base BRANCH` selects a local integration
branch. Without it, Rally uses a matching local branch for `origin/HEAD`, then
`main`, `master`, or `trunk`; it fails if none exists. Rows are sorted by ref
name or path and contain no wall-clock field, so an unchanged Git state produces
the same plan. The command uses `GIT_OPTIONAL_LOCKS=0`, disables fsmonitor, and
does not fetch.

Each local branch includes its relation to the base, ahead/behind counts, an
upstream relation and kind (local or remote tracking) when a configured upstream
ref still exists, and suggested base and upstream actions. Checked-out worktrees
include clean, dirty, unavailable, and
unknown status; detached worktrees appear separately. Worktree locks remain
visible as inventory and do not block Git merges. A dirty or unavailable
source worktree blocks a base-relative update recommendation. A dirty or
unavailable base worktree blocks a base-relative merge recommendation.
`unique_patch_commits` is advisory:
zero can indicate equivalent patches, but merge commits may still carry
important topology or conflict choices. Recommendations do not attest to live
agent ownership or predict merge conflicts. Verify both before executing a
merge or removing a worktree.

`rally worktree closeout --json` adds the versioned
`agent-rally.command.worktree-closeout.v1` projection described in
[WORKTREE-CLOSEOUT.md](WORKTREE-CLOSEOUT.md). It does not change `worktree plan`
v1 or authorize cleanup. Its ownership join requires a canonical path and
the exact managed-session record; branch names and tool labels alone cannot
prove ownership. A repo without an existing Rally room is reported as
`unavailable` and is not initialized by this read.

## Simplification Direction

Do not simplify Rally by deleting established commands first. Agents already
depend on the command names and JSON envelopes.

Simplify in this order:

1. Keep the command names stable and group them in docs by user intent.
2. Move each command implementation out of `crates/rally-cli/src/lib.rs` into a
   command module with one owner and focused tests.
3. Add a true no-write audit mode after the command semantics are executable
   enough to enforce, not just documented.
4. Only then consider aliases or deprecations, with compatibility warnings and
   envelope-contract tests.

## Recover one claim left by an exited CLI process

Run `rally doctor --orphan-claim <claim-id> --json` to preview recovery, then add `--apply` to append one `claim.expired` fact. This command targets only that exact active claim and does not reap other claims, sessions, or the lead. The ledger retains the original claim and its author.

Recovery accepts only an explicit `sess:proc:<local-host>:<positive-pid>#live` owner whose process probe returns `ESRCH`. Live or reused PIDs, foreign hosts, parent/managed sessions, malformed identities, and permission errors are refused. The store repeats the process check under its mutation lock, so a preview is not authority for a later write. Ordinary release and retraction rules remain unchanged.

Avoid stranding another claim: establish the parent lease with `rally session ensure` before issuing child CLI commands, and reuse its exported environment. In a Codex shell that already provides `CODEX_SESSION_ID`, a manual sequence can consistently export `RALLY_SESSION_ID="$CODEX_SESSION_ID"`; never substitute an old process identity to release it.
