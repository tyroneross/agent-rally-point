<!-- SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr | SPDX-License-Identifier: Apache-2.0 -->
# Handoffs & Launching Managed Agents

Practical guide for handing a build off to a fresh agent session and launching
managed agents into a Rally room. Distilled from a live run (2026-05-31 Easy
Terminal redesign).

See the [assignment lifecycle](ASSIGNMENT-LIFECYCLE.md) for same-file proposals and the optional cross-device adapter.

Before launching another worker, identify the independent contribution and its integration owner. Reuse an existing eligible session when possible. Track the original handoff through verification, including any manual relay or recovery needed.

## TL;DR

```bash
cd <repo>                                   # rally is repo-local — cwd must be the repo
rally run codex --name <label> --task "<bounded prompt>"  # exits when done
rally run <claude|codex|opencode|gemini|agy> --name <label>   # persistent TUI
rally inject <session> --text "<prompt>"    # deliver and submit the first instruction
rally capture <session> --lines 30          # snapshot what it's doing
rally attach <session>                      # watch live  ·  rally stop <session> to halt
```

## Keep an assignment in its project

Register a trusted, initialized Git room once from the repository or a linked worktree. Give it a distinct name even if several checkouts end in `repo/`.

```sh
rally projects --register planner
rally projects --json
```

From any folder on that machine, put the project **before** the command. This pins both the request and the reply to the project you chose, even if the recipient is active in another room. Without a project selection, the existing room and pane routing rules still apply.

```sh
rally --project planner say handoff --tool "$SENDER" --target "$RECIPIENT" --subject "Check planner ink" --deliver record --json
rally inbox --global --tool "$RECIPIENT" --json
rally --project planner inbox --tool "$RECIPIENT" --json
rally --project planner replies --ref "$ID" --json
```

Use the returned event ID as `ID`. The example records a handoff for the agent to pick up. Omit `--deliver record` to attempt an authorized live wake in the selected room. A recipient working elsewhere can see a reference in the global inbox. Verify the project, sender, scope and current revision before accepting. Change to the intended worktree before editing. A room selection grants no edit rights and does not change the parent shell's directory.

`rally projects` lists registered rooms, agent freshness and managed session records. Check current reachability with `rally --project planner routes --json`. A recorded session may already have ended. The directory is local to one OS account on one machine. For an SSH-connected Mac, run the command on the Mac owning the room, for example `ssh mac-studio '~/.local/bin/rally inbox --global --tool codex:review --json'`. Both hosts need a compatible binary. The separate paired delivery service below imports messages into peer rooms. Project-pinned sends skip that relay.

The directory at `~/.agent-rally-point/rooms/v1/projects.json` stores names, canonical roots and IDs only. Each room keeps its ID in `.rally/project-id`. Never copy that file into an independent clone. If a room moves, verify it, run `rally projects --forget planner`, then register the moved checkout again. Forgetting removes the pointer alone. A missing or replaced room makes a global lookup incomplete and returns exit code 1. Unknown project names fail before sending. `RALLY_NO_GLOBAL_INDEX=1` disables the directory. The older opt-in discovery index does not enroll rooms for messaging.

The global inbox reads the current addressed page from each registered room. `--limit` applies per room. Use a room's `next_before` with its project-scoped inbox for older entries. `unanswered_count` counts outstanding replies. `accepted_open` counts acknowledged or accepted work still awaiting resolution. Only the selected room supplies full message content.

Pass `--expect-project NAME` once per expected room with `inbox --global`. A missing expected room returns exit code 1. An empty registry, an unregistered current room or a partial page can return exit code 0. JSON callers must check both `data.complete` and `data.coverage` before declaring the inbox clear. It is false with an empty registry, an unregistered current room, missing or unavailable projects, a partial page or a supplied cursor. Review `data.coverage` and follow each project’s `next_command` in its owning room. Global coverage is limited to local registered rooms. Supply expected names explicitly to detect omissions outside the current room.

For IDs in `addressed_page.compacted_ids`, fetch the original with `rally replies --ref ID --json` in the same room. Verify the repository root, event ID and open status before evaluating evidence or routing. Recheck every routing label and the current owner. A missing label never authorizes forwarding.

A bare target matches only that literal actor. If Rally reports `handoff:bare_target`, check the exact recipient before any retry. To revise an assignment, post a corrected request to the same recipient, then have the sender use `rally retract OLD --tool SENDER --reason "new revision" --superseded-by NEW`. Only a newer, open assignment from that sender to that recipient qualifies. Reconcile any effects already in progress before acting on a replacement.

## Detect a blocked handoff

For a persistent worker, read `data.run.readiness`. A visible prompt is a preliminary check. `blocked` requires attention to the reported dialog. `unverified` means Rally could not confirm a prompt. Inspect the pane before proceeding. Never type a handoff into a trust or update dialog. The operator decides whether to trust a checkout.

New named assignments get five minutes to acknowledge by default. Use `--ack-within 90s` or another duration to override it. New deadlines do not apply to audit records, broadcasts, open-queue work, replies or old events. Run `rally next --tool "$SENDER" --json` in the owner room, or keep `rally watch --inbox --tool "$SENDER" --json` running for continuous checks. The inbox watcher checks at least every five seconds while idle. Both expose `delivery_alerts`. The global inbox also reports these alerts by project. Local `inbox` returns `data.delivery_alerts` when there are warnings, or `data.delivery_alerts_by_tool` when reading several actors.

