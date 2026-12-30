#!/usr/bin/env python3
"""Fail when public source files contain known release-only artifacts.

This is intentionally dependency-free. Generated dependencies, build output,
Git history, and local agent settings are excluded; the audit script itself is
excluded because it contains the patterns it searches for.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
EXCLUDED_DIRS = {
    ".git",
    ".venv",
    ".claude",
    "node_modules",
    "__pycache__",
    "target",
    "dist",
}
# Keep the literal patterns out of this file's own scanned text.
FORBIDDEN = (
    re.compile("eleven" + "labs", re.IGNORECASE),
    re.compile(r"/Users/" + r"[^/\s]+"),
    re.compile("quoth-local-" + "signing"),
)


def main() -> int:
    violations: list[str] = []
    for path in sorted(REPO.rglob("*")):
        if not path.is_file() or path == Path(__file__).resolve():
            continue
        relative = path.relative_to(REPO)
        if any(part in EXCLUDED_DIRS for part in relative.parts):
            continue
        try:
            data = path.read_bytes()
        except OSError:
            continue
        if b"\0" in data:
            continue
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(text.splitlines(), 1):
            for pattern in FORBIDDEN:
                if pattern.search(line):
                    violations.append(f"{relative}:{number}: {line.strip()}")
                    break
    if violations:
        print("Public release audit failed:")
        for violation in violations:
            print(f"  {violation}")
        return 1
    print("Public release audit passed: no known provider, home-path, or signing-password artifacts.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
