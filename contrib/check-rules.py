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
  11. Generated doc blocks match sources (contrib/gen-docs.py --check):
      keybindings, internal '%'-commands, ACP recipes, and MCP tools.
  12. Top-level 'set' options in src/rc/options.rs match docs/configuration.md
      and appear in config/devacprc.
  13. Block scalar options in src/rc/blocks.rs match docs/agents.md,
      docs/sandboxes.md, and docs/configuration.md.
  14. Status bar variables and default format templates in src/status_bar.rs
      match docs/status-bar.md and config/devacprc.
  15. Stock presets in config/agents/*.rc and config/sandboxes/*.rc are
      documented in docs/agents.md and docs/sandboxes.md.
  16. Every docs/*.md guide (except docs/README.md) is linked from docs/README.md.
  17. No keybinding mentions outside docs/keybindings.md (use ':' commands).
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


src_roots = [ROOT / "src"] + sorted((ROOT / "crates").glob("*/src"))
src_rs = sorted(p for base in src_roots for p in base.rglob("*.rs"))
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
    is_src = any(p.is_relative_to(base) for base in src_roots)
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

# 8. Clean stdout in src/mcp/, devacp-mcp-worker, and devacp-provider-ollama: no print!/println!/dbg! macros (AGENTS.md §3.6).
stdout_macro_re = re.compile(r"\b(print|println|dbg)!")
clean_stdout_roots = [
    ROOT / "src" / "mcp",
    ROOT / "crates" / "devacp-mcp-worker" / "src",
    ROOT / "crates" / "devacp-provider-ollama" / "src",
]
for p in src_rs:
    if not any(p.is_relative_to(base) for base in clean_stdout_roots):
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


def find_matching_brace(text: str, open_idx: int) -> int:
    """Return index of matching '}' while skipping strings and // comments."""
    depth = 0
    i = open_idx
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            nl = text.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue
        if ch == '"':
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if ch == "'":
            if i + 2 < n and text[i + 1] == "\\" and i + 3 < n and text[i + 3] == "'":
                i += 4
                continue
            if i + 2 < n and text[i + 2] == "'":
                i += 3
                continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise ValueError(f"unmatched '{{' at offset {open_idx}")


def extract_depth1_match_keys(text: str, match_open: int) -> set[str]:
    """Extract '\"key\" =>' string literal arms at depth 1 inside a Rust match block."""
    match_close = find_matching_brace(text, match_open)
    body = text[match_open + 1 : match_close]
    keys: set[str] = set()
    depth = 0
    i = 0
    n = len(body)
    line_start = True
    while i < n:
        ch = body[i]
        if ch == "/" and i + 1 < n and body[i + 1] == "/":
            nl = body.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            line_start = True
            continue
        if ch == "\n":
            i += 1
            line_start = True
            continue
        if ch in (" ", "\t", "\r") and line_start:
            i += 1
            continue
        if depth == 0 and line_start and ch == '"':
            m = re.match(r'"([a-z0-9_]+)"\s*=>', body[i:])
            if m:
                keys.add(m.group(1))
                i += m.end()
                line_start = False
                continue
        if ch == '"':
            i += 1
            while i < n:
                if body[i] == "\\":
                    i += 2
                    continue
                if body[i] == '"':
                    i += 1
                    break
                i += 1
            line_start = False
            continue
        if ch == "'":
            if i + 2 < n and body[i + 1] == "\\" and i + 3 < n and body[i + 3] == "'":
                i += 4
                line_start = False
                continue
            if i + 2 < n and body[i + 2] == "'":
                i += 3
                line_start = False
                continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        line_start = False
        i += 1
    return keys


def slice_md_section(md_text: str, heading: str, next_heading_prefix: str = "## ") -> str:
    m = re.search(rf"^{re.escape(heading)}\s*$", md_text, re.M)
    if not m:
        return ""
    start = m.end()
    nxt = re.search(rf"^{re.escape(next_heading_prefix)}", md_text[start:], re.M)
    return md_text[start:] if not nxt else md_text[start : start + nxt.start()]


def extract_table_code_keys(md_text: str) -> set[str]:
    return set(re.findall(r"^\|\s*`([a-z0-9_]+)`\s*\|", md_text, re.M))


# 11. Generated doc blocks match sources (contrib/gen-docs.py --check).
gen_docs_res = subprocess.run(
    [sys.executable, "-B", str(ROOT / "contrib" / "gen-docs.py"), "--check"],
    capture_output=True,
    text=True,
    check=False,
)
if gen_docs_res.returncode != 0:
    detail = (gen_docs_res.stderr or gen_docs_res.stdout).strip() or "out of date"
    for line in detail.splitlines():
        err("contrib/gen-docs.py", line.removeprefix("ERROR: ").strip())

