# Rally Point with Engine on two Macs

Deploy one private Rally Point command-line app on each Mac. Engine is required.
Both commands resolve through the same release pointer. The worker, transport
and model routes update with that release. The public CLI archive alone cannot
provide this installation.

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

For a paired rollback on each Mac, use the previous verified release.

```sh
cd "$HOME/.local/lib/rally-point/previous" &&
  /usr/bin/python3 -IB install.py --activate "$(basename "$(pwd -P)")"
```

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
