#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Read-only event review. Emit a private CSV without message bodies or paths."""
import argparse
import csv
from collections import Counter, defaultdict
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re

# These are protocol roles, not claims about the author's intent or a human reader.
ROLES = {
    "presence": ("Declare participation", "Roster and freshness", "Agent may disappear or appear stale"),
    "read": ("Save progress", "Reader position", "Already seen items may resurface"),
    "risk": ("Record a warning", "Risk review", "A hazard or its recurrence may be missed"),
    "claim": ("Reserve scope", "Write conflict checks", "Competing edits may proceed"),
    "claim.renewed": ("Extend ownership", "Lease freshness", "An active claim may look expired"),
    "claim.expired": ("Record lease expiry", "Ownership review", "Expired work may look current"),
    "release": ("End ownership", "Unblock another writer", "A claim may stay active"),
    "artifact": ("Share evidence", "Review or verification", "Evidence or provenance may be lost"),
    "wake": ("Request attention", "Notify target", "A pending request may be delayed"),
    "handoff": ("Assign follow-up", "Addressed obligation", "No durable request for the recipient"),
    "receipt": ("Acknowledge a request", "Correlate response", "Acknowledgment becomes uncertain"),
    "resolve": ("Close an issue", "Update open work", "Resolved work may stay open"),
    "decision": ("Record a choice", "Coordinate direction", "Agents may repeat a decision"),
    "session": ("Track session", "Route work", "Session routing may be stale"),
    "session.closed": ("Mark exit", "Retire session", "Dead session may still receive work"),
    "backlog-item": ("Track queued work", "Prioritization", "Queue history may be incomplete"),
    "blocker": ("Report impediment", "Escalation", "Blocked work may go unnoticed"),
    "lesson": ("Save learning", "Reuse prior findings", "A mistake may recur"),
    "mission": ("Record shared goal", "Align tasks", "Agents may work toward different goals"),
    "standby": ("Signal availability", "Scheduling", "Capacity may be misread"),
}


def classify(kind, fact):
    subject = fact.get("subject") or ""
    if kind == "presence" and subject.startswith("state="):
        state = subject.split(" | ")[0]
        label = state if state in {"state=idle", "state=working", "state=blocked", "state=done"} else "agent state"
        return ("Report " + label, "State and liveness",
                "State or wake time may be stale")
    if kind == "risk":
        for tag, reason in [("duplicate-active-squad-id", "Flag identity conflict"),
                            ("unmanaged-agent", "Flag unmanaged participant"),
                            ("external-intake", "Flag external intake")]:
            if subject.startswith(tag + ":"):
                return (reason, *ROLES[kind][1:])
    return ROLES.get(kind, ("Unknown", "Requires inspection", "Unknown impact"))


def priority(kind, fact, projected):
    """Conservative triage. Historical severity alone does not establish current urgency."""
    if "active_blockers" in projected:
        return "Check now", "Room still lists a blocker. Confirm before closing"
    if kind == "blocker" or fact.get("severity") in {"stop", "critical", "high"}:
        return "Safety", "Blocker or elevated severity. Verify outcome before suppressing"
    if kind == "decision" and fact.get("subject") in {"role:lead", "role:lead:relinquished"}:
        return "Authority", "Determines who may direct work"
    if kind == "mission" or fact.get("status") in {"binding", "retraction"}:
        return "Authority", "Changes the goal, rule or validity of past evidence"
    if kind in {"claim", "release", "claim.renewed", "claim.expired"}:
        return "Ownership", "Determines whether a competing edit is safe"
    if kind in {"handoff", "receipt", "resolve"}:
        return "Obligation", "Preserves assignment, acknowledgment or closure"
    if "system_health" in projected:
        return "Health", "Check routing, identity or version before relying on delivery"
    if kind == "session.closed" or (kind == "session" and fact.get("status") in {"closed", "stopped"}):
        return "Routing", "Prevents routing to a departed session"
    if kind == "presence" and (fact.get("subject") or "").split(" | ")[0] in {"state=done", "state=blocked"}:
        return "Transition", "Signals completion or inability to proceed"
    if kind in {"artifact", "decision", "risk", "backlog-item"} and re.search(
            r"\b(release block|no[- ]go|do not (?:merge|push|ship|deploy|publish|tag)|"
            r"critical|blocker|data loss|clobber|p0|rollback|security breach|stop work)\b",
            fact.get("subject") or "", re.IGNORECASE):
        return "Review wording", "Possible hold or severe problem. Check context and superseding evidence"
    return "Context", "Check dependencies and freshness before combining"