# 12. Top-level `set` options in src/rc/options.rs match docs/configuration.md and config/devacprc.
options_rs = (ROOT / "src/rc/options.rs").read_text(encoding="utf-8")
set_fn_split = options_rs.split("pub(crate) fn set_option", 1)[1]
set_fn_body = set_fn_split.split("pub(crate) fn set_bool_shorthand", 1)[0]
set_match_idx = set_fn_body.index("{", set_fn_body.index("match name.trim()"))
rs_set_opts = extract_depth1_match_keys(set_fn_body, set_match_idx)

cfg_doc_path = ROOT / "docs/configuration.md"
cfg_doc = cfg_doc_path.read_text(encoding="utf-8")
cfg_opts_section = slice_md_section(cfg_doc, "## Options Reference")
if not cfg_opts_section:
    err("docs/configuration.md", "missing '## Options Reference' section for rule 12")
    md_set_opts: set[str] = set()
else:
    md_set_opts = extract_table_code_keys(cfg_opts_section)
    if rs_set_opts != md_set_opts:
        err(
            "src/rc/options.rs vs docs/configuration.md",
            f"set option mismatch: only_rs={sorted(rs_set_opts - md_set_opts)}, only_md={sorted(md_set_opts - rs_set_opts)}",
        )

devacprc_text = (ROOT / "config/devacprc").read_text(encoding="utf-8")
rc_set_opts = set(re.findall(r"^\s*#?\s*set\s+([a-z0-9_]+)\b", devacprc_text, re.M))
missing_in_rc = sorted(rs_set_opts - rc_set_opts)
if missing_in_rc:
    err(
        "src/rc/options.rs vs config/devacprc",
        f"missing set options in config/devacprc: {missing_in_rc}",
    )

# 13. Block scalar options in src/rc/blocks.rs match docs/agents.md, docs/sandboxes.md, docs/configuration.md.
blocks_rs = (ROOT / "src/rc/blocks.rs").read_text(encoding="utf-8")


def extract_block_assign_opts(fn_name: str) -> set[str]:
    fn_m = re.search(rf"\bfn\s+{re.escape(fn_name)}\b", blocks_rs)
    if not fn_m:
        raise ValueError(f"src/rc/blocks.rs: missing {fn_name}")
    assign_m = re.search(
        r"SetArgs::Assign\([^)]*\)\s*=>\s*match\s+opt\.as_str\(\)\s*\{",
        blocks_rs[fn_m.start() :],
    )
    if not assign_m:
        raise ValueError(f"src/rc/blocks.rs: missing SetArgs::Assign match in {fn_name}")
    open_idx = fn_m.start() + assign_m.end() - 1
    return extract_depth1_match_keys(blocks_rs, open_idx)


agents_doc = (ROOT / "docs/agents.md").read_text(encoding="utf-8")
sandboxes_doc = (ROOT / "docs/sandboxes.md").read_text(encoding="utf-8")
agent_table_opts = extract_table_code_keys(agents_doc)
sandbox_table_opts = extract_table_code_keys(sandboxes_doc)
project_section = slice_md_section(cfg_doc, "## Project Profiles")
project_table_opts = extract_table_code_keys(project_section)

for fn_name, doc_rel, doc_keys in [
    ("eval_agent_stmt", "docs/agents.md", agent_table_opts),
    ("eval_sandbox_stmt", "docs/sandboxes.md", sandbox_table_opts),
    ("eval_project_stmt", "docs/configuration.md", project_table_opts),
]:
    rs_keys_blk = extract_block_assign_opts(fn_name)
    missing_blk = sorted(rs_keys_blk - doc_keys)
    if missing_blk:
        err(
            f"src/rc/blocks.rs ({fn_name}) vs {doc_rel}",
            f"missing block options in {doc_rel}: {missing_blk}",
        )

# 14. Status bar variables and default format templates match docs/status-bar.md and config/devacprc.
sb_rs = (ROOT / "src/status_bar.rs").read_text(encoding="utf-8")
sb_doc = (ROOT / "docs/status-bar.md").read_text(encoding="utf-8")

def extract_sb_vars(impl_name: str) -> set[str]:
    m = re.search(rf"\bimpl\s+{re.escape(impl_name)}\s*\{{", sb_rs)
    if not m:
        raise ValueError(f"src/status_bar.rs: missing impl {impl_name}")
    match_m = re.search(r"match\s+name\.trim\(\)\s*\{", sb_rs[m.start() :])
    if not match_m:
        raise ValueError(f"src/status_bar.rs: missing match in {impl_name}")
    return extract_depth1_match_keys(sb_rs, m.start() + match_m.end() - 1)


