#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Real CLI lifecycle. Isolate all facts and settings from the developer room.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
hook="$root/hooks/rally-coordination-hook.sh"
export RALLY_BIN="${RALLY_BIN:-$(command -v rally)}"
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo"
export HOME="$repo" RALLY_SESSION_ID="receipt-test" RALLY_TOOL_ID="codex:receipt-test"
unset RALLY_ROOT RALLY_HOME RALLY_AGENT_ID RALLY_HOOK_SOURCE EASY_TERMINAL_PANE_ID
git init -q
"$RALLY_BIN" init >/dev/null
fire() { "$hook" "$1" codex <<<'{"session_id":"receipt-test"}'; }
say() {
  "$RALLY_BIN" say "$@" --tool "$RALLY_TOOL_ID" --json |
    python3 -c 'import json,sys; print(next(r["fact"]["event_id"] for r in json.load(sys.stdin)["data"]["append_outcomes"] if r["committed"] and r["fact"]["kind"] == sys.argv[1]))' "$1"
}
expect() {
  local actual
  actual=$(fire after-write)
  if [[ "$actual" != "$1" ]]; then
    printf 'Expected %s, got %s\n' "$1" "$actual" >&2
    exit 1
  fi
}
fire start >/dev/null
fire idle >/dev/null
claim=$(say claim --path hello.txt --subject test)
expect "{\"systemMessage\":\"Claim acquired · $claim\"}"
expect '{}'
say release --ref "$claim" --subject done >/dev/null
handoff=$(say handoff --to codex:other --subject "Review the login fix")
expect "{\"systemMessage\":\"Claim released · $claim\\nHandoff sent · $handoff\"}"
expect '{}'
(
  export RALLY_TOOL_ID=codex:other RALLY_SESSION_ID=other
  fire start >/dev/null
  fire idle >/dev/null
  expect "{\"systemMessage\":\"Handoff received · “Review the login fix” · $handoff\"}"
  expect '{}'
  say handoff --target codex:receipt-test --ref "$handoff" --handoff-state acked --subject Received --deliver local >/dev/null
)
expect "{\"systemMessage\":\"Handoff acknowledged · $handoff\"}"
expect '{}'
for i in {1..25}; do
  id=$(say artifact --subject "private body $i")
done
fire after-write | python3 -c '
import json, sys
lines=json.load(sys.stdin)["systemMessage"].splitlines()
assert len(lines)==3 and lines[1]=="More updates",lines
assert lines[-1]=="Artifact submitted · "+sys.argv[1],lines
assert "private" not in str(lines)
' "$id"
expect '{}'
echo "PASS real claim, release, handoff, burst, deduplication"
# A mixed burst must not consume ACKs that did not fit on the first turn.
for i in 1 2 3 4; do
  id=$(say handoff --to codex:other --subject "review $i" --deliver local)
  expect "{\"systemMessage\":\"Handoff sent · $id\"}"
  echo "Handoff acknowledged · $id" >>expected
done
while read -r id; do
  RALLY_TOOL_ID=codex:other RALLY_SESSION_ID=other say handoff --target codex:receipt-test --ref "$id" --handoff-state acked --subject Received --deliver local >/dev/null
done < <(awk '{print $NF}' expected)
say artifact --subject noise >/dev/null
for i in 1 2; do
  fire after-write | python3 -c 'import json,sys; lines=json.load(sys.stdin)["systemMessage"].splitlines(); assert len(lines)<=3;print(*lines,sep="\n")' >>actual
done
diff -u <(sort expected) <(sort actual)
expect '{}'
echo "PASS four ACKs across two turns without replay"
