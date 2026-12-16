# Agent Rally Point

**Coordinate coding agents working in the same Git repository.** Rally gives agents in separate terminals and harnesses a shared record of who owns each change, what needs a response, and what evidence is available for review.

For example, Claude Code can claim a parser change while Codex reviews the tests. Both read the same room. The reviewer can acknowledge an exact handoff and post findings against it. The lead can see which work is open and inspect the result before accepting or integrating it.

## What Rally does

- **Share the current state of work.** Agents join a repository room with a distinct session identity and see its lead, assignments, claims, decisions, blockers, and results. Git worktrees share the room through their common Git directory.
- **Prevent conflicting claims.** Agents can share context and read in parallel. Rally refuses overlapping exclusive claims in the same scope. Configured edit checks advise by default and can block on supported paths when strict enforcement is enabled. Managed launches use isolated worktrees by default.
- **Track handoffs through review.** Rally records the request, any delivery attempt, the recipient’s acknowledgement or acceptance, and evidence of completion as distinct steps. A managed route can send a live prompt when the target and backend support it. Agents without a live route can pick up work through the CLI.
- **Launch and coordinate on demand.** An explicit `rally run` starts a supported agent harness. [Rally Flow](dynamic-workflows/README.md) validates workstream plans and derives which tasks are ready. The lead or host chooses what to dispatch, evaluates the results, and owns integration.

