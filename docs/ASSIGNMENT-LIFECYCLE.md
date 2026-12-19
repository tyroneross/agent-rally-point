<!-- SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr | SPDX-License-Identifier: Apache-2.0 -->
# Coordinate parallel changes to one file

Give each agent a separate copy at the same commit and a distinct part of the file. Choose one integration owner for the destination. Independent clones have independent rooms and claims. Linked worktrees share a room, so respect any overlapping claims there. Keep a single writer for each protected resource.

For a speed comparison, start timing at assignment and stop after the integrated change passes the shared tests. Record waits and operator steps using the [measurement plan](../ROADMAP.md#how-to-measure-success).

## Follow an assignment to verification

1. The lead names the target, allowed changes, starting commit and acceptance tests in a handoff. Keep the returned event ID.
2. The worker follows [onboarding](ANY-AGENT-ONBOARDING.md) and reads its inbox. Check the sender, scope and current assignment. Use the actor-specific actions in the JSON from `rally next`. Acknowledge receipt and explicitly accept work you can take. Reference the original handoff ID throughout.
3. Claim the required scope and check ownership before editing. If another agent owns it, leave the file intact, report the blocker to the lead and work on independent tasks. Recheck the revision and claim after release.
4. Report progress and return an artifact linked to the handoff with the change, test commands, results and remaining limits. Release claims when finished. A bare resolution leaves the result unverified.
5. The lead checks `rally replies --ref "$event" --json`, reviews evidence, tests the combined result and records verification. Keep the assignment open if required work is missing.

## Preview two edits

Run this source-checkout helper from the clean destination root. Set RALLY_SOURCE to the absolute Rally checkout path and pin BASE to the agreed full commit ID. Supply complete UTF-8 copies in trusted directories. The example assigns lines 3 and 8 of the original file, counting from 1 with inclusive ends.

```sh
preview=$(mktemp)
python3 "$RALLY_SOURCE/scripts/rally_compose.py" --base "$BASE" --path calc.py \
  --part "3:3:$LEFT/calc.py" --part "8:8:$RIGHT/calc.py" > "$preview" &&
  diff -u calc.py "$preview"
```

A diff exit status of 1 means the files differ. Use the preview only if composition succeeded. Never redirect to the source file. Overlap, a changed base or edits outside the assigned ranges require review and a fresh proposal. Disjoint edits can still disagree about behavior. Test the preview in isolation, then recheck strict write permission, revision and file contents before the owner applies it. Repeat acceptance tests on the actual result.

## Optional transfer between trusted clones

The source adapter requires Python 3.9+, Git, Rally and a compatible Rally Engine on PATH. Use a dedicated enrolled Engine session for one assignment. The operator authorizes both peers, reserves proxy names and pins all arguments independently on both devices. The adapter neither starts workers nor grants write access. Treat messages and returned files as untrusted input.

On the origin, address the handoff from lead to peer:agent-b. Include separate evidence values `repo:demo`, `task:rebate`, `forward:$SESSION`, `base:$BASE` and `path:calc.py` with variables expanded. Forward that event as the first frame using the Engine network forward command. Sync the session after each transfer. Use the original event ID as EVENT. From each checkout root define this helper.

```sh
assignment_transfer() {
  python3 "$RALLY_SOURCE/scripts/rally_assignment.py" "$@" \
    --repo demo --task rebate --session "$SESSION" --sender lead \
    --worker agent-b --event "$EVENT" --base "$BASE" --path calc.py
}
```

- On the receiving device, run `assignment_transfer receive`. This creates a local handoff from peer:lead to agent-b and returns its local ID. The worker uses that ID for replies.
- Run `assignment_transfer report` after acceptance. It sends the latest correlated response. For the final evidenced artifact use `assignment_transfer report --candidate` on the first send of that reply. Review the entire file and subject for disclosure first. The serialized report including the full UTF-8 file must fit in 6,144 bytes.
- On the origin, run `assignment_transfer collect` and review the returned reports. Use `--after N` for the last processed sequence. Add `--record` only with one remaining reviewed report to mirror acceptance or an evidenced candidate as peer:agent-b. If several arrived, inspect all before advancing the cursor. Record the latest eligible result without replaying earlier states. Verify the returned file independently. No step applies it automatically.
- Keep the local journal in the Git common directory under `rally-transfer`. Repeating a completed operation returns its receipt. If a write is uncertain, reconcile both inboxes and room events before any further send. Stop and revoke temporary sessions after checking both queues.

## What the two-Mac trial demonstrated

Fresh Codex sessions on each Mac handled assignments using generated guidance and task descriptions without command-by-command prompts. Two workers changed different functions of one file. The combined file passed 40,602 checks on each Mac and again with one worker on each device. A separate reviewer ran 82,418 checks on the cross-device result. A competing claim also stopped a worker until release, after which it resumed the same assignment.

On one Mac the two parallel workers finished in 53 seconds versus 93 seconds sequentially in one comparison. The skill setup differed between trials. Timing excluded integration and review. The operator launched agents, transferred reports and applied the preview in disposable checkouts. These trials establish neither automatic scheduling nor an optimal agent count. See the [North Star](../NORTH_STAR.md) for the end-to-end measurement plan.
