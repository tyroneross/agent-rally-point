# SPDX-License-Identifier: Apache-2.0
"""Two private installations. Only the SSH wire and macOS services are simulated."""
import importlib.util
import io
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import unittest
from unittest.mock import patch

APP = Path(__file__).resolve().parents[2] / "scripts/rally_app"


def load(path):
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class PairTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.key = secrets.token_hex(32)
        self.old, self.new = (self.package(i) for i in (1, 2))
        self.studio = self.machine("studio")
        self.book = self.machine("book")
        self.lose = None
        self.real = subprocess.run
        mocked = patch.object(subprocess, "run", self.transport)
        mocked.start()
        self.addCleanup(mocked.stop)

    def package(self, i):
        core, engine = self.root / "core", self.root / "engine"
        core.write_text("#!/bin/sh\necho rally 1 replies inbox handoff\n")
        engine.write_text(f"#!/bin/sh\necho rally-engine {i} agent consult rpc bind grant\n")
        package = self.root / str(i)
        release = load(APP / "install.py").build(package, core, engine)
        return dict(generation=i, release=release)

    def machine(self, node):
        home = self.root / node
        state = home / ".local/share/rally-point"
        state.mkdir(parents=True, mode=0o700)
        (state / "node").write_text(node)
        with patch.dict(os.environ, HOME=str(home)):
            installer = load(self.root / "1/install.py")
            installer.activate(self.old["release"], None, None)
            pair = load(installer.BASE / "current/pair.py")
            with patch("sys.stdin", io.StringIO(self.key)):
                pair.enroll("mbp" if node == "studio" else None)
        def runtime(d):
            pair.HERE = (pair.BASE / "current").resolve()
            self.assertEqual(pair.HERE.name, d["release"])
            self.assertEqual(pair.read("approved-release")["release"], pair.HERE.name)
            return dict(worker=7, node=node, release=pair.HERE.name, delivery={})
        pair.runtime = runtime
        apply = pair.apply
        def local(d):
            # Use the actual installer, suppress only login item registration.
            with patch.dict(os.environ, HOME=str(home)), patch.object(pair.runpy, "run_path", load_script):
                apply(d)
        run = pair.runpy.run_path
        def load_script(path):
            script = run(path)
            if path.endswith("install.py"):
                activate = script["activate"]
                script["activate"] = lambda *a, **kw: activate(*a, **dict(kw, supervise=False))
            return script
        pair.apply = local
        return pair

    def transport(self, cmd, **kw):
        if cmd[0] != "/usr/bin/ssh":
            return self.real(cmd, **kw)
        data = kw["input"]
        req = json.loads(data.split(b"\n", 1)[0])["request"]
        result = self.book.receive(self.book.config(), io.BytesIO(data))
        if self.lose == (req["action"], req["decision"]["generation"]):
            self.lose = None
            raise TimeoutError("Lost receipt")
        return subprocess.CompletedProcess(cmd, 0, self.book.encode(result), b"")

    def sync(self, d, source=None):
        return self.studio.reconcile(self.studio.config(), d, source)

    def test_switch_rollback_and_retry_preserve_previous(self):
        self.sync(self.old)
        self.sync(self.new, self.root / "2")
        self.sync(self.new)
        rollback = dict(self.old, generation=3)
        self.sync(rollback)
        self.sync(rollback)
        for p in (self.studio, self.book):
            self.assertTrue(p.ready())
            self.assertEqual(p.read("desired.json"), rollback)
            self.assertEqual(p.read("approved-release")["previous"], self.new["release"])
            p.HERE = p.BASE / self.new["release"]
            self.assertFalse(p.ready())

    def test_interruption_and_duplicate_receipts(self):
        self.sync(self.old)
        self.lose = ("stage", 2)
        with self.assertRaises(TimeoutError):
            self.sync(self.new, self.root / "2")
        for p in (self.studio, self.book):
            self.assertEqual(p.read("desired.json"), self.old)
        self.lose = ("commit", 2)
        with self.assertRaises(TimeoutError):
            self.sync(self.new)
        for p in (self.studio, self.book):
            self.assertFalse(p.ready())
        self.lose = ("confirm", 2)
        with self.assertRaises(TimeoutError):
            self.sync(self.new)
        self.assertFalse(self.book.ready())
        self.sync(self.new)
        self.assertTrue(self.book.ready())

    def test_failed_runtime_does_not_prevent_explicit_rollback(self):
        with patch.object(self.studio, "runtime", side_effect=ValueError):
            with self.assertRaises(ValueError):
                self.sync(self.new, self.root / "2")
        self.sync(dict(self.old, generation=3))
        self.assertTrue(self.studio.ready())
        self.assertTrue(self.book.ready())

    def test_stale_conflicting_and_skipped_decisions(self):
        self.sync(self.new, self.root / "2")
        for d in (self.old, dict(self.old, generation=2), dict(self.old, generation=4)):
            with self.assertRaises(ValueError):
                self.sync(d)
            with self.assertRaises(ValueError):
                self.studio.remote(self.studio.config(), "commit", d)
        self.assertTrue(self.book.ready())

    def test_wrong_key_expired_lease_and_missing_configuration(self):
        self.sync(self.old)
        with self.assertRaises(ValueError):
            self.studio.remote(dict(self.studio.config(), key=secrets.token_hex(32)), "confirm", self.old)
        with patch.object(self.book.time, "time", return_value=0):
            self.assertFalse(self.book.ready())
        lease = self.book.read("pair-lease.json")
        self.book.save("pair-lease.json", dict(lease, checked=lease["checked"] - 100))
        self.assertFalse(self.book.ready())
        (self.studio.BASE / "pair.json").unlink()
        self.assertFalse(self.studio.ready())

    def test_tampered_engine_never_published(self):
        (self.root / "2/rally-engine").write_bytes(b"corrupt")
        with self.assertRaises(ValueError):
            self.sync(self.new, self.root / "2")
        for p in (self.studio, self.book):
            self.assertEqual(p.read("approved-release")["release"], self.old["release"])

    def test_enrolled_worker_alias_is_repaired_and_original_preserved(self):
        p = self.studio
        guard = load(p.HERE / "guard.py")
        worker = p.HOME / ".rally-engine/worker/bin/rally-engine"
        worker.parent.mkdir(parents=True)
        worker.write_bytes(b"retained")
        binary = p.HOME / ".local/bin"
        self.assertTrue(guard.run(p.BASE, binary)["ok"])
        self.assertFalse(worker.is_symlink())
        (p.BASE / "legacy-engine-link").write_bytes(b"worker/bin/rally-engine\n")
        report = guard.run(p.BASE, binary)
        self.assertTrue(report["ok"])
        self.assertEqual(worker.resolve(), p.HERE / "rally-engine")
        self.assertEqual(Path(report["last_repair"]["backups"][0]).read_bytes(), b"retained")
        worker.unlink()
        self.assertFalse(guard.run(p.BASE, binary, check_only=True)["ok"])
        self.assertTrue(guard.run(p.BASE, binary)["ok"])
        self.assertEqual(worker.resolve(), p.HERE / "rally-engine")

    def test_modified_confirmation_is_rejected(self):
        self.sync(self.old)
        p = self.book
        lease = p.read("pair-lease.json")
        lease["checked"] -= 1
        (p.BASE / "pair-lease.json").write_bytes(p.encode(lease))
        self.assertFalse(p.ready())
