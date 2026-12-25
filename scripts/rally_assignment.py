#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Transfer one marked handoff and its checkpoints between trusted checkouts.

Use an exclusive enrolled Engine session per handoff. Import creates a local
handoff only. No remote text is executed, no claims are granted, and a report
is only recorded on the origin with explicit --record. See docs/ASSIGNMENT-LIFECYCLE.md.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

PROTOCOL = "rally.assignment.v1"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def call(*argv, data=None, env=None):
    return subprocess.run(argv, input=data, env=env, stdout=subprocess.PIPE, check=True).stdout


def rally(*args, env=None):
    row = json.loads(call("rally", *args, "--json", env=env))
    require(row.get("ok") is True, "Rally rejected the operation")
    return row["data"]


def proxy_say(session, proxy, kind, *args):
    # A shell may also be the requester or worker. Give only the proxy child
    # a separate, stable lease across imports, acceptance and completion.
    env = os.environ.copy()
    env.pop("RALLY_MANAGED_SESSION_MODE", None)
    key = json.dumps([session, proxy]).encode()
    env["RALLY_SESSION_ID"] = "transfer-" + hashlib.sha256(key).hexdigest()
    return rally("say", kind, "--tool", proxy, *args, env=env)


def once(directory, identity, operation=None):
    """Reserve before an external effect. Never auto-retry an uncertain write."""
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    name = hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()
    record = directory / name
    if operation is None:
        require(record.is_file(), "receive before reporting")
        return json.loads(record.read_text())
    try:
        handle = record.open("x")
    except FileExistsError:
        raw = record.read_text()
        require(raw, "operation in progress or uncertain; inspect both inboxes before retry")
        return dict(json.loads(raw), replayed=True)
    with handle:
        os.fsync(handle.fileno())
        parent = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(parent)
        finally:
            os.close(parent)
        result = operation()
        handle.write(json.dumps(result))
        handle.flush()
        os.fsync(handle.fileno())
    return result


def handoff(event, sender, target):
    row = rally("replies", "--ref", event)["replies"]["rows"][0]
    fact = row.get("fact") or {}
    require((fact.get("event_id"), fact.get("kind"), fact.get("tool"), fact.get("target"))
            == (event, "handoff", sender, target), "wrong handoff or actors")
    return row


def record_report(report, proxy, directory):
    """Mirror a reviewed peer checkpoint under a dedicated proxy, never a local worker."""
    link = report["binding"]
    state = report["state"]
    require(state == "accepted" or (state == "done" and report.get("completion") == "evidenced"
                                  and "candidate" in report), "no admissible proxy update")
    content = json.dumps(report, sort_keys=True).encode()
    digest = hashlib.sha256(content).hexdigest()

    def append():
        common = ["--ref", link["event_id"],
                  "--subject=Peer reported: " + report["subject"],
                  "--evidence", "peer-reply:" + report["reply_id"],
                  "--evidence", "report-sha256:" + digest]
        if state == "accepted":
            data = proxy_say(link["session"], proxy, "handoff", *common, "--target", link["sender"],
                             "--handoff-state", "accepted", "--deliver", "record")
        else:
            data = proxy_say(link["session"], proxy, "artifact", *common)
        return {"event_id": data["say"]["fact"]["event_id"], "digest": digest}

    result = once(directory, ["record", link["session"], report["reply_id"]], append)
    require(result["digest"] == digest, "changed proxy update")
    return result