rs_chat_vars = extract_sb_vars("StatusVar")
rs_index_vars = extract_sb_vars("IndexStatusVar")
chat_sec = slice_md_section(sb_doc, "## Chat Variables (`chat_format`)")
index_sec = slice_md_section(sb_doc, "## Index Variables (`index_format`)")
md_chat_vars = set(re.findall(r"^\|\s*`#\{([a-z0-9_]+)\}`\s*\|", chat_sec, re.M))
md_index_vars = set(re.findall(r"^\|\s*`#\{([a-z0-9_]+)\}`\s*\|", index_sec, re.M))

if rs_chat_vars != md_chat_vars:
    err(
        "src/status_bar.rs (StatusVar) vs docs/status-bar.md",
        f"chat var mismatch: only_rs={sorted(rs_chat_vars - md_chat_vars)}, only_md={sorted(md_chat_vars - rs_chat_vars)}",
    )
if rs_index_vars != md_index_vars:
    err(
        "src/status_bar.rs (IndexStatusVar) vs docs/status-bar.md",
        f"index var mismatch: only_rs={sorted(rs_index_vars - md_index_vars)}, only_md={sorted(md_index_vars - rs_index_vars)}",
    )

for const_name in ("DEFAULT_CHAT_STATUS_BAR_FORMAT", "DEFAULT_INDEX_STATUS_BAR_FORMAT"):
    cm = re.search(rf'const\s+{const_name}\s*:\s*&str\s*=\s*"((?:\\.|[^"\\])*)"\s*;', sb_rs)
    if not cm:
        err("src/status_bar.rs", f"could not parse {const_name}")
        continue
    val = cm.group(1)
    if val not in sb_doc:
        err("docs/status-bar.md", f"missing verbatim {const_name}")
    if val not in devacprc_text:
        err("config/devacprc", f"missing verbatim {const_name}")

# 15. Stock presets in config/agents/*.rc and config/sandboxes/*.rc appear in docs.
stock_agents: set[str] = set()
for p in sorted((ROOT / "config/agents").glob("*.rc")):
    stock_agents.update(re.findall(r"^agent\s+([a-zA-Z0-9_-]+)\s*\{", p.read_text(encoding="utf-8"), re.M))
for name in sorted(stock_agents):
    if not re.search(rf"(?<![A-Za-z0-9_-]){re.escape(name)}(?![A-Za-z0-9_-])", agents_doc):
        err("docs/agents.md", f"missing stock agent preset '{name}' from config/agents/*.rc")

stock_sandboxes: set[str] = set()
for p in sorted((ROOT / "config/sandboxes").glob("*.rc")):
    stock_sandboxes.update(re.findall(r"^sandbox\s+([a-zA-Z0-9_-]+)\s*\{", p.read_text(encoding="utf-8"), re.M))
for name in sorted(stock_sandboxes):
    if not re.search(rf"(?<![A-Za-z0-9_-]){re.escape(name)}(?![A-Za-z0-9_-])", sandboxes_doc):
        err("docs/sandboxes.md", f"missing stock sandbox preset '{name}' from config/sandboxes/*.rc")

# 16. Every docs/*.md guide (except docs/README.md) is linked from docs/README.md.
docs_readme_path = ROOT / "docs/README.md"
if not docs_readme_path.is_file():
    err("docs/README.md", "missing docs index file")
else:
    docs_readme = docs_readme_path.read_text(encoding="utf-8")
    linked_docs = {
        target
        for target in link_re.findall(docs_readme)
        if not target.startswith(("http://", "https://"))
    }
    for doc_file in sorted((ROOT / "docs").glob("*.md")):
        if doc_file.name == "README.md":
            continue
        if doc_file.name not in linked_docs:
            err("docs/README.md", f"docs/{doc_file.name} is not linked from docs/README.md")

# 17. No keybinding mentions outside docs/keybindings.md (use ':' commands instead).
keybinding_outside_doc_re = re.compile(
    r"(?:(?i:ctrl|alt|shift|meta|option)\+[A-Za-z0-9_+]+|\bF(?:[1-9]|1[0-9]|2[0-4])\b|`(?:Tab|BackTab|PgUp|PgDn|PageUp|PageDown|Home|End|Insert|Backspace|Delete)`)"
)
for f in md_files:
    if f == ROOT / "docs/keybindings.md":
        continue
    for lineno, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
        m = keybinding_outside_doc_re.search(line)
        if m:
            err(
                f"{f.relative_to(ROOT)}:{lineno}",
                f"keybinding mention outside docs/keybindings.md (use ':' command instead): {m.group(0)}",
            )

if errors:
    for message in errors:
        print(message, file=sys.stderr)
    print(f"{len(errors)} repository rule violation(s)", file=sys.stderr)
    sys.exit(1)
print(
    f"All repository rule checks passed "
    f"({len(rs_keys)} theme keys, {len(rs_set_opts)} set options, "
    f"{len(rs_chat_vars)}+{len(rs_index_vars)} status vars, "
    f"{len(stock_agents)} agents, {len(stock_sandboxes)} sandboxes)."
)