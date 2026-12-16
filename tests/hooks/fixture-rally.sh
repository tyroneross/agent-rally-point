# SPDX-License-Identifier: Apache-2.0
# Sourced by real-CLI tests before they move into a disposable repository.
# GitHub supplies a single cloud identity for both simulated agents.
unset GITHUB_ACTIONS GITHUB_RUN_ID
if [ -z "${RALLY_BIN:-}" ]; then
  RALLY_BIN=$(cd "$root" && cargo build --locked -p rally-cli --bin rally \
    --message-format=json-render-diagnostics | python3 -c '
import json, sys
paths = [m["executable"] for m in map(json.loads, sys.stdin)
         if m.get("executable") and m["target"]["name"] == "rally"]
if len(paths) != 1:
    sys.exit("Expected one Rally test binary")
print(paths[0])')
fi
export RALLY_BIN
