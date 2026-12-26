#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
# SPDX-License-Identifier: Apache-2.0
"""Manage one login LaunchAgent per explicitly enrolled Rally room on macOS."""
import argparse
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time

SEARCH = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"
DOMAIN = f"gui/{os.getuid()}"


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    for verb in ("install", "status", "uninstall"):
        action = actions.add_parser(verb)
        action.add_argument("--repo", type=Path, default=Path.cwd())
        if verb == "install":
            action.add_argument("--bin", type=Path, default=Path.home() / ".local/bin/rally")
            action.add_argument("--local", required=True, help="machine label")
            action.add_argument("--remote", help="peer machine label")
            action.add_argument("--passive", action="store_true", help="let the peer initiate exchanges")
            action.add_argument("--peer", help="trusted SSH host alias")
            action.add_argument("--peer-root", help="absolute peer room path")
            action.add_argument("--peer-bin", help="absolute peer rally binary")
            action.add_argument("--dry-run", action="store_true")
    return parser.parse_args(argv)


def check_owner(path):
    info = path.lstat()
    if (info.st_uid not in (0, os.getuid()) or stat.S_ISLNK(info.st_mode)
            or info.st_mode & 0o022):
        raise ValueError(f"Use a private, owner-controlled path: {path}")


def environment(args):
    names = [args.local]
    variables = {"PATH": SEARCH, "RALLY_DELIVERY_LOCAL": args.local}
    peer = (args.peer, args.remote, args.peer_root, args.peer_bin)
    if args.passive:
        if (not args.remote or args.remote == args.local or not args.peer_root
                or args.peer is not None or args.peer_bin is not None):
            raise ValueError("Use --passive with a distinct --remote and --peer-root only")
        names.append(args.remote)
        variables["RALLY_DELIVERY_REMOTE"] = args.remote
    elif any(value is not None for value in peer):
        if not all(peer) or args.local == args.remote:
            raise ValueError("Supply --peer, --peer-root, --peer-bin and a distinct --remote together")
        names.extend((args.peer, args.remote))
        variables.update(RALLY_DELIVERY_REMOTE=args.remote, RALLY_DELIVERY_PEER=args.peer,
                         RALLY_DELIVERY_PEER_ROOT=args.peer_root, RALLY_DELIVERY_PEER_BIN=args.peer_bin)
    for path in (args.peer_root, args.peer_bin):
        if path and (not re.fullmatch(r"/[A-Za-z0-9_./-]+", path) or ".." in Path(path).parts):
            raise ValueError("Use absolute peer paths without shell characters or '..'")
    for name in names:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", name):
            raise ValueError(f"Invalid machine label or SSH alias: {name!r}")
    return variables


def job(args, repo, label, log):
    if not (repo / ".rally").is_dir() or (repo / ".rally").is_symlink():
        raise ValueError("Initialize the local Rally room before installing delivery")
    binary = args.bin.resolve(strict=True)
    if (not args.bin.is_absolute() or binary.name != "rally" or repo in binary.parents
            or not binary.is_file() or not os.access(binary, os.X_OK)):
        raise ValueError("Use an absolute path to a trusted executable named rally outside this repository")
    check_owner(binary)
    check_owner(binary.parent)
    current = Path.home() / ".local/lib/rally-point/current"
    if current.is_symlink():
        if binary != (current / "rally").resolve(strict=True):
            raise ValueError("Use the enrolled Rally Point app for delivery")
        binary = current / "rally"
    if not shutil.which("tmux", path=SEARCH):
        raise ValueError("Install tmux in /opt/homebrew/bin or /usr/local/bin")
    return {
        "Label": label, "WorkingDirectory": str(repo),
        "ProgramArguments": [str(binary), "delivery", "--json"],
        "EnvironmentVariables": environment(args),
        "RunAtLoad": True, "KeepAlive": True, "ThrottleInterval": 10,
        "Umask": 0o077, "StandardOutPath": str(log), "StandardErrorPath": str(log),
    }


def launch(*args):
    if sys.platform != "darwin" or not os.getuid():
        raise ValueError("Run as the signed-in macOS user")
    result = subprocess.run(["/bin/launchctl", *args], capture_output=True, text=True,
                            timeout=15, check=False)
    if args[0] == "print" and result.returncode == 113:
        return None
    if result.returncode:
        raise RuntimeError(f"launchctl {args[0]} failed: {result.stderr.strip()}")
    return result.stdout


def write_private(path, data):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as temp:
        try:
            temp.write(data)
            temp.close()
            os.replace(temp.name, path)
        finally:
            Path(temp.name).unlink(missing_ok=True)


def running_pid(report):
    match = re.search(r"^\s*pid = (\d+)\s*$", report or "", re.M)
    return int(match[1]) if match else None


