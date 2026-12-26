#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Explicit, text-only Rally handoffs through a private Engine coordinator."""
import argparse
import contextlib
import fcntl
import json
import os
from pathlib import Path
import plistlib
import runpy
import select
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parent
CORE, ENGINE = ROOT / "rally-core", ROOT / "rally-engine"
STATE = Path.home() / ".local/share/rally-point"
LABEL = "ai.rosslabs.rally-point"
DOMAIN = "gui/" + str(os.getuid())
PLIST = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
ROUTES = {
    "studio-claude": ("claude", "claude-opus-5-5"),
    "book-gemini": ("agy", "gemini-4-neon-high"),
    "studio-gemma": ("harness", "hub/ollama/gemma4:31b"),
    "studio-oss": ("harness", "hub/ollama/gpt-oss:20b"),
}
SENDERS = ("send-studio", "send-book")


def require(test, reason):
    if not test:
        raise ValueError(reason)


class Refused(ValueError):
    """A negative Engine receipt, distinct from transport failure."""


class Hold(Exception):
    """The original room or assignment no longer matches."""


def database():
    db = sqlite3.connect(STATE / "wake.sqlite", timeout=10, isolation_level=None)
    db.row_factory = sqlite3.Row
    db.executescript("""
        CREATE TABLE IF NOT EXISTS requests(
          token TEXT PRIMARY KEY, ref TEXT UNIQUE, room TEXT, inode INTEGER,
          sender TEXT, route TEXT, prompt TEXT, job TEXT, state TEXT, updated INTEGER);
        CREATE TABLE IF NOT EXISTS calls(
          job TEXT PRIMARY KEY, route TEXT, state TEXT, answer TEXT, updated INTEGER);
        CREATE TABLE IF NOT EXISTS runtime(node TEXT PRIMARY KEY, release TEXT, pid INTEGER);
        CREATE TABLE IF NOT EXISTS health(
          role TEXT PRIMARY KEY, state TEXT, updated INTEGER);
    """)
    return db


def point(room, *args, lease=None):
    env = os.environ.copy()
    if lease:
        env.pop("RALLY_MANAGED_SESSION_MODE", None)
        env["RALLY_SESSION_ID"] = "point-worker-" + lease
    output = subprocess.run([CORE, *args, "--json"], env=env, cwd=room,
                            capture_output=True, timeout=20)
    if output.returncode:
        raise ValueError("Rally refused " + args[0] + ". Check the room and original ID.")
    value = json.loads(output.stdout)
    require(value["ok"], "Rally operation failed")
    return value


def handoff(db, argv):
    # No watcher interprets untrusted ledger text as permission to invoke a provider.
    parser = argparse.ArgumentParser(prog="rally wake send", allow_abbrev=False)
    parser.add_argument("--target", required=True, choices=["wake:" + r for r in ROUTES])
    parser.add_argument("--tool", required=True)
    parser.add_argument("--subject", required=True)
    parser.add_argument("--summary", default="")
    parser.add_argument("--ack-within", default="10m")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--deliver", choices=("local",))
    parser.add_argument("--run")
    parser.add_argument("--step")
    args = parser.parse_args(argv)
    route = args.target[5:]
    require(args.tool != args.target and args.subject.strip(), "Choose a distinct sender and task")
    prompt = args.subject + ("\n" + args.summary if args.summary else "")
    require(len(prompt.encode()) <= 8000, "Use at most 8000 UTF-8 bytes for the task")
    room = Path(subprocess.check_output(["git", "rev-parse", "--show-toplevel"],
                                        text=True).strip()).resolve()
    require((room / ".rally").is_dir(), "Initialize the Rally room first")
    token = uuid.uuid4().hex
    db.execute("INSERT INTO requests VALUES (?,NULL,?,?,?,?,?,NULL,'preparing',?)",
               (token, str(room), room.stat().st_ino, args.tool, route, prompt, int(time.time())))
    flags = [a for a in argv if a != "--json"]
    if not args.deliver:
        flags.extend(["--deliver", "local"])
    try:
        output = point(room, "say", "handoff", *flags,
                       "--evidence", "wake-request:" + token)
        fact = output["data"]["say"]["fact"]
        require(fact["tool"] == args.tool and fact["target"] == args.target
                and fact["subject"] == args.subject and not fact.get("ref"), "Unexpected handoff")
        ref = fact["event_id"]
        db.execute("UPDATE requests SET ref=?, state='queued' WHERE token=?", (ref, token))
    except Exception:
        # A CLI timeout may follow a committed request. Reconcile by the private token.
        print("Checking uncertain handoff", token, file=sys.stderr)
        raise
    output["data"]["wake"] = {"state": "queued", "route": route, "ref": ref}
    print(json.dumps(output) if args.json else f"Queued {ref} for {route}")


