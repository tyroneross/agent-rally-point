#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Recover a paired installation without invoking the CLI or any drifting file."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile
import time

LABEL = "ai.rosslabs.rally-point.guard"
COMMANDS = ("rally", "rally-engine")


def digest(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def check_dir(directory, private=False):
    mode = directory.lstat()
    if (directory.is_symlink() or not directory.is_dir() or mode.st_uid != os.getuid()
            or mode.st_mode & (0o077 if private else 0o022)):
        raise ValueError("Untrusted directory: " + str(directory))


def regular(path):
    return (not path.is_symlink() and path.is_file() and path.stat().st_uid == os.getuid()
            and not path.stat().st_mode & 0o022)


def valid(root, release):
    # A verified manifest, never directory discovery, names the trusted payload.
    try:
        check_dir(root)
        manifest = root / "manifest.json"
        if not regular(manifest) or digest(manifest) != release:
            return False
        files = json.loads(manifest.read_bytes())
        return (set(COMMANDS).issubset(files) and "rally-core" in files
                and all(name == Path(name).name and regular(root / name)
                        and os.access(root / name, os.X_OK) and digest(root / name) == expected
                        for name, expected in files.items()))
    except (ValueError, OSError):
        return False


def publish(file, data, mode=0o600):
    with tempfile.TemporaryDirectory(dir=file.parent) as tmp:
        stage = Path(tmp) / "new"
        stage.write_bytes(data)
        stage.chmod(mode)
        os.replace(stage, file)


def pin(base):
    file = base / "approved-release"
    if not regular(file) or file.stat().st_mode & 0o077:
        raise ValueError("Missing or invalid release pin. Reinstall the approved package.")
    result = json.loads(file.read_bytes())
    for value in [result["release"], result["guard"], result["previous"] or result["release"]]:
        if not re.fullmatch("[0-9a-f]{64}", value):
            raise ValueError("Invalid release ID")
    return result


# launchd authenticates the bytes it executes even if guard.py itself is replaced.
# The launch descriptor and owner-only approved-release are the trust anchors.
BOOT = """
import fcntl, hashlib, json, os, sys
from pathlib import Path
entry = Path(sys.argv.pop(1))
with os.fdopen(os.open(entry.parent / "install.lock", os.O_RDONLY | os.O_NOFOLLOW)) as lock:
    fcntl.flock(lock, fcntl.LOCK_SH)
pin = entry.parent / "approved-release"
if pin.is_symlink() or pin.stat().st_uid != os.getuid() or pin.stat().st_mode & 0o077:
    sys.exit("Untrusted release pin")
expected = json.loads(pin.read_bytes())["guard"]
for candidate in (entry, entry.parent / "recovery" / ("guard-" + expected)):
    if candidate.is_symlink() or not candidate.is_file():
        continue
    source = candidate.read_bytes()
    if hashlib.sha256(source).hexdigest() == expected:
        exec(compile(source, str(candidate), "exec"))
        break
else:
    sys.exit("No verified guard. Reinstall the approved package.")
"""


def plist(base):
    return plistlib.dumps(dict(
        Label=LABEL, ProgramArguments=["/usr/bin/python3", "-IB", "-c", BOOT, str(base / "guard.py")],
        RunAtLoad=True, StartInterval=30, Umask=0o077,
        StandardErrorPath=str(base / "guard-errors.log")))


def login_item(base, home, initial):
    folder = home / "Library/LaunchAgents"
    folder.mkdir(parents=True, exist_ok=True)
    check_dir(folder)
    file = folder / (LABEL + ".plist")
    if file.is_symlink() or (file.exists() and (not regular(file) or file.read_bytes() != plist(base))):
        raise ValueError("Different login item owns the guard label")
    domain = "gui/" + str(os.getuid())
    loaded = subprocess.run(["launchctl", "print", domain + "/" + LABEL], capture_output=True)
    if not loaded.returncode and (str(base / "guard.py").encode() not in loaded.stdout
                                  or (initial and (not file.exists() or
                                      f"path = {file}\n".encode() not in loaded.stdout))):
        raise ValueError("Different service owns the guard label")
    if not file.exists():
        publish(file, plist(base))
    if loaded.returncode:
        subprocess.run(["launchctl", "bootstrap", domain, file], check=True)


def quarantine(base, file):
    if not os.path.lexists(file):
        return None
    root = base / "quarantine"
    root.mkdir(mode=0o700, exist_ok=True)
    check_dir(root, private=True)
    dest = Path(tempfile.mkdtemp(dir=root)) / file.name
    file.rename(dest)
    return str(dest)


def restore(base, source, target, release):
    if not valid(source, release):
        raise ValueError("Invalid repair source. Reinstall the approved package.")
    with tempfile.TemporaryDirectory(dir=base) as tmp:
        staged = Path(tmp) / "release"
        staged.mkdir(mode=0o700)
        for name in [*json.loads((source / "manifest.json").read_bytes()), "manifest.json"]:
            shutil.copy2(source / name, staged / name)
        if not valid(staged, release):
            raise ValueError("Staged recovery failed verification")
        saved = quarantine(base, target)
        staged.rename(target)
        return saved


def approve(base, dest, previous, script, home):
    """Called only by the verified installer under install.lock."""
    slot = base / "recovery"
    slot.mkdir(mode=0o700, exist_ok=True)
    check_dir(slot, private=True)
    if not valid(slot / dest.name, dest.name):
        restore(base, dest, slot / dest.name, dest.name)
    record = dict(release=dest.name, previous=previous, guard=digest(script))
    publish(slot / ("guard-" + record["guard"]), script.read_bytes(), 0o500)
    publish(base / "guard.py", script.read_bytes(), 0o500)
    if home:
        login_item(base, home, not (base / "approved-release").exists())
    publish(base / "approved-release", json.dumps(record).encode())


def repair(base, binary, home, report, check_only=False):
    """Caller owns the installation lock. Never select a release from current."""
    approved = pin(base)
    release = report["release"] = approved["release"]
    dest = base / release
    slot = base / "recovery"
    if not slot.exists() and not slot.is_symlink() and valid(dest, release):
        if check_only:
            raise ValueError("Missing recovery directory")
        slot.mkdir(mode=0o700)
    check_dir(slot, private=True)
    check_dir(binary)
    saved = []

    def replace(file, action):
        if check_only:
            raise ValueError("Deployment drift: " + str(file))
        backup = action()
        if backup:
            saved.append(backup)
        report["repaired"].append(str(file))

    if not valid(dest, release):
        replace(dest, lambda: restore(base, slot / release, dest, release))
    if not valid(slot / release, release):
        replace(slot / release, lambda: restore(base, dest, slot / release, release))

    current = base / "current"
    links = {current: dest, **{binary / name: current / name for name in COMMANDS}}
    # Only migrate the fixed legacy worker entry point after explicit opt-in.
    # Its work directory, jobs and credentials stay under the existing owner.
    if os.path.lexists(base / "legacy-engine-link"):
        marker = base / "legacy-engine-link"
        if not regular(marker) or marker.read_bytes() != b"worker/bin/rally-engine\n":
            raise ValueError("Invalid worker link enrollment")
        location = binary.parent.parent / ".rally-engine"
        for folder in (location, location / "worker", location / "worker/bin"):
            check_dir(folder)
        links[location / "worker/bin/rally-engine"] = current / "rally-engine"
    if approved["previous"]:
        links[base / "previous"] = base / approved["previous"]
    for link, target in links.items():
        if link.is_symlink() and os.readlink(link) == str(target):
            continue

        def fix_link():
            with tempfile.TemporaryDirectory(dir=link.parent) as tmp:
                staged = Path(tmp) / "link"
                staged.symlink_to(target)
                backup = quarantine(base, link)
                os.replace(staged, link)
                return backup
        replace(link, fix_link)

    if home:
        folder = home / "Library/LaunchAgents"
        check_dir(folder)
        file = folder / (LABEL + ".plist")
        if not regular(file) or file.read_bytes() != plist(base):
            def fix_plist():
                backup = quarantine(base, file)
                publish(file, plist(base))
                return backup
            replace(file, fix_plist)
    entry, recovery = base / "guard.py", slot / ("guard-" + approved["guard"])
    for file, source in ((entry, recovery), (recovery, entry)):
        if regular(file) and digest(file) == approved["guard"]:
            continue

        def fix_guard():
            if not regular(source) or digest(source) != approved["guard"]:
                raise ValueError("No verified guard. Reinstall the approved package.")
            backup = quarantine(base, file)
            publish(file, source.read_bytes(), 0o500)
            return backup
        replace(file, fix_guard)
    if report["repaired"]:
        report["last_repair"] = dict(at=report["checked"], paths=report["repaired"], backups=saved)
    report["ok"] = True


def run(base, binary, home=None, check_only=False, maintain=False):
    check_dir(base, private=True)
    status = base / "guard.json"
    with os.fdopen(os.open(base / "install.lock", os.O_RDWR | os.O_NOFOLLOW), "r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        report = dict(ok=False, checked=int(time.time()), release=None, repaired=[], last_repair=None)
        if regular(status):
            try:
                report["last_repair"] = json.loads(status.read_bytes()).get("last_repair")
            except (OSError, ValueError, AttributeError):
                pass
        try:
            repair(base, binary, home, report, check_only)
            if maintain and not check_only:
                release = base / report["release"]
                if "session.py" in json.loads((release / "manifest.json").read_bytes()):
                    subprocess.run(["/usr/bin/python3", "-IB", release / "session.py", "maintain"],
                                   stdout=subprocess.DEVNULL, timeout=15, check=True)
        except (ValueError, KeyError, OSError, TypeError, subprocess.SubprocessError) as exc:
            report["ok"] = False
            report["error"] = str(exc)
        if not check_only:
            publish(status, json.dumps(report).encode())
        return report


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Report drift without repairing")
    args = parser.parse_args()
    user = Path.home()
    result = run(user / ".local/lib/rally-point", user / ".local/bin", user, args.check, maintain=True)
    # Never hold install.lock while the pair manager takes its own lock or activates.
    base = user / ".local/lib/rally-point"
    if (result["ok"] and not args.check and os.path.lexists(base / "pair.json")
            and "pair.py" in json.loads((base / result["release"] / "manifest.json").read_bytes())):
        try:
            process = subprocess.run(["/usr/bin/python3", "-IB", base / result["release"] / "pair.py",
                                      "reconcile"], capture_output=True, timeout=90)
            result["pair"] = (json.loads(process.stdout) if not process.returncode else
                              dict(ok=False, error=process.stderr.decode(errors="replace")[-300:]))
        except (ValueError, OSError, subprocess.SubprocessError) as exc:
            result["pair"] = dict(ok=False, error=str(exc))
    print(json.dumps(result))
    raise SystemExit(0 if result["ok"] else 1)
