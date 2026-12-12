#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Exercise a standalone CLI in a disposable Git room, without host settings."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def check(condition, label):
    if not condition:
        raise ValueError(label)
    print("PASS", label, flush=True)


def exercise(root, binary):
    repo, home = root / "room", root / "home"
    repo.mkdir()
    home.mkdir()
    env = dict(PATH="/usr/bin:/bin", HOME=str(home), RALLY_HOOKS="off",
               GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
    subprocess.run(["git", "init", "-q"], cwd=repo, env=env, check=True, timeout=15)
    doc = repo / "AGENTS.md"
    doc.write_bytes(b"Keep this note.\n")
    undo = str(root / "setup.json")

    def run(*args, role="writer", code=0):
        result = subprocess.run([binary, *args, "--json"], cwd=repo, timeout=20,
                                env=dict(env, RALLY_SESSION_ID="exercise-" + role),
                                capture_output=True, text=True)
        if result.returncode != code:
            raise ValueError(f"{args} expected exit {code}, got {result.returncode}. "
                             f"{result.stderr[:300]} {result.stdout[:300]}")
        body = json.loads(result.stdout)
        if not code and not body.get("ok"):
            raise ValueError(f"{args} did not complete")
        return body["data"]

    preview = run("init", "--dry-run")["init"]
    check(preview["dry_run"] and not (repo / ".rally").exists()
          and doc.read_bytes() == b"Keep this note.\n" and not (repo / "CLAUDE.md").exists(),
          "Preview left the checkout untouched")
    applied = run("init", "--save-undo", undo)["init"]
    check(all(preview[k] == applied[k] for k in ("manifest", "ignore", "pointers")),
          "Setup matched the preview")
    writer, reviewer = "pilot:writer", "pilot:reviewer"

    def say(role, kind, subject, *args):
        result = run("say", kind, "--tool", "pilot:" + role, "--subject", subject,
                     *args, role=role)["say"]["fact"]
        if result["kind"] != kind:
            raise ValueError(f"Missing {kind} fact")
        return result

    try:
        claim = say("writer", "claim", "Update the guide", "--path", "guide.md")
        check(claim["tool"] == writer, "Writer claimed guide.md")
        (repo / "guide.md").write_text("Getting started\n")
        guard = ("check", "before-write", "--tool", reviewer, "--path", "guide.md", "--strict")
        check(run(*guard, role="reviewer", code=4)["check"]["allow"] is False,
              "Conflicting reviewer write blocked as expected")
        say("writer", "release", "Ready for review", "--ref", claim["event_id"])
        check(run(*guard, role="reviewer")["check"]["allow"] is True,
              "Reviewer allowed after release")
        request = say("writer", "handoff", "Review guide.md", "--target", reviewer)["event_id"]

        def inbox():
            return run("inbox", "--tool", reviewer, role="reviewer")["inbox"]

        check(inbox()["count"] == 1 and inbox()["items"][0]["event_id"] == request,
              "Reading the handoff kept it open")
        say("reviewer", "receipt", "Review accepted", "--ref", request)
        check(inbox()["count"] == 0, "Reviewer acknowledged the exact request")
        evidence = (repo / "guide.md").read_text().strip()
        result = say("reviewer", "artifact", "Reviewed guide.md", "--ref", request,
                     "--evidence", evidence)
        check(result["ref"] == request and evidence in result["evidence"],
              "Review evidence linked to the original handoff")
        run("init", "--undo", undo)
        check(doc.read_bytes() == b"Keep this note.\n" and not (repo / "CLAUDE.md").exists()
              and (repo / "guide.md").exists(), "Undo restored the original note and kept the work")
    finally:
        run("daemon", "stop")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", default="rally", help="Rally executable to check")
    binary = shutil.which(parser.parse_args().bin)
    if not binary:
        parser.error("Install Rally or supply --bin PATH")
    with tempfile.TemporaryDirectory(prefix="rally-exercise-") as scratch:
        exercise(Path(scratch), Path(binary).resolve())
    print("PASS Disposable room removed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, IndexError, subprocess.SubprocessError) as error:
        sys.exit(f"FAIL {error}")
