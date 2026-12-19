#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
# SPDX-License-Identifier: Apache-2.0
"""End-to-end checks for the single-file composition preview."""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "rally_compose.py"


class ComposeTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        self.git("init", "-q")
        self.target = self.repo / "source.py"
        self.original = b"a\r\nb\r\nc\r\nd"
        self.target.write_bytes(self.original)
        self.git("add", "source.py")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.org",
                 "commit", "-qm", "base")
        self.base = self.git("rev-parse", "HEAD").decode().strip()
        self.a = self.root / "first"
        self.b = self.root / "second"
        self.a.write_bytes(b"A\r\nextra\r\nb\r\nc\r\nd")
        self.b.write_bytes(b"a\r\nb\r\nd")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, env=self.env)

    def preview(self, *parts, path="source.py", base=None):
        cmd = [sys.executable, str(SCRIPT), "--base", base or self.base, "--path", path]
        for part in parts:
            cmd.extend(["--part", part])
        return subprocess.run(cmd, cwd=self.repo, capture_output=True, env=self.env)

    def refuse(self, *parts, **kwargs):
        result = self.preview(*parts, **kwargs)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertNotIn(b"Traceback", result.stderr)

    def test_reversed_parts_growth_deletion_and_missing_final_newline(self):
        result = self.preview(f"3:3:{self.b}", f"1:1:{self.a}")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"A\r\nextra\r\nb\r\nd")
        self.assertEqual(self.git("status", "--porcelain"), b"")
        self.assertEqual(self.target.read_bytes(), self.original)

    def test_same_line_and_invalid_ranges(self):
        self.refuse(f"1:3:{self.a}", f"3:4:{self.b}")
        for prefix in ("1:5", "0:1", "2:1", "x:3", "2:2"):
            self.refuse(f"{prefix}:{self.a}")
        self.refuse(f"1:1:{self.a}", f"3:4:{self.a}")

    def test_requires_exact_base_index_and_file(self):
        part = f"1:1:{self.a}"
        self.refuse(part, base=self.base[:8])
        self.refuse(part, base="0" * 40)
        self.target.write_bytes(b"new")
        self.refuse(part)
        self.git("add", "source.py")
        self.target.write_bytes(self.original)
        self.refuse(part)

    def test_rejects_unsafe_paths(self):
        part = f"1:1:{self.a}"
        for name in (str(self.target), "../repo/source.py", "./source.py", ".git/config"):
            self.refuse(part, path=name)
        self.refuse("1:1:source.py")
        link = self.root / "link"
        link.symlink_to(self.a)
        self.refuse(f"1:1:{link}")
        self.target.unlink()
        self.target.symlink_to(self.b)
        self.refuse(part)

    def test_rejects_noop_binary_and_invalid_utf8(self):
        for content in (self.original, b"\x00", b"\xff"):
            self.a.write_bytes(content)
            self.refuse(f"1:4:{self.a}")


if __name__ == "__main__":
    unittest.main()
