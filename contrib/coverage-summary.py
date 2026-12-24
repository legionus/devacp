#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Format `cargo llvm-cov report --json --summary-only` output for CI.

Prints a concise summary to stdout, optionally emits a GitHub Actions
workflow-command annotation (::notice / ::error), and optionally appends a
Markdown breakdown to $GITHUB_STEP_SUMMARY (or --step-summary).
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path


def escape_data(value: str) -> str:
    return value.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def escape_property(value: str) -> str:
    return escape_data(value).replace(":", "%3A").replace(",", "%2C")


def normalize_filename(raw: str, repo_root: Path | None) -> str:
    path = Path(raw)
    if repo_root is not None:
        try:
            return path.resolve().relative_to(repo_root.resolve()).as_posix()
        except ValueError:
            pass
        if not path.is_absolute():
            return path.as_posix()
    return path.as_posix()


def subsystem_key(rel_path: str) -> str:
    parts = Path(rel_path).parts
    if len(parts) >= 3 and parts[0] == "src":
        return f"src/{parts[1]}"
    if len(parts) == 2 and parts[0] == "src":
        return "src (top-level)"
    if parts:
        return parts[0]
    return "(other)"


def metric_pct(covered: int, count: int) -> float:
    if count <= 0:
        return 100.0
    return (covered * 100.0) / count


def extract_metric(summary: dict, name: str) -> tuple[int, int, float]:
    m = summary.get(name, {})
    covered = int(m.get("covered", 0))
    count = int(m.get("count", 0))
    percent = float(m.get("percent", metric_pct(covered, count)))
    return covered, count, percent


def format_metric_cell(covered: int, count: int, percent: float) -> str:
    return f"{percent:.2f}% ({covered}/{count})"