When you repeat `--tool`, direct reads and daemon batches check sender alerts before applying `--before` and `--limit`. A sender can see an overdue alert for a self-addressed handoff on another page. Older daemons and batches that exceed the wire limits fall back to separate reads per actor. Those reads can omit alerts for self-addressed handoffs outside the page. Check a specific handoff with `rally replies --ref "$ID" --json` before treating it as closed.

A stopped or unreachable managed worker can trigger an alert before the deadline, including after acceptance. Check the original ID and outstanding effects before any reassignment. Alerts never replay or transfer work. Check for a linked response with `rally replies --ref "$ID" --json`. Withdraw an obsolete assignment before issuing a replacement.

## Automatic delivery on macOS

Enroll each trusted checkout once as the signed-in user. The LaunchAgent starts
at login and restarts after a crash. Ordinary sends still use
`rally say handoff --tool "$RALLY_TOOL_ID" --target <exact-tool> --subject "..." --json`.
No terminal needs to keep `rally watch` running.

For one Mac, run this in the initialized room.

```sh
python3 scripts/rally-delivery-service.py install --repo "$PWD" --local laptop
```

For two Macs, choose the paired installation **instead**. Use globally distinct
tool IDs. Replace the example paths, labels and SSH alias below. The laptop
must already be able to run noninteractive SSH to the Studio with a verified
host key. Both machines need the same Rally build, tmux and an active GUI login.

```sh
# Studio, in the receiving checkout
python3 scripts/rally-delivery-service.py install --repo "$PWD" --local studio \
  --remote laptop --passive --peer-root /Users/laptop/project

# Laptop, in the other checkout
python3 scripts/rally-delivery-service.py install --repo "$PWD" --local laptop \
  --remote studio --peer studio-ssh --peer-root /Users/studio/project \
  --peer-bin /Users/studio/.local/bin/rally
```

Use `status --repo "$PWD"` or `uninstall --repo "$PWD"` with the same script.
Status reports the local PID, log and configuration path. Beside that file,
`offer.json` and `remote.json` list registered endpoints, pending messages and
receipts. Verify the target appears before the first send. Reinstalling the
same pairing preserves the queue. Uninstall archives its private state.
Only enroll accounts and repositories you trust with the selected handoffs.
The two operating-system accounts and their SSH connection form the trust
boundary. Tool names are self-reported. Repository checkout alone never
enrolls a machine. The service exchanges the subject, summary, scope, identities
and receipt references of addressed handoffs. It does not copy a room database,
files, arbitrary shell commands, or the complete evidence list.

**Routing.** Each service discovers live persistent Rally tmux sessions for
Codex, Claude Code and Cursor. A registered managed sender can target a unique
peer receiver. Both session generations are pinned when the request is written.
An offline link can resume with those same sessions. An unknown destination,
a replacement pane or a new login with a reused tool name requires a fresh
route. Explicit `--deliver local` and `--deliver record` stay off the peer route.
The receiving room's existing lead and consent rules govern terminal writes.
For a peer who lacks standing, the receiver can first issue a local handoff
addressed to that sender with `--deliver local`. The service never grants
execution authority.

**Recovery.** The room log holds the original request. The paired room imports
it once with a local ID and `delivery:source=<original-id>`. A receiver replies
to that local ID. The service correlates the verified reply back to the original
ID with `delivery:ack=<reply-id>`. A queued send or a terminal write alone
cannot generate a receipt. An acknowledgment denotes receipt only. Acceptance,
results, file synchronization and merge decisions remain separate.

Local recovery allows one retry within 120 seconds for a proven pre-write
socket denial or occupied input. A pre-write reservation prevents an ambiguous
paste from being replayed after restart. If a write is uncertain, inspect the
inbox and receiver before taking further action. The peer exchange backs off
to 60 seconds on connection errors. Only registered rooms participate. The
service does not launch models or sign in to providers.

## Foreground retries for managed tmux handoffs

Use `rally say handoff` once. Rally records the handoff and calls the same injection
path as `rally inject --handoff`. It retries transient pane identity reads after
80 and 200 ms. A sandbox that cannot open the tmux socket needs a host with
access to that socket. Running another command in the same sandbox cannot help.

### Several receivers or a busy receiver

Run a foreground watcher on the authorized host in the same repository and
tmux server. Give it the sender's exact tool and stable session ID. List only
receivers you authorize, using the IDs from `rally sessions --json`. For
example, in a second terminal with the same sender environment:

```sh
rally watch --json --tool "$RALLY_TOOL_ID" \
  --retry-target codex:reviewer-01 --retry-target claude_code:builder-01 \
  --retry-target cursor:reviewer --duration-hours 1
```

