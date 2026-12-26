# Rally Point with Engine on two Macs

Deploy one private Rally Point command-line app on each Mac. Engine is required.
Both commands resolve through the same release pointer. The worker, transport
and model routes update with that release. The public CLI archive alone cannot
provide this installation.

## Wake an existing coding session

Use the persistent session path for an existing interactive agent. Use a
`wake:` target only for a separate model review. Engine handles the review
queue. The same Rally Point package provides native session delivery with
the room ledger, tmux generation checks and authenticated SSH.

1. In each initialized checkout, use `rally sessions --json` to find a live,
   persistent tmux agent running Claude Code, Codex or Cursor. Use unique
   tool IDs. For an existing tmux agent use `rally adopt --help` to register
   it explicitly. Sign in and verify a working agent prompt before leaving.
2. Enroll each trusted room once. Substitute absolute physical paths. The
   Studio is passive. The MacBook initiates the connection in both directions.

```sh
# Studio
rally wake sessions install --repo "$STUDIO_ROOM" --local studio \
  --remote mbp --passive --peer-root "$BOOK_ROOM"
# MacBook
rally wake sessions install --repo "$BOOK_ROOM" --local mbp \
  --remote studio --peer mac-studio --peer-root "$STUDIO_ROOM" \
  --peer-bin "$STUDIO_HOME/.local/lib/rally-point/current/rally"
```

3. From each checkout, check `rally wake sessions status`. The last
   advertised local and peer IDs appear under `endpoints.offer` and
   `endpoints.remote`. A cached route can outlive a connection. Confirm
   authority in the receiving room before sending.
4. From the registered sender, use
   `rally say handoff --tool "$RALLY_TOOL_ID" --target "$PEER_TOOL" --subject "$TASK" --json`.
   Check the new fact for `delivery:peer=`. Without it, do not assume a
   peer was queued. Check `rally replies --ref "$ID" --json` for an
   acknowledgment linked to the imported ID. Acknowledgment confirms
   receipt. Verify any resulting code or artifact separately.

A queued handoff can wait through sleep or an interrupted SSH connection.
Both original sessions must still be available. A replacement with the same
name cannot inherit a pending instruction. Delivery checks the original
pane, idle input and room permissions. Inspect uncertain writes before retrying.
Use `rally wake sessions uninstall --repo "$PWD"` to revoke this pairing.
This leaves the separate review workers running. See
[managed delivery](HANDOFFS-AND-LAUNCHING-AGENTS.md) for details.

## Request an unattended review

Use the installed `~/.local/bin/rally` in an initialized Rally Git room. Replace
the sender with your own Rally tool ID. Send only text approved for that model.

```sh
rally wake status
rally say handoff --tool "$TOOL" --target wake:book-gemini \
  --subject "Review the following retry rule …" --json
rally replies --ref "$EVENT_ID" --json
```

Use `data.wake.ref` as the event ID. `rally wake send` accepts the same flags.
The receiver records acceptance and a result with the Engine job ID and model
route. Check for `completion_status == "evidenced"` and review the answer.
The result is a proposal. It does not certify a code change.

| Target | Worker | Execution |
| --- | --- | --- |
| `wake:book-gemini` | MacBook Pro | Gemini via Antigravity |
| `wake:studio-claude` | Mac Studio | Claude via Engine consult |
| `wake:studio-gemma` | Mac Studio | Gemma 4 31B via the local harness |
| `wake:studio-oss` | Mac Studio | GPT-OSS 20B via the local harness |

Only a direct invocation through this app queues a review. An ordinary target,
an audit-only fact, a reply or a handoff written by another CLI stays on the
normal Rally path. The app does not type into live sessions or perform edits.
It forwards the supplied subject and summary, up to 8,000 UTF-8 bytes in total.
No checkout is sent. The room, private job store and providers can retain text.

## Check service and delivery

The Studio hosts the Engine queue. The MacBook connects over authenticated SSH.
Engine assigns scoped work to the named pool and stores results independently
of the sender's terminal. Rally records the handoff and mirrors the reply
under a separate proxy lease in the original checkout.

Keep the Macs awake, signed in and reachable. Use `rally wake status` on each.
Check that `worker_pid` is present, `worker_release` matches `release`, and
each role is current. A login item starts at sign-in and relaunches after exit.
Use `rally wake stop` only after active calls drain. It removes the login item.
Use `rally wake start` to re-enable it.

- A disconnected worker reconnects. Keep the original checkout and request.
  Reissuing the command creates a new assignment.
- A local worker can wait for memory. Check `hub-models route` on the Studio.
- A missing checkout, conflicting reply or uncertain provider call can leave
  work held. Inspect the original reply, job and private service log before
  intervening. The app avoids automatically repeating a possibly completed
  model call. A saved answer can be delivered again without a second call.
- Use `rally wake engine` for the app's coordinator and `rally engine` for
  the normal Engine home. Inspect `reconcile --help` before resolving a held
  Engine job. A held local request requires separate inspection.
- State lives in `~/.local/share/rally-point`. Keep credentials and the
  SQLite journal private. The service log is `errors.log` in that directory.

## Detect and repair drift

The installer registers a per-user launchd check every 30 seconds and at
login. Checks resume when macOS schedules the job after wake. An independent
verifier checks the approved release, both command links, the complete
payload, its recovery copy and the guard. It restores verified files and
preserves displaced files in `~/.local/lib/rally-point/quarantine`.
It checks explicitly enrolled service plists and reloads missing jobs.
Use `rally wake start` on an existing review installation and repeat session
enrollment once on older paired rooms to record their service choices.
Intentional stop and uninstall remove their enrollment.

