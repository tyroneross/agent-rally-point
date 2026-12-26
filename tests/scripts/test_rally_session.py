# SPDX-License-Identifier: Apache-2.0
"""Test service ownership and incomplete Engine replies without touching launchd."""
import importlib.util
import os
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch


def load(name):
    path = Path(__file__).resolve().parents[2] / "scripts/rally_app" / (name + ".py")
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class Recovery(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.s = load("session")
        self.w = load("wake")
        for item in (patch.object(Path, "home", return_value=self.home),
                     patch.object(self.s, "launch", return_value=None)):
            item.start()
            self.addCleanup(item.stop)
        self.base = self.s.directory()
        self.base.mkdir(parents=True)
        (self.base / "approved-release").touch()
        self.label = self.w.LABEL
        self.plist = self.home / "Library/LaunchAgents" / (self.label + ".plist")
        self.plist.parent.mkdir(parents=True)
        self.data = plistlib.dumps(dict(Label=self.label,
            WorkingDirectory=str(self.home),
            ProgramArguments=[str(self.base / "current/rally"), "wake", "serve"]))
        self.plist.write_bytes(self.data)
        self.s.enroll(self.plist, True)

    def test_missing_job_restored_unless_stopped(self):
        self.plist.unlink()
        self.assertEqual(self.s.maintain(), {self.label: "restored"})
        self.s.launch.assert_called_with("bootstrap", self.s.DOMAIN, str(self.plist))
        self.assertEqual(self.plist.read_bytes(), self.data)
        self.s.enroll(self.plist, False)
        self.plist.unlink()
        self.assertEqual(self.s.maintain(), {})
        self.assertFalse(self.plist.exists())

    def test_other_labels_untouched(self):
        self.s.launch.return_value = "path = another-owner\npid = 1234\n"
        with self.assertRaisesRegex(RuntimeError, "Unrelated service"):
            self.s.maintain()
        self.assertEqual(self.s.launch.call_count, 1)

    def test_never_load_unknown_program(self):
        self.plist.write_bytes(plistlib.dumps(dict(Label=self.label,
            WorkingDirectory=str(self.home), ProgramArguments=["wrong"])))
        self.s.enroll(self.plist, True)
        with self.assertRaisesRegex(RuntimeError, "entry point"):
            self.s.maintain()
        self.s.launch.assert_not_called()

    def test_partial_frame_bounded(self):
        a, b = os.pipe()
        with os.fdopen(a, "rb") as reader, os.fdopen(b, "wb", buffering=0) as writer:
            writer.write(b'{"part":')
            with self.assertRaisesRegex(ValueError, "timeout"):
                self.w.read_reply(reader, timeout=0.03)

    def test_complete_reply(self):
        a, b = os.pipe()
        with os.fdopen(a, "rb") as reader, os.fdopen(b, "wb", buffering=0) as writer:
            writer.write(b'{"ok":true}\n')
            self.assertTrue(self.w.read_reply(reader)["ok"])


if __name__ == "__main__":
    unittest.main()