def audit(root, out, room=None):
    projected = defaultdict(list)
    if room:
        snapshot = json.loads(room.read_text())["data"]["room"]
        for field in ("active_blockers", "active_claims", "current_risks", "open_handoffs", "system_health"):
            for row in snapshot[field]:
                projected[row["event_id"]].append(field)
    priorities, repeats, last_presence = Counter(), Counter(), {}
    events, uses = [], defaultdict(list)
    seen = set()
    files = sorted(root.glob("*.jsonl"))
    for path in files:
        with path.open("rb") as stream:
            for number, raw in enumerate(stream, 1):
                entry = json.loads(raw)
                f = entry["payload"]
                eid = f["event_id"]
                if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.:-]*", eid) or eid in seen:
                    raise ValueError(f"ambiguous event at line {number}")
                seen.add(eid)
                stamp = entry["occurred_at"].replace("Z", "+00:00")
                stamp = re.sub(r"^(\d{4}-\d\d-\d\d) (\d):", r"\1 0\2:", stamp)
                when = datetime.fromisoformat(stamp.replace(" +00:00:00", "+00:00"))
                kind = entry["event_type"]
                if kind.replace("-", "_") != f["kind"] or not re.fullmatch(r"[a-z][a-z0-9._-]*", kind):
                    raise ValueError(f"unexpected kind at line {number}")
                if f.get("ref"):
                    uses[f["ref"]].append((when, kind, eid, f.get("tool")))
                events.append((when, len(events), eid, kind, len(raw), f, path.stem, number))
    if not events:
        raise ValueError("no active JSONL events")
    totals, sizes, verdicts, previous = Counter(), Counter(), Counter(), {}
    with os.fdopen(os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(["event_id", "timestamp", "kind", "bytes", "stream_hash", "line",
                         "purpose_inferred", "coordination_role", "observed_followup",
                         "first_followup_id", "other_tool_refs", "value_assessment", "loss_if_omitted",
                         "session_identified", "similar_prior_id", "seconds_since_similar", "recommendation",
                         "priority", "why_protect", "room_snapshot", "repeat_check"])
        for when, _, eid, kind, size, f, stream, number in sorted(events):
            refs = [x for x in uses[eid] if x[0] >= when]
            others = sum(bool(t and f.get("tool") and t != f["tool"]) for _, _, _, t in refs)
            purpose, role, loss = classify(kind, f)
            signature = {k: v for k, v in f.items() if k not in ("created_at", "seq", "event_id", "thread_id")}
            key = (stream, json.dumps(signature, sort_keys=True))
            prior = previous.get(key)
            previous[key] = (when, eid)
            gap = (when - prior[0]).total_seconds() if prior else None
            assessment = "Cross-tool reference" if others else "Linked event" if refs else "Use unobserved"
            recommendation = "Keep"
            if not refs and gap is not None and gap < 60 and kind in {"presence", "read", "risk", "wake"}:
                recommendation = "Review repeat. Check intervening changes and deadlines"
            elif not refs and kind not in ROLES:
                recommendation = "Inspect unknown role"
            fields = projected[eid]
            level, protect = priority(kind, f, fields)
            priorities[level] += 1
            owner = (stream, f.get("tool"), f.get("from_session_id"))
            check = ""
            if recommendation.startswith("Review"):
                if not f.get("from_session_id"):
                    check = "Unknown session"
                elif kind != "presence":
                    check = "Check delivery and recurrence"
                elif last_presence.get(owner) != prior[1]:
                    check = "Intervening presence"
                elif (f.get("subject") or "").startswith("state="):
                    check = "Repeated status. Check freshness and leases"
                else:
                    check = "Other presence"
                repeats[check] += 1
            if level != "Context":
                recommendation = "Protect"
            if kind == "presence":
                last_presence[owner] = eid
            totals[kind] += 1
            sizes[kind] += size
            verdicts[assessment] += 1
            verdicts[recommendation] += 1
            writer.writerow([eid, when.isoformat(), kind, size, hashlib.sha256(stream.encode()).hexdigest()[:16],
                             number, purpose, role, json.dumps(Counter(x[1] for x in refs), sort_keys=True),
                             min(refs)[2] if refs else "", others, assessment, loss,
                             bool(f.get("from_session_id")), prior[1] if prior else "", gap, recommendation,
                             level, protect, " ".join(fields), check])
    print(json.dumps(dict(files=len(files), events=len(events), bytes=sum(sizes.values()),
                          counts=totals, by_kind_bytes=sizes, assessments=verdicts, priorities=priorities, repeats=repeats), indent=2))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--log", type=Path, default=Path(".rally/log"))
    cli.add_argument("--out", type=Path, required=True)
    cli.add_argument("--room", type=Path, help="Optional same-repository rally room --json snapshot")
    args = cli.parse_args()
    audit(args.log, args.out, args.room)
