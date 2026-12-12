#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Replay the wrapper's lifecycle requests in a fresh room. Counts internal framed bytes."""
import argparse
import collections
import concurrent.futures
import json
from pathlib import Path
import statistics
import subprocess
import tempfile
import time


def exercise(root, binary, agents, cycles, compact, cold):
    repo = root / "room"
    repo.mkdir()
    home = root / "home"
    home.mkdir()
    env = dict(HOME=str(home), PATH="/usr/bin:/bin", RALLY_HOOK_COMPACT=str(int(compact)),
               GIT_CONFIG_NOSYSTEM="1")
    subprocess.run(["git", "init", "-q"], env=env, cwd=repo, check=True)

    def call(i, *args):
        return subprocess.check_output([binary, *args], cwd=repo, timeout=25,
                                       env=dict(env, RALLY_SESSION_ID=f"bench-{i}"))

    def cycle(i, phase):
        tool = f"pilot:{i}"
        ops = [("hooks", "status", "--json")]
        if phase == "start":
            ops += [("enter", "--tool", tool, "--session-id", f"bench-{i}", "--json"),
                    ("room", "--json"),
                    ("next", "--tool", tool, "--audit", "--json")]
        ops.append(("status", "read", "--json"))
        if phase == "after-write":
            ops.append(("check", "before-complete", "--tool", tool, "--strict", "--json"))
        if phase != "start":
            ops.append(("next", "--tool", tool, "--audit", "--json"))
        ops.append(("status", "post", "--tool", tool, "--state", "idle", "--json"))
        then = time.perf_counter()
        data = call(i, "hook", "batch", "--gate-hooks", "--counts",
                    ",".join(str(len(op)) for op in ops), "--",
                    *(x for op in ops for x in op), "--timeout-ms", "15000")
        ms = (time.perf_counter() - then) * 1000
        header, body = data.split(b"\n", 1)
        fields = header.split()
        if fields[0] != b"RALLY-HOOK-BATCH/1" or len(fields) != len(ops) + 1:
            raise ValueError("invalid frame")
        offset = 0
        ignored = 0
        for op, item in zip(ops, fields[1:]):
            rc, length = map(int, item.split(b":"))
            if rc:
                raise ValueError((op[0], rc, body[offset:offset+length][-550:]))
            payload = body[offset:offset+length]
            offset += length
            if op[0] == "enter" or op[:2] == ("status", "post"):
                ignored += length
            elif not json.loads(payload)["ok"]:
                raise ValueError("failed read")
        if body[offset:] != b"\n":
            raise ValueError("frame length mismatch")
        return len(data), ignored, ms, len(ops)

    call(0, "init")
    call(0, "daemon", "start")
    try:
        if not cold:
            call(0, "enter", "--tool", "lead:seed", "--json")
        with concurrent.futures.ThreadPoolExecutor(max_workers=agents) as pool:
            rows = []
            for phase in ["start"] + ["idle", "after-write"] * cycles:
                rows.extend(pool.map(lambda i: cycle(i, phase), range(agents)))
        events = [json.loads(line) for path in (repo/".rally/log").glob("*.jsonl")
                  for line in path.read_text().splitlines()]
        active = {e["payload"]["tool"] for e in events if e["event_type"] == "presence"
                  and e["payload"]["subject"] == "state=idle"}
        if active != {f"pilot:{i}" for i in range(agents)}:
            raise ValueError("missing idle heartbeat")
        leads = [e for e in events if e["payload"].get("subject") == "role:lead"]
        if len(leads) != 1:
            raise ValueError("expected one lead")
        sizes, ignored, elapsed, ops = zip(*rows)
        print(json.dumps(dict(agents=agents, batches=len(rows), operations=sum(ops),
                              bytes=sum(sizes), ignored_bytes=sum(ignored),
                              median_ms=round(statistics.median(elapsed), 2),
                              events=collections.Counter(e["event_type"] for e in events))))
    finally:
        call(0, "daemon", "stop")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--bin", type=Path, required=True)
    cli.add_argument("--compact", action="store_true")
    cli.add_argument("--cycles", type=int, default=5)
    cli.add_argument("--cold", action="store_true")
    args = cli.parse_args()
    for n in (2, 4, 6):
        with tempfile.TemporaryDirectory(prefix="rally-traffic-") as folder:
            exercise(Path(folder), args.bin.resolve(strict=True), n, args.cycles, args.compact, args.cold)
