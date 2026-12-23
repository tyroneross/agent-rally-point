#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Wake a trusted decision client for open handoffs and released dependencies."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import selectors
import signal
import sqlite3
import subprocess
import sys
import time


def report(status, **fields):
    print(json.dumps(dict(status=status, **fields)), flush=True)


def read(*args):
    result = subprocess.run(["rally", *args, "--json"], capture_output=True, check=True)
    return json.loads(result.stdout)["data"]


def addressed(tool, page):
    before = None
    while True:
        yield from page["items"]
        cursor = page.get("next_before")
        if cursor is None:
            return
        if before is not None and cursor >= before:
            raise ValueError("inbox cursor did not advance")
        before = cursor
        page = read("inbox", "--tool", tool, "--before", str(before))["inbox"]["addressed_page"]


def stop_group(child):
    # The decision program can launch its own model or verifier.
    try:
        os.killpg(child.pid, signal.SIGTERM)
        try:
            child.wait(timeout=2)
        except subprocess.TimeoutExpired:
            pass
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def invoke(args, request):
    """Accept progress frames followed by one final decision. Bound silent clients."""
    with subprocess.Popen(args.client, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          start_new_session=True) as child, selectors.DefaultSelector() as selector:
        try:
            child.stdin.write((json.dumps(request) + "\n").encode())
            child.stdin.close()
            selector.register(child.stdout, selectors.EVENT_READ)
            deadline = time.monotonic() + args.idle_seconds
            pending = b""
            decision = None
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not selector.select(remaining):
                    raise subprocess.TimeoutExpired(args.client, args.idle_seconds)
                chunk = os.read(child.stdout.fileno(), 4096)
                pending += chunk
                while b"\n" in pending or (not chunk and pending):
                    line, _, pending = pending.partition(b"\n")
                    if not line.strip():
                        continue
                    if decision is not None:
                        raise ValueError("multiple decisions")
                    frame = json.loads(line)
                    if isinstance(frame, dict) and len(frame) == 1 and frame.get("progress") is True:
                        deadline = time.monotonic() + args.idle_seconds
                    else:
                        decision = frame
                if len(pending) > 65536:
                    raise ValueError("oversize client frame")
                if not chunk:
                    code = child.wait(timeout=max(0, deadline - time.monotonic()))
                    if code:
                        raise subprocess.CalledProcessError(code, args.client)
                    return decision
        except BaseException:
            if child.returncode is None:
                stop_group(child)
            raise


def assignment(args, ref):
    rows = read("replies", "--ref", ref)["replies"]["rows"]
    if len(rows) != 1:
        return None
    row = rows[0]
    if (row["event_id"] == ref and row["fact"]["tool"] == args.sender
            and row["fact"]["target"] == args.tool):
        return row["assignment"]
    return None


def recover(args, db, ref, **details):
    # An artifact may already have closed the inbox item before the client died.
    # Never ask the execution client to repeat an interrupted invocation.
    try:
        current = assignment(args, ref)
    except (KeyError, ValueError, OSError, subprocess.CalledProcessError):
        current = None
    if current and current["diagnosis"] in ("result_reported", "late_result"):
        with db:
            db.execute("UPDATE wakes SET state='handled' WHERE ref=? AND state='uncertain'", (ref,))
        report("result_found", event_id=ref, next_action="verify_evidence")
    else:
        report("uncertain", event_id=ref, next_action="inspect_effects", **details)


def reconcile(args, db, page):
    active = None
    for fact in addressed(args.tool, page):
        if (fact["kind"] != "handoff" or fact.get("target") != args.tool
                or fact.get("tool") != args.sender or fact.get("ref")):
            continue
        ref = fact["event_id"]
        previous = db.execute("SELECT state, dependency FROM wakes WHERE ref=?", (ref,)).fetchone()
        if previous:
            state, dependency = previous
            if state != "waiting":
                continue
            if active is None:
                active = {row["event_id"] for row in read("claims")["claims"]["rows"]
                          if not row["expired"]}
            if dependency in active:
                continue

        # A buffered watch page may predate the last invocation.
        current = assignment(args, ref)
        diagnosis = current["diagnosis"] if current else None
        review = diagnosis in ("ack_overdue", "acknowledged", "progress_overdue")
        if not review and diagnosis not in ("awaiting_ack", "accepted"):
            continue
        # Commit before invoking. An uncertain side effect requires reconciliation.
        with db:
            db.execute("INSERT OR REPLACE INTO wakes VALUES (?, 'uncertain', NULL)", (ref,))
        request = dict(event_id=ref, tool=args.tool, sender=args.sender,
                       reason="claim_cleared" if previous else "open")
        if review:
            request.update(reason="reconcile", diagnosis=diagnosis, retry_allowed=False,
                           next_action=current["next_action"])
        try:
            reply = invoke(args, request)
            if isinstance(reply, dict) and len(reply) == 1 and reply.get("handled") is True:
                state, dependency = "handled", None
            elif (isinstance(reply, dict) and set(reply) == {"wait_for_claim"}
                  and isinstance(reply["wait_for_claim"], str) and reply["wait_for_claim"]
                  and (not previous or previous[1] != reply["wait_for_claim"])):
                state, dependency = "waiting", reply["wait_for_claim"]
            else:
                raise ValueError("invalid or repeated decision")
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            recover(args, db, ref, error=type(error).__name__)
            continue
        with db:
            db.execute("UPDATE wakes SET state=?,dependency=? WHERE ref=?", (state, dependency, ref))
        active = None
        report(state, event_id=ref, dependency=dependency)