See the [latest GitHub release](https://github.com/tyroneross/agent-rally-point/releases/latest) for downloadable builds and the [changelog](CHANGELOG.md) for changes by version.

For agents on separate Macs or an always-on worker, see the [cloud room relay setup and acceptance test](deploy/rally-relay/README.md).

## Install with a coding agent (recommended)

Paste this into a coding agent that can run shell commands:

```text
Set up Agent Rally Point for this Git repository using
https://github.com/tyroneross/agent-rally-point and its README.
Confirm the target repo and active host. Use the latest published tag of the
Rally checkout. Preview the CLI install with scripts/install-rally.sh --dry-run,
then use the verified release installer.
Run rally init only in the target repo. Preserve existing agent instructions
and host settings. Use the manual CLI loop unless I request host hooks.
Report the binary path and version, the files changed, and the results of
rally doctor --json, rally hooks status, and rally whoami --json
with a unique --tool ID.
```

### Install manually

Choose a tag from [GitHub Releases](https://github.com/tyroneross/agent-rally-point/releases).
The installer uses the version declared by your checkout. Replace `v0.2.10`
below if you chose a different tag.

```bash
git clone --branch v0.2.10 https://github.com/tyroneross/agent-rally-point.git
cd agent-rally-point
./scripts/install-rally.sh --dry-run
./scripts/install-rally.sh
rally --version
```

The release installer uses GitHub CLI (`gh`) to check build provenance and verifies the asset’s SHA256 before making it executable. Release binaries cover macOS and GNU/Linux on ARM64 and x86-64. To build the checked-out source, use `cargo install --locked --path crates/rally-cli`. The CLI declares Rust 1.89 as its minimum and the checkout pins the contributor toolchain. See [Upgrading Rally](docs/UPGRADING.md) before replacing an existing CLI or upgrading a room with a running coordinator.

In the Git repository your agents will share, run:

```bash
rally init
rally doctor --json
```

`rally init` creates repo-local Rally files and adds a fenced onboarding pointer to `AGENTS.md` and `CLAUDE.md`. Review the resulting diff. Hook activation is a separate host setup step.

### Try the source build without changing your project

From this checkout, run the following with Git and Python 3.9 or later. The exercise uses an isolated home and a temporary repository. It needs no API key, cloud service, host plugin or private engine.

```bash
cargo build --locked -p rally-cli
python3 scripts/rally-first-run.py --bin target/debug/rally
```

Look for ten PASS lines. A blocked conflicting write is a pass only when the same check succeeds after release. The reviewer then reads and acknowledges a handoff and posts evidence. The exercise removes its temporary room. See [public workflow checks](docs/PUBLIC-WORKFLOWS.md).

### Preview and undo setup

With this source build on PATH, run these commands inside your project. Check `rally --help` for flag support on earlier releases.

```bash
rally init --dry-run
backup_dir=$(mktemp -d)
rally init --save-undo "$backup_dir/setup.json"
```

Keep the undo file private. It contains the previous and generated file contents. Use a new absolute path outside the checkout and main repository. To undo, preview with `rally init --dry-run --undo "$backup_dir/setup.json"`, then run `rally init --undo "$backup_dir/setup.json"`. Only use your own trusted record. Rally refuses a different checkout or conflicting edits. Writes are atomic per file. A retry skips restored files. Undo preserves later work, ledger history and unrelated settings. A room with remaining data can still activate installed hooks.

### Verify a first result

Run this in a fresh disposable Git repo with the CLI on your PATH. The two pilot identities simulate a writer and a reviewer. No model or terminal backend is needed.

```bash
git init
rally init
export RALLY_SESSION_ID="pilot-writer-$(date +%s)-$$"
rally say claim --tool pilot:writer --path README.md --subject "Edit the README" --json

RALLY_SESSION_ID="pilot-reviewer-$(date +%s)-$$" \
  rally check before-write --tool pilot:reviewer --path README.md --strict --json
```

The claim command returns the exclusive claim’s `data.say.fact.event_id`. The strict check exits **4** and reports `data.check.allow: false`. Keep that writer session ID to release the claim via `rally say release --tool pilot:writer --ref <claim-event-id>`. A host hook needs its own activation and edit check. [Manual coordination guide](RALLY.md) · [Hook verification](docs/AUTO-COORDINATION-HOOKS.md)

A claim has to name a resource it can reserve. `say claim` refuses a scope with no known type prefix (`--scope garbage-scope`, or a bare path where `--path` was meant) and a claim with no `--path`/`--scope` at all, exiting 2 before anything is written. Lineage markers (`run:`, `step:`, `parent-step:`, `owns:`, `produces:`, `depends:`) record provenance and never substitute for a real scope. Prose kinds (`artifact`, `decision`, `risk`, `lesson`, `blocker`) keep free-form scopes.

## Host integrations

Any coding agent that can run shell commands can join a room through `rally`. Automatic hooks and direct prompt delivery depend on the host and runtime.

| Host | Available integration |
|---|---|
| Claude Code | Plugin with skills and hooks, or separate hook configuration |
| Codex | Plugin with skills. Automatic hooks use project configuration and the Rally hook script. |
| Muse | Skills and Claude-compatible hooks in the dedicated bundle |
| Cursor | Skills and hooks in the dedicated bundle, plus project hook configuration |
| Antigravity | Skills in the dedicated bundle |
| Gemini, OpenCode, and other CLI-capable hosts | Manual coordination loop. Managed launch is available for built-in targets and custom CLI commands. |

See [host plugin surfaces](docs/HOST-PLUGIN-SURFACES.md) for packaging, activation checks, and host-specific limits. Read the [trust model](docs/security/TRUST-MODEL.md) before enabling hooks.

## Managed sessions and handoffs

With the target harness installed and signed in, inspect a launch before starting it:

```bash
rally run codex --name test-review --task "Review the parser tests and report gaps with file references." --dry-run --json
rally run codex --name test-review --task "Review the parser tests and report gaps with file references." --json
rally sessions --json
```

Use `rally run HOST --model ID` for Claude, Codex, Antigravity (`agy`) or local Ollama. Add `--task "prompt"` for one bounded response. [Model selection and verification](docs/HANDOFFS-AND-LAUNCHING-AGENTS.md#1-launching-a-managed-agent) covers provider requirements and the difference between a requested and an observed model.

Successful bounded tasks write their final response to `.rally/task-results/`. Rally closes the session and removes its clean worktree or reports the retained recovery path. Interactive sessions can receive later handoffs. `rally run claude` is one interactive entry point. Its `--backend <auto|tmux|cmux|ptyd|ptyd-strict>` option controls the terminal runtime. Use [setup and route tests](docs/SETUP-AND-ROUTING.md) to check whether a specific recipient can receive a live prompt. Use [handoff receipts](docs/HANDOFFS-AND-LAUNCHING-AGENTS.md) to verify what a recipient actually acknowledged.

### Local agent messages

For frequent questions between trusted local processes in an initialized repository, keep a sender and a listener open per tool. Linked worktrees share a mailbox. No model starts automatically. A host reads each JSON line from the listener and invokes its chosen model.

Run the listener for the recipient, then wait for the ready line.

```sh
rally local-stream --tool reviewer --listen
```

Open the sender separately and write one JSON object per line after it reports ready. This one-message example closes the sender on EOF.

```sh
printf '%s\n' '{"id":"review-47","target":"reviewer","subject":"Which checks failed?"}' |
  rally local-stream --tool builder --messages
```

Only the addressed tool should reply. A receipt closes the message and goes to the original sender's listener.

```sh
printf '%s\n' '{"id":"result-47","ref":"review-47","subject":"All checks passed"}' |
  rally local-stream --tool reviewer --messages
```

- Generate a unique ID for each message and receipt. Retry an uncertain send using the same ID and payload. An exact repeat returns the original sequence. Conflicting reuse fails. IDs and tools accept 1–128 ASCII letters, digits or `:@._-`, excluding `all` and `rally`. Each frame, including LF, is limited to 65,536 bytes.
- A committed send means the message is stored. A receipt records the recipient's response. Neither proves that a task was verified. Use one consumer per tool and deduplicate side effects by event ID. Listener delivery can repeat across restarts.
- A fresh listener replays unanswered messages and receipts. Resume with `--listen --after SEQ` using the last sequence safely handled by that tool. Processing must finish before advancing the cursor. Kernel events wake listeners after commit. A one-second check recovers missed notifications.
- SQLite stores local messages in `.rally/local-messages/` separately from the assignment ledger. They stay on disk until removed. Treat this as private local state and keep it out of version control. Tool IDs are assertions within one trusted OS account. This path provides no cross-device encryption or access control between those processes.

**Wait for a specific reply.** Keep `rally local-stream --tool builder --receipts` open. After the ready line, send one request per line.

```json
{"ref":"review-47","timeout_ms":5000}
```

Rally matches the original sender, recipient and message ID. It returns the receipt or `{"kind":"timeout","ref":"review-47"}`. A timeout leaves the request intact. Repeat the lookup with the same reference to recover a late reply. Check the worker’s progress before retrying any work. Unknown outgoing IDs return an error frame. Waits run in order on each stream, up to 300,000 ms each. Use zero for an immediate lookup. Looking up a receipt leaves the inbox cursor unchanged.

**Resume a worker after restart.** Run `rally local-stream --tool reviewer --consume` with stdin open. Only one managed consumer can hold a tool’s inbox at once. The ready line includes its saved sequence in `after`. For each event, finish processing and record the result before writing `{"ack":"review-47"}` with that event’s exact ID. Wait for the matching `ack` and saved `after` sequence. This checkpoint is local to the consumer. Send a separate receipt to reply to the original sender.

A crash before the checkpoint can replay an unanswered event. A message with a committed reply is already closed. Make external actions safe to repeat by event ID. Closing the input pipe with an outstanding event exits with an error. Passive `--listen` observers remain independent.

For **tracked work**, use `rally say handoff` and `rally watch --inbox`. A host that only sends simple local handoffs or receipts can run `rally daemon start` and keep `rally local-stream --tool builder` open without either message flag. Send `{"target":"reviewer","subject":"Review the parser"}` or `{"ref":"FACT_ID","subject":"Received"}`. This mode returns the verified ledger append outcome, including any projection warnings. Inspect the room after a lost response before retrying. Use the regular CLI for scoped work, Git base evidence, pane delivery and assignment transitions.

### Persistent input to a local agent

On Unix, a trusted controller can keep one connection to a running open-source ptyd with `pane.input_stream` support. Use the exact socket and live pane ID returned by `rally run --backend ptyd-strict`. Check the recipient before writing. The command submits every complete line as terminal input, including Enter. Never pipe untrusted content or model output into a shell.

```sh
rally pty-stream "$SOCKET" "$PANE_ID"
```

When an agent process runs this command, Rally puts `[RALLY AGENT INPUT | typed-by=agent-process | … | not typed by the user]` in front of every line, so the agent reading that pane cannot take the text for the user's own typing. Only a person typing at a terminal, with no agent host around the process, sends unframed lines. The frame counts toward the line limit.

Wait for `stream` before sending input. Each nonempty UTF-8 line accepts up to 65,535 bytes without control characters. Wait for `sent` after each line. EOF ends the connection and leaves the agent running. A lost reply leaves the outcome unknown. Inspect the pane before retrying. Older daemons reject the handshake without writing input.

This is a low-level terminal operation. Keep assignments, claims, receipts and verification in the room. Only the PTY write is confirmed here. Existing managed delivery and tmux routes remain available.

## Where state lives

Rally is local-first. The append-only ledger under `.rally/log/` is the canonical coordination record. `.rally/facts.db` is a rebuildable index. Commands can work directly against the local store. An optional per-repo coordinator serves the same state through a Unix socket. This project tracks its Rally manifest and keeps live ledger history local. Review the trust implications before opting to commit any room history.

Rally’s trust boundary is one operator coordinating trusted local processes. Ledger authorship is self-asserted, and same-user agents share operating-system privileges. Release binaries and CI cover macOS and Linux. Live integration evidence varies by host and route. [Architecture](docs/RALLY_ARCHITECTURE.md) · [Trust model](docs/security/TRUST-MODEL.md)

## More documentation

- [Rally guide](RALLY.md) for the everyday session loop and command examples
- [Any-agent onboarding](docs/ANY-AGENT-ONBOARDING.md) for harness and adapter authors
- [Rally Flow protocol](dynamic-workflows/PROTOCOL.md) for multi-agent workstreams
- [North Star](NORTH_STAR.md) for the product direction and operating boundaries
- [Contributing](CONTRIBUTING.md) for development and verification

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