def read_reply(stream, timeout=35):
    # A partial line is readable even if the peer never sends its newline.
    # Keep one bounded deadline for the complete reply.
    deadline = time.monotonic() + timeout
    buf = bytearray()
    while not buf.endswith(b"\n"):
        left = deadline - time.monotonic()
        require(left > 0 and select.select([stream], [], [], left)[0], "Engine timeout")
        chunk = os.read(stream.fileno(), 65536)
        require(chunk, "Engine disconnected")
        buf.extend(chunk)
        require(len(buf) <= 4194304, "Oversized Engine frame")
    return json.loads(buf)


class Agent:
    """One persistent Engine stream. Reconnect with the same scoped binding."""
    def __init__(self, name, pair_ready):
        self.pair_ready = pair_ready
        self.waiting_for_pair = False
        self.name = name
        self.child = None
        self.deferred = None
        self.refusals = {}

    def close(self):
        if self.child:
            with contextlib.suppress(BrokenPipeError):
                self.child.stdin.close()
            try:
                self.child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.child.kill()
                self.child.wait()
            self.child.stdout.close()
            self.child = None

    def __call__(self, op, **params):
        if not self.child:
            self.child = subprocess.Popen([ENGINE, "agent", self.name, "wake"],
                                          cwd=STATE, stdin=subprocess.PIPE,
                                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.child.stdin.write(json.dumps(dict(op=op, **params)).encode() + b"\n")
        self.child.stdin.flush()
        reply = read_reply(self.child.stdout)
        if reply.get("ok") is False:
            raise Refused("Engine refused " + op)
        require(reply.get("ok") is True, "Invalid Engine reply")
        return reply["data"]


def answer(route, work):
    host, model = ROUTES[route]
    instruction = "Read-only text review. Do not use tools. Answer in under 150 words.\n"
    task = instruction + work["text"]
    if host == "harness":
        cmd = [str(Path.home() / ".local/bin/harness"), "chat", "--json", "--model", model, "-"]
        payload = task
    else:
        cmd = [ENGINE, "consult", host, model, work["id"]]
        payload = json.dumps({"ok": True, "data": {"work": dict(work, text=task)}})
    with tempfile.TemporaryDirectory() as tmp:
        proc = subprocess.run(cmd, cwd=tmp, input=payload, text=True, capture_output=True,
                              timeout=180, env=dict(os.environ, RALLY_HOOKS="off"))
    require(proc.returncode == 0, "Provider did not return an answer")
    reply = json.loads(proc.stdout)
    if host == "harness":
        row, = reply["results"]
        require(row["model"] == model and row["status"] == "completed", "Wrong local route")
        value = row["output"]
    else:
        require(reply["id"] == work["id"] and reply["op"] == "finish", "Wrong Engine receipt")
        value = reply["result"]
    require(isinstance(value, str) and value.strip() and len(value.encode()) <= 8000,
            "No usable model result")
    return value.strip()


def capacity_reserved(route):
    if ROUTES[route][0] != "harness":
        return False
    plan = subprocess.check_output([Path.home() / ".local/bin/hub-models", "route"],
                                   stderr=subprocess.DEVNULL, timeout=15)
    return any(row.get("skip") in ("MLX Serve reserves memory",
                                    "memory pressure unknown or elevated")
               for row in json.loads(plan)["local"])


def paused(agent, sender, route, job=None):
    # Engine runs on Studio. Even a Book-to-Book job crosses Macs.
    if (sender == "send-book" or route.startswith("book-")) and not agent.pair_ready():
        agent.waiting_for_pair = True
        agent.deferred = job
        return True
    return False


def execute(db, agent, work):
    job, route = work["id"], agent.name
    require(work["sender"] in SENDERS and route in ROUTES, "Unknown enrollment")
    if not db.execute("SELECT 1 FROM calls WHERE job=?", (job,)).fetchone():
        if capacity_reserved(route):
            agent.deferred = job
            return
    # A running job can be resumed. Do not reserve its call until eligible.
    if paused(agent, work["sender"], route, job):
        return
    agent.deferred = None
    reserved = db.execute("INSERT OR IGNORE INTO calls VALUES (?,?,'calling',NULL,?)",
                          (job, route, int(time.time()))).rowcount
    if reserved:
        try:
            value = answer(route, work)
        except Exception as exc:
            print("Provider held", route, job, type(exc).__name__, file=sys.stderr, flush=True)
        else:
            db.execute("UPDATE calls SET state='ready',answer=?,updated=? WHERE job=?",
                       (value, int(time.time()), job))
    record = db.execute("SELECT * FROM calls WHERE job=?", (job,)).fetchone()
    require(record["route"] == route, "Mismatched job owner")
    # A release may have changed during a long provider call.
    if paused(agent, work["sender"], route, job):
        return
    if record["state"] == "ready":
        try:
            result = agent("finish", id=job, result=record["answer"])
        except Refused:
            agent.refusals[job] = agent.refusals.get(job, 0) + 1
            if agent.refusals[job] < 3:
                raise
            agent("block", id=job, reason="finish_refused")
            db.execute("UPDATE calls SET state='held',updated=? WHERE job=?", (int(time.time()), job))
            agent.refusals.pop(job)
            return
        agent.refusals.pop(job, None)
        require(result["state"] == "done" and result["id"] == job, "Missing finish receipt")
        db.execute("UPDATE calls SET state='done',answer=NULL,updated=? WHERE job=?",
                   (int(time.time()), job))
    else:
        # Never infer non-execution from a timeout or process death.
        agent("block", id=job, reason="uncertain_provider_call")
        db.execute("UPDATE calls SET state='held',updated=? WHERE job=?", (int(time.time()), job))


def receive(db, agent):
    if time.monotonic() >= getattr(agent, "renew", 0):
        agent("heartbeat")
        agent.renew = time.monotonic() + 25
    if getattr(agent, "deferred", None):
        reply = agent("resume", id=agent.deferred)
    else:
        reply = agent("take")
    work = reply.get("work")
    if not work:
        page = reply["active"]
        while True:
            running = next((item for item in page["items"] if item["state"] == "running"), None)
            if running:
                work = agent("resume", id=running["id"])["work"]
                break
            if page["complete"]:
                break
            page = agent("active", after=page["next_after"], through=page["through"])
    if work:
        db.execute("INSERT OR REPLACE INTO health VALUES (?, 'calling', ?)",
                   (agent.name, int(time.time())))
        execute(db, agent, work)
    return bool(work)


def deliver(db, agent, req):
    room, ref, route = Path(req["room"]), req["ref"], req["route"]
    if not room.is_dir() or room.stat().st_ino != req["inode"]:
        raise Hold("Checkout replaced")
    target = "wake:" + route
    def update(state):
        db.execute("""UPDATE requests SET state=?,updated=?,
            prompt=CASE WHEN ? IN ('done','cancelled') THEN NULL ELSE prompt END WHERE ref=?""",
                   (state, int(time.time()), state, ref))
    if paused(agent, agent.name, route):
        return
    if not req["job"]:
        row, = point(room, "replies", "--ref", ref)["data"]["replies"]["rows"]
        fact = row.get("fact") or {}
        if (not fact or row["reply"]["state"] != "pending"
                or row["assignment"]["diagnosis"] not in ("awaiting_ack", "ack_overdue")):
            update("cancelled")
            return
        require(fact["tool"] == req["sender"] and fact["target"] == target
                and "wake-request:" + req["token"] in fact["evidence"], "Request differs")
        if paused(agent, agent.name, route):
            return
        job = agent("work", pool=route, key=req["token"], text=req["prompt"])["id"]
        db.execute("UPDATE requests SET job=?,state='sent',updated=? WHERE ref=?",
                   (job, int(time.time()), ref))
        return
    job = req["job"]
    status = agent("status", id=job)
    if status["state"] not in ("running", "blocked", "done"):
        return
    require(status["recipient"] == route and status["id"] == job, "Unexpected Engine owner")
    if status["state"] == "running" and req["state"] == "accepted":
        return
    row, = point(room, "replies", "--ref", ref)["data"]["replies"]["rows"]
    fact = row.get("fact") or {}
    if (fact.get("target") != target or fact.get("tool") != req["sender"]
            or "wake-request:" + req["token"] not in fact["evidence"]):
        raise Hold("Original no longer open")
    common = ["--tool", target, "--ref", ref, "--evidence", "engine-job:" + job]
    if row["reply"]["state"] == "pending":
        point(room, "say", "handoff", *common, "--target", req["sender"],
              "--subject", route + " worker took the Engine job",
              "--handoff-state", "accepted", "--deliver", "local", lease=req["token"])
        update("accepted")
    else:
        if "engine-job:" + job not in row["reply_fact"]["evidence"]:
            raise Hold("Different reply")
        if row["reply"]["state"] == "done":
            update("done")
            return
        require(row["reply"]["state"] == "accepted", "Unexpected reply state")
    if status["state"] == "done":
        point(room, "say", "artifact", *common, "--subject=" + status["result"],
              "--evidence", "model-route:" + ROUTES[route][1], lease=req["token"])
        update("done")
    elif status["state"] == "blocked":
        point(room, "say", "handoff", *common, "--target", req["sender"], "--deliver", "local",
              "--handoff-state", "accepted", "--subject",
              "Held for inspection. The model may have run. Check rally wake status before retrying.",
              lease=req["token"])
        update("held")


def recover(db, req):
    # No new handoff is created here. Only recover a unique, exact match.
    room, target = Path(req["room"]), "wake:" + req["route"]
    if not room.is_dir() or room.stat().st_ino != req["inode"]:
        raise Hold("Checkout replaced")
    found = []
    cursor = []
    while True:
        page = point(room, "inbox", "--tool", target, *cursor)["data"]["inbox"]["addressed_page"]
        for fact in page["items"]:
            if (fact.get("tool") == req["sender"] and fact.get("target") == target
                    and fact.get("kind") == "handoff" and not fact.get("ref")
                    and "wake-request:" + req["token"] in fact["evidence"]
                    and (fact["subject"] + ("\n" + fact["summary"] if fact.get("summary") else ""))
                    == req["prompt"]):
                found.append(fact["event_id"])
        if page.get("next_before") is None:
            break
        before = str(page["next_before"])
        if cursor and int(before) >= int(cursor[-1]):
            raise Hold("Inbox cursor stalled")
        cursor = ["--before", before]
    if len(found) != 1:
        raise Hold("No unique committed request")
    db.execute("UPDATE requests SET state='queued',ref=? WHERE token=? AND state='preparing'",
               (found[0], req["token"]))


def dispatch(db, agent):
    rows = db.execute("""SELECT * FROM requests WHERE state IN ('queued','sent','accepted')
        OR (state='preparing' AND updated < ?)""", (int(time.time()) - 30,)).fetchall()
    if not hasattr(agent, "retry"):
        agent.retry = {}
    for req in rows:
        key = req["token"]
        delay, due = agent.retry.get(key, (0, 0))
        if time.monotonic() < due:
            continue
        try:
            if req["state"] == "preparing":
                recover(db, req)
            else:
                deliver(db, agent, req)
        except (Hold, TypeError, AttributeError) as exc:
            db.execute("UPDATE requests SET state='held',updated=? WHERE token=?", (int(time.time()), key))
            print("Held", req["ref"] or key, exc if isinstance(exc, Hold) else "Invalid reply",
                  file=sys.stderr, flush=True)
        except (ValueError, OSError, subprocess.SubprocessError, KeyError) as exc:
            agent.close()
            delay = min(60, 2 * delay or 2)
            agent.retry[key] = delay, time.monotonic() + delay
            if delay == 2:
                print("Reconcile", req["ref"] or key, type(exc).__name__, file=sys.stderr, flush=True)
            continue
        agent.retry.pop(key, None)
    return bool(rows)


def loop(role, pair_ready, sender=False):
    db = database()
    agent = Agent(role, pair_ready)
    delay = 1
    last = time.time()
    # Finish the current operation, then yield to launchd on a release switch.
    while (ROOT.parent / "current").resolve() == ROOT:
        try:
            if time.time() - last > delay + 10:
                # A transport that survived sleep can still be half-open.
                agent.close()
                agent.renew = 0
                agent.retry = {}
                delay = 1
            # Close even idle SSH streams while paused. A resumed worker
            # must bind to the current RPC on Studio.
            agent.waiting_for_pair = False
            busy = False
            if not paused(agent, role, role, agent.deferred):
                busy = dispatch(db, agent) if sender else receive(db, agent)
            state = "retrying" if getattr(agent, "retry", {}) else "online"
            delay = 1 if sender or busy else min(4, delay + 1)
            if agent.waiting_for_pair:
                agent.close()
                agent.renew = 0
                state, delay = "waiting_for_pair", 1 if sender else 4
            elif agent.deferred:
                state, delay = "waiting_for_memory", 15
        except Exception as exc:
            with contextlib.suppress(OSError):
                agent.close()
            agent.deferred = None
            agent.renew = 0
            state = "reconnecting:" + type(exc).__name__
            delay = min(60, delay * 2)
        db.execute("""INSERT INTO health VALUES (?,?,?)
            ON CONFLICT(role) DO UPDATE SET state=excluded.state,updated=excluded.updated
            WHERE state!=excluded.state OR updated < excluded.updated - 15""",
                   (role, state, int(time.time())))
        last = time.time()
        # Recheck the release and wall clock promptly after a long suspension.
        for _ in range(delay):
            time.sleep(1)
            if time.time() - last > delay + 10 or (ROOT.parent / "current").resolve() != ROOT:
                break
    agent.close()


def roles(node):
    return ["send-" + node] + [r for r in ROUTES if r.startswith(node + "-")]


def serve(node):
    with (STATE / "worker.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with contextlib.closing(database()) as db:
            db.execute("INSERT OR REPLACE INTO runtime VALUES (?,?,?)", (node, ROOT.name, os.getpid()))
            db.execute("DELETE FROM health")
        pair_ready = runpy.run_path(str(ROOT / "pair.py"))["ready"]
        threads = [threading.Thread(target=loop, args=(r, pair_ready, r in SENDERS), daemon=True)
                   for r in roles(node)]
        for t in threads:
            t.start()
        while all(t.is_alive() for t in threads):
            time.sleep(2)
        if (ROOT.parent / "current").resolve() == ROOT:
            raise RuntimeError("A worker stopped")
        for t in threads:
            t.join()


def service(action, node):
    entry = Path.home() / ".local/lib/rally-point/current/rally"
    config = dict(Label=LABEL, ProgramArguments=[str(entry), "wake", "serve"],
                  WorkingDirectory=str(STATE), RunAtLoad=True, KeepAlive=True, Umask=0o077,
                  StandardErrorPath=str(STATE / "errors.log"),
                  EnvironmentVariables={"PATH": str(Path.home() / ".local/bin") +
                                        ":/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"})
    PLIST.parent.mkdir(exist_ok=True, parents=True)
    require(not PLIST.is_symlink(), "Unexpected login item link")
    if PLIST.exists():
        require(plistlib.loads(PLIST.read_bytes()) == config, "Different login job owns this label")
    enroll = runpy.run_path(str(ROOT / "session.py"))["enroll"]
    target = DOMAIN + "/" + LABEL
    report = subprocess.run(["launchctl", "print", target], capture_output=True, text=True)
    loaded = report.returncode == 0
    if loaded:
        require(PLIST.exists() and f"path = {PLIST}\n" in report.stdout,
                "Unrelated service owns " + LABEL)
    if action == "start":
        if not PLIST.exists():
            with PLIST.open("xb") as dest:
                plistlib.dump(config, dest)
        if not loaded:
            subprocess.run(["launchctl", "bootstrap", DOMAIN, PLIST], check=True)
        enroll(PLIST, True)
    else:
        if loaded:
            subprocess.run(["launchctl", "bootout", target], check=True)
        enroll(PLIST, False)
        PLIST.unlink(missing_ok=True)
    print(json.dumps({"service": action, "node": node}))


def main(argv):
    os.umask(0o077)
    if argv[:1] == ["routes"]:
        print(json.dumps(ROUTES, indent=2))
        return
    if not argv or argv[0] in ("-h", "--help"):
        print("rally wake send --tool ID --target wake:ROUTE --subject TEXT [--json]\n"
              "rally wake routes | status | start | stop\n"
              "rally wake sessions install | status | uninstall   Manage a coding room\n"
              "rally wake check | repair   Verify or restore the approved release\n"
              "rally wake engine COMMAND  Inspect the app coordinator\n"
              "Only send text approved for that model. Results return via rally replies.")
        return
    require(STATE.is_dir() and not STATE.is_symlink() and STATE.stat().st_uid == os.getuid()
            and not STATE.stat().st_mode & 0o077, "Use a private app directory")
    os.environ["RALLY_ENGINE_HOME"] = str(STATE / "engine")
    node = (STATE / "node").read_text().strip()
    require(node in ("studio", "book"), "Unknown node")
    db = database()
    if argv[0] in ("send", "handoff"):
        handoff(db, argv[3:] if argv[0] == "handoff" else argv[1:])
    elif argv == ["serve"]:
        serve(node)
    elif argv in (["start"], ["stop"]):
        with (ROOT.parent / "install.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            service(argv[0], node)
    elif argv == ["status"]:
        now = int(time.time())
        health = {row["role"]: dict(row) for row in db.execute("SELECT * FROM health")}
        for role in roles(node):
            row = health.setdefault(role, dict(role=role, state="not_started", updated=0))
            row["stale"] = now - row["updated"] > (200 if row["state"] == "calling" else 60)
        active = db.execute("SELECT * FROM runtime WHERE node=?", (node,)).fetchone()
        job = subprocess.run(["launchctl", "print", DOMAIN + "/" + LABEL], capture_output=True)
        running = bool(active and any(line.strip() == "pid = " + str(active["pid"])
                                      for line in job.stdout.decode(errors="replace").splitlines()))
        if not running:
            for row in health.values():
                row.update(state="stopped", stale=True)
        guard = {}
        with contextlib.suppress(OSError, ValueError):
            guard = json.loads((ROOT.parent / "guard.json").read_bytes())
        if not isinstance(guard, dict):
            guard = {}
        guard["current"] = (guard.get("release") == ROOT.name and guard.get("ok") is True
                            and now - guard.get("checked", 0) < 100)
        print(json.dumps(dict(node=node, release=ROOT.name, now=now, guard=guard,
            worker_release=active["release"] if running else None,
            worker_pid=active["pid"] if running else None,
            workers=list(health.values()),
            requests=[dict(r) for r in db.execute(
                "SELECT ref,route,job,state,updated FROM requests ORDER BY updated DESC LIMIT 20")],
            calls=[dict(r) for r in db.execute(
                "SELECT job,route,state,updated FROM calls ORDER BY updated DESC LIMIT 20")]), indent=2))
    else:
        raise ValueError("See rally wake --help")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (ValueError, OSError, subprocess.SubprocessError, sqlite3.Error) as error:
        sys.exit(str(error))
