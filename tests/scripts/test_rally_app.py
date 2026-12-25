# SPDX-License-Identifier: Apache-2.0
"""Run with temporary state only. No real provider, host login item or SSH."""
import contextlib
import importlib.util
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import Mock

APP = Path(__file__).resolve().parents[2] / "scripts/rally_app"


def load(name):
    spec = importlib.util.spec_from_file_location(name, APP / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class WakeTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.app = load("wake")
        self.app.STATE = self.root
        self.db = self.app.database()
        self.addCleanup(self.db.close)
        self.job = dict(id="job1", sender="send-book", text="Test")
        self.agent = Mock(return_value=dict(id="job1", state="done"))
        self.agent.name = "studio-claude"
        self.agent.renew = 0
        self.agent.deferred = None
        self.agent.retry = {}
        self.agent.refusals = {}
        self.app.answer = Mock(return_value="ok")

    def test_ambiguous_call_held_across_restart(self):
        self.app.answer.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.app.execute(self.db, self.agent, self.job)
        with contextlib.closing(self.app.database()) as reopened:
            self.app.execute(reopened, self.agent, self.job)
        self.app.answer.assert_called_once()
        self.agent.assert_called_once_with("block", id="job1", reason="uncertain_provider_call")

    def test_lost_finish_reuses_answer(self):
        self.agent.side_effect = [BrokenPipeError(), dict(id="job1", state="done")]
        with self.assertRaises(BrokenPipeError):
            self.app.execute(self.db, self.agent, self.job)
        self.app.execute(self.db, self.agent, self.job)
        self.app.answer.assert_called_once()
        self.assertEqual(self.agent.call_args_list[0], self.agent.call_args_list[1])
        self.assertIsNone(self.db.execute("SELECT answer FROM calls").fetchone()[0])

    def test_repeated_finish_refusal_holds_saved_answer(self):
        self.agent.side_effect = [self.app.Refused()] * 3 + [dict(state="blocked")]
        for _ in range(2):
            with self.assertRaises(self.app.Refused):
                self.app.execute(self.db, self.agent, self.job)
        self.app.execute(self.db, self.agent, self.job)
        self.agent.assert_called_with("block", id="job1", reason="finish_refused")
        self.assertEqual(tuple(self.db.execute("SELECT state,answer FROM calls").fetchone()),
                         ("held", "ok"))
        self.app.answer.assert_called_once()

    def test_malformed_reply_does_not_starve_next_request(self):
        for key in ("a", "b"):
            self.db.execute("""INSERT INTO requests VALUES
                (?,?,?,?,'lead','studio-claude','task',NULL,'queued',0)""",
                (key, key, str(self.root), self.root.stat().st_ino))
        self.app.deliver = Mock(side_effect=[TypeError(), None])
        self.app.dispatch(self.db, self.agent)
        self.assertEqual(self.app.deliver.call_count, 2)
        self.assertEqual(self.db.execute("SELECT COUNT(*) FROM requests WHERE state='held'").fetchone()[0], 1)

    def test_unenrolled_sender(self):
        with self.assertRaises(ValueError):
            self.app.execute(self.db, self.agent, dict(self.job, sender="untrusted"))
        self.app.answer.assert_not_called()

    def test_lost_take_resume_later_page(self):
        self.agent.side_effect = [{}, {"work": None, "active": dict(
            items=[], complete=False, next_after=12, through=16)},
            {"items": [{"state": "running", "id": "job1"}], "complete": True},
            {"work": self.job}, {"state": "done", "id": "job1"}]
        self.assertTrue(self.app.receive(self.db, self.agent))
        self.agent.assert_any_call("resume", id="job1")
        self.app.answer.assert_called_once()

    def test_first_result_already_recorded(self):
        req = dict(room=str(self.root), inode=self.root.stat().st_ino, ref="r",
                   route="studio-claude", job="job1", sender="lead", token="token", state="accepted")
        row = dict(fact=dict(target="wake:studio-claude", tool="lead", evidence=["wake-request:token"]),
                   reply=dict(state="done"), reply_fact=dict(evidence=["engine-job:job1"]))
        self.app.point = Mock(return_value={"data": {"replies": {"rows": [row]}}})
        self.agent.return_value = dict(id="job1", recipient="studio-claude", state="done")
        self.app.deliver(self.db, self.agent, req)
        self.app.point.assert_called_once_with(self.root, "replies", "--ref", "r")

    def test_wait_before_call_and_resume_same_job(self):
        self.agent.name = "studio-gemma"
        self.app.capacity_reserved = Mock(side_effect=[True, False])
        self.agent.side_effect = [{}, {"work": self.job}, {"work": self.job},
                                  {"state": "done", "id": "job1"}]
        self.app.receive(self.db, self.agent)
        self.app.answer.assert_not_called()
        self.assertIsNone(self.db.execute("SELECT job FROM calls").fetchone())
        self.app.receive(self.db, self.agent)
        self.agent.assert_any_call("resume", id="job1")
        self.app.answer.assert_called_once()

    def test_recovery_skips_missing_room_and_matches_private_token(self):
        for token, inode in [("gone", 0), ("real", self.root.stat().st_ino)]:
            self.db.execute("""INSERT INTO requests VALUES
                (?,NULL,?,?,'lead','studio-claude','task',NULL,'preparing',0)""",
                (token, str(self.root), inode))
        fact = dict(tool="lead", target="wake:studio-claude", kind="handoff",
                    evidence=["wake-request:real"], subject="task", event_id="original")
        self.app.point = Mock(return_value={"data": {"inbox": {"addressed_page": {
            "items": [dict(fact, evidence=["wake-request:another"]), fact]}}}})
        self.app.dispatch(self.db, self.agent)
        self.assertEqual([tuple(r) for r in self.db.execute(
            "SELECT state, ref FROM requests ORDER BY token")],
            [("held", None), ("queued", "original")])
        self.agent.assert_not_called()

    def test_incompatible_engine_cannot_be_activated(self):
        installer = load("install")
        core, engine = self.root / "core", self.root / "engine"
        core.write_text("#!/bin/sh\necho rally 1 replies inbox handoff\n")
        engine.write_text("#!/bin/sh\necho rally-engine 1\n")
        dest = self.root / "release"
        version = installer.build(dest, core, engine)
        with self.assertRaisesRegex(ValueError, "Missing required commands"):
            installer.verify(dest, version)

    def test_combined_update(self):
        installer = load("install")
        installer.BASE, installer.BIN = self.root / "app", self.root / "bin"
        core, engine = self.root / "core", self.root / "engine"
        core.write_text("#!/bin/sh\necho rally 1 replies inbox handoff\n")
        engine.write_text("#!/bin/sh\necho rally-engine 1 agent consult rpc bind grant\n")
        first = self.root / "first"
        version = installer.build(first, core, engine)
        installer.HERE = first
        installer.BIN.mkdir()
        old = installer.BIN / "rally"
        old.write_text("old core")
        backup = installer.BASE / "before-bundle"
        backup.mkdir(parents=True, mode=0o700)
        installer.BASE.chmod(0o700)
        (backup / "rally").write_text("unrelated backup")
        with self.assertRaisesRegex(ValueError, "different backup"):
            installer.activate(version, installer.digest(old), None)
        self.assertEqual((backup / "rally").read_text(), "unrelated backup")
        shutil.copy2(old, backup / "rally")
        installer.activate(version, installer.digest(old), None)
        second = self.root / "second"
        engine.write_text("#!/bin/sh\necho rally-engine 2 agent consult rpc bind grant\n")
        second_version = installer.build(second, core, engine)
        installer.HERE = second
        (second / "rally-engine").write_text("corrupt")
        with self.assertRaises(ValueError):
            installer.activate(second_version, None, None)
        self.assertEqual((installer.BASE / "current").resolve().name, version)
        shutil.copyfile(engine, second / "rally-engine")
        installer.activate(second_version, None, None)
        self.assertEqual((installer.BASE / "previous").resolve().name, version)
        for name in ("rally", "rally-engine"):
            self.assertEqual((installer.BIN / name).resolve().parent.name, second_version)
        installer.HERE = first
        installer.activate(version, None, None)
        self.assertEqual((installer.BIN / "rally-engine").resolve().parent.name, version)


if __name__ == "__main__":
    unittest.main()
