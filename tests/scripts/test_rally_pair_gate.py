# SPDX-License-Identifier: Apache-2.0
"""Exercise release changes with an isolated queue and no live transports."""
import hashlib
import importlib.util
import json
import os
import runpy
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest.mock import Mock, patch


class PairGate(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        path = Path(__file__).resolve().parents[2] / "scripts/rally_app/wake.py"
        spec = importlib.util.spec_from_file_location("wake", path)
        self.app = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.app)
        self.app.STATE = self.home
        self.db = self.app.database()
        self.addCleanup(self.db.close)
        self.agent = Mock()
        self.agent.name = "studio-claude"
        self.agent.refusals = {}
        self.agent.retry = {}
        self.agent.pair_ready.return_value = False
        self.app.answer = Mock(return_value="saved answer")
        self.work = dict(sender="send-book", id="original", text="review")

    def test_remote_waits_and_local_proceeds(self):
        for key, route in [("remote", "book-gemini"), ("local", "studio-claude")]:
            self.db.execute("""INSERT INTO requests VALUES
                (?,?,?,?,'lead',?,'prompt',NULL,'queued',0)""",
                (key, key, str(self.home), self.home.stat().st_ino, route))
        def replies(room, _, flag, key):
            route = "book-gemini" if key == "remote" else "studio-claude"
            row = dict(fact=dict(tool="lead", target="wake:" + route,
                                 evidence=["wake-request:" + key]),
                       reply=dict(state="pending"), assignment=dict(diagnosis="awaiting_ack"))
            return dict(data=dict(replies=dict(rows=[row])))
        self.app.point = replies
        self.agent.name = "send-studio"
        self.agent.side_effect = [dict(id="a"), dict(id="b")]
        self.app.dispatch(self.db, self.agent)
        self.agent.assert_called_once_with("work", pool="studio-claude", key="local", text="prompt")
        self.assertEqual(tuple(self.db.execute(
            "SELECT state,prompt FROM requests WHERE token='remote'").fetchone()), ("queued", "prompt"))
        self.agent.pair_ready.return_value = True
        self.app.deliver(self.db, self.agent, self.db.execute(
            "SELECT * FROM requests WHERE token='remote'").fetchone())
        self.agent.assert_called_with("work", pool="book-gemini", key="remote", text="prompt")

    def test_paused_after_take_and_after_answer(self):
        self.app.execute(self.db, self.agent, self.work)
        self.assertEqual(self.agent.deferred, "original")
        self.app.answer.assert_not_called()
        self.assertIsNone(self.db.execute("SELECT * FROM calls").fetchone())
        self.agent.pair_ready.side_effect = [True, False, True, True]
        self.app.execute(self.db, self.agent, self.work)
        self.agent.assert_not_called()
        self.assertEqual(tuple(self.db.execute("SELECT state,answer FROM calls").fetchone()),
                         ("ready", "saved answer"))
        self.agent.return_value = dict(state="done", id="original")
        self.app.execute(self.db, self.agent, self.work)
        self.agent.assert_called_once_with("finish", id="original", result="saved answer")
        self.app.answer.assert_called_once()

    def test_studio_local_call_continues(self):
        self.agent.return_value = dict(state="done", id="original")
        self.app.execute(self.db, self.agent, dict(self.work, sender="send-studio"))
        self.app.answer.assert_called_once()
        self.agent.pair_ready.assert_not_called()

    def test_book_stream_closes_even_when_idle(self):
        self.app.ROOT = self.home / "bundle"
        self.app.ROOT.mkdir()
        current = self.home / "current"
        for role in ["send-book", "book-gemini"]:
            current.symlink_to(self.app.ROOT)
            agent = self.app.Agent(role, lambda: False)
            agent.close = Mock()
            with patch.object(self.app, "Agent", return_value=agent), \
                    patch.object(self.app.time, "sleep", side_effect=lambda _: current.unlink()), \
                    patch.object(self.app.subprocess, "Popen", side_effect=AssertionError):
                self.app.loop(role, agent.pair_ready, role == "send-book")
            self.assertEqual(agent.close.call_count, 2)  # pause, then shutdown
            self.assertEqual(self.db.execute("SELECT state FROM health WHERE role=?",
                                             (role,)).fetchone()[0], "waiting_for_pair")

    @unittest.skipUnless(os.getenv("RALLY_TEST_CORE"), "set RALLY_TEST_CORE to the built rally CLI")
    def test_native_passive_exchange(self):
        repo = self.home / "repo"
        repo.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
        base = self.home / ".local/lib/rally-point"
        release = "a" * 64
        binary = base / release / "rally-core"
        binary.parent.mkdir(parents=True)
        shutil.copy2(os.environ["RALLY_TEST_CORE"], binary)
        room = self.home / ".config/rally-delivery" / hashlib.sha256(os.fsencode(repo)).hexdigest()
        room.mkdir(mode=0o700, parents=True)
        cfg = room / "config.json"
        cfg.write_text(json.dumps(dict(local="studio", remote="book", peer_root="/book")))
        cfg.chmod(0o600)
        packet = dict(version=1, to="studio", root="/book", destination=str(repo),
                      endpoints={}, requests=[], receipts=[], **{"from": "book"})
        (room / "offer.json").write_text(json.dumps(dict(packet, to="book", root=str(repo),
            destination="/book", **{"from": "studio"})))
        def exchange():
            return subprocess.run([binary, "delivery", "--exchange"], cwd=repo,
                env=dict(os.environ, HOME=str(self.home), SSH_CONNECTION="fixture"),
                input=json.dumps(packet), text=True, capture_output=True, timeout=5)
        received = room / "remote.json"
        self.assertEqual(exchange().returncode, 0)
        received.unlink()
        for name in ("desired.json", "pair.json", "pair-lease.json"):
            marker = base / name
            marker.touch()
            self.assertNotEqual(exchange().returncode, 0, name)
            self.assertFalse(received.exists())
            marker.unlink()
        (base / "pair.json").touch()
        gate = binary.with_name("pair.py")
        gate.write_text("raise SystemExit(1)")
        self.assertNotEqual(exchange().returncode, 0)
        self.assertFalse(received.exists())
        # The lease expires between opening the connection and accepting the packet.
        gate.write_text("from pathlib import Path\n"
                        "marker = Path(__file__).with_suffix('.checked')\n"
                        "if marker.exists(): raise SystemExit(1)\n"
                        "marker.touch()")
        self.assertNotEqual(exchange().returncode, 0)
        self.assertFalse(received.exists())
        # Exercise the real installed readiness helper against a private fake HOME.
        shutil.copy2(Path(self.app.__file__).with_name("pair.py"), gate)
        node = self.home / ".local/share/rally-point/node"
        node.parent.mkdir(parents=True)
        node.write_text("studio")
        (base / "current").symlink_to(binary.parent)
        decision = dict(generation=1, release=release)
        cfg = dict(node="studio", key="a" * 64, peer="test")
        lease = dict(node="studio", checked=time.time(), decision=decision)
        lease["proof"] = runpy.run_path(str(gate))["tag"](cfg, lease)
        for name, record in {
            "pair.json": cfg,
            "desired.json": decision,
            "approved-release": dict(release=release),
            "pair-lease.json": lease
        }.items():
            (base / name).write_text(json.dumps(record))
            (base / name).chmod(0o600)
        result = exchange()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(received.read_text()), packet)
