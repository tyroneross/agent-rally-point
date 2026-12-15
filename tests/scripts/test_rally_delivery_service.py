#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
# SPDX-License-Identifier: Apache-2.0
"""Run with python3 -m unittest discover -s tests/scripts -p test_rally_delivery_service.py."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/rally-delivery-service.py"
SPEC = importlib.util.spec_from_file_location("service", SCRIPT)
service = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(service)


class DeliveryServiceTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.repo = self.home / "path with spaces" / "repo"
        (self.repo / ".rally").mkdir(parents=True)
        self.binary = self.home / ".local/bin/rally"
        self.binary.parent.mkdir(parents=True)
        self.binary.touch(mode=0o700)
        self.active = ["--remote", "studio", "--peer", "mac-studio", "--peer-root",
                       "/Users/studio/repo", "--peer-bin", "/Users/studio/.local/bin/rally"]
        self.job = None
        self.fail_next = False
        for ctx in (patch.object(Path, "home", return_value=self.home),
                    patch.object(service.sys, "platform", "darwin"),
                    patch.object(service.shutil, "which", return_value="/opt/homebrew/bin/tmux"),
                    patch.object(service.time, "sleep"),
                    patch.object(service, "launch", side_effect=self.launch)):
            ctx.start()
            self.addCleanup(ctx.stop)

    def launch(self, verb, *args):
        if verb == "print":
            if self.job:
                return f"\tpath = {self.job}\n\tpid = 123\n"
        elif verb == "bootout":
            self.assertIsNotNone(self.job)
            self.job = None
        elif verb == "bootstrap":
            if self.fail_next:
                self.fail_next = False
                raise RuntimeError("simulated bootstrap failure")
            self.assertIsNone(self.job)
            self.job = args[1]
        else:
            self.fail(f"unexpected launchctl {verb}")

    def command(self, verb, *args):
        opts = ["--local", "mbp"] if verb == "install" else []
        return service.manage(service.arguments([verb, "--repo", str(self.repo), *opts, *args]))

    def test_active_install_status_and_remove(self):
        installed = self.command("install", *self.active)
        self.assertEqual(installed["state"], "running")
        job = plistlib.loads(Path(installed["plist"]).read_bytes())
        self.assertEqual(job["ProgramArguments"], [str(self.binary), "delivery", "--json"])
        self.assertTrue(job["RunAtLoad"] and job["KeepAlive"])
        self.assertEqual(job["WorkingDirectory"], str(self.repo))
        self.assertEqual(job["EnvironmentVariables"]["RALLY_DELIVERY_PEER"], "mac-studio")
        settings = Path(installed["settings"])
        digest = hashlib.sha256(os.fsencode(self.repo)).hexdigest()
        self.assertEqual(settings, self.home / ".config/rally-delivery" / digest / "config.json")
        self.assertEqual(json.loads(settings.read_text()), {
            "local": "mbp", "remote": "studio", "floor": 0, "peer_root": "/Users/studio/repo",
            "peer": "mac-studio"})
        for key in ("settings", "log", "plist"):
            self.assertEqual(Path(installed[key]).stat().st_mode & 0o777, 0o600)
        self.assertEqual(settings.parent.stat().st_mode & 0o777, 0o700)
        self.assertEqual(self.command("status")["pid"], 123)
        self.command("uninstall")
        self.assertFalse(settings.exists() or Path(installed["plist"]).exists())
        self.assertFalse(self.command("status")["installed"])
        self.command("uninstall")

    def test_passive_room_has_no_ssh_target(self):
        result = self.command("install", "--passive", "--remote", "studio",
                              "--peer-root", "/Users/studio/repo", "--dry-run")
        self.assertEqual(result["registration"]["peer_root"], "/Users/studio/repo")
        self.assertNotIn("RALLY_DELIVERY_PEER", result["config"]["EnvironmentVariables"])
        self.assertFalse(Path(result["settings"]).exists())
        service.launch.assert_not_called()

    def test_local_only_does_not_inherit_peers(self):
        with patch.dict(os.environ, {"RALLY_DELIVERY_PEER": "other"}):
            cfg = self.command("install", "--dry-run")["config"]
        self.assertEqual(set(cfg["EnvironmentVariables"]), {"PATH", "RALLY_DELIVERY_LOCAL"})
        self.assertIn("/opt/homebrew/bin", cfg["EnvironmentVariables"]["PATH"].split(":"))

    def test_reject_ambiguous_or_unsafe_peer(self):
        for args in (["--passive", "--remote", "studio"], ["--remote", "mbp"],
                     [*self.active, "--peer=-oProxyCommand=other"],
                     [*self.active, "--peer-root", "/Users/x;id"],
                     [*self.active, "--peer-bin", "/bin/../bin/rally"],
                     [*self.active, "--remote", "mbp"], [*self.active, "--passive"]):
            with self.subTest(args=args), self.assertRaises(ValueError):
                self.command("install", *args)
        service.launch.assert_not_called()

    def test_reject_repo_binary_and_unsafe_binary(self):
        repo_binary = self.repo / "rally"
        repo_binary.touch(mode=0o700)
        self.binary.chmod(0o777)
        for path in (repo_binary, self.binary):
            with self.assertRaises(ValueError):
                self.command("install", "--bin", str(path))
        service.launch.assert_not_called()

    def test_private_configuration_cannot_be_replaced_via_symlink(self):
        path = Path(self.command("install", "--dry-run")["settings"])
        path.parent.mkdir(mode=0o700, parents=True)
        path.symlink_to(self.binary)
        with self.assertRaises(ValueError):
            self.command("install")
        self.assertEqual(self.binary.read_bytes(), b"")
        service.launch.assert_not_called()

    def test_failed_reinstall_restores_old_configuration_and_process(self):
        original = self.command("install", *self.active)
        files = [Path(original[key]) for key in ("settings", "plist")]
        contents = [path.read_bytes() for path in files]
        self.fail_next = True
        with self.assertRaisesRegex(RuntimeError, "bootstrap failure"):
            self.command("install", *self.active)
        self.assertEqual(contents, [path.read_bytes() for path in files])
        self.assertEqual(self.job, original["plist"])

    def test_reinstall_preserves_cursor_until_explicit_revocation(self):
        original = self.command("install", *self.active)
        settings = Path(original["settings"])
        saved = json.loads(settings.read_text())
        saved["floor"] = 37
        settings.write_text(json.dumps(saved))
        remote = settings.with_name("remote.json")
        remote.write_text("old peer")
        self.command("install", *self.active)
        self.assertEqual(json.loads(settings.read_text())["floor"], 37)
        for option, change in (("--peer", "other"), ("--peer-root", "/new/room"),
                               ("--remote", "another"), ("--local", "different")):
            with self.subTest(option=option), self.assertRaisesRegex(ValueError, "Uninstall"):
                self.command("install", *self.active, option, change)
        self.assertEqual(self.command("status")["state"], "running")
        archive = Path(self.command("uninstall")["archive"])
        self.assertEqual((archive / "remote.json").read_text(), "old peer")
        self.command("install", *self.active, "--peer", "other")
        self.assertFalse(remote.exists())
        self.assertEqual(json.loads(settings.read_text())["floor"], 0)

    def test_failed_first_install_removes_config(self):
        preview = self.command("install", "--dry-run")
        self.fail_next = True
        with self.assertRaisesRegex(RuntimeError, "bootstrap failure"):
            self.command("install")
        for key in ("settings", "plist"):
            self.assertFalse(Path(preview[key]).exists())

    def test_reject_foreign_service_before_bootout(self):
        existing = self.command("install")
        self.job = "/other/job.plist"
        with self.assertRaisesRegex(ValueError, "unrelated service"):
            self.command("uninstall")
        self.assertTrue(Path(existing["settings"]).exists())
        self.assertEqual(self.job, "/other/job.plist")

    def test_service_label_is_unique_per_canonical_repository(self):
        first = self.command("install", "--dry-run")["label"]
        alias = self.home / "alias"
        alias.symlink_to(self.repo)
        self.repo = alias
        self.assertEqual(self.command("install", "--dry-run")["label"], first)
        self.repo = self.home / "different project" / "repo"
        (self.repo / ".rally").mkdir(parents=True)
        self.assertNotEqual(self.command("install", "--dry-run")["label"], first)


if __name__ == "__main__":
    unittest.main()
