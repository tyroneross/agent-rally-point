#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Compare 1, 2 and 4 concurrent Rally assignments through verified integration."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

SCHEMA = json.dumps({
    "type": "object", "required": ["row"], "additionalProperties": False,
    "properties": {"row": {"type": "string", "pattern": "^[A-D],[0-9]+,[0-9]+,[0-9]+$"}},
})
COMPOSE = Path(__file__).resolve().with_name("rally_compose.py")
SOURCE = "zone,base,per_item,cap\n" + "".join(f"{z},0,0,0\n" for z in "ABCD")
EXPECTED = ("A,125,20,360", "B,210,15,480", "C,320,30,750", "D,450,45,960")
PROMPT = ("Return only one CSV row without a header, spaces or markdown. Use a single zone letter, "
          "then base, per item and cap in integer cents. For example, for zone X, base $1.10, "
          "per item $0.05 and cap $6.00 the entire response is X,110,5,600. ")


def command(cwd, *args, env=None, timeout=30):
    return subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True,
                          check=True, timeout=timeout).stdout.strip()


def rally(root, actor, *args):
    env = dict(os.environ, RALLY_DAEMON_AUTOSTART="0", RALLY_TOOL_ID=actor,
               RALLY_SESSION_ID=f"{root.name}-{actor}")
    result = json.loads(command(root, "rally", *args, "--json", env=env))
    if not result["ok"]:
        raise ValueError("Rally refused operation")
    return result["data"]


def generate(root, prompt, model, index):
    if not model:
        return EXPECTED[index], "fixture", 0
    response = json.loads(command(
        root, "claude", "-p", "--model", model, "--restricted", "--no-session-persistence",
        "--output-format", "json", "--json-schema", SCHEMA, "--tools", "", "--", prompt, timeout=180))
    if response.get("is_error") or not response.get("modelUsage"):
        raise ValueError("missing provider evidence")
    return (response["structured_output"]["row"], ",".join(sorted(response["modelUsage"])),
            response.get("total_cost_usd"))


def worker(root, index, model):
    actor = f"worker{index}"
    zone, base, unit, cap = EXPECTED[index].split(",")
    prompt = PROMPT + f"Now for zone {zone} return a row starting with {zone}, and nothing else. Cap ${int(cap)/100:.2f}, base ${int(base)/100:.2f}, per item ${int(unit)/100:.2f}."
    start = time.monotonic()
    event = rally(root, "lead", "say", "handoff", "--tool", "lead", "--target", actor,
                  "--subject", prompt, "--deliver", "local")["say"]["fact"]["event_id"]
    inbox = rally(root, actor, "inbox", "--tool", actor)["inbox"]["items"]
    item, = [m for m in inbox if m["event_id"] == event and m["from"] == "lead"]
    if item["subject"] != prompt:
        raise ValueError("assignment changed")
    rally(root, actor, "say", "handoff", "--tool", actor, "--ref", event, "--target", "lead",
          "--handoff-state", "accepted", "--subject", "accepted", "--deliver", "record")
    candidate = root / f"{zone}.csv"
    row, observed, cost = generate(root, item["subject"], model, index)
    if row != EXPECTED[index]:
        raise ValueError(f"{zone} failed acceptance")
    candidate.write_text(SOURCE.replace(f"{zone},0,0,0", row))
    digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
    reply = rally(root, actor, "say", "artifact", "--tool", actor, "--ref", event,
                  "--subject", f"Verified {zone}", "--evidence", digest)["say"]["fact"]
    return dict(event=event, reply=reply["event_id"], actor=actor, digest=digest,
                model=observed, cost_usd=cost, seconds=time.monotonic()-start)


def verify(data):
    if data != ("zone,base,per_item,cap\n" + "\n".join(EXPECTED) + "\n").encode():
        raise ValueError("integrated table lost or changed required rows")


