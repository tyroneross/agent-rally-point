# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Explicit macOS login enrollment for one Rally continuation worker."""
import argparse
import contextlib
import fcntl
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import sqlite3
import subprocess
import sys

DOMAIN = f"gui/{os.getuid()}"


def trusted(path):
    """Reject paths replaceable by peers, including through a parent directory."""
    for part in (path, *path.parents):
        info = part.lstat()
        if part.is_symlink() or info.st_uid not in (0, os.getuid()) or info.st_mode & 0o022:
            raise ValueError(f"Expected a trusted owner-controlled path: {part}")


def config(args, label, log, pin):
    repo = Path.cwd()
    trusted(repo)
    if not (repo / ".git").exists():
        raise ValueError("Run from the checkout root")
    if not (repo / ".rally").is_dir() or (repo / ".rally").is_symlink():
        raise ValueError("Initialize a trusted Rally room first")
    if len(args.client) != 1:
        raise ValueError("Use a single trusted executable. Put options in a private wrapper.")
    host = Path(__file__).resolve().with_name("rally_continue.py")
    client = Path(args.client[0])
    binary = Path(shutil.which("rally") or "")
    for path in (client, binary, host):
        if not path.is_absolute() or not path.is_file() or repo in path.resolve().parents:
            raise ValueError("Install the host, CLI and client outside the checkout")
        trusted(path)
    if not os.access(client, os.X_OK):
        raise ValueError("The decision client must be executable")
    return {
        "Label": label, "WorkingDirectory": str(repo),
        "ProgramArguments": ["/usr/bin/python3", str(host), "--tool", args.tool,
                             "--sender", args.sender, "--idle-seconds", str(args.idle_seconds),
                             "--progress-seconds", str(getattr(args, "progress_seconds", 600)),
                             "--", str(client)],
        "EnvironmentVariables": {
            "PATH": f"{binary.parent}:/usr/bin:/bin:/usr/sbin:/sbin",
            "RALLY_SESSION_ID": os.environ["RALLY_SESSION_ID"],
            "RALLY_CONTINUE_ROOT": pin,
        },
        "RunAtLoad": True, "KeepAlive": True, "Umask": 0o077,
        "StandardOutPath": str(log), "StandardErrorPath": str(log),
    }


def launch(*args):
    result = subprocess.run(["/bin/launchctl", *args], capture_output=True, text=True, timeout=15)
    if args[0] == "print" and result.returncode == 113:
        return None
    if result.returncode:
        raise ValueError(f"launchctl {args[0]} failed: {result.stderr.strip()}")
    return result.stdout


def manage(args, key, directory, pin):
    if sys.platform != "darwin" or not os.getuid():
        raise ValueError("Run as the signed-in macOS user")
    label = "local.rally.continue." + key
    target = DOMAIN + "/" + label
    plist = Path.home() / "Library/LaunchAgents" / (label + ".plist")
    log = directory / (key + ".log")
    details = dict(enrollment=key, label=label, plist=str(plist), log=str(log))
    report = launch("print", target)
    if plist.exists() or plist.is_symlink():
        trusted(plist)
        saved = plistlib.loads(plist.read_bytes())
        if saved.get("Label") != label or (pin is not None and
                saved.get("WorkingDirectory") != str(Path.cwd())):
            raise ValueError(f"Enrollment belongs to another checkout: {plist}")
        folder = Path(saved["WorkingDirectory"])
        argv = saved["ProgramArguments"]
        if not folder.is_absolute() or "--tool" not in argv or "--sender" not in argv:
            raise ValueError("Unrecognized service configuration")
        # A watcher may recreate .rally under a vacated path. Only the pinned
        # checkout counts, even if a different repository now occupies that path.
        identity = saved["EnvironmentVariables"]["RALLY_CONTINUE_ROOT"].split(":")
        missing = (not (folder / ".git").exists() or len(identity) != 3
                   or str(folder.stat().st_ino) != identity[1])
        details.update(repo=str(folder), missing=missing,
                       tool=argv[argv.index("--tool")+1], sender=argv[argv.index("--sender")+1])
    if report and (not plist.exists() or f"path = {plist}\n" not in report):
        raise ValueError("Unrelated job owns this label")
    if args.service == "status":
        pid = re.search(r"^\s*pid = (\d+)\s*$", report or "", re.M)
        return dict(installed=plist.exists(), loaded=report is not None,
                    pid=int(pid[1]) if pid else None, **details)
    if args.service == "uninstall":
        if report:
            launch("bootout", target)
        plist.unlink(missing_ok=True)
        return dict(installed=False, **details)
    if report or plist.exists():
        raise ValueError("Already enrolled. Uninstall before changing the client.")
    with (directory / (key + ".lock")).open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Stop the foreground worker before enrolling it") from None
    data = plistlib.dumps(config(args, label, log, pin))
    plist.parent.mkdir(mode=0o700, exist_ok=True)
    trusted(plist.parent)
    if not log.exists():
        log.touch(mode=0o600, exist_ok=False)
    trusted(log)
    if not log.is_file() or log.stat().st_mode & 0o077:
        raise ValueError("Expected a private log")
    fd = os.open(plist, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)
        launch("bootstrap", DOMAIN, str(plist))
    except Exception:
        # A timeout can leave a live job. Preserve its removal path in that case.
        if not launch("print", target):
            plist.unlink(missing_ok=True)
        raise
    return dict(installed=True, **details)


