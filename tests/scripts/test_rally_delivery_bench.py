# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
# SPDX-License-Identifier: Apache-2.0
"""Offline safety and comparison checks. No provider or installed Rally required."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import rally_delivery_bench as bench


class DeliveryTests(unittest.TestCase):
    def test_lost_duplicated_changed_out_of_order_rows(self):
        valid = ("zone,base,per_item,cap\n" + "\n".join(bench.EXPECTED) + "\n").encode()
        bench.verify(valid)
        for invalid in (valid[:-1], valid + valid, valid.replace(b"125", b"150"),
                        valid.replace(b"A,", b"B,"), bench.SOURCE.encode()):
            with self.assertRaises(ValueError):
                bench.verify(invalid)

    def test_fixture_never_calls_provider(self):
        with patch.object(bench, "command", side_effect=AssertionError):
            self.assertEqual(bench.generate(None, "", None, 0), ("A,125,20,360", "fixture", 0))

    def test_structured_reply_required(self):
        with patch.object(bench, "command", return_value='{"modelUsage":{"test":{}},"result":"A,125,20,360"}'):
            with self.assertRaises(KeyError):
                bench.generate(None, "", "test", 0)

    def test_no_comparison_on_failure_or_drift(self):
        runs = [dict(width=w, seconds=8/w, base="a", passed=True,
                     assignments=[dict(model="same")]) for w in [1,2,4,4,2,1]]
        report = bench.summary(runs)
        self.assertEqual(report["stats"][4]["speedup"], 4)
        self.assertEqual(report["stats"][1]["samples"], 2)
        for change in (dict(passed=False), dict(base="other"),
                       dict(assignments=[dict(model="other")])):
            bad = runs[:-1] + [dict(runs[-1], **change)]
            self.assertFalse(bench.summary(bad)["stats"])


if __name__ == "__main__":
    unittest.main()
