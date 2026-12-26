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
  4. Lint suppression policy (single-line and multi-line attributes):
     - No allow/expect for dead_code, clippy::too_many_arguments, or
       unsafe_code anywhere under src/ or tests/.
     - In src/: no inner #![allow(...)] or #![expect(...)], no #[allow(...)]
       for unreachable_pub or clippy::{unwrap_used,expect_used,panic,indexing_slicing,string_slice},
       and every #[expect(...)] must specify a non-empty reason = "...".
     - In tests/unit/*.rs: no inner #![allow(...)] or #![expect(...)] for
       clippy::{unwrap_used,expect_used,panic,indexing_slicing} (configured
       centrally in clippy.toml).
  5. No hardcoded ratatui Color::* literals outside src/theme.rs.
  6. Theme palette keys stay in sync across src/theme.rs, config/theme.rc,
     and docs/theme.md.
  7. Relative markdown links in README.md, AGENTS.md, and docs/*.md resolve.
  8. Clean stdout in src/mcp/: no print!/println!/dbg! macros.
  9. No shell spawning outside src/tui/pipe.rs (Command::new("sh"|"bash"|...)).
  10. docs/keybindings.md default keybindings tables match src/rc/default.rc.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPDX = "// SPDX-License-Identifier: GPL-2.0-or-later"

errors: list[str] = []


def err(location: str, message: str) -> None:
    errors.append(f"ERROR: {location}: {message}")


src_rs = sorted((ROOT / "src").rglob("*.rs"))
test_rs = sorted((ROOT / "tests").rglob("*.rs"))

# 1. SPDX header; 2. inline mod tests; 4. lint suppression policy.
mod_tests_re = re.compile(r"mod tests\s*\{")
attr_re = re.compile(r'#(!?)\[\s*(allow|expect)\s*\(((?:[^\]"]|"(?:\\.|[^"\\])*")*)\)\s*\]', re.S)
always_forbidden_lint_re = re.compile(r"\b(dead_code|clippy::too_many_arguments|unsafe_code)\b")
prod_forbidden_allow_re = re.compile(
    r"\b(unreachable_pub|clippy::unwrap_used|clippy::expect_used|clippy::panic|clippy::indexing_slicing|clippy::string_slice)\b"
)
test_unit_lint_re = re.compile(
    r"\bclippy::(unwrap_used|expect_used|panic|indexing_slicing)\b"
)
reason_re = re.compile(r'\breason\s*=\s*"([^"]+)"')


def check_lint_attrs(text_no_line_comments: str, rel: Path, is_src: bool, is_unit_test: bool) -> None:
    for m in attr_re.finditer(text_no_line_comments):
        bang, kind, body = m.group(1), m.group(2), m.group(3)
        lineno = text_no_line_comments.count("\n", 0, m.start()) + 1
        summary = " ".join(m.group(0).split())
        if always_forbidden_lint_re.search(body):
            err(f"{rel}:{lineno}", f"forbidden {kind} attribute: {summary}")
        if is_src:
            if bang == "!":
                err(f"{rel}:{lineno}", f"forbidden inner #![{kind}(...)] in src/: {summary}")
            if kind == "allow" and prod_forbidden_allow_re.search(body):
                err(f"{rel}:{lineno}", f"forbidden #[allow(...)] in src/: {summary}")
            if kind == "expect":
                rm = reason_re.search(body)
                if not rm or not rm.group(1).strip():
                    err(
                        f"{rel}:{lineno}",
                        f"#[expect(...)] in src/ must include a non-empty reason = \"...\": {summary}",
                    )
        if is_unit_test and bang == "!" and test_unit_lint_re.search(body):
            err(
                f"{rel}:{lineno}",
                f"redundant inner #![{kind}(...)] in tests/unit/ (configured in clippy.toml): {summary}",
            )


unit_dir = ROOT / "tests" / "unit"
for p in src_rs + test_rs:
    lines = p.read_text(encoding="utf-8").splitlines()
    rel = p.relative_to(ROOT)
    if not lines or lines[0] != SPDX:
        err(rel, "missing SPDX license header on first line")
    is_src = p.is_relative_to(ROOT / "src")
    is_unit_test = p.is_relative_to(unit_dir)
    if p.parent != ROOT / "tests":
        for lineno, line in enumerate(lines, 1):
            if mod_tests_re.search(line):
                err(f"{rel}:{lineno}", "inline 'mod tests {' inside src/ (move test body to tests/unit/)")
    stripped_text = "\n".join("" if line.lstrip().startswith("//") else line for line in lines)
    check_lint_attrs(stripped_text, rel, is_src, is_unit_test)

# 3. Orphan unit test files must be referenced from src/ via #[path].
src_text = "\n".join(p.read_text(encoding="utf-8") for p in src_rs)
for p in sorted((ROOT / "tests" / "unit").glob("*.rs")):
    if f"tests/unit/{p.name}" not in src_text:
        err(f"tests/unit/{p.name}", "orphan unit test file (link it from src via #[path])")

# 8. Clean stdout in src/mcp/: no print!/println!/dbg! macros (AGENTS.md §3.6).
stdout_macro_re = re.compile(r"\b(print|println|dbg)!")
for p in src_rs:
    if not p.is_relative_to(ROOT / "src" / "mcp"):
        continue
    for lineno, line in enumerate(p.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.lstrip()
        if stripped.startswith("//"):
            continue
        if stdout_macro_re.search(line):
            err(f"{p.relative_to(ROOT)}:{lineno}", f"forbidden stdout macro in src/mcp/: {stripped}")

# 9. No shell spawning outside src/tui/pipe.rs (AGENTS.md §3.2).
shell_spawn_re = re.compile(r'Command::new\(\s*"(?:/bin/)?(?:sh|bash)"\s*\)')
pipe_rs = ROOT / "src" / "tui" / "pipe.rs"
for p in src_rs:
    if p == pipe_rs:
        continue
    for lineno, line in enumerate(p.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.lstrip()
        if stripped.startswith("//"):
            continue
        if shell_spawn_re.search(line):
            err(f"{p.relative_to(ROOT)}:{lineno}", f"forbidden shell Command::new outside src/tui/pipe.rs: {stripped}")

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

# 10. Default keybindings tables in docs/keybindings.md stay in sync with src/rc/default.rc.
gen_res = subprocess.run(
    [sys.executable, "-B", str(ROOT / "contrib" / "gen-keybindings-doc.py"), "--check"],
    capture_output=True,
    text=True,
    check=False,
)
if gen_res.returncode != 0:
    detail = (gen_res.stderr or gen_res.stdout).strip() or "out of date"
    err("docs/keybindings.md", detail.removeprefix("ERROR: ").strip())

if errors:
    for message in errors:
        print(message, file=sys.stderr)
    print(f"{len(errors)} repository rule violation(s)", file=sys.stderr)
    sys.exit(1)
print(f"All repository rule checks passed ({len(rs_keys)} theme keys synced).")