def registry(args, directory):
    """Use the persistent job files themselves as the enrollment inventory."""
    if args.service != "list":
        if not re.fullmatch("[0-9a-f]{64}", args.enrollment):
            raise ValueError("Expected the full enrollment ID")
        return manage(args, args.enrollment, directory, None)
    jobs = []
    for path in sorted((Path.home() / "Library/LaunchAgents").glob("local.rally.continue.*.plist")):
        key = path.stem.split(".")[-1]
        if re.fullmatch("[0-9a-f]{64}", key):
            try:
                jobs.append(manage(argparse.Namespace(service="status"), key, directory, None))
            except (ValueError, OSError, KeyError, IndexError, plistlib.InvalidFileException) as error:
                jobs.append(dict(enrollment=key, error=str(error)))
    return dict(enrollments=jobs)


def acquire_stopped_worker(lock):
    """bootout can return before the previous process lets go of its journal."""
    def expired(*_):
        raise TimeoutError("Worker still owns the journal. Check its status before retrying.")

    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.alarm(15)
        fcntl.flock(lock, fcntl.LOCK_EX)
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def migrate(args, key, directory, pin):
    """Re-enroll the same renamed checkout without dispatching its old work again."""
    old = args.enrollment
    info = registry(argparse.Namespace(service="status", enrollment=old), directory)
    if not info["installed"] or not info["missing"] or info["tool"] != args.tool:
        raise ValueError("Expected a missing checkout with the same worker")
    previous = Path(info["plist"])
    original = previous.read_bytes()
    env = plistlib.loads(original)["EnvironmentVariables"]
    old_pin = old + ":" + pin.split(":", 1)[1]
    if (env.get("RALLY_CONTINUE_ROOT") != old_pin or info["sender"] != args.sender
            or env.get("RALLY_SESSION_ID") != os.environ["RALLY_SESSION_ID"]):
        raise ValueError("Checkout, sender or worker session changed. Reconcile before enrolling.")
    config(args, info["label"], Path(info["log"]), pin)
    source = directory / (old + ".sqlite")
    dest = directory / (key + ".sqlite")
    if not source.is_file() or (key != old and dest.exists()):
        raise ValueError("Missing source or conflicting destination journal")
    trusted(source)
    if info["loaded"]:
        launch("bootout", DOMAIN + "/" + info["label"])
    # Keep the old stopped enrollment recoverable until the new job loads.
    with (directory / (old + ".lock")).open("a") as lock:
        acquire_stopped_worker(lock)
        if old != key:
            dest.touch(mode=0o600, exist_ok=False)
            try:
                with contextlib.closing(sqlite3.connect(source)) as src, \
                        contextlib.closing(sqlite3.connect(dest)) as dst:
                    src.backup(dst)
            except Exception:
                dest.unlink()
                raise
        else:
            previous.unlink()
    try:
        result = manage(args, key, directory, pin)
    except Exception:
        if key == old and not previous.exists():
            with previous.open("xb") as stream:
                os.fchmod(stream.fileno(), 0o600)
                stream.write(original)
        raise
    if old != key:
        previous.unlink()
    return result
