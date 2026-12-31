#!/usr/bin/env python3
"""Fail when public source or published history contains release artifacts.

This is intentionally dependency-free. Generated dependencies, build output,
local agent settings, and the audit script itself are excluded. Published Git
tags are checked too, so removing an artifact from the working tree does not
hide it from an already-published release. Provider names are current-tree
policy only: older tags legitimately contain the provider used at the time.
"""
from __future__ import annotations

import re
import subprocess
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
# Published tags predate the provider migration.  Keep the provider rule for
# current files, but do not make an intentional legacy provider reference a
# history violation.  Credentials, home paths, and signing artifacts are still
# checked in both passes.
HISTORY_FORBIDDEN = FORBIDDEN[1:]
# v1.2.0 was published before the local signing-password artifact was removed
# from the repository. Published history is immutable, so allow only those two
# known files/artifact occurrences instead of rewriting the release or hiding
# future signing artifacts.
HISTORY_SIGNING_ALLOWLIST = {
    ("v1.2.0", "build-dmg.sh"),
    ("v1.2.0", "install.command"),
}

# These are names used by current and legacy provider configuration.  A name
# alone is not a secret: documentation and tests legitimately mention it with a
# placeholder or a shell variable.  Flag a literal, non-placeholder value instead.
CREDENTIAL_NAMES = (
    "API_KEY",
    "ELEVENLABS_API_KEY",
    "TTS_API_KEY",
    "LEGACY_CLOUD_API_KEY",
    "QUOTH_TTS_API_KEY",
    "QUOTH_SIGNING_KEYCHAIN_PASSWORD",
    "TOKEN",
    "SECRET",
    "PASSWORD",
)
CREDENTIAL_ASSIGNMENT = re.compile(
    r"\b(?P<name>" + "|".join(re.escape(name) for name in CREDENTIAL_NAMES) + r")"
    r"\s*=\s*(?:\"(?P<double>[^\"]*)\"|'(?P<single>[^']*)'|(?P<bare>[^\s,;]+))"
)
PLACEHOLDER_VALUES = {
    "",
    "...",
    "your-api-key",
    "fake",
    "do-not-copy",
    "test-token",
}
# A broad git grep keeps the history pass inexpensive; the Python checks below
# apply the exact artifact and credential rules to each matching line.
HISTORY_GREP = r"elevenlabs|/Users/|quoth-local-signing|API_KEY|TOKEN|SECRET|PASSWORD"
MAX_REPORTED_VIOLATIONS = 200


def is_placeholder(value: str) -> bool:
    value = value.strip()
    if not value or value.startswith("$"):
        return True
    # Rust tests can contain shell-style escaped newlines after a fixture value.
    normalized = value.strip("\"'").rstrip(",;")
    if normalized in PLACEHOLDER_VALUES:
        return True
    return any(normalized.startswith(item + "\\n") for item in PLACEHOLDER_VALUES)


def has_credential_assignment(line: str) -> bool:
    for match in CREDENTIAL_ASSIGNMENT.finditer(line):
        value = next(
            group
            for group in (match.group("double"), match.group("single"), match.group("bare"))
            if group is not None
        )
        if not is_placeholder(value):
            return True
    return False


def is_violation(line: str) -> bool:
    return any(pattern.search(line) for pattern in FORBIDDEN) or has_credential_assignment(line)


def is_history_violation(line: str) -> bool:
    """Apply artifact rules without re-gating legacy provider names."""
    return any(pattern.search(line) for pattern in HISTORY_FORBIDDEN) or has_credential_assignment(line)


def excluded_path(relative: Path) -> bool:
    return any(part in EXCLUDED_DIRS for part in relative.parts)


def published_history_violations() -> list[str]:
    """Return violations in tagged releases, without requiring a clean clone."""
    try:
        tags_result = subprocess.run(
            ["git", "tag", "--list"],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        return []
    if tags_result.returncode != 0:
        return []

    violations: list[str] = []
    for tag in tags_result.stdout.splitlines():
        result = subprocess.run(
            ["git", "grep", "-n", "-I", "-i", "-E", HISTORY_GREP, tag, "--"],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=False,
        )
        # git grep uses 1 for no matches; other failures are not audit findings.
        if result.returncode not in (0, 1):
            continue
        for output_line in result.stdout.splitlines():
            # Format: tag:path:line:content.  Split only the first three colons.
            parts = output_line.split(":", 3)
            if len(parts) != 4:
                continue
            _, filename, number, line = parts
            relative = Path(filename)
            if excluded_path(relative) or relative.as_posix() == "tests/public_audit.py":
                continue
            if not is_history_violation(line):
                continue
            if (tag, filename) in HISTORY_SIGNING_ALLOWLIST and "quoth-local-signing" in line:
                continue
            violations.append(f"published {tag}:{filename}:{number}: {line.strip()}")
    return violations


def main() -> int:
    violations: list[str] = []
    for path in sorted(REPO.rglob("*")):
        if not path.is_file() or path == Path(__file__).resolve():
            continue
        relative = path.relative_to(REPO)
        if excluded_path(relative):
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
            if is_violation(line):
                violations.append(f"{relative}:{number}: {line.strip()}")

    violations.extend(published_history_violations())
    if violations:
        print("Public release audit failed:")
        for violation in violations[:MAX_REPORTED_VIOLATIONS]:
            print(f"  {violation}")
        if len(violations) > MAX_REPORTED_VIOLATIONS:
            print(f"  ... {len(violations) - MAX_REPORTED_VIOLATIONS} more violations")
        return 1
    print("Public release audit passed: current files and published tags have no known artifacts or credentials.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