def trial(root, base, width, model, serial):
    start = time.monotonic()
    file = root / "table.csv"
    claim = rally(root, "lead", "say", "claim", "--tool", "lead", "--scope", "file:table.csv",
                  "--subject", "Integrate verified rates")["say"]["fact"]["event_id"]
    assigned = time.monotonic()
    with ThreadPoolExecutor(max_workers=1 if serial else width) as pool:
        results = list(pool.map(lambda i: worker(root, i, model), range(4)))
    received = time.monotonic()
    refs = [v for r in results for v in ("--ref", r["event"])]
    rows = rally(root, "lead", "replies", *refs)["replies"]["rows"]
    parts = []
    for i, result in enumerate(results):
        row, = [r for r in rows if r["fact"]["event_id"] == result["event"]]
        reply = row["reply_fact"]
        path = root / f"{'ABCD'[i]}.csv"
        if (row["completion_status"] != "evidenced" or reply["tool"] != result["actor"]
                or reply["event_id"] != result["reply"] or result["digest"] not in reply["evidence"]
                or hashlib.sha256(path.read_bytes()).hexdigest() != result["digest"]):
            raise ValueError("missing or inconsistent evidence")
        parts.extend(["--part", f"{i+2}:{i+2}:{path}"])
    preview = subprocess.run([sys.executable, str(COMPOSE.resolve()), "--base", base,
                              "--path", file.name, *parts], cwd=root, capture_output=True,
                             timeout=30, check=True).stdout
    verify(preview)
    rally(root, "lead", "check", "before-write", "--tool", "lead", "--strict", "--path", file.name)
    if command(root, "git", "rev-parse", "HEAD") != base or file.read_text() != SOURCE:
        raise ValueError("destination changed")
    file.write_bytes(preview)
    verify(file.read_bytes())
    finished = time.monotonic()
    rally(root, "lead", "say", "release", "--tool", "lead", "--ref", claim, "--subject", "Verified")
    return dict(seconds=finished-start, setup=assigned-start, work=received-assigned,
                integration=finished-received, assignments=results, passed=True)


def run(width, model, serial):
    with tempfile.TemporaryDirectory(prefix="rally-delivery-") as temp:
        root = Path(temp).resolve()
        (root / "table.csv").write_text(SOURCE)
        command(root, "git", "init", "-q")
        command(root, "git", "add", "table.csv")
        env = dict(os.environ, GIT_AUTHOR_DATE="2026-01-01T00:00:00Z",
                   GIT_COMMITTER_DATE="2026-01-01T00:00:00Z")
        command(root, "git", "-c", "user.name=fixture", "-c", "user.email=test@example.invalid",
                "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null",
                "commit", "-qm", "fixture", env=env)
        base = command(root, "git", "rev-parse", "HEAD")
        record = dict(width=width, base=base, effective=1 if serial else width)
        started = time.monotonic()
        try:
            record.update(trial(root, base, width, model, serial))
        except (ValueError, KeyError, OSError, subprocess.SubprocessError) as exc:
            record.update(passed=False, seconds=time.monotonic()-started, error=str(exc)[:240])
        return record


def summary(runs):
    models = sorted({a["model"] for r in runs for a in r.get("assignments", [])})
    passed = (all(r["passed"] for r in runs) and len({r["base"] for r in runs}) == 1
              and len(models) == 1 and "," not in models[0])
    stats = {}
    if passed:
        for width in (1, 2, 4):
            times = [r["seconds"] for r in runs if r["width"] == width]
            stats[width] = dict(samples=len(times), median=statistics.median(times),
                                minimum=min(times), maximum=max(times))
        for row in stats.values():
            row["speedup"] = stats[1]["median"] / row["median"]
    return dict(passed=passed, observed_models=models, stats=stats,
                failures=sum(not r["passed"] for r in runs))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--claude", metavar="MODEL", help="Use paid Claude CLI calls instead of fixture replies")
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--serial-control", action="store_true", help="Allow only one ready task at all widths")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("rounds must be positive")
    runs = []
    for n in range(args.rounds):
        for width in ([4, 2, 1] if n % 2 else [1, 2, 4]):
            result = run(width, args.claude, args.serial_control)
            runs.append(result)
            print(f"round {n+1} width {width}", result.get("error", result.get("seconds")), file=sys.stderr)
    report = summary(runs)
    report.update(requested_model=args.claude, runs=runs, serial_control=args.serial_control,
                  build=command(Path.cwd(), "rally", "version"))
    print(json.dumps(report))
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
