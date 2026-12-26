#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Generate Markdown tables of default keybindings and commands from src/rc/default.rc.

Updates the region between BEGIN_MARKER and END_MARKER in docs/keybindings.md
by default, or verifies it is up to date with --check.
"""

from __future__ import annotations

import argparse
import re
import shlex
import sys
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_RC = ROOT / "src" / "rc" / "default.rc"
DEFAULT_DOC = ROOT / "docs" / "keybindings.md"

BEGIN_MARKER = "<!-- BEGIN GENERATED KEYBINDINGS (contrib/gen-keybindings-doc.py) -->"
END_MARKER = "<!-- END GENERATED KEYBINDINGS -->"

RULE_RE = re.compile(r"^#\s*-{3,}\s*$")
MISSING_DESC = "without description"


@dataclass
class BindEntry:
    contexts: str
    key: str
    commands: str
    description: str


@dataclass
class CommandEntry:
    name: str
    commands: str
    description: str


@dataclass
class Section:
    title: str
    binds: list[BindEntry] = field(default_factory=list)
    commands: list[CommandEntry] = field(default_factory=list)


def format_code(value: str) -> str:
    escaped = value.replace("|", r"\|")
    if "`" in escaped:
        return f"`` {escaped} ``"
    return f"`{escaped}`"


def escape_text(value: str) -> str:
    return value.replace("|", r"\|").replace("<", "&lt;").replace(">", "&gt;")


def iter_logical_lines(text: str) -> list[tuple[int, str]]:
    """Join lines ending with an unescaped trailing backslash continuation."""
    logical: list[tuple[int, str]] = []
    buf: list[str] = []
    start_line = 0
    for lineno, raw in enumerate(text.splitlines(), 1):
        if not buf:
            start_line = lineno
        stripped_right = raw.rstrip()
        if stripped_right.endswith("\\") and not stripped_right.lstrip().startswith("#"):
            # Count trailing backslashes so an even count is not a continuation.
            bs_count = len(stripped_right) - len(stripped_right.rstrip("\\"))
            if bs_count % 2 == 1:
                buf.append(stripped_right[:-1])
                continue
        buf.append(raw)
        logical.append((start_line, "".join(buf)))
        buf = []
    if buf:
        logical.append((start_line, "".join(buf)))
    return logical


def parse_default_rc(rc_path: Path) -> list[Section]:
    text = rc_path.read_text(encoding="utf-8")
    sections: list[Section] = []
    current: Section | None = None
    in_banner = False
    banner_lines: list[str] = []

    def ensure_section(default_title: str) -> Section:
        nonlocal current
        if current is None:
            current = Section(title=default_title)
            sections.append(current)
        return current

    for lineno, line in iter_logical_lines(text):
        stripped = line.strip()
        if not stripped:
            if in_banner:
                in_banner = False
                banner_lines = []
            continue

        if RULE_RE.match(stripped):
            if in_banner:
                title = " ".join(banner_lines).strip()
                if title:
                    current = Section(title=title)
                    sections.append(current)
                in_banner = False
                banner_lines = []
            else:
                in_banner = True
                banner_lines = []
            continue

        if in_banner and stripped.startswith("#"):
            content = stripped[1:].strip()
            if content:
                banner_lines.append(content)
            continue

        if stripped.startswith("#"):
            continue

        try:
            tokens = shlex.split(line, comments=True)
        except ValueError as exc:
            raise ValueError(f"{rc_path}:{lineno}: failed to parse line: {exc}") from exc

        if not tokens:
            continue

        head = tokens[0]
        if head == "bind":
            if len(tokens) not in (4, 5):
                raise ValueError(
                    f"{rc_path}:{lineno}: expected 4 or 5 tokens for 'bind', got {len(tokens)}"
                )
            _, contexts, key, commands = tokens[:4]
            description = tokens[4] if len(tokens) == 5 else MISSING_DESC
            ensure_section("Keybindings").binds.append(
                BindEntry(
                    contexts=contexts,
                    key=key,
                    commands=commands,
                    description=description,
                )
            )
        elif head == "command":
            if len(tokens) not in (3, 4):
                raise ValueError(
                    f"{rc_path}:{lineno}: expected 3 or 4 tokens for 'command', got {len(tokens)}"
                )
            _, name, commands = tokens[:3]
            description = tokens[3] if len(tokens) == 4 else MISSING_DESC
            ensure_section("Command aliases").commands.append(
                CommandEntry(
                    name=name,
                    commands=commands,
                    description=description,
                )
            )

    return [sec for sec in sections if sec.binds or sec.commands]


def render_bind_table(binds: list[BindEntry]) -> list[str]:
    unique_contexts = {entry.contexts for entry in binds}
    show_context = len(unique_contexts) > 1

    grouped: dict[tuple[str, str, str], list[str]] = {}
    for entry in binds:
        key = (entry.contexts, entry.commands, entry.description)
        grouped.setdefault(key, []).append(entry.key)

    lines: list[str] = []
    if show_context:
        lines.append("| Context | Key | Command | Description |")
        lines.append("| --- | --- | --- | --- |")
    else:
        lines.append("| Key | Command | Description |")
        lines.append("| --- | --- | --- |")

    for (contexts, commands, description), keys in grouped.items():
        keys_cell = ", ".join(format_code(k) for k in keys)
        cmd_cell = format_code(commands)
        desc_cell = escape_text(description)
        if show_context:
            ctx_cell = format_code(contexts)
            lines.append(f"| {ctx_cell} | {keys_cell} | {cmd_cell} | {desc_cell} |")
        else:
            lines.append(f"| {keys_cell} | {cmd_cell} | {desc_cell} |")
    return lines


def render_command_table(commands: list[CommandEntry]) -> list[str]:
    grouped: dict[tuple[str, str], list[str]] = {}
    for entry in commands:
        key = (entry.commands, entry.description)
        grouped.setdefault(key, []).append(entry.name)

    lines = [
        "| Alias | Command | Description |",
        "| --- | --- | --- |",
    ]
    for (cmd, description), names in grouped.items():
        aliases_cell = ", ".join(format_code(f":{n}") for n in names)
        cmd_cell = format_code(cmd)
        desc_cell = escape_text(description)
        lines.append(f"| {aliases_cell} | {cmd_cell} | {desc_cell} |")
    return lines


def render_markdown(sections: list[Section]) -> str:
    blocks: list[str] = []
    for sec in sections:
        parts = [f"### {sec.title}"]
        if sec.binds:
            parts.append("")
            parts.extend(render_bind_table(sec.binds))
        if sec.commands:
            parts.append("")
            parts.extend(render_command_table(sec.commands))
        blocks.append("\n".join(parts))
    return "\n\n".join(blocks)


def replace_generated_block(doc_text: str, generated: str, doc_path: Path) -> str:
    begin_idx = doc_text.find(BEGIN_MARKER)
    if begin_idx == -1:
        raise ValueError(f"{doc_path}: missing begin marker '{BEGIN_MARKER}'")
    end_idx = doc_text.find(END_MARKER, begin_idx + len(BEGIN_MARKER))
    if end_idx == -1:
        raise ValueError(f"{doc_path}: missing end marker '{END_MARKER}'")
    if doc_text.find(BEGIN_MARKER, begin_idx + len(BEGIN_MARKER)) != -1:
        raise ValueError(f"{doc_path}: duplicate begin marker '{BEGIN_MARKER}'")
    if doc_text.find(END_MARKER, end_idx + len(END_MARKER)) != -1:
        raise ValueError(f"{doc_path}: duplicate end marker '{END_MARKER}'")

    replacement = f"{BEGIN_MARKER}\n\n{generated}\n\n{END_MARKER}"
    return doc_text[:begin_idx] + replacement + doc_text[end_idx + len(END_MARKER) :]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate default keybindings Markdown tables from src/rc/default.rc."
    )
    parser.add_argument("--rc", type=Path, default=DEFAULT_RC, help="Path to default.rc")
    parser.add_argument(
        "--doc", type=Path, default=DEFAULT_DOC, help="Path to keybindings.md"
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--check",
        action="store_true",
        help="Verify that the generated tables in --doc are up to date",
    )
    mode.add_argument(
        "--stdout",
        action="store_true",
        help="Print the generated Markdown block to stdout without modifying --doc",
    )
    args = parser.parse_args(argv)

    try:
        sections = parse_default_rc(args.rc)
        generated = render_markdown(sections)
    except (OSError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if args.stdout:
        print(generated)
        return 0

    try:
        doc_text = args.doc.read_text(encoding="utf-8")
        updated = replace_generated_block(doc_text, generated, args.doc)
    except (OSError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    if args.check:
        if doc_text != updated:
            print(
                f"ERROR: {args.doc} is out of date with {args.rc}; "
                "run 'python3 contrib/gen-keybindings-doc.py'",
                file=sys.stderr,
            )
            return 1
        return 0

    if doc_text != updated:
        args.doc.write_text(updated, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