def read_settings(settings):
    for folder in (settings.parent.parent.parent, settings.parent.parent, settings.parent):
        if folder.is_symlink() or folder.exists():
            check_owner(folder)
    if not settings.is_symlink() and not settings.exists():
        return None
    check_owner(settings)
    if (not settings.is_file() or settings.stat().st_uid != os.getuid()
            or stat.S_IMODE(settings.stat().st_mode) != 0o600):
        raise ValueError(f"Require a private configuration file: {settings}")
    return settings.read_bytes()


def registration_for(args, settings, previous):
    identity = dict(local=args.local, remote=args.remote or "")
    if args.peer_root:
        identity["peer_root"] = args.peer_root
    if args.peer:
        identity["peer"] = args.peer
    if previous is not None:
        saved = json.loads(previous)
        if isinstance(saved, dict) and all(saved.get(k) == identity.get(k)
                                           for k in ("local", "remote", "peer_root", "peer")):
            return saved  # Keep the initial sequence and any later service metadata.
        raise ValueError("Uninstall the previous pairing before enrolling a different peer")
    if settings.parent.exists() and any(settings.parent.iterdir()):
        raise ValueError("Run uninstall to archive the previous delivery state before enrolling")
    return dict(identity, floor=0)


def manage(args):
    repo = args.repo.resolve()
    digest = hashlib.sha256(os.fsencode(repo)).hexdigest()
    label = "ai.rosslabs.rally-delivery." + digest[:20]
    plist = Path.home() / "Library/LaunchAgents" / (label + ".plist")
    settings = Path.home() / ".config/rally-delivery" / digest / "config.json"
    log = Path.home() / "Library/Logs/Rally" / (label + ".log")
    target = f"{DOMAIN}/{label}"
    details = {"label": label, "repo": str(repo), "plist": str(plist),
               "log": str(log), "settings": str(settings)}
    previous_settings = read_settings(settings)
    if args.action == "install":
        config = job(args, repo, label, log)
        registration = registration_for(args, settings, previous_settings)
        if args.dry_run:
            return dict(state="preview", **details, config=config, registration=registration)
    report = launch("print", target)
    if args.action == "status":
        pid = running_pid(report)
        state = "running" if pid else "loaded" if report else "unloaded"
        endpoints = {}
        for side in ("offer", "remote"):
            packet = settings.with_name(side + ".json")
            if packet.is_file() and not packet.is_symlink():
                try:
                    obj = json.loads(packet.read_bytes())
                    endpoints[side] = sorted(obj["endpoints"])
                except (ValueError, KeyError, TypeError):
                    endpoints[side] = None
        return dict(state=state, endpoints=endpoints, installed=plist.is_file(), registered=bool(previous_settings),
                    pid=pid, **details)
    if plist.parent.exists():
        check_owner(plist.parent)
    previous = None
    if plist.is_symlink() or plist.exists():
        check_owner(plist)
        previous = plist.read_bytes()
        saved = plistlib.loads(previous)
        if saved.get("Label") != label or saved.get("WorkingDirectory") != str(repo):
            raise ValueError(f"Refusing to replace an unrelated LaunchAgent at {plist}")
    if report and (not previous or f"path = {plist}\n" not in report):
        raise ValueError(f"An unrelated service already owns {target}")
    if args.action == "uninstall":
        if report:
            launch("bootout", target)
        # Revoke the pairing and preserve pending state for inspection. A later
        # enrollment must start with fresh cursors and fresh peer advertisements.
        if settings.parent.exists():
            archive = settings.parent.with_name(f"{digest}.revoked-{time.time_ns()}")
            settings.parent.rename(archive)
            details["archive"] = str(archive)
        plist.unlink(missing_ok=True)
        return dict(state="uninstalled", **details)
    settings.parent.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    settings.parent.mkdir(mode=0o700, exist_ok=True)
    if settings.parent.stat().st_mode & 0o077:
        raise ValueError(f"Require a private configuration directory: {settings.parent}")
    plist.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    log.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    check_owner(log.parent)
    if not log.exists():
        log.touch(mode=0o600, exist_ok=False)
    check_owner(log)
    if not log.is_file() or log.stat().st_mode & 0o077:
        raise ValueError(f"Use a private log file: {log}")
    data = plistlib.dumps(config)
    if report:
        launch("bootout", target)
    loaded = False
    try:
        write_private(settings, json.dumps(registration).encode())
        write_private(plist, data)
        launch("bootstrap", DOMAIN, str(plist))
        loaded = True
        for _ in range(30):
            time.sleep(0.1)
            pid = running_pid(launch("print", target))
            if pid:
                time.sleep(0.5)
                if pid == running_pid(launch("print", target)):
                    return dict(state="running", pid=pid, **details)
                break
        raise RuntimeError(f"Delivery could not stay running. Check {log}")
    except Exception:
        if loaded and launch("print", target):
            launch("bootout", target)
        if previous_settings is None:
            settings.unlink(missing_ok=True)
        else:
            write_private(settings, previous_settings)
        if previous:
            write_private(plist, previous)
            if report:
                launch("bootstrap", DOMAIN, str(plist))
        else:
            plist.unlink(missing_ok=True)
        raise


