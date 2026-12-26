# SPDX-License-Identifier: Apache-2.0
"""Release transitions under a private installation root."""
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch


class InstallPairTests(unittest.TestCase):
    def setUp(self):
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.home = Path(fixture.name).resolve()
        self.source = Path(__file__).resolve().parents[2] / "scripts/rally_app"
        spec = importlib.util.spec_from_file_location("install", self.source / "install.py")
        app = self.app = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(app)
        app.HOME = self.home
        app.BASE = self.base = self.home / ".local/lib/rally-point"
        app.BIN = self.home / ".local/bin"
        self.first = self.package("one")

    def package(self, name):
        core, engine = self.home / "core", self.home / "engine"
        core.write_text(f"#!/bin/sh\necho rally {name} replies inbox handoff\n")
        engine.write_text("#!/bin/sh\necho rally-engine 1 agent consult rpc bind grant\n")
        self.app.HERE = self.source
        release = self.app.build(self.home / name, core, engine)
        self.app.HERE = self.home / name
        return release

    def test_upgrade_from_previous_layout(self):
        app = self.app
        self.base.mkdir(mode=0o700, parents=True)
        app.BIN.mkdir(parents=True)
        old = self.home / "old"
        shutil.copytree(app.HERE, old)
        (old / "pair.py").unlink()
        manifest = old / "manifest.json"
        manifest.write_text(json.dumps(app.manifest(old, app.PRE_PAIR), sort_keys=True))
        prior = app.digest(manifest)
        old.rename(self.base / prior)
        current = self.base / "current"
        current.symlink_to(self.base / prior)
        for name in "rally", "rally-engine":
            (app.BIN / name).symlink_to(current / name)
        pin = self.base / "approved-release"
        pin.write_text(json.dumps(dict(release=prior, previous=None, guard=app.digest(current / "guard.py"))))
        pin.chmod(0o600)
        with self.assertRaises(ValueError):
            app.verify(self.base / prior, prior)
        self.assertEqual(app.activate(self.first, None, None)["previous"], prior)
        self.assertTrue((current / "pair.py").is_file())
        self.assertEqual(app.rollback(prior)["release"], prior)
        self.assertEqual(app.rollback(prior)["previous"], self.first)
        self.assertEqual(current.resolve().name, prior)

    def test_exact_target_required(self):
        app = self.app
        app.activate(self.first, None, None)
        second = self.package("two")
        app.activate(second, None, None)
        for target in None, "", "../current", "a" * 64:
            with self.assertRaises(ValueError):
                app.rollback(target)
        with self.assertRaises(ValueError):
            app.activate(None, None, None)
        self.assertEqual((self.base / "current").resolve().name, second)

    def test_partial_pair_state_blocks_direct_changes(self):
        app = self.app
        app.activate(self.first, None, None)
        second = self.package("two")
        for name in "pair.json", "desired.json", "pair-lease.json":
            marker = self.base / name
            marker.symlink_to(self.home / "missing")
            with self.assertRaisesRegex(ValueError, "pair manager"):
                app.activate(second, None, None)
            with self.assertRaisesRegex(ValueError, "pair manager"):
                app.rollback(self.first)
            marker.unlink()
        self.assertEqual((self.base / "current").resolve().name, self.first)

    def test_only_exact_paired_decision_can_switch(self):
        app = self.app
        app.activate(self.first, None, None)
        second = self.package("two")
        decision = dict(generation=2, release=second)
        desired = self.base / "desired.json"
        desired.write_text(json.dumps(decision))
        desired.chmod(0o600)
        with self.assertRaises(ValueError):
            app.activate(second, None, None, pair_decision=decision)
        pair = self.base / "pair.json"
        pair.write_text("{}")
        pair.chmod(0o600)
        for record in pair, desired:
            record.chmod(0o644)
            with self.assertRaisesRegex(ValueError, "pair state"):
                app.activate(second, None, None, pair_decision=decision)
            record.chmod(0o600)
        with patch.object(subprocess, "run", side_effect=AssertionError("unexpected probe")):
            for bad in (None, {}, dict(decision, generation=1), dict(decision, release=self.first),
                        dict(decision, generation=2.0), dict(decision, extra=True)):
                with self.assertRaises(ValueError):
                    app.activate(second, None, None, pair_decision=bad)
            desired.write_text(json.dumps(dict(decision, generation=2.0)))
            with self.assertRaises(ValueError):
                app.activate(second, None, None, pair_decision=decision)
        self.assertEqual((self.base / "current").resolve().name, self.first)
        desired.write_text(json.dumps(decision))
        result = app.activate(second, None, None, pair_decision=decision)
        self.assertEqual(result, dict(release=second, previous=self.first))
        self.assertEqual(result, app.activate(second, None, None, pair_decision=decision))
        with self.assertRaises(ValueError):
            app.rollback(self.first)
        self.assertEqual((self.base / "current").resolve().name, second)
        self.assertEqual((self.base / "previous").resolve().name, self.first)
        self.assertEqual(json.loads((self.base / "approved-release").read_bytes())["previous"], self.first)
