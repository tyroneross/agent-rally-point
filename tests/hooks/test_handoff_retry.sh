#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Exercise the host retry with real facts and a tmux stub. Never contact a pane.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
export RALLY_BIN="${RALLY_BIN:-$(command -v rally)}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
unset RALLY_ROOT RALLY_HOME RALLY_AGENT_ID RALLY_HOOK_SOURCE EASY_TERMINAL_PANE_ID RALLY_ET_ROUTER_HEALTH
export HOME="$tmp" PATH="$tmp:$PATH" RALLY_SESSION_ID=sender-test RALLY_TOOL_ID=codex:sender
export RALLY_DAEMON_AUTOSTART=0 RALLY_HOOK_TIMEOUT_MS=12000
cd "$tmp"
cat >tmux <<'STUB'
#!/bin/sh
case "$1" in
  list-panes) printf 'receiver\n@1\n%%1\n' ;;
  display-message)
    if test -e transient; then rm transient; echo 'connection interrupted' >&2; exit 1; fi
    if test -e deny; then echo 'error connecting to tmux (Operation not permitted)' >&2; exit 1; fi
    printf '%%1\t101\t202\t/tmp/test.sock\t0\t0\t0\t0\n' ;;
  capture-pane) if test -e draft; then echo '› my draft'; else echo '› Ask Codex to do anything'; fi ;;
  load-buffer) cat >/dev/null; echo send >>writes ;;
  send-keys) echo send >>writes ;;
esac
exit 0
STUB
chmod +x tmux
git init -q
"$RALLY_BIN" enter --tool "$RALLY_TOOL_ID" --json >/dev/null
"$RALLY_BIN" ack --tool "$RALLY_TOOL_ID" >/dev/null
"$RALLY_BIN" adopt test --tmux receiver --agent codex --tool codex:receiver --json >/dev/null
fire() { "$root/hooks/rally-coordination-hook.sh" "$1" codex <<<'{"session_id":"sender-test"}'; }
fire start >/dev/null
fire idle >/dev/null
send() {
  touch deny
  "$RALLY_BIN" say handoff --tool "$RALLY_TOOL_ID" --target codex:receiver --subject review --json >sent
  rm deny
  id=$(python3 -c 'import json; d=json.load(open("sent"))["data"]; assert d["delivery"]["status"]=="record_only"; print(d["say"]["fact"]["event_id"])')
  wake=$(python3 -c 'import json;print(json.load(open("sent"))["data"]["delivery"]["wake_event_id"])')
}
export RALLY_RETRY_TARGET=codex:other
send
[[ $(fire after-write) == *"delivery failed · $id"* && ! -e writes ]]
export RALLY_RETRY_TARGET=codex:receiver
send
touch draft
[[ $(fire after-write) == *"delivery failed · $id"* && ! -e writes ]]
rm draft
send
retry() { "$RALLY_BIN" inject codex:receiver --handoff "$id" --tool "$RALLY_TOOL_ID" --retry-wake "$wake" --json >/dev/null 2>&1; }
if RALLY_SESSION_ID=other retry; then exit 1; fi
[[ $(fire after-write) == *"Handoff sent · $id"* ]]
[[ $(fire after-write) == '{}' ]]
if retry; then exit 1; fi
[[ $(grep -c send writes) == 1 ]]
[[ $(wc -l <.rally/inbox/codex:receiver.jsonl) -eq 3 ]]
# A receiver may have polled the room before the sender reaches Stop.
send
RALLY_SESSION_ID=other "$RALLY_BIN" say handoff --tool codex:receiver --target "$RALLY_TOOL_ID" --ref "$id" --handoff-state acked --subject Received --deliver local --json >/dev/null
if retry; then exit 1; fi
[[ $(fire after-write) == *"Handoff acknowledged · $id"* ]]
[[ $(grep -c send writes) == 1 ]]
# A failed read-only probe can recover immediately, without a host retry.
touch transient
"$RALLY_BIN" say handoff --tool "$RALLY_TOOL_ID" --target codex:receiver --subject transient --json >sent
[[ ! -e transient && $(grep -c send writes) == 2 ]]
python3 -c 'import json; assert json.load(open("sent"))["data"]["delivery"]["status"]=="injected"'
echo 'PASS transient probe, prior ACK, denied socket, target opt-in, draft, sender lease, one retry, no duplicate directive'

# A long-lived watch must release direct room ownership between ticks. Leave
# an existing failed handoff behind the startup floor and hold new work behind
# a draft until the original failure has left the recent-events window.
unset RALLY_RETRY_TARGET
send
old=$id
"$RALLY_BIN" watch --tool "$RALLY_TOOL_ID" --retry-target codex:receiver --json --duration-hours .02 >watch.log &
watch_pid=$!
trap 'kill "$watch_pid" 2>/dev/null || true; rm -rf "$tmp"' EXIT
wait_for_event() {
  for _ in {1..100}; do
    grep -q "$1" watch.log && return 0
    kill -0 "$watch_pid" || return 1
    sleep .1
  done
  cat watch.log >&2
  return 1
}
wait_for_event retry_ready
touch draft
send
for i in {1..25}; do
  "$RALLY_BIN" say artifact --tool "$RALLY_TOOL_ID" --subject "fixture $i" --json >/dev/null
done
sleep 2
[[ $(grep -c send writes) == 2 ]]
rm draft
wait_for_event "$id"
grep "$id" watch.log | grep -q sent_unverified
if grep -q "$old" watch.log; then exit 1; fi
[[ $(grep -c send writes) == 3 ]]
"$RALLY_BIN" replies --ref "$id" --json >/dev/null
kill "$watch_pid"
wait "$watch_pid" || true
trap 'rm -rf "$tmp"' EXIT
echo 'PASS watcher releases lock, ignores old work and waits for idle beyond 24 events'
