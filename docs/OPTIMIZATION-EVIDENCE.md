# Coordination optimization: capabilities and validation

The [product measurement plan](../ROADMAP.md#how-to-measure-success) counts time through verified integration. Treat lookup latency, throughput, delivery receipts and room size as diagnostics. The [two-Mac trial](ASSIGNMENT-LIFECYCLE.md#what-the-two-mac-trial-demonstrated) measured worker time separately.

Rally remains a local, durable coordination protocol. Host names are metadata;
handoff state and receiver identity determine receipt. A terminal transports a
notification. Only a receiver-authored response proves acknowledgement.

The [delivery benchmark](research/2026-12-19-delivery-benchmark.md) includes measured model time, coordination, composition and final checks on two Macs.

The [December 19 integration run](plans/2026-12-19-local-main.md#reconciliation-evidence-and-remaining-decisions) checked that both assignments contributed to the exact final file. SSH bridged separate rooms. Test native pickup separately before attributing delivery to Rally alone.

## Available interfaces

| Capability | Interface | Reliability boundary |
| --- | --- | --- |
| Compact observation | `rally room --compact --tool <id> --path <path> --json` | Advisory. Retains applicable claims, blockers, decisions and addressed obligations. Explicitly reports omitted inventory and critical overflow. Use `rally check` before writing. |
| Incremental observation | Add `--since <max_seq>` | Reports whether state changed; old active obligations remain visible. Reads append no presence or read facts. |
| Durable context | `node dynamic-workflows/core/checkpoint.mjs put <directory> <context.json>` | Immutable, versioned, content-addressed JSON; bounded to 64 KiB. Preserves supplied context exactly; does not invent or summarize missing context. |
| Context consumption | `packet.mjs ... --task <id> --checkpoint <file> --revision <full-sha>` | Verifies hash, run, task and revision before rendering. Source and packaged Codex runtime include the reader. |
| Custom host launch | `rally run <host-label> --command-json '["/path/to/host"]' ...` | Explicit argv; no invented vendor flags. Custom commands cannot use the built-in `--task` lifecycle. CLI fallback works without a host hook. |
| Safe stock-tmux delivery | Normal managed `run` / `adopt` / `inject` | Captures pane, process, server and socket identity. Rejects observed copy mode or replacement. Small frames share one send command; large frames use a unique stdin buffer. |
| Receipt reuse | Inject a previously acknowledged handoff | Returns the effective exact receiver receipt without another directive or terminal send. Withdrawn responses and retraction artifacts cannot prove receipt. Uncertain, unacknowledged sends are not automatically replayed. |
| Storage inspection | `python3 scripts/rally_storage.py inventory --rally-dir <directory>` | Streaming inventory. No database or ledger mutation. |
| Explicit archive compression | `rally_storage.py compress --rally-dir <directory> --file facts.db.corrupt.<stamp>` | Verifies a lossless gzip round trip before replacing one quarantine snapshot. Protects live DB/WAL, ledger, task results and recovery bundles. Restore refuses overwrite. |

For launch examples, ACK variants and checkpoint structure, see
[any-agent onboarding](ANY-AGENT-ONBOARDING.md).

## Measured evidence

Local measurements on 2026-09-07 used macOS and stock tmux 3.6a.

| Probe | Result | Scope |
| --- | --- | --- |
| Crowded live room: six alternating reads per mode, same release executable and path scope | Full median 261,210 bytes / 0.224 s; compact median 49,903 bytes / 0.119 s | 80.9% smaller output and 47.1% lower median CLI read time in this sample. Views intentionally expose different detail. Not a billed-token or end-to-end model latency comparison. |
| Routine 800-peer fixture | Compact fits 6,000 bytes and saves over 50% of serialized bytes | Critical context is never cut to force the byte target. The crowded live room above exceeded the target and reported overflow. |
| Live Claude ↔ Codex pilot | 20/20 synthetic tasks: ten each direction, exact capsule content, correct answers, receiver-authored ACKs | Four provider calls. Tests CLI handoff and receipt semantics; does not test interactive model TUIs or production task generality. |
| Real stock-tmux fault probe | 8/8 checks passed | Unicode/control sanitization, honest receipt state, 15 KB payload, concurrent frames, active-pane switch, copy mode, failed initial binding, and process replacement with durable directive retained. |
| Lossless compression of a copied quarantine snapshot | 7,749,632 input bytes; 6,723,103 bytes saved (86.8%); restored SHA-256 matched | Original repository snapshot remained unchanged. This is potential space reduction, not space already reclaimed from the user's store. |

Deterministic tests cover Codex, Claude, Gemini, Cursor and RossLabs host labels
using the same command and capsule contracts. Live model execution is verified
for Claude and Codex only. Other harnesses still require their own executable,
permissions and lifecycle integration tests.

## Reproduce the acceptance probes

```sh
cargo build --release -p rally-cli --bin rally
python3 scripts/rally_optimization_probe.py --binary target/release/rally --output /tmp/rally-transport.json
python3 scripts/rally_model_handoff_probe.py --binary target/release/rally --output /tmp/rally-models.json
node --test dynamic-workflows/tests/checkpoint.test.mjs
python3 -m unittest discover -s tests/scripts -p test_rally_storage.py
bash scripts/run-quality-gate.sh
bash scripts/run-release-auxiliary-gate.sh
```

The model probe uses authenticated local Claude and Codex CLIs and their configured
models. `--codex-binary <path>` selects a compatible installed executable without
changing the global CLI. Fixtures use private temporary directories and tmux
sockets; traces contain synthetic tasks. Record executable hashes with results
when comparing builds.

## Design limits and the tmux extension decision

The tested stock adapter meets the current transport baseline, so this change
does not introduce a maintained tmux fork. An extension would need a reproduced
stock limitation and a passing comparison on the same acceptance probes before
its maintenance cost is justified. The implementation follows tmux's
[load-buffer](https://github.com/tmux/tmux/blob/3.6a/cmd-load-buffer.c),
[paste-buffer](https://github.com/tmux/tmux/blob/3.6a/cmd-paste-buffer.c) and
[send-keys](https://github.com/tmux/tmux/blob/3.6a/cmd-send-keys.c) mechanisms.

Pane echo does not prove that an LLM accepted a prompt. Identity checks cannot
eliminate the race between checking a process and writing to its terminal.
New sessions record an initial binding failure and refuse delivery; recovery
requires launching or adopting a new ready target. Legacy sessions without either
binding field remain unbound. An application may
ignore a valid paste or be busy; missing capture evidence stays unverified.
No universal exactly-once or never-fails guarantee is made.

Checkpoint hashes detect corruption, not authenticity of peer content. Evidence
URIs remain references to verify. Compression applies only to explicitly selected
quarantine snapshots; it adds no automatic memory eviction, retention deletion or
database migration. Existing durability settings remain intact.

## Capture only what supports coordination or recovery

| Stored data | Purpose and disposition |
| --- | --- |
| Canonical ledger, active inbox, task inputs/results and recovery bundles | Preserve replay, pending delivery and unfinished work. Use supported lifecycle/archive operations; age alone does not establish that the data is unnecessary. Compressing live `.jsonl` files ad hoc breaks replay discovery. |
| Hook dedupe markers | Store a payload signature, timestamp, source counts and maximum declared retention, without raw tool inputs. Explicit maintenance reclaims expired markers under the writer lock; hooks never scan other markers on the coordination deadline. A nonnumeric second line preserves compatibility with old five-number readers. Legacy/unknown retention stays recoverable; do not invent its expiry. |
| Quarantined database and WAL/SHM groups | Preserve forensic bytes with verified lossless compression. Include historical `-wal`/`-shm` and newer `-db-wal`/`-db-shm` siblings. Record original names, hashes, sizes and timestamps; never substitute a quarantine file for the live database. Empty files stay uncompressed when gzip would increase size. |
| Worktree build output | Regenerable, unlike the checkout and Git index. Reclaim only after checking exact-path processes and open files; preserve staged/uncommitted source and recovery bundles. |
| Concurrent verification output | Use a separate temporary `CARGO_TARGET_DIR` when another build can replace the same executables. A clean checkout alone did not prevent an October 21 run from executing older fixtures from shared output. Remove temporary output after verification; keep the active development cache. |
| Maintenance receipts and diagnostic output | Keep compact identity, hash, size, outcome and recovery-path receipts. Retain raw output for failures or unresolved diagnoses, rather than copying complete successful room snapshots into another permanent log. |

The storage inventory distinguishes these categories and reports logical and
allocated bytes. Neither those totals nor a compression ratio guarantees equal
APFS free-space recovery. Measure directory growth and cleanup latency before
adding a new retention quota or background collector.

Run marker maintenance with `python3 scripts/rally_storage.py reclaim-hook-events
--hook-dir <repo>/.rally/.hook-events`, and separately for the shell marker
directory `<git-common-dir>/rally-hook-events`. Run it during storage maintenance,
outside host hook deadlines. It adds no timer, per-event process or raw-payload log.
