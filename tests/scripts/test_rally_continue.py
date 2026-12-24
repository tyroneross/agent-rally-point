# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Exercise the foreground host against real Rally rooms and isolated clients."""
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
RALLY = os.environ.get("RALLY_BIN") or shutil.which("rally")


@unittest.skipUnless(RALLY, "requires Rally CLI")
class ContinueTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(HOME=tmp.name, PATH=str(Path(RALLY).resolve().parent)+":"+os.environ["PATH"],
                        RALLY_SESSION_ID="test-lead", RALLY_DAEMON_AUTOSTART="0")
        subprocess.run(["git", "init", "-q"], cwd=self.root, env=self.env, check=True)
        self.rally("init")
        self.calls = self.root / "calls"
        self.client = self.root / "client.py"
        self.client.write_text("""
import json, sys
from pathlib import Path
event = json.load(sys.stdin)
with open('calls','a') as f:
    print(event['event_id'], event['reason'], file=f)
if event['event_id'] == Path('fail').read_text():
    sys.exit(1)
if event['reason'] == 'open':
    print(json.dumps({'wait_for_claim':Path('claim').read_text()}))
else:
    print(json.dumps({'handled':True}))
""")

    def rally(self, *args):
        output = subprocess.check_output(["rally", *args, "--json"], cwd=self.root, env=self.env)
        return json.loads(output)["data"]

    def post(self, kind, *args):
        return self.rally("say", kind, "--tool", "lead:01", "--subject", "fixture",
                          *args)["say"]["fact"]["event_id"]

    def host(self):
        p = subprocess.Popen([sys.executable, str(ROOT / "scripts/rally_continue.py"),
                              "--tool", "agent:01", "--sender", "lead:01",
                              "--", sys.executable, str(self.client)], cwd=self.root,
                             env=dict(self.env, RALLY_SESSION_ID="test-agent"),
                             stdout=subprocess.PIPE, bufsize=0)
        self.addCleanup(p.stdout.close)
        self.addCleanup(p.wait, 5)
        self.addCleanup(p.terminate)
        return p

    def event(self, p, expected=None):
        with selectors.DefaultSelector() as selector:
            selector.register(p.stdout, selectors.EVENT_READ)
            self.assertTrue(selector.select(12), expected)
        event = json.loads(p.stdout.readline())
        if expected:
            self.assertEqual(event["status"], expected, event)
        return event

    def test_stop_during_lookup_waits_for_child(self):
        from unittest.mock import patch
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue as host

        previous = signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
        self.addCleanup(signal.signal, signal.SIGTERM, previous)
        handler = signal.getsignal(signal.SIGTERM)
        completed = []

        def interrupt(*args, **kwargs):
            signal.raise_signal(signal.SIGTERM)
            completed.append(kwargs["timeout"])

        with patch.object(host.subprocess, "run", interrupt), self.assertRaises(SystemExit):
            host.read("replies")
        self.assertEqual(completed, [30])
        self.assertIs(signal.getsignal(signal.SIGTERM), handler)

    def test_idle_limit_resets_only_on_progress(self):
        from types import SimpleNamespace
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue as host

        args = SimpleNamespace(client=[sys.executable, str(self.client)], idle_seconds=1)
        self.client.write_text("""
import time
for _ in range(3):
    time.sleep(.45)
    print('{"progress":true}', flush=True)
print('{"handled":true}')
""")
        self.assertEqual(host.invoke(args, {}), {"handled": True})
        self.client.write_text("import time; time.sleep(30)")
        with self.assertRaises(subprocess.TimeoutExpired):
            host.invoke(args, {})

    def test_reconcile_open_diagnoses_and_interrupted_result(self):
        from types import SimpleNamespace
        import sqlite3
        from unittest.mock import patch
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue as host

        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.execute("CREATE TABLE wakes(ref TEXT PRIMARY KEY, state TEXT, dependency TEXT)")
        args = SimpleNamespace(tool="worker", sender="lead", client=["client"])
        states = ("ack_overdue", "acknowledged", "progress_overdue", "accepted", "expired", "result_reported")
        page = {"items": [dict(event_id=s, kind="handoff", target="worker", tool="lead")
                          for s in states]}
        def lookup(args, ref):
            return dict(diagnosis=ref, next_action="inspect")

        with patch.object(host, "assignments", lambda a, refs: {r: lookup(a, r) for r in refs}), patch.object(host, "report"), \
                patch.object(host, "invoke") as client:
            client.return_value = {"handled": True}
            host.reconcile(args, db, page)
            host.reconcile(args, db, page)
            requests = [c.args[1] for c in client.call_args_list]
            self.assertEqual([r["diagnosis"] for r in requests], list(states[:4]))
            self.assertTrue(all(r["reason"] == "reconcile" and not r["retry_allowed"]
                                for r in requests))
            db.execute("INSERT INTO wakes VALUES ('result_reported','uncertain',NULL)")
            host.recover(args, db, "result_reported")
            self.assertEqual(db.execute("SELECT state FROM wakes WHERE ref='result_reported'").fetchone(),
                             ("handled",))
            self.assertEqual(client.call_count, 4)

    def test_handled_without_reply_monitors_progress_and_never_reexecutes(self):
        from types import SimpleNamespace
        import sqlite3
        from unittest.mock import patch
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue as host
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.execute("CREATE TABLE wakes(ref TEXT PRIMARY KEY, state TEXT, dependency TEXT)")
        args = SimpleNamespace(tool="worker", sender="lead", client=["client"], progress_seconds=5)
        fact = dict(event_id="ref", kind="handoff", target="worker", tool="lead")
        page = {"items": [fact]}
        def check(reason):
            return {"replies":{"rows":[dict(event_id="ref", fact=fact,
                                            assignment=dict(diagnosis=reason, next_action="inspect"))]}}
        with patch.object(host, "read") as lookup, patch.object(host, "report") as reports, \
                patch.object(host, "invoke", return_value={"handled": True}) as client:
            for state in ("awaiting_ack", "awaiting_ack", "accepted", "progress_overdue", "progress_overdue"):
                lookup.return_value = check(state)
                host.reconcile(args, db, page)
            self.assertEqual(client.call_count, 1)
            self.assertEqual([c.kwargs["diagnosis"] for c in reports.call_args_list],
                             ["awaiting_ack", "accepted", "progress_overdue"])
            self.assertTrue(reports.call_args_list[0].kwargs["attention_required"])
            self.assertTrue(reports.call_args.kwargs["attention_required"])
            self.assertFalse(reports.call_args.kwargs["retry_allowed"])
            self.assertEqual(lookup.call_args.args[-2:], ("--progress-within", "5s"))
            reports.side_effect = BrokenPipeError()
            lookup.return_value = check("ack_overdue")
            with self.assertRaises(BrokenPipeError):
                host.reconcile(args, db, page)
            reports.side_effect = None
            host.reconcile(args, db, page)
            self.assertEqual(reports.call_args.kwargs["diagnosis"], "ack_overdue")
            self.assertEqual(reports.call_args_list[-2].kwargs, reports.call_args.kwargs)
            lookup.side_effect = OSError("interrupted")
            host.reconcile(args, db, {"items":[]})
            self.assertEqual(reports.call_args.kwargs["diagnosis"], "lookup_failed")
            lookup.side_effect = None
            lookup.return_value = check("closed_without_evidence")
            host.reconcile(args, db, {"items":[]})
            self.assertEqual(reports.call_args.kwargs["diagnosis"], "closed_without_evidence")
            self.assertTrue(reports.call_args.kwargs["attention_required"])
            lookup.reset_mock()
            host.reconcile(args, db, {"items":[]})
            lookup.assert_not_called()
            self.assertEqual(client.call_count, 1)

    def test_monitor_rotates_and_isolates_a_failed_batch(self):
        import sqlite3
        from types import SimpleNamespace
        from unittest.mock import patch
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue as host
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        args = SimpleNamespace(tool="worker", sender="lead")
        host.reconcile(args, db, {"items": []})
        db.executemany("INSERT INTO observations VALUES (?, 'accepted')",
                       [(f"id{i:03}",) for i in range(65)])
        seen = []
        def lookup(_, refs):
            seen.append(refs)
            if len(seen) == 1:
                raise OSError("first batch unavailable")
            return {ref: dict(diagnosis="accepted", next_action="monitor_progress") for ref in refs}
        with patch.object(host, "assignments", lookup), patch.object(host, "report"):
            host.reconcile(args, db, {"items": []})
            self.assertEqual([len(batch) for batch in seen], [32, 32])
            host.reconcile(args, db, {"items": []})
            self.assertEqual(seen[-1], ["id064"])
            host.reconcile(args, db, {"items": []})
            self.assertEqual(seen[-2][0], "id000")
            self.assertEqual(db.execute("SELECT count(*) FROM observations WHERE diagnosis='accepted'").fetchone(), (65,))

    def test_recover_release_without_duplicate_or_uncertain_replay(self):
        claim = self.post("claim", "--path", "calc.py")
        (self.root / "claim").write_text(claim)

        def send(target):
            return self.post("handoff", "--target", target, "--deliver", "record")

        send("agent:other")
        failed = send("agent:01")
        (self.root / "fail").write_text(failed)
        ref = send("agent:01")
        p = self.host()
        watcher = self.event(p, "watching")["pid"]
        events = [self.event(p) for _ in range(2)]
        self.assertCountEqual([(e["event_id"], e["status"]) for e in events],
                              [(failed, "uncertain"), (ref, "waiting")])
        os.kill(watcher, signal.SIGTERM)
        self.event(p, "reconnecting")
        self.post("release", "--ref", claim)
        self.event(p, "watching")
        self.assertEqual(self.event(p, "handled")["event_id"], ref)
        p.terminate()
        p.wait(5)
        second = self.host()
        self.assertEqual(self.event(second, "uncertain")["event_id"], failed)
        self.event(second, "watching")
        fresh = send("agent:01")
        notice = self.event(second)
        # Termination immediately after flush can replay a notice, never work.
        if notice["status"] == "assignment_update":
            self.assertEqual(notice["event_id"], ref)
            self.assertTrue(notice["attention_required"])
            notice = self.event(second)
        self.assertEqual((notice["status"], notice["event_id"]), ("waiting", fresh))
        self.assertEqual(self.event(second, "handled")["event_id"], fresh)
        self.assertCountEqual(self.calls.read_text().splitlines(), [
            failed+" open", ref+" open", ref+" claim_cleared", fresh+" open", fresh+" claim_cleared"])


