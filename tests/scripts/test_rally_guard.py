# SPDX-License-Identifier: Apache-2.0
"""Paired deployment regression tests. All user paths are private fixtures."""
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch


def load(name):
    root = Path(__file__).resolve().parents[2] / "scripts/rally_app"
    spec = importlib.util.spec_from_file_location(name, root / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class GuardTests(unittest.TestCase):
    def setUp(self):
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.home = Path(fixture.name).resolve()
        self.base = self.home / ".local/lib/rally-point"
        self.bin = self.home / ".local/bin"
        self.live = self.base / "current"
        self.guard, self.app = load("guard"), load("install")
        self.app.HOME, self.app.BASE, self.app.BIN = self.home, self.base, self.bin
        self.core, self.engine = self.home / "core", self.home / "engine"
        self.core.write_text("#!/bin/sh\necho rally 1 replies inbox handoff\n")
        self.engine.write_text("#!/bin/sh\necho rally-engine 1 agent consult rpc bind grant\n")
        self.original = self.app.HERE
        self.first = self.package("v1")

    def package(self, name):
        self.app.HERE = self.original
        dest = self.home / name
        release = self.app.build(dest, self.core, self.engine)
        self.app.HERE = dest
        return release

    def activate(self):
        self.app.activate(self.first, None, None)
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])

    def test_missing_recovery_directory_restored_from_verified_live_release(self):
        self.activate()
        slot = self.base / "recovery"
        shutil.rmtree(slot)
        self.assertFalse(self.guard.run(self.base, self.bin, check_only=True)["ok"])
        self.assertFalse(slot.exists())
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        self.assertTrue(self.guard.valid(slot / self.first, self.first))

    def test_standalone_and_missing_command(self):
        self.activate()
        rally, engine = self.bin / "rally", self.bin / "rally-engine"
        rally.unlink()
        rally.write_text("unrelated replacement")
        engine.unlink()
        self.assertFalse(self.guard.run(self.base, self.bin, check_only=True)["ok"])
        self.assertFalse(rally.is_symlink())
        result = self.guard.run(self.base, self.bin)
        self.assertTrue(result["ok"])
        self.assertEqual(rally.resolve(), (self.base / self.first / "rally"))
        self.assertEqual(engine.resolve(), (self.base / self.first / "rally-engine"))
        saved, = result["last_repair"]["backups"]
        self.assertEqual(Path(saved).read_text(), "unrelated replacement")
        next_check = self.guard.run(self.base, self.bin)
        self.assertEqual(next_check["repaired"], [])
        self.assertEqual(next_check["last_repair"], result["last_repair"])

    def test_no_drifted_code_runs(self):
        self.activate()
        external = self.home / "other"
        external.write_text("untouched")
        (self.live / "rally").unlink()
        (self.live / "rally").symlink_to(external)
        (self.live / "rally-engine").write_text("#!/bin/sh\nexit 8\n")
        with patch.object(subprocess, "run", side_effect=AssertionError("unexpected launch")):
            result = self.guard.run(self.base, self.bin)
        self.assertTrue(result["ok"])
        self.assertEqual((self.live / "rally-engine").read_bytes(), self.engine.read_bytes())
        self.assertEqual(external.read_text(), "untouched")
        (self.live / "manifest.json").unlink()
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        shutil.rmtree(self.base / self.first)
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        self.assertTrue(self.guard.valid(self.base / self.first, self.first))

    def test_recovery_requires_an_intact_verified_copy(self):
        self.activate()
        backup = self.base / "recovery" / self.first
        (backup / "wake.py").write_text("damage")
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        self.assertTrue(self.guard.valid(backup, self.first))
        for dest in (backup, self.live):
            (dest / "rally-engine").write_text("damage")
        result = self.guard.run(self.base, self.bin)
        self.assertFalse(result["ok"])
        self.assertIn("Invalid repair source", result["error"])
        self.assertEqual(result["repaired"], [])

    def test_no_automatic_downgrade_or_cross_directory_selection(self):
        self.activate()
        self.core.write_text("#!/bin/sh\necho rally 2 replies inbox handoff\n")
        second = self.package("v2")
        self.app.activate(second, None, None)
        self.live.unlink()
        self.live.symlink_to(self.base / self.first)
        (self.base / "previous").unlink()
        (self.base / "previous").symlink_to(self.home)
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        self.assertEqual(self.live.resolve().name, second)
        self.assertEqual((self.base / "previous").resolve().name, self.first)
        self.app.rollback(self.first)
        self.assertEqual(self.live.resolve().name, self.first)
        self.assertEqual(self.guard.run(self.base, self.bin)["repaired"], [])
        (self.base / "approved-release").write_text('{"release":"../oops","previous":null,"guard":""}')
        self.assertFalse(self.guard.run(self.base, self.bin)["ok"])

    def test_realistic_pre_guard_upgrade_and_rollback(self):
        self.bin.mkdir(parents=True)
        self.base.mkdir(parents=True, mode=0o700)
        old = self.home / "legacy"
        old.mkdir()
        for name in self.app.LEGACY:
            shutil.copy2(self.app.HERE / name, old / name)
        manifest = old / "manifest.json"
        manifest.write_text(json.dumps(self.app.manifest(old, self.app.LEGACY), sort_keys=True))
        prior = self.base / self.app.digest(manifest)
        old.rename(prior)
        self.live.symlink_to(prior)
        for name in self.guard.COMMANDS:
            (self.bin / name).symlink_to(self.live / name)
        self.activate()
        self.app.rollback(prior.name)
        self.assertEqual(self.live.resolve(), prior)
        with patch.object(subprocess, "run", side_effect=AssertionError("no legacy maintenance")):
            self.assertTrue(self.guard.run(self.base, self.bin, maintain=True)["ok"])

    def test_bootstrap_does_not_execute_a_drifted_guard(self):
        self.activate()
        entry = self.base / "guard.py"
        entry.unlink()
        entry.write_text("raise SystemExit(42)")
        import hashlib
        source = b"print('pinned')"
        digest = hashlib.sha256(source).hexdigest()
        pin = self.base / "approved-release"
        approved = self.guard.pin(self.base)
        pin.write_text(json.dumps(dict(approved, guard=digest)))
        recovery = self.base / "recovery" / ("guard-" + digest)
        recovery.write_bytes(source)
        cmd = ["/usr/bin/python3", "-IB", "-c", self.guard.BOOT, str(entry)]
        self.assertEqual(subprocess.check_output(cmd).strip(), b"pinned")
        recovery.unlink()
        self.assertEqual(subprocess.run(cmd, capture_output=True).returncode, 1)
        pin.write_text(json.dumps(approved))
        self.assertTrue(self.guard.run(self.base, self.bin)["ok"])
        self.assertEqual(self.guard.digest(entry), approved["guard"])

    def test_login_item_and_bounded_session_maintenance(self):
        self.activate()
        (self.home / "Library/LaunchAgents").mkdir(parents=True)
        absent = subprocess.CompletedProcess([], 1, stdout=b"")
        with patch.object(subprocess, "run", return_value=absent) as call:
            self.guard.login_item(self.base, self.home, True)
            self.assertEqual(call.call_args.args[0][:2], ["launchctl", "bootstrap"])
        label = self.home / "Library/LaunchAgents" / (self.guard.LABEL + ".plist")
        label.write_bytes(b"drift")
        with patch.object(subprocess, "run") as call:
            result = self.guard.run(self.base, self.bin, self.home, maintain=True)
            self.assertTrue(result["ok"])
            self.assertEqual(label.read_bytes(), self.guard.plist(self.base))
            call.assert_called_once_with(["/usr/bin/python3", "-IB",
                                          self.base / self.first / "session.py", "maintain"],
                                         stdout=subprocess.DEVNULL, timeout=15, check=True)
        with patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired("session", 15)):
            result = self.guard.run(self.base, self.bin, self.home, maintain=True)
            self.assertFalse(result["ok"])
            self.assertIn("timed out", result["error"])


if __name__ == "__main__":
    unittest.main()