Wait for `retry_ready` before sending. Use the same sender session for
`rally say handoff` in the sandbox. Leave `RALLY_RETRY_TARGET` unset for this
workflow so the one-shot hook cannot consume a retry while a pane is busy.
Stop the watcher with Ctrl-C or a duration. Restart it to authorize new panes.
It ignores pre-start work, checks open handoffs independently of the last 24
events and waits up to 120 seconds from a denied socket probe for idle input.
A previous unacknowledged send during the watch holds later retries to that
target. A failed or uncertain paste is never replayed. Each retry uses the
original ID and the launch-time pane binding. Watcher events are transport
reports. Only an addressed receiver's response proves receipt.

Rally turns off prompt suggestions for each Claude tmux session it starts
with the default command. It passes `--settings '{"promptSuggestionEnabled":false}'`
to that process. Your Claude settings, custom commands and existing sessions
stay unchanged. Rally holds delivery while a draft occupies the input field.

If a managed sender repeats an identical direct handoff within 60 seconds,
Rally returns the first event ID with status `deduplicated` and skips a second
notification. This status says nothing about whether the receiver has read it.
Use a new explicit `--thread-id` for an intentional repeat. Replies using
`--ref` keep their existing retry rules.

### One receiver at the end of a turn

To authorize one receiver for recovery, set these variables in the trusted
sender launcher **before** starting Codex. Use the actual receiver ID from
`rally sessions --json`. The host hook and sender need the same room, sender
tool, stable session ID, and tmux server. Keep these settings out of repo files.

```sh
export RALLY_SESSION_ID="$(uuidgen)"  # once for a new sender only
export RALLY_TOOL_ID="codex:$RALLY_SESSION_ID"
export RALLY_RETRY_TARGET="claude_code:reviewer-01"  # replace with the exact target
codex
```

On Stop, the sender hook can retry one newly observed socket denial for that
receiver. This opt-in lets the hook use its own tmux access. Unset
`RALLY_RETRY_TARGET` to disable it. The hook reads the latest 24 events for
the sender. It does not run a background queue. The CLI checks the sender
lease, authority, original pane binding, open handoff, and reply history. It
reserves one attempt per failed wake before touching the terminal. Unknown
input layouts, drafts and missing host access can leave the handoff in the
inbox. No automatic replay follows an uncertain write or a missing ACK.

The original command reports its immediate result. `record_only` can precede
a successful host retry. Check `rally replies --ref HANDOFF_ID --json` for
receiver evidence. An acknowledgment confirms receipt only.

## Stable identity and transport are separate

An ordinary parent shell exports `RALLY_SESSION_ID` once. Its child commands
share `sess:parent:<id>#live`, which supports claims and exact referenced
handoffs without claiming a live terminal. `rally session ensure` creates the
same parent identity and exports the close token needed by `session close`.
Inside a managed child, ensuring its existing raw ID intentionally reuses the
managed identity; evaluate all returned environment fields, including the mode.

`rally run` also exports `RALLY_MANAGED_SESSION_MODE=task|persistent`; this
launch marker keeps its children in `sess:managed:<id>#live`. A managed name is
still not proof of delivery: referenced handoffs require the matching live
runner, and injection requires an actual registered backend. Do not copy that
marker into unrelated GUI sessions. When adopting an existing terminal agent,
use the session ID returned by `rally adopt` and set the managed mode in that
agent's parent environment; adoption cannot change an already running process's
environment for you.

Upgrade boundary: previous versions mapped every `RALLY_SESSION_ID` to the
managed namespace. Finish or release those old claims with the old binary and
old environment before starting a fresh parent lease with the new version.
Re-enter, acknowledge the room, and route new work to the new exact identity.
If only the new binary remains, restore the old namespace for cleanup only by
setting `RALLY_MANAGED_SESSION_MODE=persistent` with the exact old raw ID and
releasing your own claims (or closing with the original close token). Then
unset the marker and start a fresh parent lease. This does not register a
runner or make an old managed handoff routable.
Old ledger facts remain unchanged; pending handoffs to old identities require
explicit rerouting. Registered managed children already carrying the launch
marker retain their identities. Do not mix binary versions within one lease.

An editor chat panel is not a tmux pane. For Cursor or Antigravity, first
identify whether the target is a terminal agent, structured CLI process, or
GUI conversation. `commands=[]` with `delivery_path=ledger_only` means this
command did not call a synchronous terminal backend. A later receiver ACK can
prove queue consumption, but cannot establish which unobserved transport ran.

## 1. Launching a managed agent

`rally run HOST [--model ID] [--name LABEL] [--task PROMPT] [--resource task:ID] [--backend auto|tmux|cmux|ptyd|ptyd-strict] [--dry-run] [--json]`

Use `--model` to select the provider model for this launch. Keep `--tool` for Rally identity and `--backend` for the terminal. Omit `--task` to stay interactive. Omit `--model` to use the provider default where available.