def build_report(
    data: dict,
    repo_root: Path | None,
    floor: float | None,
    suites: str | None,
) -> tuple[str, str, str]:
    entries = data.get("data") or []
    if not entries:
        raise ValueError("JSON report contains no 'data' entries")

    entry = entries[0]
    totals = entry.get("totals", {})
    lines_cov, lines_cnt, lines_pct = extract_metric(totals, "lines")
    regs_cov, regs_cnt, regs_pct = extract_metric(totals, "regions")
    funcs_cov, funcs_cnt, funcs_pct = extract_metric(totals, "functions")

    passed = floor is None or lines_pct >= floor
    gate_text = "PASS" if passed else "FAIL"
    gate_detail = f"{gate_text} (floor {floor:.2f}%)" if floor is not None else "n/a"

    file_rows: list[tuple[str, tuple[int, int, float], tuple[int, int, float], tuple[int, int, float]]] = []
    subsystems: dict[str, list[int]] = {}
    for fobj in entry.get("files", []):
        rel = normalize_filename(str(fobj.get("filename", "")), repo_root)
        fsum = fobj.get("summary", {})
        fl = extract_metric(fsum, "lines")
        fr = extract_metric(fsum, "regions")
        ff = extract_metric(fsum, "functions")
        file_rows.append((rel, fl, fr, ff))

        key = subsystem_key(rel)
        agg = subsystems.setdefault(key, [0, 0, 0, 0, 0, 0])
        agg[0] += fl[0]
        agg[1] += fl[1]
        agg[2] += fr[0]
        agg[3] += fr[1]
        agg[4] += ff[0]
        agg[5] += ff[1]

    file_rows.sort(key=lambda row: (row[1][2], row[0]))
    lowest = [row for row in file_rows if row[1][1] > 0][:5]

    subsystem_rows: list[tuple[str, tuple[int, int, float], tuple[int, int, float], tuple[int, int, float]]] = []
    for key, agg in subsystems.items():
        subsystem_rows.append(
            (
                key,
                (agg[0], agg[1], metric_pct(agg[0], agg[1])),
                (agg[2], agg[3], metric_pct(agg[2], agg[3])),
                (agg[4], agg[5], metric_pct(agg[4], agg[5])),
            )
        )
    subsystem_rows.sort(key=lambda row: (row[1][2], row[0]))

    summary_line = (
        f"Lines: {format_metric_cell(lines_cov, lines_cnt, lines_pct)} | "
        f"Regions: {format_metric_cell(regs_cov, regs_cnt, regs_pct)} | "
        f"Functions: {format_metric_cell(funcs_cov, funcs_cnt, funcs_pct)}"
    )
    lowest_line = (
        "Lowest files: " + ", ".join(f"{name} ({fl[2]:.1f}%)" for name, fl, _, _ in lowest)
        if lowest
        else "Lowest files: none"
    )

    msg_parts = [summary_line]
    if suites:
        msg_parts.append(f"Suites: {suites}")
    msg_parts.append(lowest_line)
    plain = "\n".join(msg_parts)

    level = "notice" if passed else "error"
    if floor is not None:
        title = f"Coverage {lines_pct:.2f}% ({gate_text}, floor {floor:.2f}%)"
    else:
        title = f"Coverage {lines_pct:.2f}%"
    annotation = f"::{level} title={escape_property(title)}::{escape_data(plain)}"

    md_lines = [
        "## Test Coverage Summary",
        "",
    ]
    if suites:
        md_lines.extend([f"**Suites:** {suites}", ""])
    md_lines.extend(
        [
            "| Metric | Covered | Total | Coverage | Gate |",
            "| :--- | ---: | ---: | ---: | :--- |",
            f"| Lines | {lines_cov} | {lines_cnt} | {lines_pct:.2f}% | {gate_detail} |",
            f"| Regions | {regs_cov} | {regs_cnt} | {regs_pct:.2f}% | - |",
            f"| Functions | {funcs_cov} | {funcs_cnt} | {funcs_pct:.2f}% | - |",
            "",
            "### By Subsystem",
            "",
            "| Subsystem | Lines | Regions | Functions |",
            "| :--- | ---: | ---: | ---: |",
        ]
    )
    for key, sl, sr, sf in subsystem_rows:
        md_lines.append(
            f"| `{key}` | {format_metric_cell(*sl)} | {format_metric_cell(*sr)} | {format_metric_cell(*sf)} |"
        )
    md_lines.extend(
        [
            "",
            f"<details><summary>Per-file coverage ({len(file_rows)} files)</summary>",
            "",
            "| File | Lines | Regions | Functions |",
            "| :--- | ---: | ---: | ---: |",
        ]
    )
    for rel, fl, fr, ff in file_rows:
        md_lines.append(
            f"| `{rel}` | {format_metric_cell(*fl)} | {format_metric_cell(*fr)} | {format_metric_cell(*ff)} |"
        )
    md_lines.extend(["", "</details>", ""])

    return plain, annotation, "\n".join(md_lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Format cargo-llvm-cov JSON summary for CI.")
    parser.add_argument("summary_json", type=Path, help="Path to coverage-summary.json")
    parser.add_argument("--floor", type=float, default=None, help="Line coverage floor percent")
    parser.add_argument("--repo-root", type=Path, default=None, help="Repository root for relative paths")
    parser.add_argument("--suites", default=None, help="Label describing included test suites")
    parser.add_argument(
        "--github-annotations",
        action="store_true",
        help="Emit a GitHub Actions ::notice or ::error annotation",
    )
    parser.add_argument(
        "--step-summary",
        type=Path,
        default=None,
        help="Path to append Markdown summary (defaults to $GITHUB_STEP_SUMMARY)",
    )
    args = parser.parse_args()

    data = json.loads(args.summary_json.read_text(encoding="utf-8"))
    repo_root = args.repo_root if args.repo_root is not None else Path.cwd()
    plain, annotation, markdown = build_report(data, repo_root, args.floor, args.suites)

    print(plain)
    if args.github_annotations:
        print(annotation)

    summary_path = args.step_summary
    if summary_path is None:
        env_path = os.environ.get("GITHUB_STEP_SUMMARY")
        if env_path:
            summary_path = Path(env_path)
    if summary_path is not None:
        with summary_path.open("a", encoding="utf-8") as fh:
            fh.write(markdown)

    return 0


if __name__ == "__main__":
    sys.exit(main())