class LoginServiceTest(unittest.TestCase):
    def test_enrollment_and_rollback(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import plistlib

        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue_service as service

        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            (home / "Library").mkdir()
            repo = home / "checkout"
            (repo / ".rally").mkdir(parents=True)
            (repo / ".git").mkdir()
            client = home / "worker"
            client.touch(mode=0o700)
            args = SimpleNamespace(service="install", client=[str(client)],
                                   tool="agent:01", sender="lead:01", idle_seconds=60)
            def manage():
                return service.manage(args, "test", home, "pinned")

            with patch.object(service.sys, "platform", "darwin"), \
                    patch.object(service.os, "getuid", return_value=501), \
                    patch.object(service, "trusted"), patch.object(Path, "home", return_value=home), \
                    patch.object(Path, "cwd", return_value=repo), \
                    patch.object(service.shutil, "which", return_value=str(client)), \
                    patch.dict(os.environ, RALLY_SESSION_ID="worker", PRIVATE_TEST="secret"), \
                    patch.object(service, "launch") as launch:
                launch.side_effect = [None, ValueError("failed bootstrap"), None]
                with self.assertRaisesRegex(ValueError, "failed bootstrap"):
                    manage()
                self.assertFalse(list(home.rglob("*.plist")))
                launch.side_effect = None
                launch.return_value = None
                result = manage()
                plist = Path(result["plist"])
                config = plistlib.loads(plist.read_bytes())
                self.assertTrue(config["RunAtLoad"] and config["KeepAlive"])
                self.assertEqual(config["EnvironmentVariables"]["RALLY_CONTINUE_ROOT"], "pinned")
                self.assertNotIn("PRIVATE_TEST", config["EnvironmentVariables"])
                self.assertEqual(config["ProgramArguments"][-1], str(client))
                with self.assertRaisesRegex(ValueError, "Already enrolled"):
                    manage()
                args.service = "uninstall"
                launch.return_value = f"path = {plist}\n"
                manage()
                launch.assert_called_with("bootout", service.DOMAIN + "/" + result["label"])
                self.assertFalse(plist.exists())

    def test_moved_checkout_preserves_journal_and_detached_uninstall(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import sqlite3
        import contextlib
        sys.path.insert(0, str(ROOT / "scripts"))
        self.addCleanup(sys.path.pop, 0)
        import rally_continue_service as service
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            (home / "Library").mkdir()
            repo = home / "old"
            (repo / ".rally").mkdir(parents=True)
            (repo / ".git").mkdir()
            client = home / "worker"
            client.touch(mode=0o700)
            old, new = "a"*64, "b"*64
            args = SimpleNamespace(service="install", client=[str(client)], tool="agent:01",
                                   sender="lead:01", idle_seconds=60, enrollment=old)
            with patch.object(service.sys, "platform", "darwin"), \
                    patch.object(service.os, "getuid", return_value=501), \
                    patch.object(service, "trusted"), patch.object(Path, "home", return_value=home), \
                    patch.object(Path, "cwd", return_value=repo) as cwd, \
                    patch.object(service.shutil, "which", return_value=str(client)), \
                    patch.dict(os.environ, RALLY_SESSION_ID="worker"), \
                    patch.object(service, "launch", return_value=None):
                service.manage(args, old, home, old+":1:2")
                with contextlib.closing(sqlite3.connect(home / (old+".sqlite"))) as db:
                    db.execute("CREATE TABLE wakes AS SELECT 'uncertain' AS state")
                cwd.return_value = repo.rename(home / "moved")
                (repo / ".rally").mkdir(parents=True)  # old watcher recreated its cache
                args.service = "list"
                self.assertTrue(service.registry(args, home)["enrollments"][0]["missing"])
                args.service = "migrate"
                with self.assertRaisesRegex(ValueError, "changed"):
                    service.migrate(args, new, home, new+":1:3")
                service.migrate(args, new, home, new+":1:2")
                with contextlib.closing(sqlite3.connect(home / (new+".sqlite"))) as db:
                    self.assertEqual(db.execute("SELECT state FROM wakes").fetchone(), ("uncertain",))
                cwd.return_value = home
                args.enrollment = new
                args.service = "uninstall"
                service.registry(args, home)
                self.assertFalse(list(home.rglob("*.plist")))
