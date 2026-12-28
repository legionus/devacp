#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Generate Markdown tables from Rust and rc sources across docs/.

Updates marker-delimited regions in place by default, or verifies they are up
to date with --check:
  1. Keybindings & ':' aliases  (docs/keybindings.md <- src/rc/default.rc)
  2. Internal '%'-commands      (docs/keybindings.md <- src/rc/commands.rs)
  3. Built-in ACP recipes       (docs/agents.md      <- src/agents/recipes.rs)
  4. Embedded MCP tools         (docs/mcp.md         <- src/mcp/tools/mod.rs)

Delegates keybindings rendering to contrib/gen-keybindings-doc.py so that
script remains usable standalone.
"""

from __future__ import annotations

import argparse
import importlib.util
import re
import sys
from pathlib import Path

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parent.parent
KB_SCRIPT = ROOT / "contrib" / "gen-keybindings-doc.py"

COMMANDS_RS = ROOT / "src" / "rc" / "commands.rs"
RECIPES_RS = ROOT / "src" / "agents" / "recipes.rs"
MCP_TOOLS_RS = ROOT / "src" / "mcp" / "tools" / "mod.rs"

DEFAULT_RC = ROOT / "src" / "rc" / "default.rc"
KEYBINDINGS_DOC = ROOT / "docs" / "keybindings.md"
AGENTS_DOC = ROOT / "docs" / "agents.md"
MCP_DOC = ROOT / "docs" / "mcp.md"

CMD_BEGIN = "<!-- BEGIN GENERATED COMMANDS (contrib/gen-docs.py) -->"
CMD_END = "<!-- END GENERATED COMMANDS -->"

RECIPES_BEGIN = "<!-- BEGIN GENERATED RECIPES (contrib/gen-docs.py) -->"
RECIPES_END = "<!-- END GENERATED RECIPES -->"

MCP_BEGIN = "<!-- BEGIN GENERATED MCP_TOOLS (contrib/gen-docs.py) -->"
MCP_END = "<!-- END GENERATED MCP_TOOLS -->"


def load_kb_module():
    spec = importlib.util.spec_from_file_location("gen_keybindings_doc", KB_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load {KB_SCRIPT}")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


def format_code(value: str) -> str:
    escaped = value.replace("|", r"\|")
    if "`" in escaped:
        return f"`` {escaped} ``"
    return f"`{escaped}`"


def escape_text(value: str) -> str:
    return value.replace("|", r"\|").replace("<", "&lt;").replace(">", "&gt;")


def find_matching_brace(text: str, open_idx: int) -> int:
    """Return index of the '}' matching '{' at open_idx, skipping strings and // comments."""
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
            # Skip char literals like '{' or '}' without eating lifetimes like 'static.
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


def replace_block(
    doc_text: str,
    begin_marker: str,
    end_marker: str,
    generated: str,
    doc_path: Path,
) -> str:
    begin_idx = doc_text.find(begin_marker)
    if begin_idx == -1:
        raise ValueError(f"{doc_path}: missing begin marker '{begin_marker}'")
    end_idx = doc_text.find(end_marker, begin_idx + len(begin_marker))
    if end_idx == -1:
        raise ValueError(f"{doc_path}: missing end marker '{end_marker}'")
    if doc_text.find(begin_marker, begin_idx + len(begin_marker)) != -1:
        raise ValueError(f"{doc_path}: duplicate begin marker '{begin_marker}'")
    if doc_text.find(end_marker, end_idx + len(end_marker)) != -1:
        raise ValueError(f"{doc_path}: duplicate end marker '{end_marker}'")

    replacement = f"{begin_marker}\n\n{generated}\n\n{end_marker}"
    return doc_text[:begin_idx] + replacement + doc_text[end_idx + len(end_marker) :]


def unescape_rust_str(raw: str) -> str:
    return raw.replace(r'\"', '"').replace(r"\\", "\\")