def transfer(a):
    def network(verb, *args, data=None):
        return json.loads(call("rally-engine", "network", verb, a.session, *args, data=data))

    proxy = "peer:" + a.sender
    require(a.worker not in (a.sender, proxy), "distinct actors required")
    require(a.after >= 0 and (not a.after or a.action == "collect"), "invalid cursor")
    path = Path(a.path)
    require(not path.is_absolute() and ".." not in path.parts and a.path == path.as_posix()
            and path.is_file() and path.resolve() == Path.cwd() / path, "unsafe path")
    call("git", "--literal-pathspecs", "ls-files", "--error-unmatch", "--", a.path)
    require(call("git", "rev-parse", "--show-prefix").strip() == b"", "run at checkout root")
    require(call("git", "rev-parse", "HEAD").decode().strip() == a.base, "wrong base")
    entry = call("git", "--literal-pathspecs", "ls-tree", "-z", "HEAD", "--", a.path)
    require(entry.startswith((b"100644 blob ", b"100755 blob ")), "expected regular file in base")
    binding = dict(session=a.session, repo=a.repo, task=a.task, event_id=a.event,
                   sender=a.sender, worker=a.worker, base=a.base, path=a.path)
    journal = Path(call("git", "rev-parse", "--git-common-dir").decode().strip()) / "rally-transfer"
    page = network("inbox", "--after", str(a.after))
    require(page["repo"] == a.repo and page["task"] == a.task, "wrong enrolled scope")
    if a.action == "collect":
        destination = "peer:" + a.worker
        origin = handoff(a.event, a.sender, destination)["fact"]
        tags = origin["evidence"]
        for prefix, value in [("repo:", a.repo), ("task:", a.task), ("forward:", a.session),
                              ("base:", a.base), ("path:", a.path)]:
            require([t for t in tags if t.startswith(prefix)] == [prefix + value],
                    "origin does not authorize this session")
        reports = []
        for item in page["items"]:
            report = json.loads(item["text"])
            require(report.get("protocol") == PROTOCOL and report.get("binding") == binding,
                    "unexpected reply scope")
            require(all(isinstance(report.get(k), str) and report[k]
                        for k in ("local_id", "reply_id", "state", "subject")), "missing report fields")
            if "candidate" in report:
                candidate = report["candidate"]
                require(report["completion"] == "evidenced" and report["state"] == "done"
                        and candidate["path"] == a.path and isinstance(candidate["text"], str),
                        "invalid candidate")
            reports.append(dict(seq=item["seq"], report=report))
        if a.record:
            require(len(reports) == 1, "record only one reviewed report at a time; select with --after")
            reports[0]["recorded"] = record_report(reports[0]["report"], destination, journal)
        return {"reports": reports, "verification_required": True}

    require(a.after == 0 and page["items"] and page["items"][0]["seq"] == 1,
            "expected initial forwarded handoff")
    frame = json.loads(page["items"][0]["text"])
    require(frame.get("event_id") == a.event and isinstance(frame.get("subject"), str)
            and frame["subject"].strip(), "unexpected handoff")
    marker = "remote:" + a.event

    def receive():
        result = proxy_say(a.session, proxy, "handoff", "--target", a.worker,
                           "--deliver", "local", "--subject=" + frame["subject"],
                           "--evidence", marker, "--evidence", "base:" + a.base)
        return {"binding": binding, "local_id": result["say"]["fact"]["event_id"]}

    # One import per local session, even if a later caller changes the worker.
    local = once(journal, ["receive", a.session], receive if a.action == "receive" else None)
    require(local["binding"] == binding, "session already bound to another assignment")
    row = handoff(local["local_id"], proxy, a.worker)
    require(marker in row["fact"]["evidence"] and row["fact"]["subject"] == frame["subject"],
            "local handoff mismatch")
    if a.action == "receive":
        return local
    reply = row.get("reply_fact") or {}
    require(reply.get("tool") == a.worker and reply.get("ref") == local["local_id"],
            "no correlated worker response")
    report = dict(protocol=PROTOCOL, binding=binding, local_id=local["local_id"],
                  reply_id=reply["event_id"], state=row["reply"]["state"],
                  subject=reply["subject"], completion=row.get("completion_status"))
    if a.candidate:
        require(reply["kind"] == "artifact" and row.get("completion_status") == "evidenced",
                "candidate requires linked evidence")
        require(path.stat().st_size <= 6144, "oversized candidate")
        report["candidate"] = {"path": a.path, "text": path.read_bytes().decode()}
    payload = json.dumps(report, ensure_ascii=False, sort_keys=True).encode()
    require(len(payload) <= 6144, "report exceeds Engine limit")
    digest = hashlib.sha256(payload).hexdigest()
    result = once(journal, ["report", a.session, reply["event_id"]],
                  lambda: dict(network("send", data=payload), payload_hash=digest))
    require(result["payload_hash"] == digest, "reply already sent with a different payload")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["receive", "report", "collect"])
    for key in ["session", "repo", "task", "sender", "worker", "event", "base", "path"]:
        parser.add_argument("--" + key, required=True)
    parser.add_argument("--record", action="store_true",
                        help="mirror one reviewed report as the enrolled peer proxy")
    parser.add_argument("--candidate", action="store_true", help="include the entire reviewed UTF-8 file named by --path")
    parser.add_argument("--after", type=int, default=0, help="last processed collect sequence")
    args = parser.parse_args()
    if (args.candidate and args.action != "report") or (args.record and args.action != "collect"):
        parser.error("invalid candidate or cursor")
    try:
        print(json.dumps(transfer(args)))
    except (ValueError, KeyError, IndexError, TypeError, AttributeError, OSError,
            subprocess.CalledProcessError) as exc:
        parser.error(str(exc) if not isinstance(exc, subprocess.CalledProcessError)
                     else "command failed; reconcile any outstanding write")


if __name__ == "__main__":
    main()
