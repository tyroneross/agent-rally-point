#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Release Rally Point and Engine together on an enrolled pair of Macs."""
import argparse
import fcntl
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
HOME = Path.home()
BASE = HOME / ".local/lib/rally-point"
LEASE = 85
PYTHON = "/usr/bin/python3"
ERRORS = (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError)


def require(test, reason):
    if not test:
        raise ValueError(reason)


def read(name):
    path = BASE / name
    st = path.lstat()
    require(not path.is_symlink() and path.is_file() and st.st_uid == os.getuid()
            and not st.st_mode & 0o077, "Untrusted " + name)
    return json.loads(path.read_bytes())


def encode(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":")).encode()


def save(name, data):
    if name == "pair-lease.json":
        data = dict(data, proof=tag(config(), data))
    with tempfile.NamedTemporaryFile(dir=BASE, delete=False) as f:
        try:
            f.write(encode(data))
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, BASE / name)
        finally:
            Path(f.name).unlink(missing_ok=True)


def decision(d):
    require(type(d) is dict and set(d) == {"generation", "release"}
            and type(d["generation"]) is int and d["generation"] > 0
            and re.fullmatch("[0-9a-f]{64}", d["release"]), "Invalid release decision")
    return d


def compatible(old, new):
    decision(old)
    decision(new)
    require(old == new or new["generation"] == old["generation"] + 1,
            "Stale, conflicting or skipped generation. Check both release records.")