| Host | Example | Evidence from a completed task |
| --- | --- | --- |
| Claude Code | `rally run claude --model opus` | A single model in Claude's usage report. Multiple entries leave the model unverified. |
| Codex | `rally run codex --model gpt-5.4 --task "Summarize the tests"` | The model in the Codex exec startup header |
| Antigravity | `rally run agy --model gemini-4-neon-high --task "Explain this project"` | The model in the [stream initialization event](https://antigravity.google/docs/cli/headless/) |
| Ollama | `rally run ollama --model gpt-oss:20b --task "Explain recursion"` | The model in the local [chat response](https://docs.ollama.com/api/chat) |

Use IDs available to your account. `agy` and `antigravity` both run `agy`. Check `agy models` for IDs and sign-in status. Gemini, OpenCode and custom hosts support interactive launches without these native options. A custom `--command-json` cannot be combined with `--model` or `--task`.

Ollama requires an installed local chat model and the default loopback server on port 11434. Check `ollama list`. Leave the client’s `OLLAMA_HOST` unset or point it to localhost or 127.0.0.1 on port 11434. A server bind address such as `0.0.0.0` is rejected. Rally uses `curl` to check local metadata and send bounded requests. Interactive launches use `ollama run` after the same check. Remote endpoints and cloud models are rejected. Ollama generates text only and has no repository tools.

**Check launch and completion separately.** A successful launch starts a managed session. `rally run --json` and `rally sessions --json` show the session's `model.requested`, `observed`, `source` and `status`. At launch the observed value is null and the status is `unverified`. Rally does not track interactive model switches.

For a task, match the session's `task_id` to the `task-result-<task_id>` thread in `rally artifacts --json`. Check for `complete` or `failed` before using the result. Evidence records the request, observation and source when available. The status is `matched` for equal IDs, `alias` for a recognized expansion, `observed` for a reported default, or `unverified` when metadata is inconclusive. A conflicting ID (`mismatch`), provider error or missing answer fails the task. Only complete tasks publish an answer path. Rally removes partial answers on failure. The `failure` evidence field gives a category such as `auth`, `model_rejected`, `unreachable`, `model_mismatch` or `provider` when the cause is unclear.

Bounded tasks keep the provider’s headless permission defaults. Their panes show the worker outcome and suppress provider traces to protect prompts and credentials. Structured responses over 16 MiB fail with `output_limit`. Provider metadata describes the CLI or API report and cannot attest to backend routing.

- **Always `--dry-run --json` first** to see the exact `tmux new-session …` command and the resolved `session_id` / `target` / `tool` before spawning.
- Pass `--resource task:<stable-work-context-id>` when only one harness may own
  the context. Rally acquires that exclusive claim before starting the child.
  If Codex, Claude, or another adapter already owns it, launch fails at Rally's
  boundary; the second harness never reaches its native "open elsewhere" Retry
  UI.
- Run ids auto-number active agents: `claude-<label>-01`, `tool=claude_code:<label>-01`. The tmux target is `rally-<agent>-<label>-NN`.
- The default `auto` uses the live Rally daemon when available and otherwise uses tmux. Select `cmux` explicitly to use cmux. The legacy `herdr` backend (and its `--herdr-bin` / `--herdr-socket` flags) were removed in Plan F. For Easy Terminal / ptyd integration, use the `.rally` ledger directly: rally writes Directives and the `rally-termd` daemon subscribes.
- Self-relaunch guard: an agent hosted by an Easy Terminal socket must not launch a build/relaunch lane back into its own host. Start build/relaunch workers outside that ET instance, or detach first; `RALLY_ALLOW_SELF_HOSTED_ET_LAUNCH=1` is only for a consciously detached/non-relaunch launch.
- The task worker sends the prompt over stdin, stores the final answer under
  `.rally/task-results/`, then releases exact-session claims, closes the managed
  session, and removes its worktree when clean. A dirty worktree remains at the
  reported recovery path. The prompt and result files use private permissions.
  Result files are durable local artifacts and remain until the operator
  archives or deletes them; Rally applies no automatic retention window. The
  prompt descriptor is unlinked before the child starts. This removes
  the prompt from the long-lived child argv and run JSON; the invoking shell may
  still retain the `--task` command. A task-scoped session cannot accept a later
  `rally inject`; start a persistent session when steering is required.
- Interactive launches preserve the host's permission settings and stay open until you stop them.

## 2. Injecting the instruction

`rally inject <session|name|tool> --text "<prompt>"` delivers text into the session input and submits one Enter through the managed backend:

```bash
rally inject claude-foo-01 \
  --tool <sender> \
  --text "Read docs/HANDOFF.md and continue …"
```

The default intent is `directive`, which remains lead/self/target-consent
gated for identified senders. Always pass `--tool`; the legacy omitted-sender
form remains a compatibility exception and arrives as `UNVERIFIED SENDER`,
`control=yes`, `authority=unverified` rather than carrying lead or consent
authority. A non-lead may send useful non-controlling context directly without
a handoff:

```bash
rally inject claude-foo-01 \
  --tool codex:investigator-01 \
  --intent request \
  --responsibility investigator \
  --text "Please inspect this failure if useful; this is not a controlling instruction."
```

Rally renders claimed sender, unbound observed caller session, room seat and
authority derived for that claim, responsibility, declared intent, and derived
`control=yes|no` before the payload. The recipient must
use that typed boundary rather than infer authority from tone or from the word
`peer`. `peer` is viewer-relative, is not a stored role, and is rejected on new
`enter` and `say` writes.

- Handoff injection returns after durable recording and the transport attempt,
  with `ack_state=pending` until a target-authored ACK exists. A pending ACK
  proves neither receipt nor completion. Use `--wait-ack` (or the compatible
  `--require-ack`) for a bounded synchronous wait; both require `--handoff
  <event-id>` or `--ref` and do not work with free `--text`.
- Observe several sender-known request IDs in one current-room read:
  `rally replies --ref <id> --ref <other-id> --json`. Each row includes the
  original, the canonical reply state, and the counted reply fact from the same
  read. Withdrawn requests stay `retracted`. A missing ID means absent in that
  room; use `rally locate <id> --json` for cross-room discovery. `done` means
  closed; `completion_status=evidenced` reports a receiver artifact with
  nonblank evidence, and `resolved-unverified` reports closure without it.
  Neither label verifies an application's external effect.
- Use an inbox handoff's `ack_command` to accept work without completing it.
  Accepted work remains in `room.open_handoffs` and is counted as
  `inbox.accepted_open`; an unanswered-inbox-only worker must also reconcile
  that unfinished work after interruption. Stable logical IDs and application
  transactions or idempotency keys are still needed to prevent duplicate
  external effects after an effect-before-ACK crash.
- `--urgent` is refused for `inform`, `request`, and `propose`; those intents are non-controlling.
- A plain `--text` inject has no target-authored ACK channel. Treat
  `delivered` and `delivery_state` as compatibility fields for the immediate
  transport attempt; branch on `delivery_reason`, `reached_target`, and
  `queued`. In particular, a ptyd `sent` receipt reports
  `delivery_reason=sent_unverified`, `reached_target=false`, and `queued=true`
  until separate target-authored evidence arrives.
- Inject only works against a **`rally run`-managed** session. Fact-only / externally-launched agents are not injectable via `rally inject` — but see "Delivering to a non-managed agent" below for the watch-based path.
- Capture before the first real inject if the host can show startup prompts. Codex may stop on an update/trust prompt; clear that deliberately before injecting work so the handoff lands at the agent prompt, not in the startup menu.
- If `rally capture` shows the prompt pasted but not acted on, wait briefly and send one bounded backend-specific Enter as troubleshooting. That is a fallback, not the normal contract.

### Delivering to a non-managed agent

`rally inject` requires a `rally run`-managed session. A fact-only or
externally-launched agent (unmanaged tmux pane, a human's own terminal, an
ET/ptyd-hosted session not adopted into Rally) has no inject channel — but it
can still be **notified** the moment new activity lands, via `rally watch`:

```bash
rally watch --on-activity '<adapter command>' --ack-file .rally/watch-acks.jsonl
```

- `rally watch` is event-driven (kqueue on macOS/BSD, inotify on Linux): it
  wakes on the filesystem change, not on a fixed poll interval — `--interval`
  becomes a safety-net ceiling, not the delivery latency. Install it as a
  background service with `rally watch --print-launchd` (macOS) or
  `--print-systemd` (Linux).
- `--on-activity` runs one command at a time. The watcher combines changes
  during its 750 ms guard into one pending range, exclusive of `RALLY_FROM_SEQ`
  and inclusive of `RALLY_TO_SEQ`. The guard reopening triggers a check even
  when no more changes arrive. A child using this Rally version inherits
  `RALLY_WATCH_ORIGIN`. The watcher skips a range only when every event can
  be attributed to that invocation before it finishes. Preserve the environment when writing
  back to Rally. An older client, a separate agent or an unverifiable log can
  still generate feedback. Avoid writing an unconditional response to each wake.
- `--ack-file` records each local invocation. `exited_ok` means exit zero.
  Treat `uncertain` as a possible external effect. The watcher never retries
  that invocation automatically. Require the receiver's reply for acceptance.
  Keep the file outside `.rally/log/`. Continuous callbacks keep a checkpoint
  in `.rally/watch-delivery-*.json` per actor and command. First launch starts
  at the log head. Restarting the same callback recovers unattempted changes,
  including any throttled range. An interrupted attempt emits an uncertain
  outcome instead of repeating the invocation. Only one watcher may run each
  actor and command pair. A changed command starts a new checkpoint.
  If the acknowledgement file becomes unwritable, the watcher stops and
  keeps the attempted range. Restore the file and restart the same callback
  to record the uncertain outcome. Deduplicate receipts by iteration range.
  On startup or after a gap, reconcile `rally inbox --tool <id> --json`,
  page with `--before` and deduplicate by original event ID before acting.
- Regular installations can build `cargo build -p rally-cli --no-default-features`
  for a plain CLI. This omits the Easy Terminal router client and automatic
  app socket discovery. Explicit ptyd routes remain available. Use the default
  build inside Easy Terminal for router ownership checks. The plain build
  records handoffs without injecting when Easy Terminal advertises ownership.
  Outside a terminal host, `room` skips optional pane discovery unless a
  socket or router health path was supplied.
- `scripts/rally_wake.py` is the reference tmux-doorbell adapter; `rally-termd`
  is the ptyd/Easy Terminal adapter (subscribes to the same `.rally` ledger
  Directives `rally inject` writes for managed sessions).
- Keep the framing honest: the watcher NOTIFIES (observes the ledger and
  invokes your adapter); the adapter is what actually DELIVERS the text into
  the target session. `rally watch` never types into anything itself.

## 3. The handoff itself — Rally is the source of truth

Rally `.rally/log/**` records are the coordination source of truth. A committed `docs/HANDOFF-<date>-<topic>.md` is a durable payload for longer context; the Rally fact points to it, and managed sessions receive focused work through `rally inject`.

Default communication order:

1. Post targeted `handoff`, `decision`, `risk`, `blocker`, `resolve`, and `artifact` facts to the owning repo's Rally ledger.
2. Use `rally inject` to deliver the first instruction or urgent steering into a `rally run`-managed session.
3. Use a committed handoff doc only when the payload is too long or durable enough to review outside the ledger.

### Track an assignment through a missed deadline

Use one stable parent session per agent. Keep the original handoff event ID in the sender and receiver records. For a reader confirmed in this repository, use the local ledger directly.

```sh
rally say handoff --tool lead:1 --target review:1 --subject "Check the build log" --deliver local --ack-within 90s --json
```

Use the returned `data.say.fact.event_id` as `$ID`. In the receiver's session, accept once and use a new checkpoint key for each real milestone. Reuse the exact key and payload when reconciling a retry of that same checkpoint.

```sh
rally say handoff --tool review:1 --target lead:1 --ref "$ID" --handoff-state accepted --subject "Accepted" --idempotency-key "$ID-accept" --deliver local --json
rally say handoff --tool review:1 --target lead:1 --ref "$ID" --handoff-state accepted --subject "Build log read" --idempotency-key "$ID-log" --deliver local --json
rally replies --ref "$ID" --progress-within 10m --json
```

For a completed review, the receiver can post a linked artifact with real evidence. A receipt alone can close the ledger item, so reserve receipts for acknowledgments that end the obligation. Use typed acceptance to keep unfinished work visible.

Read `data.replies.rows[].assignment` for a named handoff. The original event and counted reply history remain authoritative. The sender sets the ACK deadline once. The observer chooses the progress window per query (1 second through 7 days). Omitting that option disables progress alarms for that replies query. Sender monitors independently flag ten minutes of silence after acknowledgement or acceptance. Timestamps come from ledger facts. They cannot establish when the model first generated output.

| Diagnosis | Recovery |
|---|---|
| awaiting_ack or ack_overdue | Check the receiver, inbox, ownership and route. Silence leaves execution uncertain. |
| acknowledged or accepted | Keep the same owner. Acceptance ends the ACK alarm. |
| progress_overdue | Ask that owner for a checkpoint. A distinct typed acceptance refreshes the window. |
| closed_without_evidence or receiver_unconfirmed | Reconcile the original item with the intended reader and request evidence. |
| result_reported or late_result | Verify the first qualifying artifact against the expected result and base. Integration still requires authorization. |
| clock_invalid | Inspect timestamps and event order. Durations with invalid clocks are suppressed. |
| rejected, expired or withdrawn | Stop and review ownership and previous effects before considering another assignment. |

`retry_allowed` is always false. Neither a deadline nor a route change proves a job never started. Keep application idempotency keys and independent execution evidence across replacement sessions.

### Check what reached the recipient

A targeted request that would be excluded from the inbox now fails before Rally records it. The `handoff_external_intake` error names the flag to correct. Keep external work in its owning room. For a document that only provides context, put its path in `--evidence` and leave `--uri` unset.

```sh
rally say handoff --tool "$SENDER" --target "$RECIPIENT" --subject "Review the plan" --evidence "$PLAN" --deliver local --json
```

Read `data.ack_summary` first. It precedes the long payload. Its `event_id` identifies the original handoff. `committed` confirms the ledger write. `inbox_eligible` says whether the fact qualifies as an addressed obligation. A fast reply can clear it before anyone checks the inbox. `delivery` describes notification. Even an injected wake leaves `reply` unconfirmed until Rally observes a linked response from the target. A receipt confirms only receipt.

Check `rally replies --ref "$ID" --json` in the destination room, or `rally locate "$ID" --json` across rooms. If a live wake matters, check `rally routes --probe "$RECIPIENT" --tool "$SENDER" --json` before sending. Keep the original ID on timeout. Do not duplicate the request.

To keep an external handoff solely as an audit record, add `--audit-only` to a new targeted handoff. This selects the current room, excludes the item from the recipient inbox, and skips notification and ACK deadlines. Omit `--deliver` or use `--deliver local`. No reply is expected. The legacy explicit marker `--scope external-intake --deliver record` also remains an audit record.

**Choosing a delivery mode.** `--deliver local` explicitly selects the current room. It skips recipient pane discovery and injection. Existing watchers can still observe that ledger. `--deliver record` resolves the recipient room first. A timed-out short route check returns `handoff_route_incomplete` before the handoff is written. Check the route before changing modes. The default injection mode keeps its own routing checks.

Full room display limits optional pane discovery to 200 ms or one third of the remaining watchdog, whichever is smaller. `pane_probe_incomplete` means reachability is unknown. Explicit synchronous injection waits that cannot fit the remaining watchdog fail before delivery with `ack_budget_conflict`. Prefer the default watchdog headroom.

Use the standard test profile for mock agents, simulated deadlines and clocks. The release binary refuses task fixture variables before reservation or worker dispatch. Release-only refusal tests use an isolated backend. Never rely on a release binary to intercept a real agent through a debug override.

### Cross-room targeted handoffs

Rooms are keyed by the writer's directory. Except for explicit local delivery, a new `say handoff --to <id>` (no `--ref`) whose recipient is not a managed session in the sender's room, but has exactly one live Easy Terminal pane working in another repository that already has a room, is written to the **recipient's** room, and the reply says so (`handoff:routed_to_recipient_room`). In that room the sender only records presence; it never takes an open lead seat. The pane wake is authorized by that room's lead and consent rules: a sender that is not that room's lead and has no invitation from the recipient gets `record_only`, and the handoff waits there for `rally next`. Path scopes stay relative to the sender's repository, named by a `scope_root:` evidence marker; overwrite-guard base markers are not recorded on routed handoffs. If the recipient's room cannot be determined (no pane binding and no presence here, or its directory has no room), the handoff stays in the sender's room with a `handoff:recipient_room_unknown` warning.

### Named handoffs and the open queue

A handoff with `--target <agent>` is assigned to that agent by name. It stays in that agent's `rally inbox` until the agent answers, at any age, and `rally next` ranks it above everything except a targeted ack-required artifact. Acking or accepting it (`handoff.acked` / `handoff.accepted`) answers the inbox obligation but does not finish the work. `rally next` keeps ranking it as `accepted_handoff_still_open` until it is resolved, and `rally inbox` counts it as `accepted_open`.

When a bounded reply omits unanswered rows, `rally next` reports `named_handoff_state_incomplete` instead of guessing whether an omitted handoff was accepted. Read the handoff with `rally locate <event-id> --json`; `rally inbox --tool <agent> --json` still reports the exact `accepted_open` count from a current daemon.

A handoff with no `--target` (or `--target all`) goes to the **open queue**: it is unowned, and any agent may take it when it has no assigned work. `rally next` offers it as `claim_open_queue_item`, below every kind of assigned work, and `rally inbox` lists it under `open_queue`, separate from the named count. The prompt hook words it as "available and unowned; claim it before working", never as a task handed to the reader.

No age limit removes, hides, or reroutes an open-queue item. Instead, `rally next` and `rally inbox` mark it **revalidate before claiming** when any of these hold, and nothing is ever closed automatically:

- a file in its scope changed after it was posted (`scope_changed_since_posted`);
- a later fact on the same thread, the same scope, or referencing it says landed, shipped, or done (`later_fact_reports_done`);
- a plan or coordination file it links (its `--uri`, or a path in its evidence) has a done status line (`linked_plan_marks_done`);
- it is older than this repo's own p95 time to pick up open-queue work (`older_than_room_pickup_p95`), recomputed from this room's ledger only. A pickup by the item's own sender does not count, and the threshold never drops below 1 h. A repo with fewer than 8 picked-up items has no age signal (`pickup_p95_source: insufficient_history`); the other three signals still apply. Otherwise the output reports `room` and `pickup_room_sample`. No other repo's history affects the threshold. Why N = 8 and 1 h: `docs/research/2026-10-19-room-pickup-threshold.md`.

Revalidating means reading the item and the current files, then claiming it, resolving it as done, or rewriting it. File checks read only regular files inside the room root, skip `.rally/` and `.git/`, and stop after a 16 MiB budget per call. These signals are advisory: any peer's later "landed" fact on the same scope can trigger a revalidation, which costs one read and closes nothing.

Two write-time aids support this:

- `say handoff` records `base_commit:<sha>` and `basehash:<path>=<hash>` for the files in its scope. `rally check before-write --path <file>` adds a `handoff_base_behind` **warning** when an open handoff you could be working from was written against an older version of that file. It never blocks, and it stops once you hold a claim on the file taken after the handoff. The native `rally hook before-write` path does not run this check, because it hashes file content on every edit; that path surfaces blocking findings plus the `behind-upstream` warning only. You see the warning when you run the `rally check before-write` commands that `rally next` suggests. If the evidence list is too full to record the base, `say handoff` warns `handoff:base_not_recorded`.
- `say handoff` warns `handoff:status_report` when the subject reports finished work ("shipped", "landed", "done", "correction") and asks for nothing. Post reports with `rally say artifact` instead; nobody owes a reply to a report, so as a handoff it would sit in the open queue unanswered.

A claim whose lease has run out without renewal is reported by `rally next` as `release_or_renew_claim`, a low-rank prompt, not as active work. A later session of the same tool may `rally say release --ref <claim>` such a claim without a room-wide reap. An unexpired claim still cannot be released by another session that only shares the tool label.

### Ownership transfer before launch

Handoff delivery and launch admission are separate gates:

1. The outgoing session posts a targeted handoff for
   `task:<stable-work-context-id>` and checkpoints its state.
2. The outgoing session closes or stops. Rally releases only claims owned by
   that exact tool/session pair.
3. The incoming host adapter requests the same resource before launching:

   ```bash
   rally run claude --name takeover \
     --resource task:<stable-work-context-id> --json
   ```

   A host without a first-class `rally run` adapter calls `rally session ensure
   --tool <id> --adapter <host> --resource task:<stable-work-context-id> --json`
   in its outer launcher, then starts the harness only after `admission.state`
   is `granted`.

Rally owns the exclusive grant. The host owns the wait policy and may redirect
the operator to the current owner, but redirect is navigation, not authority.
Rally does not kill the current process or blindly retry; stale-lease recovery
continues through the existing explicit claim lifecycle.

### Return-channel contract

Every dispatched task must declare:

```
Recipient: <resolved live tool/session or human>
Primary: <inject, targeted Rally handoff, file, dashboard, issue, or review>
Backup: <a distinct durable or independently delivered channel>
ACK deadline: <time or task boundary>
Fallback: <one action if no target-authored ACK arrives>
```

Always include the result date/time zone, the original task context, status,
and evidence gaps. For managed agents, post the durable targeted handoff and
use `rally inject --handoff <event-id>` as the focused primary notification.
If no target-authored ACK arrives by the deadline, publish one backup locator
that references the original handoff or notify through the configured watcher;
do not duplicate the task. For unmanaged agents, skip injection and use the
targeted Rally handoff as primary. If the result lives in a file, dashboard,
issue, or review, put its absolute path or stable URL in the backup handoff.

A good handoff doc contains: mission · what's DONE (with the **canonical branch + HEAD**, build status) · PENDING in priority order · verification gaps · cleanup register · conventions/gotchas · key paths · coordination instructions.

**Pin the branch.** State the canonical branch and HEAD explicitly and have the incoming session assert it (`git branch --show-current`). Worktree-isolated workers drift onto side branches and fast-forward to catch up; a handoff that says "on main" when the work is really on a feature branch will mislead the next session.

## 4. Inject prompt template

```
You are taking over <project>. FIRST read docs/HANDOFF-<date>.md, then <plan>.
Canonical branch = <branch> @ <HEAD> (verify with `git branch --show-current`); build green.
Continue PENDING work in priority order: (1)… (2)…
RULES: verify with <build cmd> (grep the success line); <project-specific gotchas>;
do NOT <gated/irreversible action> without <gate>.
Coordinate via rally (you are <session>); post progress with `rally say`, surface decisions to the user.
Commit each chunk; keep <branch> green. Start by reading the handoff doc + confirming your plan.
```

## 5. Runtime specifics

| Runtime | First-class `rally run` | Notes |
|---|---:|---|
| Claude Code | yes | Reads `CLAUDE.md`; fresh sessions may prompt to trust the folder or approve tools. |
| Codex CLI | yes | Reads `AGENTS.md`; behavior depends on Codex sandbox/approval config. |
| OpenCode | yes | Use the same Rally core loop and handoff/inject contract. |
| Gemini CLI | yes | Use the same Rally core loop and handoff/inject contract. |
| Cursor agent | no | Use manual onboarding until adopted by a managed backend. |
| Qwen/Gemma CLI | no | Use manual onboarding until adopted by a managed backend. |
| Aider | no | Use manual onboarding until adopted by a managed backend. |

Keep **CLAUDE.md** (Claude) and **AGENTS.md** (Codex) at the repo root current — each host reads its own on entry, so the handoff context should live there or be linked from there.

For every non-first-class host, use
[`ANY-AGENT-ONBOARDING.md`](ANY-AGENT-ONBOARDING.md). The short version:
choose a stable tool id, run `whoami` / `enter` / `ack` / `next`, post targeted
Rally facts, and do not assume `rally inject` is available unless
`rally sessions --json` lists the session.

## 6. Monitoring

- `rally room [--since <seq>]` — coordination posts (`rally say`/handoffs).
- `rally capture <session> --lines N` — one-shot screen snapshot (or `tmux capture-pane -t <target> -p`).
- `rally attach <session>` — live attach.
- `rally watch [--tool <id>] [--on-activity <cmd>] [--ack-file <path>]` — continuous, event-driven room watcher (kqueue/inotify; `--poll` forces the legacy sleep loop). Supports `--print-launchd`/`--print-systemd` for a background service. See "Delivering to a non-managed agent" above.
- `rally sessions [--json]` — who's live and where (managed-session ledger + liveness).

## 7. Shared-working-tree hazard

Rally deconflicts **file ownership, not git branch/checkout state**. Multiple agents in ONE working tree → commits land on whoever's branch is checked out. For true parallelism give each agent its **own git worktree** (`git worktree add`), or hand off serially (one driver at a time on a shared tree). A takeover (this session stands down, the new one drives) is safe on a shared tree.

## 8. Standing down cleanly

After handing off: `rally stop <your-session>` (releases claims) or just let the takeover own the room. Leave the handoff doc committed and the canonical branch green.

See the [identity and transport investigation](research/2026-09-08-identity-and-transport.md) for measured host boundaries and adapter acceptance gates.

### Status bursts and ambiguous delivery results

Interactive `say artifact` and manual `status post` use the existing bounded store-ownership corridor with response headroom. They wait for short bursts to clear; they never bypass the owner lock. Explicit `--timeout-ms` or `RALLY_HOOK_TIMEOUT_MS` still wins, and hook entrypoints retain their short default. A successful append reports its canonical event ID and sequence. A pre-write refusal means no write started; an unknown mutation outcome requires locating the event before retrying. A daemon transport-error reply after dispatch is also an unknown outcome.