def generate_commands_markdown(rs_path: Path) -> str:
    text = rs_path.read_text(encoding="utf-8")

    # 1. Extract enum CommandId variants grouped by section comment.
    enum_match = re.search(r"\benum\s+CommandId\s*\{", text)
    if not enum_match:
        raise ValueError(f"{rs_path}: could not find 'enum CommandId'")
    enum_open = text.index("{", enum_match.start())
    enum_close = find_matching_brace(text, enum_open)
    enum_body = text[enum_open + 1 : enum_close]

    sections: list[str] = []
    variant_section: dict[str, str] = {}
    current_section: str | None = None
    for raw_line in enum_body.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        if line.startswith("//"):
            title = line[2:].strip()
            if title:
                current_section = title
                if title not in sections:
                    sections.append(title)
            continue
        m = re.match(r"^([A-Za-z0-9_]+)\s*,$", line)
        if m:
            if current_section is None:
                current_section = "Commands"
                sections.append(current_section)
            variant_section[m.group(1)] = current_section

    if not variant_section:
        raise ValueError(f"{rs_path}: no CommandId variants found")

    # 2. Extract (Self::Variant, "%name", "desc") tuples from CommandId::all_metadata().
    meta_match = re.search(r"\bfn\s+all_metadata\s*\([^)]*\)\s*->\s*&'static\s*\[[^\]]*\]\s*\{", text)
    if not meta_match:
        raise ValueError(f"{rs_path}: could not find 'fn all_metadata'")
    meta_open = text.index("{", meta_match.start())
    meta_close = find_matching_brace(text, meta_open)
    meta_body = text[meta_open + 1 : meta_close]

    tuple_re = re.compile(
        r'\(\s*Self::([A-Za-z0-9_]+)\s*,\s*"((?:\\.|[^"\\])*)"\s*,\s*"((?:\\.|[^"\\])*)"\s*,?\s*\)',
        re.S,
    )
    grouped: dict[str, list[tuple[str, str]]] = {s: [] for s in sections}
    meta_variants: set[str] = set()
    for m in tuple_re.finditer(meta_body):
        variant, name, desc = m.group(1), unescape_rust_str(m.group(2)), unescape_rust_str(m.group(3))
        if variant not in variant_section:
            raise ValueError(f"{rs_path}: all_metadata() references unknown variant '{variant}'")
        meta_variants.add(variant)
        grouped[variant_section[variant]].append((name, desc))

    missing = sorted(set(variant_section) - meta_variants)
    if missing:
        raise ValueError(f"{rs_path}: CommandId variants missing from all_metadata(): {missing}")

    blocks: list[str] = []
    for title in sections:
        rows = grouped.get(title, [])
        if not rows:
            continue
        lines = [
            f"### {title}",
            "",
            "| Command | Description |",
            "| --- | --- |",
        ]
        for name, desc in rows:
            lines.append(f"| {format_code(name)} | {escape_text(desc)} |")
        blocks.append("\n".join(lines))
    return "\n\n".join(blocks)


def parse_rust_str_list(raw: str) -> list[str]:
    return [unescape_rust_str(m.group(1)) for m in re.finditer(r'"((?:\\.|[^"\\])*)"', raw)]