- `rally wake check` checks the release without repairing it.
- `rally wake repair` runs the verifier now.
- `rally wake status` includes the latest guard result. Check the worker
  PID and release separately. The private app directory also contains
  `guard.json`, `guard-errors.log` and, after service fixes, `service-events.json`.

If a command is suspect, avoid running it. Start the independent job with
`launchctl kickstart "gui/$(id -u)/ai.rosslabs.rally-point.guard"`.
If both copies are damaged or the trusted approval record is missing,
restore a separately verified complete archive. A periodic check cannot
prevent a same-account overwrite between checks. Keep the login item
enabled. A disabled or deleted trust anchor needs operator inspection.

## Install or update both Macs

Build once on a trusted Apple silicon Mac. Use approved, compatible Point and
Engine binaries. The manifest detects changes to the selected files. Verify
the source and transport independently before running any installer.

```sh
release=$(/usr/bin/python3 -IB scripts/rally_app/install.py \
  --build "$DEST" --core "$CORE" --engine "$ENGINE")
printf '%s\n' "$release"
COPYFILE_DISABLE=1 tar -C "$DEST" -czf "$ARCHIVE" .
```

On an enrolled pair, publish from the Studio using the instructions below.
Only use direct activation before release enrollment.
Transfer that single private archive to both hosts. Verify its digest over a
trusted channel and unpack into an empty private directory. From there, use the
release ID printed by the build on both Macs.

```sh
/usr/bin/python3 -IB install.py --activate "$release"
```

On the first migration from standalone files, inspect the old commands and
supply their verified SHA-256 values with `--old-core` and `--old-engine`.
The app keeps those files in `~/.local/lib/rally-point/before-bundle`.
Subsequent releases switch `current` as a unit. Workers finish their current
operation before launchd reloads them. Check both worker releases and send a
test each way. Never replace an individual binary or publish the private archive.

Keep the approved archive outside the installation directory. Direct rollback
before enrollment requires an explicit previous digest with
`install.py --rollback "$PREVIOUS"`. Enrollment blocks standalone installation,
direct activation and direct rollback through the current installers.

## Publish and recover a paired release

Use `rally release status` on either Mac. One generation and one digest cover
Point, Engine, workers and the manager. Studio publishes to the MacBook over
authenticated SSH. A fresh confirmation requires both installations and their
enrolled delivery and wake processes to load the release. Check provider
health separately with `rally wake status`.

After building the complete package on Studio, choose the next generation.
Retain that number with the exact digest for retries.

```sh
rally release publish "$GENERATION" "$release" --from "$DEST"
rally release status
```

Both Macs verify staged content before either switches. Studio records the
decision, then the Book records it. Each invalidates its previous confirmation.
A restart, lost reply or delayed worker may leave publication pending. The guard
rechecks every 30 seconds after local repair, outside the installer lock.
Use `rally release reconcile` on Studio to retry immediately. If staging failed
before a decision was recorded, retry the same publish command. Conflicting,
skipped or older generations are rejected. A timeout alone is never a reason
to increase the generation.

To roll back, publish the full digest of a retained, pair-capable release at
the next generation. Repeat the exact command for any retry.

```sh
rally release publish "$NEXT_GENERATION" "$KNOWN_GOOD_DIGEST"
```

A release switch cannot be simultaneous across an outage. Each host requires
a confirmation less than 85 seconds old to start cross-Mac transfers. A
disconnected host can retain its last confirmation for this interval. Native
local delivery continues. Queued peer work waits and in-flight calls may drain.
Partial or missing trust records require inspection. Both accounts and their
owner-only files are trusted. Keep pairing material outside source and logs.
An older, unmanaged client cannot participate in this release protocol.

## Enroll a new pair once

Each host needs macOS launchd, Git, Python 3 and the provider CLIs used by
its routes. Configure noninteractive SSH from the MacBook to the Studio with
a verified host key. Sign in to the providers and check the local harness and
Hub registry on the Studio. Retain existing bindings across app upgrades.

1. Create a private directory `~/.local/share/rally-point` with mode 0700
   on each host, initialize an empty Git repository there and set the file
   `node` to `studio` or `book`. Run binding commands from that directory.
2. On the Studio, use `rally wake engine register NAME` for `send-studio`,
   `send-book` and each route name without the `wake:` prefix.
3. Issue `rally wake engine grant point wake NAME` on the Studio. Add
   `--pool NAME` only for the four model routes. Pipe each secret directly
   into `rally wake engine bind` on its owning host. For the two Book bindings,
   use SSH and append `--via mac-studio --remote-bin "$STUDIO_RPC"` to bind.
   Set the alias to the verified Studio host and use its absolute
   `~/.local/lib/rally-point/current/point-rpc` path. Never log grants.
4. Run `rally wake start` on each Mac and verify the roles above.
5. Verify the same full release digest and healthy workers on both hosts.
   Check noninteractive SSH from Studio to the MacBook too. Pin both host keys.
   Substitute the correct MacBook SSH alias for `mbp`. Generate one new secret
   per pair. Pipe it privately to both commands. Run once on Studio.

```sh
/usr/bin/python3 -IB - <<'PY'
import secrets, subprocess
from pathlib import Path
material = (secrets.token_hex(32) + "\n").encode()
subprocess.run(["/usr/bin/ssh", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
                "mbp", '~/.local/bin/rally release enroll'], input=material, check=True)
subprocess.run([Path.home()/".local/bin/rally", "release", "enroll", "--peer", "mbp"],
               input=material, check=True)
PY
rally release reconcile
```

If only the Book enrolled, keep its private pairing record. Resume Studio
enrollment with the same key over the verified SSH channel. Do not generate
a second key or delete existing release decisions.
