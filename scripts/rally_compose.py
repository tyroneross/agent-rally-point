#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
# SPDX-License-Identifier: Apache-2.0
"""Preview independent edits to a single UTF-8 file from the repository root.

Give each agent a full copy of the same committed file and an inclusive range
of base lines. Supply its complete edited copy as --part START:END:/absolute/path.
A replacement may grow, shrink or delete the range. Preserve every outside line
byte for byte. Use trusted local directories for all inputs.

Only the combining owner writes the shared file, after checking Rally ownership,
reviewing the preview and rechecking the base. Redirect stdout to a fresh scratch
file. Redirecting to an input would truncate it before this command starts.
This check cannot lock the checkout, prove candidate provenance or detect
semantic conflicts. Test the combined change before accepting it.
"""

import argparse
import re
import stat
import subprocess
import sys
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def git(*args):
    return subprocess.run(
        ["git", "--literal-pathspecs", *args], stdout=subprocess.PIPE, check=True
    ).stdout


def check_base(base, path):
    require(git("rev-parse", "--show-prefix") == b"\n", "run at repository root")
    require(git("rev-parse", "--verify", "HEAD").decode().strip() == base,
            "base must be the full current HEAD commit ID")
    require(not git("diff-index", "--cached", "--name-only", base, "--", str(path)),
            "target has staged changes")
    require(path.resolve(strict=True) == Path.cwd() / path, "unsafe target path")
    mode = path.lstat().st_mode
    require(stat.S_ISREG(mode), "expected a regular target")
    entry = git("ls-tree", "-z", base, "--", str(path))
    want = b"100755" if mode & stat.S_IXUSR else b"100644"
    require(entry.startswith(want + b" blob "), "untracked target or mode mismatch")
    blob = entry.partition(b"\t")[0].split()[2].decode()
    content = git("cat-file", "blob", blob)
    require(path.read_bytes() == content, "target differs from committed bytes")
    return content


def lines(data):
    require(b"\0" not in data, "binary input")
    data.decode("utf-8")
    return data.splitlines(keepends=True)


def parse_part(value):
    match = re.fullmatch(r"([1-9][0-9]*):([1-9][0-9]*):(/.+)", value)
    require(match, "expected START:END:/absolute/candidate")
    start, end, name = match.groups()
    path = Path(name)
    require(".." not in path.parts and stat.S_ISREG(path.lstat().st_mode),
            "expected a regular candidate file")
    return int(start) - 1, int(end), path


def compose(base, name, parts):
    path = Path(name)
    require(name == path.as_posix() and not path.is_absolute() and path.parts
            and ".." not in path.parts and ".git" not in path.parts,
            "expected a safe repository-relative path")
    original = lines(check_base(base, path))
    output = []
    cursor = 0
    for start, end, candidate in sorted(map(parse_part, parts)):
        require(cursor <= start, "overlapping ranges")
        require(start < end <= len(original), "range outside base file")
        edited = lines(candidate.read_bytes())
        stop = len(edited) - (len(original) - end)
        require(stop >= start and edited[:start] == original[:start]
                and edited[stop:] == original[end:], f"out-of-range edit in {candidate}")
        replacement = edited[start:stop]
        require(replacement != original[start:end], f"unchanged candidate {candidate}")
        output.extend(original[cursor:start])
        output.extend(replacement)
        cursor = end
    output.extend(original[cursor:])
    require(output != original, "combined edits cancel out")
    check_base(base, path)
    return b"".join(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--path", required=True)
    parser.add_argument("--part", required=True, action="append")
    args = parser.parse_args()
    try:
        preview = compose(args.base, args.path, args.part)
    except (ValueError, OSError, RuntimeError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    sys.stdout.buffer.write(preview)


if __name__ == "__main__":
    main()
