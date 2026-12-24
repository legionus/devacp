#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Enforce the repository rules (AGENTS.md) locally, in pre-commit, and in CI.

Used by .github/workflows/ci.yml ("Repository rules & docs" job) via:

    python3 contrib/check-rules.py

Exit code 0 means all rules pass. Every violation is reported as
"ERROR: <relative path>:<line>: <message>" so editors can link to it.

Rules enforced (all checks are filesystem-based, no git required):
  1. Every .rs file under src/ and tests/ starts with the SPDX header.
  2. Production sources under src/ contain no inline `mod tests {` bodies.
  3. No orphan unit test files: tests/unit/*.rs linked from src/ via #[path].
  4. No forbidden lint suppressions: allow(dead_code|too_many_arguments|unsafe_code).
  5. No hardcoded ratatui Color::* literals outside src/theme.rs.
  6. Theme palette keys stay in sync across src/theme.rs, config/theme.rc,
     and docs/theme.md.
  7. Relative markdown links in README.md, AGENTS.md, and docs/*.md resolve.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPDX = "// SPDX-License-Identifier: GPL-2.0-or-later"

errors: list[str] = []


def err(location: str, message: str) -> None:
    errors.append(f"ERROR: {location}: {message}")


src_rs = sorted((ROOT / "src").rglob("*.rs"))
test_rs = sorted((ROOT / "tests").rglob("*.rs"))

# 1. SPDX header; 2. inline mod tests; 4. forbidden lint suppressions.
mod_tests_re = re.compile(r"mod tests[[:space:]]*\{".replace("[[:space:]]", r"\s"))
allow_re = re.compile(r"#!?\[allow\([^]]*\b(dead_code|clippy::too_many_arguments|unsafe_code)\b")
for p in src_rs + test_rs:
    lines = p.read_text(encoding="utf-8").splitlines()
    rel = p.relative_to(ROOT)
    if not lines or lines[0] != SPDX:
        err(rel, "missing SPDX license header on first line")
    if p.parent != ROOT / "tests":
        for lineno, line in enumerate(lines, 1):
            if mod_tests_re.search(line):
                err(f"{rel}:{lineno}", "inline 'mod tests {' inside src/ (move test body to tests/unit/)")
    for lineno, line in enumerate(lines, 1):
        stripped = line.lstrip()
        if stripped.startswith("//"):
            continue
        m = allow_re.search(line)
        if m:
            err(f"{rel}:{lineno}", f"forbidden allow attribute: {stripped}")

# 3. Orphan unit test files must be referenced from src/ via #[path].
src_text = "\n".join(p.read_text(encoding="utf-8") for p in src_rs)
for p in sorted((ROOT / "tests").glob("tests/unit/*.rs")):
    if f"tests/unit/{p.name}" not in src_text:
        err(f"tests/unit/{p.name}", "orphan unit test file (link it from src via #[path])")

# 5. Hardcoded ratatui Color::* outside src/theme.rs.
color_re = re.compile(r"\bColor::(?!Reset\b)[A-Za-z_][A-Za-z0-9_]*")
theme = ROOT / "src/theme.rs"
for p in src_rs:
    if p == theme:
        continue
    for lineno, line in enumerate(p.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.lstrip()
        if stripped.startswith("//"):
            continue
        if color_re.search(line):
            err(f"{p.relative_to(ROOT)}:{lineno}", f"hardcoded Color:: literal: {stripped}")

# 6. Theme palette keys must match across src/theme.rs, config/theme.rc, docs/theme.md.
theme_rs = theme.read_text(encoding="utf-8")
set_color_block = re.split(r"\bpub(?:\(crate\))?\s+fn set_color\b", theme_rs, maxsplit=1)[1]
rs_keys = set(re.findall(r'"([a-z0-9_]+)"\s*=>\s*&mut self\.', set_color_block))
rc_keys = set(
    re.findall(r"^color\s+([a-z0-9_]+)\s+", (ROOT / "config/theme.rc").read_text(encoding="utf-8"), re.M)
)
md_keys = set(
    re.findall(
        r"^\|\s*`([a-z0-9_]+)`\s*\|",
        (ROOT / "docs/theme.md").read_text(encoding="utf-8"),
        re.M,
    )
)
if rs_keys != rc_keys:
    err(
        "src/theme.rs vs config/theme.rc",
        f"theme key mismatch: only_rs={sorted(rs_keys - rc_keys)}, only_rc={sorted(rc_keys - rs_keys)}",
    )
if rs_keys != md_keys:
    err(
        "src/theme.rs vs docs/theme.md",
        f"theme key mismatch: only_rs={sorted(rs_keys - md_keys)}, only_md={sorted(md_keys - rs_keys)}",
    )

# 7. Relative markdown links must resolve.
md_files = [ROOT / "README.md", ROOT / "AGENTS.md"] + sorted((ROOT / "docs").glob("*.md"))
link_re = re.compile(r"\[[^\]]+\]\(([^)#]+)(?:#[^)]+)?\)")
for f in md_files:
    for lineno, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
        for target in link_re.findall(line):
            if target.startswith(("http://", "https://")):
                continue
            if not (f.parent / target).resolve().exists():
                err(f"{f.relative_to(ROOT)}:{lineno}", f"broken relative markdown link: {target}")

if errors:
    for message in errors:
        print(message, file=sys.stderr)
    print(f"{len(errors)} repository rule violation(s)", file=sys.stderr)
    sys.exit(1)
print(f"All repository rule checks passed ({len(rs_keys)} theme keys synced).")