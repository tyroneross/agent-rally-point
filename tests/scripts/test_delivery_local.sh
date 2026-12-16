#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
# SPDX-License-Identifier: Apache-2.0
# RALLY_BIN=/absolute/path/to/rally bash tests/scripts/test_delivery_local.sh
# Use the actual delivery worker and facts with two isolated simulated panes.
set -euo pipefail
bin="${RALLY_BIN:-$(command -v rally)}"
[[ "$bin" = /* && -x "$bin" ]] || { echo 'Set RALLY_BIN to an absolute executable path' >&2; exit 1; }
tmp=$(mktemp -d)
pid=
stop_worker() {
  if [[ -n "$pid" ]]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    pid=
  fi
}
cleanup() {
  stop_worker
  rm -rf "$tmp"
}
trap cleanup EXIT
unset RALLY_ROOT RALLY_HOME RALLY_AGENT_ID RALLY_HOOK_SOURCE EASY_TERMINAL_PANE_ID RALLY_ET_ROUTER_HEALTH
unset RALLY_TOOL_ID RALLY_MANAGED_SESSION_MODE RALLY_SESSION_ID RALLY_DELIVERY_PEER RALLY_RETRY_TARGET
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
export HOME="$tmp" PATH="$tmp:$PATH" RALLY_DAEMON_AUTOSTART=0
cd "$tmp"
cat >tmux <<'STUB'
#!/bin/sh
case "$1" in
  list-panes) printf 'receiver\n@1\n%%1\nsender\n@2\n%%2\n' ;;
  display-message)
    case "$*" in
      *sender*|*%2*) pane=2 ;;
      *) pane=1 ;;
    esac
    echo "$pane" >>probes
    printf '%%%s\t10%s\t202\t/tmp/test.sock\t0\t0\t0\t0\n' "$pane" "$pane" ;;
  capture-pane)
    if test -e draft; then
      echo '› my draft'
      echo busy >>captures
    else
      echo '› Ask Codex to do anything'
    fi ;;
  load-buffer) cat >/dev/null; echo send >>writes ;;
  send-keys) echo send >>writes ;;
esac
exit 0
STUB
chmod +x tmux
git init -q
"$bin" enter --tool codex:sender --json >/dev/null
"$bin" ack --tool codex:sender >/dev/null
"$bin" adopt rx --tmux receiver --agent codex --tool codex:receiver --json >/dev/null
"$bin" adopt tx --tmux sender --agent codex --tool codex:sender --json >tx.json
python3 - <<'PY'
import hashlib
from pathlib import Path

key = hashlib.sha256(str(Path.cwd()).encode()).hexdigest()
config = Path.home() / ".config" / "rally-delivery" / key / "config.json"
config.parent.mkdir(mode=0o700, parents=True)
config.write_text('{"local":"test","remote":""}')
config.chmod(0o600)
PY
wait_for() {
  for _ in {1..200}; do
    if ! kill -0 "$pid" 2>/dev/null; then break; fi
    if "$@"; then return 0; fi
    sleep .1
  done
  echo "Worker failed or timed out waiting for $*" >&2
  cat svc err >&2
  return 1
}
start_worker() {
  : >svc
  "$bin" delivery --json >svc 2>err &
  pid=$!
  wait_for grep -q delivery_ready svc
}
start_worker
touch draft
sender=$(python3 -c 'import json;print(json.load(open("tx.json"))["data"]["adopt"]["session"]["session_id"])')
RALLY_SESSION_ID="$sender" RALLY_MANAGED_SESSION_MODE=persistent \
  "$bin" say handoff --tool codex:sender --target codex:receiver --subject review --json >sent
id=$(python3 -c 'import json; d=json.load(open("sent"))["data"]; assert d["delivery"]["status"]=="record_only"; print(d["say"]["fact"]["event_id"])')
# Require the worker itself to observe the draft after the sender exited.
: >captures
wait_for test -s captures
stop_worker
[[ ! -e writes ]]
rm draft
start_worker
wait_for test -s writes
# Wait for another discovery cycle before restarting with the same room.
: >probes
wait_for test -s probes
stop_worker
: >probes
start_worker
wait_for test -s probes
: >probes
wait_for test -s probes
stop_worker
[[ $(wc -l <writes) -eq 1 ]]
[[ $(wc -l <.rally/inbox/codex:receiver.jsonl) -eq 1 ]]
echo "PASS draft held, recovered on restart, one write and one directive after two restarts ($id)"

# A managed sender re-executing the same command after successful recovery
# gets the original receipt, even when the draft no longer blocks injection.
send_again() {
  RALLY_SESSION_ID="$sender" RALLY_MANAGED_SESSION_MODE=persistent \
    "$bin" say handoff --tool codex:sender --target codex:receiver --subject review --json "$@"
}
send_again >retry
python3 - <<'PY'
import json
original = json.load(open("sent"))["data"]["say"]["fact"]
retry = json.load(open("retry"))["data"]
assert retry["say"]["fact"] == original
assert retry["delivery"]["status"] == "deduplicated"
PY
[[ $(wc -l <writes) -eq 1 ]]
[[ $(wc -l <.rally/inbox/codex:receiver.jsonl) -eq 1 ]]
send_again --deliver local >local
send_again --deliver local --summary "Separate task" >changed
send_again --deliver local --thread-id intentional >explicit
send_again --deliver local --ack-within 30s >deadline
sleep 1
send_again --deliver local --ack-within 30s >same_deadline
python3 - <<'PY'
import json
def event(path):
    return json.load(open(path))["data"]["say"]["fact"]["event_id"]
assert len({event(p) for p in ["sent","local","changed","explicit","deadline"]}) == 5
assert event("deadline") == event("same_deadline")
PY
echo "PASS repeated managed request reuses ID without reinjection, new intent stays separate"
