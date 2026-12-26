#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Build and activate one private Rally Point release from approved local binaries."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile

LEGACY = ("rally-core", "rally-engine", "rally", "point-rpc", "wake.py", "install.py")
FILES = LEGACY + ("guard.py", "session.py")
HOME = Path.home()
BASE = HOME / ".local/lib/rally-point"
BIN = HOME / ".local/bin"
HERE = Path(__file__).resolve().parent


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def manifest(root, names=FILES):
    return {name: digest(root / name) for name in names}


def build(dest, core, engine):
    dest.mkdir(mode=0o700)
    for name in FILES:
        src = {"rally-core": core, "rally-engine": engine}.get(name, HERE / name)
        shutil.copyfile(src, dest / name)
        (dest / name).chmod(0o700)
    (dest / "manifest.json").write_text(json.dumps(manifest(dest), sort_keys=True))
    return digest(dest / "manifest.json")


def verify(root, expected, allow_legacy=False, probe=True):
    path = root / "manifest.json"
    if root.is_symlink() or path.is_symlink() or not path.is_file() or digest(path) != expected:
        raise ValueError("Bundle digest mismatch")
    recorded = json.loads(path.read_bytes())
    names = LEGACY if allow_legacy and set(recorded) == set(LEGACY) else FILES
    for name in names:
        file = root / name
        if file.is_symlink() or not file.is_file() or not os.access(file, os.X_OK):
            raise ValueError("Invalid bundle member " + name)
    if recorded != manifest(root, names):
        raise ValueError("Bundle digest mismatch")
    if not probe:
        return
    for name, prefix in (("rally-core", "rally "), ("rally-engine", "rally-engine ")):
        version = subprocess.check_output([root / name, "--version"], text=True).strip()
        if not version.startswith(prefix):
            raise ValueError("Unexpected executable " + name)
        required = ("replies", "inbox", "handoff") if name == "rally-core" else (
            "agent", "consult", "rpc", "bind", "grant")
        help_text = subprocess.check_output([root / name, "--help"], text=True)
        if any(command not in help_text for command in required):
            raise ValueError("Missing required commands in " + name)


def switch(link, destination):
    with tempfile.TemporaryDirectory(dir=link.parent) as scratch:
        tmp = Path(scratch) / "link"
        tmp.symlink_to(destination)
        os.replace(tmp, link)


def activate(release, old_core, old_engine, supervise=False):
    rollback = release is None
    if not rollback:
        verify(HERE, release)
    else:
        # Use the new installer even when returning to the pre-guard bundle.
        active = json.loads((BASE / "approved-release").read_bytes())
        if digest(HERE / "guard.py") != active["guard"]:
            raise ValueError("Use the approved installer for rollback")
        verify(HERE, digest(HERE / "manifest.json"), probe=False)
    guard = runpy.run_path(str(HERE / "guard.py"))
    home = HOME if supervise else None
    BASE.mkdir(parents=True, exist_ok=True, mode=0o700)
    BIN.mkdir(parents=True, exist_ok=True)
    if BASE.is_symlink() or BASE.stat().st_uid != os.getuid() or BASE.stat().st_mode & 0o077:
        raise ValueError("Use a private Rally Point directory")
    guard["check_dir"](BIN)
    fd = os.open(BASE / "install.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        current = BASE / "current"
        approved = None
        if os.path.lexists(BASE / "approved-release"):
            approved = guard["pin"](BASE)
            # Never infer an approved revision from a redirected live link.
            if not current.is_symlink() or os.readlink(current) != str(BASE / approved["release"]):
                raise ValueError("Active release drift. Run the guard before updating.")
        if rollback:
            if not approved or not approved["previous"]:
                raise ValueError("No approved previous release")
            release = approved["previous"]
            verify(BASE / release, release, allow_legacy=True)
        previous = current.resolve(strict=True) if current.is_symlink() else None
        if previous:
            if previous.parent != BASE:
                raise ValueError("Unrecognized previous release")
            verify(previous, previous.name, allow_legacy=True, probe=False)
        paths = {"rally": old_core, "rally-engine": old_engine}
        for name, expected in paths.items():
            link = BIN / name
            if previous:
                if not link.is_symlink() or link.resolve() != previous / name:
                    raise ValueError("Command changed since last install: " + name)
            elif link.is_symlink() or (link.exists() and digest(link) != expected):
                raise ValueError("Check prior executable before replacing " + name)
        dest = BASE / release
        if not dest.exists():
            with tempfile.TemporaryDirectory(dir=BASE) as scratch:
                stage = Path(scratch) / "release"
                stage.mkdir()
                for name in (*FILES, "manifest.json"):
                    shutil.copy2(HERE / name, stage / name)
                verify(stage, release)
                stage.rename(dest)
        verify(dest, release, allow_legacy=rollback)
        if previous:
            prior = previous.name if previous != dest else (approved or {}).get("previous")
            guard["approve"](BASE, dest, prior, HERE / "guard.py", home)
            if previous != dest:
                switch(BASE / "previous", previous)
                switch(current, dest)
        else:
            backup = BASE / "before-bundle"
            backup.mkdir(exist_ok=True)
            if backup.is_symlink():
                raise ValueError("Unexpected backup directory link")
            for name in paths:
                original, saved = BIN / name, backup / name
                if saved.exists() or saved.is_symlink():
                    if saved.is_symlink() or not original.is_file() or digest(saved) != digest(original):
                        raise ValueError("Preserve and inspect different backup for " + name)
                elif original.exists():
                    with tempfile.TemporaryDirectory(dir=BASE) as scratch:
                        copy = Path(scratch) / name
                        shutil.copy2(original, copy)
                        os.replace(copy, saved)
            switch(current, dest)
            changed = []
            try:
                for name in paths:
                    switch(BIN / name, current / name)
                    changed.append(name)
                guard["approve"](BASE, dest, None, HERE / "guard.py", home)
            except BaseException:
                for name in changed:
                    (BIN / name).unlink()
                    if (backup / name).exists():
                        shutil.copy2(backup / name, BIN / name)
                current.unlink()
                raise
    return dict(release=release, previous=previous.name if previous else None)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--build", type=Path)
    group.add_argument("--activate")
    group.add_argument("--rollback", action="store_true")
    parser.add_argument("--core", type=Path)
    parser.add_argument("--engine", type=Path)
    parser.add_argument("--old-core")
    parser.add_argument("--old-engine")
    args = parser.parse_args()
    if args.build:
        if not args.core or not args.engine:
            parser.error("Supply both --core and --engine")
        print(build(args.build, args.core, args.engine))
    else:
        print(json.dumps(activate(args.activate, args.old_core, args.old_engine, supervise=True)))