def generate_recipes_markdown(rs_path: Path) -> str:
    text = rs_path.read_text(encoding="utf-8")

    # 1. Parse static *_DIRS: &[AgentDirSpec] = &[ ... ];
    dir_specs: dict[str, list[str]] = {}
    for m in re.finditer(
        r"static\s+([A-Z0-9_]+)\s*:\s*&\[AgentDirSpec\]\s*=\s*&\[(.*?)\];",
        text,
        re.S,
    ):
        name, body = m.group(1), m.group(2)
        entries: list[str] = []
        for dm in re.finditer(r"AgentDirSpec\s*\{(.*?)\}", body, re.S):
            dbody = dm.group(1)
            pm = re.search(r'path\s*:\s*"((?:\\.|[^"\\])*)"', dbody)
            rm = re.search(r"read_only\s*:\s*(true|false)", dbody)
            if not pm or not rm:
                raise ValueError(f"{rs_path}: malformed AgentDirSpec in {name}")
            item = format_code(unescape_rust_str(pm.group(1)))
            if rm.group(1) == "true":
                item += " (ro)"
            entries.append(item)
        dir_specs[name] = entries

    # 2. Parse ACP_RECIPES entries using brace-depth tracking.
    arr_match = re.search(r"static\s+ACP_RECIPES\s*:\s*&\[AgentRecipe\]\s*=\s*&\[", text)
    if not arr_match:
        raise ValueError(f"{rs_path}: could not find 'static ACP_RECIPES'")
    arr_end = text.find("];", arr_match.end())
    if arr_end == -1:
        raise ValueError(f"{rs_path}: unterminated ACP_RECIPES slice")
    arr_body = text[arr_match.end() : arr_end]

    lines = [
        "| ID | Description | Install | Command | Login | Auth dirs |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    pos = 0
    count = 0
    while True:
        rm = re.search(r"\bAgentRecipe\s*\{", arr_body[pos:])
        if not rm:
            break
        open_idx = pos + rm.end() - 1
        close_idx = find_matching_brace(arr_body, open_idx)
        entry = arr_body[open_idx + 1 : close_idx]
        pos = close_idx + 1
        count += 1

        id_m = re.search(r'\bid\s*:\s*"((?:\\.|[^"\\])*)"', entry)
        desc_m = re.search(r'\bdescription\s*:\s*"((?:\\.|[^"\\])*)"', entry)
        bin_m = re.search(r'\bbin\s*:\s*"((?:\\.|[^"\\])*)"', entry)
        acp_m = re.search(r"\bacp_args\s*:\s*&\[(.*?)\]", entry, re.S)
        login_m = re.search(r"\blogin_args\s*:\s*&\[(.*?)\]", entry, re.S)
        dirs_m = re.search(r"\bdirs\s*:\s*([A-Z0-9_]+)\s*,", entry)
        inst_m = re.search(r"\binstall\s*:\s*InstallMethod::(Scr|Npm|Pip)\s*\{", entry)

        if not all([id_m, desc_m, bin_m, acp_m, login_m, dirs_m, inst_m]):
            raise ValueError(f"{rs_path}: incomplete AgentRecipe entry #{count}")

        rid = unescape_rust_str(id_m.group(1))
        desc = unescape_rust_str(desc_m.group(1))
        cmd_parts = [unescape_rust_str(bin_m.group(1))] + parse_rust_str_list(acp_m.group(1))
        cmd_str = " ".join(cmd_parts)
        login_parts = parse_rust_str_list(login_m.group(1))
        login_cell = format_code(" ".join(login_parts)) if login_parts else "—"

        dirs_key = dirs_m.group(1)
        if dirs_key not in dir_specs:
            raise ValueError(f"{rs_path}: unknown dirs slice '{dirs_key}' in recipe '{rid}'")
        dirs_cell = ", ".join(dir_specs[dirs_key]) if dir_specs[dirs_key] else "—"

        inst_kind = inst_m.group(1)
        inst_open = inst_m.end() - 1
        inst_close = find_matching_brace(entry, inst_open)
        inst_body = entry[inst_open + 1 : inst_close]
        if inst_kind == "Scr":
            install_cell = format_code("scr")
        else:
            pkg_m = re.search(r'\bpackage\s*:\s*"((?:\\.|[^"\\])*)"', inst_body)
            if not pkg_m:
                raise ValueError(f"{rs_path}: missing package in {inst_kind} recipe '{rid}'")
            pkg = unescape_rust_str(pkg_m.group(1))
            install_cell = format_code(f"{inst_kind.lower()}: {pkg}")

        lines.append(
            f"| {format_code(rid)} | {escape_text(desc)} | {install_cell} | "
            f"{format_code(cmd_str)} | {login_cell} | {dirs_cell} |"
        )

    if count == 0:
        raise ValueError(f"{rs_path}: no AgentRecipe entries found")
    return "\n".join(lines)


def _availability_for_guard(guard_stack: list[str]) -> str:
    joined = " && ".join(guard_stack)
    if "self.access_mode == McpAccessMode::Edit" in joined:
        return "edit only"
    if "!self.skills.is_empty()" in joined:
        return "conditional (`skills_dir`)"
    if "self.session_store_enabled().is_some()" in joined:
        return "conditional (`sessions_enabled`)"
    if "self.memory_ctx_enabled()" in joined:
        return "conditional (`memory_enabled`)"
    return "readonly + edit"


def generate_mcp_tools_markdown(rs_path: Path) -> str:
    text = rs_path.read_text(encoding="utf-8")

    # 1. Parse ALL_MCP_TOOLS canonical list.
    all_m = re.search(r"pub\(crate\)\s+const\s+ALL_MCP_TOOLS\s*:\s*&\[&str\]\s*=\s*&\[(.*?)\];", text, re.S)
    if not all_m:
        raise ValueError(f"{rs_path}: could not find ALL_MCP_TOOLS")
    all_tools = parse_rust_str_list(all_m.group(1))

    # 2. Extract ToolRegistry::descriptors() body.
    fn_m = re.search(r"\bfn\s+descriptors\s*\(\s*&self\s*\)\s*->\s*Vec<ToolDescriptor>\s*\{", text)
    if not fn_m:
        raise ValueError(f"{rs_path}: could not find 'fn descriptors'")
    fn_open = text.index("{", fn_m.start())
    fn_close = find_matching_brace(text, fn_open)
    fn_body = text[fn_open + 1 : fn_close]

    # 3. Walk lines tracking enclosing `if ... {` guards at top level of descriptors().
    guard_stack: list[str] = []
    brace_depth = 0
    guard_depths: dict[int, str] = {}
    parsed: list[tuple[str, str, str]] = []

    raw_lines = fn_body.splitlines()
    idx = 0
    while idx < len(raw_lines):
        line = raw_lines[idx]
        stripped = line.strip()
        if stripped.startswith("//"):
            idx += 1
            continue

        if "ToolDescriptor {" in stripped:
            # Collect descriptor block until its matching '}'.
            joined = "\n".join(raw_lines[idx:])
            desc_open = joined.index("{", joined.index("ToolDescriptor"))
            desc_close = find_matching_brace(joined, desc_open)
            block = joined[desc_open + 1 : desc_close]

            name_m = re.search(r'\bname\s*:\s*"((?:\\.|[^"\\])*)"', block)
            if not name_m:
                raise ValueError(f"{rs_path}: ToolDescriptor missing name")
            tool_name = unescape_rust_str(name_m.group(1))

            desc_field_m = re.search(r"\bdescription\s*:\s*(.+)", block, re.S)
            if not desc_field_m:
                raise ValueError(f"{rs_path}: ToolDescriptor '{tool_name}' missing description")
            desc_expr = desc_field_m.group(1).lstrip()
            if desc_expr.startswith('"'):
                str_m = re.match(r'"((?:\\.|[^"\\])*)"', desc_expr)
                if not str_m:
                    raise ValueError(f"{rs_path}: malformed description literal for '{tool_name}'")
                tool_desc = unescape_rust_str(str_m.group(1))
            elif desc_expr.startswith("if "):
                # For memory's `if writable { "writable desc" } else { "ro desc" }`, take writable branch.
                str_m = re.search(r'\{\s*"((?:\\.|[^"\\])*)"', desc_expr)
                if not str_m:
                    raise ValueError(f"{rs_path}: malformed conditional description for '{tool_name}'")
                tool_desc = unescape_rust_str(str_m.group(1))
            else:
                raise ValueError(f"{rs_path}: unsupported description expression for '{tool_name}'")

            availability = _availability_for_guard(guard_stack)
            parsed.append((tool_name, availability, tool_desc))

            consumed_newlines = joined[: desc_close + 1].count("\n")
            idx += consumed_newlines + 1
            continue

        # Update brace depth and active top-level `if` guards (ignore vec![...] blocks).
        if stripped.startswith("if ") and stripped.endswith("{"):
            guard_depth = brace_depth + 1
            guard_depths[guard_depth] = stripped
            guard_stack.append(stripped)
            brace_depth += 1
            idx += 1
            continue

        for ch in stripped:
            if ch == "{":
                brace_depth += 1
            elif ch == "}":
                if brace_depth in guard_depths:
                    guard_depths.pop(brace_depth)
                    guard_stack.pop()
                brace_depth = max(0, brace_depth - 1)
        idx += 1

    parsed_names = [name for name, _, _ in parsed]
    if set(parsed_names) != set(all_tools) or len(parsed_names) != len(all_tools):
        only_all = sorted(set(all_tools) - set(parsed_names))
        only_parsed = sorted(set(parsed_names) - set(all_tools))
        raise ValueError(
            f"{rs_path}: descriptors() mismatch with ALL_MCP_TOOLS: "
            f"only_const={only_all}, only_descriptors={only_parsed}"
        )

    lines = [
        "| Tool | Availability | Description |",
        "| --- | --- | --- |",
    ]
    for name, avail, desc in parsed:
        lines.append(f"| {format_code(name)} | {avail} | {escape_text(desc)} |")
    return "\n".join(lines)


def run_targets(check: bool) -> list[str]:
    kb = load_kb_module()
    kb_sections = kb.parse_default_rc(DEFAULT_RC)
    kb_md = kb.render_markdown(kb_sections)
    cmd_md = generate_commands_markdown(COMMANDS_RS)
    recipes_md = generate_recipes_markdown(RECIPES_RS)
    mcp_md = generate_mcp_tools_markdown(MCP_TOOLS_RS)

    targets: list[tuple[Path, str, str, str, str]] = [
        (KEYBINDINGS_DOC, kb.BEGIN_MARKER, kb.END_MARKER, kb_md, "keybindings"),
        (KEYBINDINGS_DOC, CMD_BEGIN, CMD_END, cmd_md, "commands"),
        (AGENTS_DOC, RECIPES_BEGIN, RECIPES_END, recipes_md, "recipes"),
        (MCP_DOC, MCP_BEGIN, MCP_END, mcp_md, "mcp_tools"),
    ]

    # Group sequential updates per file so multiple blocks in one doc don't clobber each other.
    by_file: dict[Path, list[tuple[str, str, str, str]]] = {}
    for path, begin, end, body, label in targets:
        by_file.setdefault(path, []).append((begin, end, body, label))

    stale: list[str] = []
    for path, blocks in by_file.items():
        original = path.read_text(encoding="utf-8")
        updated = original
        for begin, end, body, label in blocks:
            next_text = replace_block(updated, begin, end, body, path)
            if check and next_text != updated:
                stale.append(f"{path.relative_to(ROOT)} ({label})")
            updated = next_text
        if not check and updated != original:
            path.write_text(updated, encoding="utf-8")
    return stale


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate Markdown tables across docs/ from Rust and rc sources."
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify generated blocks are up to date without modifying files",
    )
    args = parser.parse_args(argv)

    try:
        stale = run_targets(check=args.check)
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if stale:
        for item in stale:
            print(
                f"ERROR: {item} is out of date; run 'python3 contrib/gen-docs.py'",
                file=sys.stderr,
            )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
