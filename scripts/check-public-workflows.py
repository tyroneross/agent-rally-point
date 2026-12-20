#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Check the public command inventory, Cargo path boundaries and first-run flow."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def require(ok, label):
    if not ok:
        sys.exit("FAIL " + label)


def load_inventory():
    inventory = Counter()
    for line in (ROOT / "docs/PUBLIC-WORKFLOWS.md").read_text().splitlines():
        if not line.startswith("| ") or line.startswith("| Workflow |"):
            continue
        _, _, names, source, test, expected, _ = (s.strip() for s in line.split("|"))
        require(expected and names and source and test, f"incomplete row {line}")
        inventory.update(names.split())
        for name in (source, test):
            path = (ROOT / name).resolve()
            require(ROOT in path.parents and path.is_file(), f"missing public file {name}")
    return inventory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    binary = parser.parse_args().bin.resolve(strict=True)
    inventory = load_inventory()
    help_text = subprocess.check_output([binary, "--help"], text=True)
    advertised = set(re.findall(r"^  rally ([a-z][a-z-]*)\b", help_text, re.M)) - {"help"}
    require(advertised == set(inventory), f"help/inventory mismatch {sorted(advertised ^ set(inventory))}")
    require(all(n == 1 for n in inventory.values()), "duplicate inventory entry")
    print(f"PASS {len(advertised)} top-level commands mapped to public files", flush=True)
    # A host build may not cache dependencies for other target platforms.
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--locked"], cwd=ROOT))
    local = [p for p in meta["packages"] if p["source"] is None]
    for package in local:
        require(ROOT in Path(package["manifest_path"]).resolve().parents,
                f"external path dependency {package['name']}")
    print(f"PASS {len(local)} Cargo path packages inside checkout", flush=True)
    sys.exit(subprocess.call([sys.executable, ROOT / "scripts/rally-first-run.py", "--bin", binary]))


if __name__ == "__main__":
    main()