def config():
    cfg = read("pair.json")
    node = (HOME / ".local/share/rally-point/node").read_text().strip()
    require(node in ("studio", "book") and cfg["node"] == node, "Wrong release destination")
    require(re.fullmatch("[0-9a-f]{64}", cfg["key"]), "Invalid pairing key")
    if node == "studio":
        require(re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", cfg["peer"]), "Invalid SSH alias")
    return cfg


def ready():
    """Hot path for native delivery and Engine. Missing enrollment state fails closed."""
    try:
        if not any(os.path.lexists(BASE / n) for n in ("pair.json", "desired.json", "pair-lease.json")):
            return True
        cfg = config()
        d = decision(read("desired.json"))
        lease = read("pair-lease.json")
        require(isinstance(lease, dict), "Invalid confirmation")
        proof = lease.pop("proof")
        return (hmac.compare_digest(proof, tag(cfg, lease))
                and lease["decision"] == d and lease["node"] == cfg["node"]
                and 0 <= time.time() - lease["checked"] < LEASE
                and read("approved-release")["release"] == d["release"]
                and HERE == BASE / d["release"] == (BASE / "current").resolve(strict=True))
    except ERRORS:
        return False


def bundle(root, release, probe=False):
    # Always use the already installed verifier before loading staged code.
    installer = runpy.run_path(str(HERE / "install.py"))
    installer["verify"](root, release, probe=probe)
    return (*installer["FILES"], "manifest.json")


def stage(source, d):
    target = BASE / d["release"]
    files = bundle(source, d["release"], True)
    if not os.path.lexists(target):
        with tempfile.TemporaryDirectory(dir=BASE) as tmp:
            staged = Path(tmp) / "release"
            staged.mkdir(mode=0o700)
            for name in files:
                shutil.copy2(source / name, staged / name)
            bundle(staged, d["release"])
            staged.rename(target)
    bundle(target, d["release"])


def record(d):
    compatible(read("desired.json"), d)
    root = BASE / d["release"]
    bundle(root, d["release"])
    if read("desired.json") != d:
        (BASE / "pair-lease.json").unlink(missing_ok=True)
        save("desired.json", d)


def apply(d):
    record(d)
    root = BASE / d["release"]
    if read("approved-release")["release"] != d["release"]:
        installer = runpy.run_path(str(root / "install.py"))
        installer["activate"](d["release"], None, None, supervise=True, pair_decision=d)


def runtime(d):
    root = BASE / d["release"]
    require(read("desired.json") == d and read("approved-release")["release"] == root.name
            and (BASE / "current").resolve(strict=True) == root, "Release switch pending")
    bundle(root, root.name)
    for name in ("rally", "rally-engine"):
        require((HOME / ".local/bin" / name).resolve(strict=True) == root / name,
                "Command link needs repair")
    info = json.loads(subprocess.check_output([PYTHON, "-IB", root / "wake.py", "status"], timeout=10))
    node = config()["node"]
    require(info["node"] == node and info["worker_release"] == root.name and info["worker_pid"]
            and info["guard"].get("current") and info["workers"]
            and all(not item["stale"] for item in info["workers"]),
            "Waiting for the wake worker to load the release")
    service = runpy.run_path(str(root / "session.py"))
    delivery = {}
    for file in (BASE / "services").glob("ai.rosslabs.rally-delivery.*.plist"):
        pid = service["running_pid"](service["launch"]("print", service["DOMAIN"] + "/" + file.stem))
        require(pid and service["executable"](pid) == root / "rally-core",
                "Waiting for enrolled delivery to load the release")
        delivery[file.stem] = pid
    return dict(node=node, worker=info["worker_pid"], release=root.name, delivery=delivery,
                roles={item["role"]: item["state"] for item in info["workers"]})


def tag(cfg, request):
    return hmac.new(bytes.fromhex(cfg["key"]), encode(request), hashlib.sha256).hexdigest()


def receive(cfg, stream):
    require(cfg["node"] == "book", "Only the enrolled MacBook accepts releases")
    packet = json.loads(stream.readline(4096))
    req = packet["request"]
    require(hmac.compare_digest(tag(cfg, req), packet["tag"])
            and abs(time.time() - req["at"]) <= 60, "Untrusted or expired request")
    d = decision(req["decision"])
    compatible(read("desired.json"), d)
    action = req["action"]
    result = {}
    if action == "prepare":
        result["staged"] = False
        if os.path.lexists(BASE / d["release"]):
            bundle(BASE / d["release"], d["release"], True)
            result["staged"] = True
    elif action == "stage":
        names = (*runpy.run_path(str(HERE / "install.py"))["FILES"], "manifest.json")
        with tempfile.TemporaryDirectory(dir=BASE) as tmp:
            for name in names:
                size = req["sizes"][name]
                require(type(size) is int and 0 < size <= 128 * 1024**2, "Invalid file size")
                data = stream.read(size)
                require(len(data) == size, "Incomplete transfer")
                path = Path(tmp) / name
                path.write_bytes(data)
                path.chmod(0o700)
            stage(Path(tmp), d)
        result["staged"] = True
    elif action == "commit":
        record(d)
    elif action == "confirm":
        if not os.path.lexists(BASE / d["release"]):
            return receipt(cfg, req, {"missing": True})
        apply(d)
        result = runtime(d)
    elif action == "renew":
        require(read("desired.json") == d, "Wrong active generation")
        result = runtime(d)
        save("pair-lease.json", dict(decision=d, node="book", checked=int(time.time())))
    else:
        raise ValueError("Unknown pair action")
    return receipt(cfg, req, result)


def receipt(cfg, req, result):
    reply = dict(nonce=req["nonce"], decision=req["decision"], result=result)
    return dict(reply=reply, tag=tag(cfg, reply))


# A redirected current link or damaged peer must not select the receiver.
RECEIVER = """
import hashlib, json, os, re, runpy, sys
from pathlib import Path
base = Path.home() / ".local/lib/rally-point"
pin = base / "approved-release"
if pin.is_symlink() or pin.stat().st_uid != os.getuid() or pin.stat().st_mode & 0o077:
    sys.exit("Untrusted peer pin")
release = json.loads(pin.read_bytes())["release"]
if not re.fullmatch("[0-9a-f]{64}", release):
    sys.exit("Invalid peer release")
root = base / release
manifest = (root / "manifest.json").read_bytes()
if root.is_symlink() or hashlib.sha256(manifest).hexdigest() != release:
    sys.exit("Invalid peer manifest")
for name in ("pair.py", "install.py"):
    path = root / name
    if path.is_symlink() or hashlib.sha256(path.read_bytes()).hexdigest() != json.loads(manifest)[name]:
        sys.exit("Invalid peer manager")
sys.argv = ["pair.py", "receive"]
runpy.run_path(str(root / "pair.py"), run_name="__main__")
"""


def remote(cfg, action, d):
    req = dict(action=action, at=int(time.time()), nonce=secrets.token_hex(16), decision=d)
    data = b""
    if action == "stage":
        root = BASE / d["release"]
        names = bundle(root, root.name)
        req["sizes"] = {name: (root / name).stat().st_size for name in names}
        data = b"".join((root / name).read_bytes() for name in names)
    packet = encode(dict(request=req, tag=tag(cfg, req))) + b"\n" + data
    cmd = ["/usr/bin/ssh", "-T", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
           "-oConnectTimeout=5", "-oClearAllForwardings=yes", cfg["peer"],
           'exec /usr/bin/python3 -IB -c ' + shlex.quote(RECEIVER)]
    proc = subprocess.run(cmd, input=packet, capture_output=True, timeout=45)
    require(proc.returncode == 0, "MacBook unavailable or refused " + action + ". " +
            proc.stderr.decode(errors="replace")[-240:])
    response = json.loads(proc.stdout)
    reply = response["reply"]
    require(hmac.compare_digest(tag(cfg, reply), response["tag"])
            and reply["nonce"] == req["nonce"] and reply["decision"] == d, "Invalid MacBook receipt")
    return reply["result"]


def reconcile(cfg, d, source=None):
    require(cfg["node"] == "studio", "Publish releases from the Studio")
    old = decision(read("desired.json"))
    compatible(old, d)
    if source:
        stage(source, d)
    root = BASE / d["release"]
    bundle(root, root.name)
    if old != d:
        # Finish a previously interrupted decision even if its worker never started.
        # A rollback can then advance from the same generation on both machines.
        remote(cfg, "commit", old)
        if not remote(cfg, "prepare", d)["staged"]:
            require(remote(cfg, "stage", d)["staged"], "Peer staging failed")
        record(d)
    if read("approved-release")["release"] != root.name or old != d:
        # Persist the exact target on BOTH Macs and invalidate both leases first.
        remote(cfg, "commit", d)
        apply(d)
    local = runtime(d)
    peer = remote(cfg, "confirm", d)
    if peer.get("missing"):
        require(remote(cfg, "stage", d)["staged"], "Peer restaging failed")
        peer = remote(cfg, "confirm", d)
    require(peer["node"] == "book" and peer["release"] == root.name, "Incorrect destination")
    check = runtime(d)
    require(all(local[k] == check[k] for k in ("worker", "delivery", "release")),
            "Local services changed during verification")
    peer = remote(cfg, "renew", d)
    save("pair-lease.json", dict(decision=d, node="studio", checked=int(time.time()), peer=peer))
    return dict(ok=True, decision=d, studio=local, book=peer)


def enroll(peer):
    node = (HOME / ".local/share/rally-point/node").read_text().strip()
    require(node == ("studio" if peer else "book"), "Check the local node and peer alias")
    if peer:
        require(re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", peer), "Invalid SSH alias")
    require(not any(os.path.lexists(BASE / n) for n in ("pair.json", "desired.json", "pair-lease.json")),
            "Already enrolled or incomplete pair state")
    key = sys.stdin.readline(66).strip()
    require(re.fullmatch("[0-9a-f]{64}", key), "Supply a 32-byte pairing key as hex on stdin")
    require(HERE == BASE / read("approved-release")["release"], "Run from the active bundle")
    bundle(HERE, HERE.name)
    save("desired.json", dict(generation=1, release=HERE.name))
    save("pair.json", dict(node=node, peer=peer, key=key))
    return dict(ok=True, node=node, release=HERE.name)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(prog="rally release", description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True,
                                    metavar="{status,reconcile,enroll,publish}")
    actions.add_parser("status", help="Check this Mac and the last confirmation")
    actions.add_parser("reconcile", help="Retry the recorded decision")
    for name in ("ready", "receive"):
        actions.add_parser(name)
    actions.add_parser("enroll", help="Pair this Mac with the key on stdin").add_argument("--peer")
    publish = actions.add_parser("publish", help="Activate an exact version, including a rollback")
    publish.add_argument("generation", type=int)
    publish.add_argument("release")
    publish.add_argument("--from", dest="source", type=Path)
    args = parser.parse_args()
    if args.action == "ready":
        sys.exit(0 if ready() else 1)
    if args.action == "status":
        if not any(os.path.lexists(BASE / n) for n in ("pair.json", "desired.json", "pair-lease.json")):
            return dict(ready=False, state="unpaired", active=read("approved-release")["release"])
        d = decision(read("desired.json"))
        result = dict(ready=ready(), decision=d, active=read("approved-release")["release"],
                      node=config()["node"])
        try:
            result["local"] = runtime(d)
        except ERRORS as exc:
            result.update(ready=False, reason=str(exc))
        if os.path.lexists(BASE / "pair-lease.json"):
            result["last_confirmation"] = read("pair-lease.json")
        if os.path.lexists(BASE / "pair-error.json"):
            result["last_error"] = read("pair-error.json")
        return result
    with os.fdopen(os.open(BASE / "pair.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if args.action == "enroll":
            with os.fdopen(os.open(BASE / "install.lock", os.O_RDWR | os.O_NOFOLLOW), "r+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                return enroll(args.peer)
        cfg = config()
        if args.action == "receive":
            return receive(cfg, sys.stdin.buffer)
        if args.action == "reconcile" and cfg["node"] == "book":
            apply(decision(read("desired.json")))
            return dict(ready=ready())
        d = decision(read("desired.json"))
        if args.action == "publish":
            requested = decision(dict(generation=args.generation, release=args.release))
            compatible(d, requested)
            changing = d != requested
            d = requested
        try:
            output = reconcile(cfg, d, getattr(args, "source", None))
        except ERRORS as error:
            (BASE / "pair-lease.json").unlink(missing_ok=True)
            save("pair-error.json", dict(at=int(time.time()), error=str(error)))
            if args.action == "publish" and changing and read("desired.json") == d:
                # The intent is durable. An operator can retry this exact command.
                print(json.dumps(dict(ok=False, state="pending", decision=d,
                                      reason=str(error), check="rally release status")))
                sys.exit(2)
            raise
        (BASE / "pair-error.json").unlink(missing_ok=True)
        return output


if __name__ == "__main__":
    try:
        print(json.dumps(main()))
    except ERRORS as exc:
        sys.exit(str(exc))
