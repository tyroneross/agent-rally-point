# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Assignment checks with real Git, optional Rally CLI and controlled Engine responses."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import rally_assignment as adapter


@unittest.skipUnless(shutil.which("rally"), "requires Rally CLI")
class ProxyTest(unittest.TestCase):
    def test_same_shell_can_record_acceptance_and_completion(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ, {
                "HOME": root, "PATH": os.environ["PATH"], "RALLY_SESSION_ID": "sender",
                "RALLY_DAEMON_AUTOSTART": "0"}, clear=True):
            before = os.getcwd()
            try:
                os.chdir(root)
                adapter.call("git", "init", "-q")
                adapter.rally("init")
                # The operator importing the request can also be the local worker.
                imported = adapter.proxy_say("enrolled", "peer:lead", "handoff", "--target", "worker",
                                             "--subject", "check", "--deliver", "local")
                local_id = imported["say"]["fact"]["event_id"]
                adapter.rally("say", "handoff", "--tool", "worker", "--target", "peer:lead",
                              "--ref", local_id, "--handoff-state", "accepted",
                              "--subject", "received", "--deliver", "local")
                self.assertEqual(adapter.handoff(local_id, "peer:lead", "worker")["reply"]["state"],
                                 "accepted")

                proxy = "peer:worker"
                fact = adapter.rally("say", "handoff", "--tool", "lead", "--target", proxy,
                                     "--deliver", "local", "--subject", "check")["say"]["fact"]
                link = dict(session="enrolled", event_id=fact["event_id"], sender="lead")
                report = dict(binding=link, subject="received", state="accepted", reply_id="r1")
                journal = Path(".git/rally-transfer")
                adapter.record_report(report, proxy, journal)
                os.environ["RALLY_SESSION_ID"] = "new-shell"
                report.update(state="done", completion="evidenced", candidate={"text": "ok"},
                              reply_id="r2", subject="tested")
                adapter.record_report(report, proxy, journal)
                self.assertTrue(adapter.record_report(report, proxy, journal)["replayed"])
                row = adapter.handoff(fact["event_id"], "lead", proxy)
                self.assertEqual([r["state"] for r in row["reply"]["history"]], ["accepted", "done"])
                self.assertEqual(row["completion_status"], "evidenced")
            finally:
                os.chdir(before)


class AssignmentTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(tmp.name)
        self.git("init", "-q")
        Path("f").write_text("base")
        self.git("add", "f")
        self.git("-c", "user.email=test@example.invalid", "-c", "user.name=test",
                 "commit", "-qm", "fixture")
        self.args = argparse.Namespace(repo="demo", task="job", session="s", sender="a", worker="b",
            event="original", path="f", base=self.git("rev-parse", "HEAD").strip(),
            action="receive", candidate=False, record=False, after=0)
        self.sent = []
        self.imports = 0
        self.frame = dict(event_id="original", subject="review only")
        self.reply = dict(tool="b", ref="local", event_id="reply", kind="artifact", subject="edited")
        self.page = dict(repo="demo", task="job", items=[dict(seq=1,text=json.dumps(self.frame))])
        self.real = adapter.call
        for name, fn in [("call", self.call), ("rally", self.room)]:
            mock = patch.object(adapter, name, fn)
            mock.start()
            self.addCleanup(mock.stop)

    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True)

    def call(self, tool, *args, data=None):
        if tool == "git":
            return self.real(tool, *args)
        self.assertEqual(tool, "rally-engine")
        if args[1] == "inbox":
            return json.dumps(self.page)
        self.assertEqual(args[1], "send")
        self.sent.append(json.loads(data))
        return '{"seq":1}'

    def room(self, action, *args, env=None):
        if action == "say":
            self.assertNotIn("RALLY_MANAGED_SESSION_MODE", env)
            self.assertNotEqual(env["RALLY_SESSION_ID"], os.getenv("RALLY_SESSION_ID"))
            if "peer:b" in args:
                self.assertIn("original", args)
                self.assertEqual(args[0], "artifact")
                return {"say":{"fact":{"event_id":"mirrored"}}}
            self.assertIn("peer:a", args)
            self.imports += 1
            return {"say":{"fact":{"event_id":"local"}}}
        remote = "original" in args
        tags = ["repo:demo","task:job","forward:s","base:"+self.args.base,"path:f"]
        fact = dict(event_id="original" if remote else "local", kind="handoff",
                    tool="a" if remote else "peer:a", target="peer:b" if remote else "b", subject="review only",
                    evidence=tags if remote else ["remote:original"])
        return {"replies":{"rows":[dict(fact=fact, reply_fact=self.reply, reply={"state":"done"},
                                       completion_status="evidenced")]}}

    def test_proxy_lease_survives_caller_change_and_is_scoped(self):
        leases = []

        def capture(action, *args, env):
            self.assertNotIn("RALLY_MANAGED_SESSION_MODE", env)
            leases.append(env["RALLY_SESSION_ID"])

        with patch.object(adapter, "rally", capture), patch.dict(os.environ, {
                "RALLY_SESSION_ID": "caller", "RALLY_MANAGED_SESSION_MODE": "task"}):
            adapter.proxy_say("s", "peer:b", "handoff")
            self.assertEqual(os.environ["RALLY_SESSION_ID"], "caller")
            self.assertEqual(os.environ["RALLY_MANAGED_SESSION_MODE"], "task")
            os.environ["RALLY_SESSION_ID"] = "another"
            adapter.proxy_say("s", "peer:b", "artifact")
            adapter.proxy_say("other", "peer:b", "artifact")
            adapter.proxy_say("s", "peer:a", "handoff")
        self.assertEqual(leases[0], leases[1])
        self.assertEqual(len(set(leases)), 3)

    def test_roundtrip_and_changed_candidate(self):
        adapter.transfer(self.args)
        self.git("worktree", "add", "-q", "--detach", "linked")
        os.chdir("linked")
        self.assertTrue(adapter.transfer(self.args)["replayed"])
        self.assertEqual(self.imports, 1)
        self.args.action = "report"
        self.args.candidate = True
        Path("f").write_text("changed")
        adapter.transfer(self.args)
        self.assertTrue(adapter.transfer(self.args)["replayed"])
        Path("f").write_text("again")
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.assertEqual(len(self.sent), 1)
        self.page["items"][0]["text"] = json.dumps(self.sent[0])
        self.args.action = "collect"
        self.args.candidate = False
        self.assertTrue(adapter.transfer(self.args)["verification_required"])
        self.args.record = True
        self.assertEqual(adapter.transfer(self.args)["reports"][0]["recorded"]["event_id"], "mirrored")
        self.assertTrue(adapter.transfer(self.args)["reports"][0]["recorded"]["replayed"])
        self.sent[0]["candidate"]["path"] = "elsewhere"
        self.page["items"][0]["text"] = json.dumps(self.sent[0])
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)

    def test_wrong_scope_or_actor(self):
        self.args.action = "report"
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.args.action = "receive"
        self.args.task = "another"
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.args.task = "job"
        adapter.transfer(self.args)
        self.reply["tool"] = "wrong"
        self.args.action = "report"
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.assertFalse(self.sent)

    def test_no_redirect_or_unevidenced_file(self):
        adapter.transfer(self.args)
        self.args.worker = "c"
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.assertEqual(self.imports, 1)
        self.args.worker = "b"
        self.args.action = "report"
        self.args.candidate = True
        self.reply["kind"] = "resolve"
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.assertFalse(self.sent)

    def test_reject_stale_base_and_newly_staged_path(self):
        base = self.args.base
        self.args.base = "0" * len(base)
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.args.base = base
        self.args.path = "new"
        Path("new").write_text("unrelated")
        self.git("add", "new")
        with self.assertRaises(ValueError):
            adapter.transfer(self.args)
        self.assertEqual(self.imports, 0)

    def test_uncertain_send_never_retried(self):
        journal = Path("journal")
        with self.assertRaises(RuntimeError):
            adapter.once(journal, ["a"], lambda: self.fail_send())
        with self.assertRaisesRegex(ValueError, "uncertain"):
            adapter.once(journal, ["a"], lambda: self.fail("resent"))

    def fail_send(self):
        raise RuntimeError("no confirmation")


if __name__ == "__main__":
    unittest.main()