def directory():
    return Path.home() / ".local/lib/rally-point"


def enroll(plist, enabled):
    """Remember explicit login service choices independently of the live plist."""
    base = directory()
    if not (base / "approved-release").is_file():
        return
    folder = base / "services"
    folder.mkdir(mode=0o700, exist_ok=True)
    check_owner(folder)
    saved = folder / plist.name
    if enabled:
        check_owner(plist)
        write_private(saved, plist.read_bytes())
    else:
        saved.unlink(missing_ok=True)


def executable(pid):
    buf = ctypes.create_string_buffer(4096)
    if ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, buf, len(buf)) <= 0:
        return None
    return Path(os.fsdecode(buf.value))


def refresh(saved):
    base = directory()
    check_owner(saved)
    data = saved.read_bytes()
    config = plistlib.loads(data)
    label = config["Label"]
    root = Path(config["WorkingDirectory"])
    delivery = label.startswith("ai.rosslabs.rally-delivery.")
    if delivery:
        digest = hashlib.sha256(os.fsencode(root)).hexdigest()
        if label != "ai.rosslabs.rally-delivery." + digest[:20]:
            raise ValueError("Invalid delivery registration")
        settings = Path.home() / ".config/rally-delivery" / digest / "config.json"
        if not read_settings(settings) or not (root / ".rally").is_dir():
            return  # Offline or revoked checkout. Never recreate its authority.
        args = ["delivery", "--json"]
    elif label == "ai.rosslabs.rally-point":
        args = ["wake", "serve"]
    else:
        raise ValueError("Unknown Rally service")
    if saved.name != label + ".plist" or config["ProgramArguments"] != [
            str(base / "current/rally"), *args]:
        raise ValueError("Invalid Rally service entry point")
    plist = Path.home() / "Library/LaunchAgents" / saved.name
    check_owner(plist.parent)
    target = DOMAIN + "/" + label
    report = launch("print", target)
    if report and f"path = {plist}\n" not in report:
        raise ValueError("Unrelated service owns " + label)
    if plist.is_symlink() or not plist.is_file() or plist.read_bytes() != data:
        if plist.is_symlink() or plist.exists():
            quarantine = base / "quarantine"
            quarantine.mkdir(exist_ok=True, mode=0o700)
            check_owner(quarantine)
            plist.rename(Path(tempfile.mkdtemp(dir=quarantine)) / plist.name)
        write_private(plist, data)
        if report:
            launch("bootout", target)
            report = None
    if not report:
        launch("bootstrap", DOMAIN, str(plist))
        return "restored"
    # The wake worker drains itself. Reload older native delivery services
    # only when they are still running from a superseded release.
    pid = running_pid(report)
    if delivery and pid:
        actual = executable(pid)
        if actual and actual.parent.parent == base and actual.name == "rally-core" and (
                actual != (base / "current/rally-core").resolve()):
            launch("kickstart", "-k", target)
            return "updated"


def maintain():
    changes, errors = {}, {}
    for saved in (directory() / "services").glob("*.plist"):
        try:
            action = refresh(saved)
            if action:
                changes[saved.stem] = action
        except (ValueError, KeyError, OSError, RuntimeError, subprocess.TimeoutExpired,
                plistlib.InvalidFileException) as exc:
            errors[saved.stem] = str(exc)
    if changes or errors:
        write_private(directory() / "service-events.json", json.dumps(dict(
            at=int(time.time()), changes=changes, errors=errors)).encode())
    if errors:
        raise RuntimeError(json.dumps(errors))
    return changes


def command(argv):
    if argv == ["maintain"]:  # Called by the independent guard under install.lock.
        return maintain()
    args = arguments(argv)
    lock = directory() / "install.lock"
    if args.action == "status" or not lock.is_file():
        return manage(args)
    with lock.open("a") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        result = manage(args)
        if not getattr(args, "dry_run", False):
            enroll(Path(result["plist"]), args.action == "install")
        return result


if __name__ == "__main__":
    try:
        print(json.dumps(command(sys.argv[1:])))
    except (OSError, ValueError, RuntimeError, plistlib.InvalidFileException, subprocess.TimeoutExpired) as exc:
        print(json.dumps({"error": str(exc)}), file=sys.stderr)
        sys.exit(1)