def watch(args, db):
    delay = 1
    while True:
        started = time.monotonic()
        with subprocess.Popen(["rally", "watch", "--inbox", "--tool", args.tool, "--json"],
                              stdout=subprocess.PIPE, text=True) as stream:
            report("watching", pid=stream.pid)
            try:
                for line in stream.stdout:
                    event = json.loads(line)
                    if event.get("event") == "inbox" and event.get("tool") == args.tool:
                        reconcile(args, db, event["page"])
                        if time.monotonic() - started >= delay:
                            delay = 1
            except (ValueError, KeyError, subprocess.CalledProcessError) as error:
                report("read_error", error=type(error).__name__)
            finally:
                stream.terminate()
        report("reconnecting", delay=delay)
        time.sleep(delay)
        delay = min(delay * 2, 60)


def checkout_id(key, root):
    return f"{key}:{Path.cwd().stat().st_ino}:{root.stat().st_ino}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tool")
    parser.add_argument("--enrollment", help="exact ID from --service list")
    parser.add_argument("--sender")
    parser.add_argument("--idle-seconds", type=int, default=900,
                        help="maximum silence between decision client progress frames (default 900)")
    parser.add_argument("--service", choices=("install", "status", "uninstall", "list", "migrate"),
                        help="manage an opt-in macOS login worker")
    parser.add_argument("client", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not 1 <= args.idle_seconds <= 2147483:
        parser.error("--idle-seconds must be a positive interval supported by the selector")
    if args.client[:1] == ["--"]:
        args.client.pop(0)
    directory = Path.home() / ".rally-continue"
    directory.mkdir(mode=0o700, exist_ok=True)
    if directory.is_symlink() or directory.stat().st_uid != os.getuid() or directory.stat().st_mode & 0o077:
        parser.error("expected a private, owner-only ~/.rally-continue directory")
    if args.service == "list" or (args.enrollment and args.service in ("status", "uninstall")):
        if args.tool or args.sender or args.client or (args.service == "list" and args.enrollment):
            parser.error("use list alone, or select one enrollment by ID")
        import rally_continue_service
        try:
            print(json.dumps(rally_continue_service.registry(args, directory)))
        except (ValueError, OSError, subprocess.TimeoutExpired) as error:
            parser.error(str(error))
        return
    if not args.tool or bool(args.enrollment) != (args.service == "migrate"):
        parser.error("supply --tool and use --enrollment only for migration or lookup")
    if args.service in ("status", "uninstall"):
        if args.sender or args.client:
            parser.error("only --tool is needed for status or uninstall")
    else:
        if not args.sender or not args.client or not Path(args.client[0]).is_absolute():
            parser.error("supply --sender TOOL -- /absolute/path/to/trusted-client [args...]")
        if not os.environ.get("RALLY_SESSION_ID", "").strip():
            parser.error("set a stable RALLY_SESSION_ID for this worker")
    root = subprocess.check_output(["git", "rev-parse", "--path-format=absolute",
                                    "--git-common-dir"], text=True).strip()
    key = hashlib.sha256(json.dumps([str(Path(root).resolve()), args.tool]).encode()).hexdigest()
    pin = os.environ.pop("RALLY_CONTINUE_ROOT", None)
    if pin and pin != checkout_id(key, Path(root)):
        parser.error("checkout changed since enrollment")
    if args.service:
        import rally_continue_service
        try:
            operation = (rally_continue_service.migrate if args.service == "migrate"
                         else rally_continue_service.manage)
            print(json.dumps(operation(args, key, directory, checkout_id(key, Path(root)))))
        except (ValueError, OSError, subprocess.TimeoutExpired) as error:
            parser.error(str(error))
        return
    with (directory / (key + ".lock")).open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error("another host is active for this repository and tool")
        db = sqlite3.connect(directory / (key + ".sqlite"))
        db.execute("CREATE TABLE IF NOT EXISTS wakes(ref TEXT PRIMARY KEY,state TEXT,dependency TEXT)")
        for ref, in db.execute("SELECT ref FROM wakes WHERE state='uncertain'").fetchall():
            recover(args, db, ref)
        watch(args, db)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    main()
