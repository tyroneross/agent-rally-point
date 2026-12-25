# SPDX-License-Identifier: Apache-2.0
import http.client
import io
import json
import os
from pathlib import Path
import ssl
import sys
import tempfile
import unittest
from unittest.mock import patch, call
import urllib.error

import client


ITEM = {"owner": "studio", "envelope": {"event_id": "request-1"}}


class RecoveryTests(unittest.TestCase):
    def test_wait_survives_interrupted_response(self):
        for error in (ConnectionResetError(), ssl.SSLEOFError(), http.client.IncompleteRead(b"{")):
            with self.subTest(error=error), patch.object(sys, "argv", ["client", "wait"]), \
                    patch.object(client, "request", side_effect=[error, ITEM]), \
                    patch("time.sleep") as sleep, patch("sys.stdout", new_callable=io.StringIO) as output:
                client.main()
                self.assertEqual(json.loads(output.getvalue()), ITEM)
                sleep.assert_called_once_with(10)

    def test_completion_retry_reuses_journal(self):
        for restart in (False, True):
            with self.subTest(restart=restart):
                self.check_completion_retry(restart)

    def check_completion_retry(self, restart):
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "runs"
            args = ["client", "work", "--journal", tmp + "/journal", "--capability", "verify",
                    "--", sys.executable, "-c", "import sys; open(sys.argv[1], 'a').write('x')", str(marker)]
            if restart:
                args.insert(2, "--once")
            responses = [ITEM, {}, http.client.IncompleteRead(b"{"), ITEM, {}, {}]
            with patch.object(sys, "argv", args), patch.dict(os.environ, RALLY_ROOM="test",
                    RALLY_RELAY_URL="https://example.invalid"), \
                    patch.object(client, "request", side_effect=responses) as request, \
                    patch.object(client, "time") as clock:
                if restart:
                    with self.assertRaises(http.client.IncompleteRead):
                        client.main()
                    client.main()
                else:
                    clock.sleep.side_effect = [None, StopIteration]
                    with self.assertRaises(StopIteration):
                        client.main()
            self.assertEqual(marker.read_text(), "x")
            self.assertEqual(request.call_count, 6)
            self.assertEqual(request.call_args_list[2], request.call_args_list[5])
            self.assertEqual(request.call_args_list[2], call("complete", {
                "id": "request-1", "result": json.dumps({"exit": 0, "output": ""})}))

    def test_auth_error_and_one_shot_disconnect_are_terminal(self):
        denied = urllib.error.HTTPError("https://example.invalid", 403, "denied", {}, io.BytesIO())
        self.addCleanup(denied.close)
        with patch.object(sys, "argv", ["client", "wait"]), patch.object(client, "request", side_effect=denied), \
                self.assertRaises(urllib.error.HTTPError):
            client.main()
        args = ["client", "work", "--once", "--journal", ":memory:", "--capability", "verify", "unused"]
        with patch.object(sys, "argv", args), patch.object(client, "request", side_effect=ConnectionResetError), \
                self.assertRaises(ConnectionResetError):
            client.main()
