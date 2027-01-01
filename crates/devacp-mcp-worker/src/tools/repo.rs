// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only repository navigation, search, symbol extraction, and cross-reference tools.

use super::format::{
    EMPTY_OUTPUT, MAX_OUTPUT_LINE_CHARS, MAX_TOOL_OUTPUT_BYTES, format_section_header,
    format_truncation_footer, truncate_long_line, truncate_output_lines,
};
use super::worker_engine::{
    MAX_READ_FILE_BYTES, ToolError, ToolExecOutput, WorkerToolEngine, resolve_public_repo_path,
};
use crate::repo::RepoContext;
use crate::sanitize::sanitize_single_line;
use crate::symbols::{
    SymbolInfo, extract_file_symbols, find_symbols_in_extracted, is_supported_symbol_file,
};
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_ROWS, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
};
use crate::util::constant_re;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkMatch,
};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::Regex;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RepoInspectOp {
    Overview,
    Tree,
    Related,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoInspectArgs {
    /// Operation: overview (incl. refs), tree, or related.
    pub op: RepoInspectOp,
    /// Ref repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Relative dir (tree) or required file (related).
    #[serde(default)]
    pub path: Option<String>,
    /// Tree max depth (default 3).
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Tree glob filter.
    #[serde(default)]
    pub glob: Option<String>,
    /// Max entries (tree: 200, related: 15).
    #[serde(default)]
    pub limit: Option<usize>,
}

fn default_tree_depth() -> usize {
    3
}
fn default_tree_entries() -> usize {
    200
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoSearchArgs {
    /// Ref repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Search pattern (literal or regex when is_regex=true).
    pub query: String,
    /// Treat query as regex.
    #[serde(default)]
    pub is_regex: bool,
    /// Case-sensitive matching.
    #[serde(default)]
    pub case_sensitive: bool,
    /// Match whole words only.
    #[serde(default)]
    pub whole_word: bool,
    /// Subdirectory or file filter.
    #[serde(default)]
    pub path: Option<String>,
    /// Include glob (e.g. "*.rs").
    #[serde(default)]
    pub glob: Option<String>,
    /// Exclude glob (e.g. "*.lock").
    #[serde(default)]
    pub exclude_glob: Option<String>,
    /// Context lines around matches.
    #[serde(default = "default_context_lines")]
    pub context_lines: usize,
    /// Max matches (or files when files_only=true).
    #[serde(default = "default_max_matches")]
    pub max_matches: usize,
    /// Per-file match cap (1..500).
    #[serde(default)]
    pub max_per_file: Option<usize>,
    /// Matches/files to skip for pagination.
    #[serde(default)]
    pub offset: usize,
    /// Return only matching file paths.
    #[serde(default)]
    pub files_only: bool,
}

fn default_context_lines() -> usize {
    2
}
fn default_max_matches() -> usize {
    50
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoSymbolsArgs {
    /// Ref repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Relative file or directory path.
    pub path: String,
    /// Case-insensitive symbol name filter.
    #[serde(default)]
    pub query: Option<String>,
    /// Directory glob filter.
    #[serde(default)]
    pub glob: Option<String>,
    /// Symbol kind filter (e.g. fn, struct, macro).
    #[serde(default)]
    pub kind: Option<String>,
    /// Max symbol nesting depth.
    #[serde(default = "default_symbol_depth")]
    pub max_depth: usize,
    /// Max files to scan for directory path.
    #[serde(default = "default_symbol_max_files")]
    pub max_files: usize,
}

fn default_symbol_depth() -> usize {
    2
}

fn default_symbol_max_files() -> usize {
    25
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoReadItem {
    /// Ref repo name.
    #[serde(default)]
    pub repo: Option<String>,
    /// Relative file path.
    pub path: String,
    /// Git revision (default working tree).
    #[serde(default)]
    pub rev: Option<String>,
    /// 1-based start line.
    #[serde(default)]
    pub start_line: Option<usize>,
    /// 1-based inclusive end line.
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Symbol name (or Parent::child).
    #[serde(default)]
    pub symbol: Option<String>,
    /// Extra context lines.
    #[serde(default = "default_read_context")]
    pub context_lines: usize,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoReadArgs {
    /// Targets to read (1..20).
    pub items: Vec<RepoReadItem>,
    /// Shared line cap across items (max 800).
    #[serde(default = "default_batch_total_lines")]
    pub max_total_lines: usize,
}

fn default_read_context() -> usize {
    5
}

fn default_batch_total_lines() -> usize {
    400
}

fn default_related_limit() -> usize {
    15
}

impl WorkerToolEngine {
    pub fn repo_inspect(&self, args: RepoInspectArgs) -> Result<ToolExecOutput, ToolError> {
        match args.op {
            RepoInspectOp::Overview => {
                let text = self.inspect_overview(args.repo.as_deref())?;
                Ok(ToolExecOutput::text_only("overview", text))
            }
            RepoInspectOp::Tree => {
                let text = self.inspect_tree(
                    args.repo.as_deref(),
                    args.path.as_deref(),
                    args.max_depth.unwrap_or_else(default_tree_depth),
                    args.glob.as_deref(),
                    args.limit.unwrap_or_else(default_tree_entries),
                )?;
                Ok(ToolExecOutput::text_only("tree", text))
            }
            RepoInspectOp::Related => {
                let path = args
                    .path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ToolError::InvalidArgs("`path` is required for op=\"related\"".into())
                    })?;
                let text = self.inspect_related(
                    args.repo.as_deref(),
                    path,
                    args.limit.unwrap_or_else(default_related_limit),
                )?;
                Ok(ToolExecOutput::text_only("related", text))
            }
        }
    }

    fn inspect_overview(&self, repo_sel: Option<&str>) -> Result<String, ToolError> {
        let is_primary = repo_sel
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none_or(|s| s.eq_ignore_ascii_case("primary"));
        let repo = self.resolve_read_repo(repo_sel)?;
        let mut header_parts = vec![
            format!("root={}", repo.display_root_path().display()),
            format!("git={}", repo.is_git),
        ];
        if repo.is_git {
            let branch = repo
                .run_git(&["rev-parse", "--abbrev-ref", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "unknown".into());
            let head = repo
                .run_git(&["rev-parse", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "unborn".into());
            let porcelain = repo
                .run_git(&["status", "--porcelain=v1"])
                .unwrap_or_default();
            let dirty_count = porcelain.lines().filter(|l| !l.is_empty()).count();
            header_parts.push(format!("branch={branch}"));
            header_parts.push(format!("head={head}"));
            header_parts.push(format!("dirty={dirty_count}"));
        }

        let mut ext_counts: HashMap<String, usize> = HashMap::new();
        let mut total_files = 0usize;
        let mut manifests = Vec::new();
        let manifest_names: HashSet<&str> = [
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "requirements.txt",
            "go.mod",
            "Makefile",
            "CMakeLists.txt",
            "Dockerfile",
            "docker-compose.yml",
            "README.md",
            "devacprc",
        ]
        .into_iter()
        .collect();

        let mut tree_lines: Vec<String> = Vec::new();
        let mut tree_truncated = false;
        const OVERVIEW_TREE_LIMIT: usize = 80;

        for entry in WalkBuilder::new(&repo.root)
            .hidden(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|e| !crate::repo::is_forbidden_component(e.file_name()))
            .build()
            .flatten()
        {
            if entry.depth() > 0 && entry.depth() <= 2 {
                if tree_lines.len() >= OVERVIEW_TREE_LIMIT {
                    tree_truncated = true;
                } else {
                    let rel = repo.relative_display(entry.path());
                    if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                        tree_lines.push(format!("{rel}/"));
                    } else {
                        tree_lines.push(rel);
                    }
                }
            }
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            total_files += 1;
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && manifest_names.contains(name)
                && let Ok(rel) = path.strip_prefix(&repo.root)
                && rel.components().count() <= 2
            {
                manifests.push(rel.to_string_lossy().into_owned());
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{}", e.to_ascii_lowercase()))
                .unwrap_or_else(|| "(no ext)".to_string());
            *ext_counts.entry(ext).or_insert(0) += 1;
        }

        let mut sorted_exts: Vec<(String, usize)> = ext_counts.into_iter().collect();
        sorted_exts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        header_parts.push(format!("files={total_files}"));
        let mut out = format!("{}\n", header_parts.join(" | "));
        if !sorted_exts.is_empty() {
            let top_exts: Vec<String> = sorted_exts
                .into_iter()
                .take(10)
                .map(|(ext, cnt)| format!("{ext}:{cnt}"))
                .collect();
            let _ = writeln!(out, "exts: {}", top_exts.join(" "));
        }
        manifests.sort();
        if !manifests.is_empty() {
            let _ = writeln!(out, "manifests: {}", manifests.join(", "));
        }

        if is_primary && !self.refs.is_empty() {
            let _ = writeln!(out, "\n{}", format_section_header("refs"));
            for (_, entry) in self.refs.iter() {
                let ctx = entry.context();
                let git_summary = if ctx.is_git {
                    format!(
                        "branch={} head={}",
                        ctx.branch.as_deref().unwrap_or("-"),
                        ctx.head_short.as_deref().unwrap_or("-")
                    )
                } else {
                    "non-git".to_string()
                };
                let desc = entry
                    .description
                    .as_deref()
                    .map(sanitize_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(" | {s}"))
                    .unwrap_or_default();
                let mount = if entry.mount_in_sandbox {
                    format!("/refs/{}", entry.name)
                } else {
                    "none".to_string()
                };
                let _ = writeln!(
                    out,
                    "- {} | ro={} | {git_summary} | mount={mount}{desc}",
                    entry.name,
                    entry.is_read_only(),
                );
            }
        }

        let _ = writeln!(out, "\n{}", format_section_header("tree (depth<=2)"));
        if tree_lines.is_empty() {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        } else {
            out.push_str(&tree_lines.join("\n"));
            out.push('\n');
            if tree_truncated {
                let footer = format_truncation_footer(&[
                    ("shown", OVERVIEW_TREE_LIMIT.to_string()),
                    ("reason", "entries".to_string()),
                ]);
                let _ = writeln!(out, "{footer}");
            }
        }
        Ok(out)
    }

    fn inspect_tree(
        &self,
        repo_sel: Option<&str>,
        path: Option<&str>,
        max_depth: usize,
        glob: Option<&str>,
        max_entries: usize,
    ) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(repo_sel)?;
        let base = match path {
            Some(p) => resolve_public_repo_path(repo, p)?,
            None => repo.root.clone(),
        };
        if !base.exists() {
            return Err(ToolError::Execution(format!(
                "Path does not exist: {}",
                repo.relative_display(&base)
            )));
        }
        let max_depth = max_depth.clamp(1, 16);
        let max_entries = max_entries.clamp(1, 1000);
        build_tree(repo, &base, max_depth, glob, max_entries)
    }

    pub(crate) fn repo_search(&self, args: RepoSearchArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        if args.query.is_empty() {
            return Err(ToolError::InvalidArgs("query cannot be empty".into()));
        }
        let target = match args.path.as_deref() {
            Some(p) => resolve_public_repo_path(repo, p)?,
            None => repo.root.clone(),
        };
        if !target.exists() {
            return Err(ToolError::Execution(format!(
                "Search path does not exist: {}",
                repo.relative_display(&target)
            )));
        }

        let pattern = if args.is_regex {
            args.query.clone()
        } else {
            regex::escape(&args.query)
        };
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(!args.case_sensitive)
            .word(args.whole_word)
            .build(&pattern)
            .map_err(|e| ToolError::InvalidArgs(format!("Invalid search pattern: {e}")))?;

        let mut walker = WalkBuilder::new(&target);
        walker
            .hidden(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|e| !crate::repo::is_forbidden_component(e.file_name()));

        let glob_opt = args
            .glob
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let exclude_opt = args
            .exclude_glob
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if glob_opt.is_some() || exclude_opt.is_some() {
            let mut ov = OverrideBuilder::new(&target);
            if let Some(g) = glob_opt {
                ov.add(g)
                    .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob '{g}': {e}")))?;
            }
            if let Some(ex) = exclude_opt {
                let negated = if ex.starts_with('!') {
                    ex.to_string()
                } else {
                    format!("!{ex}")
                };
                ov.add(&negated).map_err(|e| {
                    ToolError::InvalidArgs(format!("Invalid exclude_glob '{ex}': {e}"))
                })?;
            }
            let built = ov
                .build()
                .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob override: {e}")))?;
            walker.overrides(built);
        }

        let max_matches = args.max_matches.clamp(1, 500);
        let max_per_file = args.max_per_file.map(|v| v.clamp(1, 500));
        let context_lines = if args.files_only {
            0
        } else {
            args.context_lines.min(10)
        };

        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .before_context(context_lines)
            .after_context(context_lines)
            .build();

        let mut total_matches = 0usize;
        let mut skipped_files = 0usize;
        let mut skipped_matches = 0usize;
        let mut matched_files: Vec<(String, usize)> = Vec::new();
        let mut output_blocks: Vec<String> = Vec::new();
        let mut output_bytes = 0usize;
        let mut display_rows: Vec<Vec<ToolDisplaySpan>> = Vec::new();
        let mut truncated = false;
        let mut truncated_by_bytes = false;

        const MAX_FILES_ONLY_PER_FILE_COUNT: usize = 10_000;

        for entry in walker.build().flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let rel = repo.relative_display(entry.path());
            let (global_limit, per_file_cap, file_skip, byte_budget, must_fit_one) =
                if args.files_only {
                    (
                        MAX_FILES_ONLY_PER_FILE_COUNT,
                        None,
                        0,
                        MAX_TOOL_OUTPUT_BYTES,
                        false,
                    )
                } else {
                    let remaining = max_matches.saturating_sub(total_matches);
                    let skip_rem = args.offset.saturating_sub(skipped_matches);
                    let header = format_section_header(&rel);
                    let sep_cost = if output_blocks.is_empty() { 0 } else { 2 };
                    let block_overhead = header.len().saturating_add(1).saturating_add(sep_cost);
                    let remaining_bytes = MAX_TOOL_OUTPUT_BYTES
                        .saturating_sub(output_bytes.saturating_add(block_overhead));
                    (
                        remaining,
                        max_per_file,
                        skip_rem,
                        remaining_bytes,
                        output_blocks.is_empty(),
                    )
                };
            let mut collector = MatchCollector {
                files_only: args.files_only,
                global_limit,
                per_file_cap,
                skip_remaining: file_skip,
                skipped: 0,
                match_count: 0,
                hit_global_cap: false,
                hit_byte_cap: false,
                last_match_kept: false,
                pending_break: false,
                pending_before: Vec::new(),
                byte_budget,
                bytes_used: 0,
                must_fit_one,
                lines: Vec::new(),
                display_hits: Vec::new(),
            };
            let file = match repo.open_public_file(entry.path(), None) {
                Ok(f) => f,
                Err(err) => {
                    tracing::debug!("Skipping {}: {}", rel, err);
                    continue;
                }
            };
            if let Err(err) = searcher.search_reader(&matcher, file, &mut collector) {
                tracing::debug!("Skipping {}: {}", rel, err);
                continue;
            }
            if args.files_only {
                if collector.match_count > 0 {
                    if skipped_files < args.offset {
                        skipped_files += 1;
                        continue;
                    }
                    if matched_files.len() >= max_matches {
                        truncated = true;
                        break;
                    }
                    let line_cost = rel.len().saturating_add(16);
                    if !matched_files.is_empty()
                        && output_bytes.saturating_add(line_cost) > MAX_TOOL_OUTPUT_BYTES
                    {
                        truncated = true;
                        truncated_by_bytes = true;
                        break;
                    }
                    output_bytes = output_bytes.saturating_add(line_cost);
                    total_matches = total_matches.saturating_add(collector.match_count);
                    matched_files.push((rel, collector.match_count));
                }
                continue;
            }
            skipped_matches = skipped_matches.saturating_add(collector.skipped);
            if collector.match_count > 0 {
                let block = format!(
                    "{}\n{}",
                    format_section_header(&rel),
                    collector.lines.join("\n")
                );
                let sep_cost = if output_blocks.is_empty() { 0 } else { 2 };
                output_bytes = output_bytes.saturating_add(block.len().saturating_add(sep_cost));
                total_matches = total_matches.saturating_add(collector.match_count);
                matched_files.push((rel.clone(), collector.match_count));
                output_blocks.push(block);
                for (line_no, hit_text) in collector.display_hits {
                    if display_rows.len() >= MAX_DISPLAY_ROWS {
                        break;
                    }
                    display_rows.push(vec![
                        ToolDisplaySpan::new(format!("{rel}:{line_no}: "), DisplayTone::Accent),
                        ToolDisplaySpan::new(hit_text, DisplayTone::Text),
                    ]);
                }
            }
            if collector.hit_byte_cap {
                truncated = true;
                truncated_by_bytes = true;
                break;
            }
            if collector.hit_global_cap {
                truncated = true;
                break;
            }
        }

        if total_matches == 0 {
            return Ok(ToolExecOutput::simple(
                EMPTY_OUTPUT.to_string(),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no hits", DisplayTone::Warning)),
                    ..ToolDisplay::minimal("search")
                },
            ));
        }

        let mut out = String::new();
        if args.files_only {
            let _ = writeln!(
                out,
                "files={} | matches={total_matches}",
                matched_files.len(),
            );
            for (file, count) in &matched_files {
                let _ = writeln!(out, "{file} ({count})");
                if display_rows.len() < MAX_DISPLAY_ROWS {
                    let word = if *count == 1 { "match" } else { "matches" };
                    display_rows.push(vec![
                        ToolDisplaySpan::new(format!("{file} "), DisplayTone::Accent),
                        ToolDisplaySpan::new(format!("({count} {word})"), DisplayTone::Text),
                    ]);
                }
            }
        } else {
            let _ = writeln!(
                out,
                "matches={total_matches} | files={}",
                matched_files.len()
            );
            out.push_str(&output_blocks.join("\n\n"));
            out.push('\n');
        }

        if truncated {
            let shown = if args.files_only {
                matched_files.len()
            } else {
                total_matches
            };
            let reason = if truncated_by_bytes { "bytes" } else { "lines" };
            let next_offset = args.offset.saturating_add(shown);
            let footer = format_truncation_footer(&[
                ("shown", shown.to_string()),
                ("reason", reason.to_string()),
                ("next_offset", next_offset.to_string()),
            ]);
            let _ = writeln!(out, "\n{footer}");
        }
        let hit_word = if total_matches == 1 { "hit" } else { "hits" };
        let file_word = if matched_files.len() == 1 {
            "file"
        } else {
            "files"
        };
        let plus = if truncated { "+" } else { "" };
        let badge_text = format!(
            "{total_matches}{plus} {hit_word} · {} {file_word}",
            matched_files.len()
        );
        let display_total = if args.files_only {
            matched_files.len()
        } else {
            total_matches
        }
        .max(display_rows.len());
        let body = if display_rows.is_empty() {
            ToolDisplayBody::None
        } else {
            ToolDisplayBody::Lines {
                rows: display_rows,
                total: display_total,
                unit: if args.files_only {
                    "files".to_string()
                } else {
                    "matches".to_string()
                },
                use_search_cap: true,
            }
        };
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                tool: "search".to_string(),
                summary: None,
                stats: None,
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                body,
            },
        ))
    }

    pub(crate) fn repo_symbols(&self, args: RepoSymbolsArgs) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let target = resolve_public_repo_path(repo, &args.path)?;
        if !target.exists() {
            return Err(ToolError::Execution(format!(
                "Path does not exist: {}",
                repo.relative_display(&target)
            )));
        }

        let max_depth = args.max_depth.clamp(1, 6);
        let max_files = args.max_files.clamp(1, 100);
        let query_lower = args
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let kind_lower = args
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_lowercase);
        let filter = SymbolFilter {
            query: query_lower.as_deref(),
            kind: kind_lower.as_deref(),
        };

        if target.is_file() {
            let content = read_bounded_file(repo, &target)?;
            let syms = extract_file_symbols(&target, &content);
            let rel = repo.relative_display(&target);
            return Ok(ToolExecOutput::text_only(
                "symbols",
                format_symbols_output(&[(rel, syms)], filter, max_depth, None),
            ));
        }

        let mut walker = WalkBuilder::new(&target);
        walker
            .hidden(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|e| !crate::repo::is_forbidden_component(e.file_name()));
        if let Some(g) = args
            .glob
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut ov = OverrideBuilder::new(&target);
            ov.add(g)
                .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob '{g}': {e}")))?;
            let built = ov
                .build()
                .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob '{g}': {e}")))?;
            walker.overrides(built);
        }

        const MAX_SYMBOL_SCAN_FILES: usize = 500;
        const MAX_SYMBOL_SCAN_BYTES: usize = 16 * 1024 * 1024;
        let mut results: Vec<(String, Vec<SymbolInfo>)> = Vec::new();
        let mut truncated: Option<(usize, &'static str)> = None;
        let mut scanned_files = 0usize;
        let mut scanned_bytes = 0usize;

        for entry in walker.build().flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            if !is_supported_symbol_file(entry.path()) {
                continue;
            }
            if scanned_files >= MAX_SYMBOL_SCAN_FILES || scanned_bytes >= MAX_SYMBOL_SCAN_BYTES {
                truncated = Some((results.len(), "scan_limit"));
                break;
            }
            let Ok(content) = read_bounded_file(repo, entry.path()) else {
                continue;
            };
            scanned_files += 1;
            scanned_bytes = scanned_bytes.saturating_add(content.len());
            if let Some(q) = query_lower.as_deref()
                && !contains_case_insensitive(&content, q)
            {
                continue;
            }
            let syms = extract_file_symbols(entry.path(), &content);
            if syms.is_empty() {
                continue;
            }
            if !filter.is_empty() && !symbols_match_filter(&syms, filter) {
                continue;
            }
            if results.len() >= max_files {
                truncated = Some((max_files, "files"));
                break;
            }
            results.push((repo.relative_display(entry.path()), syms));
        }

        Ok(ToolExecOutput::text_only(
            "symbols",
            format_symbols_output(&results, filter, max_depth, truncated),
        ))
    }

    pub(crate) fn repo_read(&self, args: RepoReadArgs) -> Result<ToolExecOutput, ToolError> {
        const MAX_BATCH_ITEMS: usize = 20;
        if args.items.is_empty() {
            return Err(ToolError::InvalidArgs("items cannot be empty".into()));
        }
        if args.items.len() > MAX_BATCH_ITEMS {
            return Err(ToolError::InvalidArgs(format!(
                "items ({}) exceeds maximum batch size of {MAX_BATCH_ITEMS}",
                args.items.len()
            )));
        }

        let single = args.items.len() == 1;
        let max_total_lines = args.max_total_lines.clamp(1, 800);
        let mut remaining_lines = max_total_lines;
        let mut remaining_bytes = MAX_TOOL_OUTPUT_BYTES;
        let mut blocks: Vec<String> = Vec::new();
        let mut lines_emitted = 0usize;
        let mut truncated = false;
        let mut single_badge: Option<String> = None;
        let mut batch_cache: Option<BatchReadCache> = (!single).then(HashMap::new);

        for item in &args.items {
            // Security checks (invalid ref repo, path traversal, .git/) always abort the call.
            let repo = self.resolve_read_repo(item.repo.as_deref())?;
            let target = resolve_public_repo_path(repo, &item.path)?;
            let rel = repo.relative_display(&target);
            let rev_opt = item.rev.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let base_label = match item
                .repo
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(r) => format!("{r}:{rel}"),
                None => rel.clone(),
            };
            let label = match rev_opt {
                Some(rev) => format!("{base_label}@{rev}"),
                None => base_label,
            };

            if remaining_lines == 0 || remaining_bytes == 0 {
                truncated = true;
                break;
            }
            if rev_opt.is_none() && !target.is_file() {
                if single {
                    return Err(ToolError::Execution(format!("File does not exist: {rel}")));
                }
                let err_block = format_section_header(&format!("path={label} | error=not_found"));
                remaining_bytes = remaining_bytes.saturating_sub(err_block.len() + 2);
                blocks.push(err_block);
                continue;
            }

            let res = read_context_section(
                repo,
                &target,
                &rel,
                &label,
                &ReadSectionParams {
                    rev: rev_opt,
                    start_line: item.start_line,
                    end_line: item.end_line,
                    symbol: item.symbol.as_deref(),
                    context_lines: item.context_lines.min(50),
                    max_lines: remaining_lines,
                    max_bytes: remaining_bytes,
                    explicit_continuation_hint: single,
                    multi_header: !single,
                },
                batch_cache.as_mut(),
            );
            match res {
                Ok(section) => {
                    if single {
                        single_badge = Some(if section.empty_file {
                            "empty".to_string()
                        } else if item.start_line == Some(section.start_line)
                            && item.end_line == Some(section.end_line)
                        {
                            format!(
                                "{} lines / {}",
                                section.end_line.saturating_sub(section.start_line) + 1,
                                section.total_lines
                            )
                        } else {
                            format!(
                                "L{}-{} / {}",
                                section.start_line, section.last_emitted, section.total_lines
                            )
                        });
                        blocks.push(section.text);
                    } else {
                        let count = section.lines_emitted();
                        lines_emitted += count;
                        remaining_lines = remaining_lines.saturating_sub(count);
                        if section.byte_capped {
                            remaining_bytes = 0;
                            truncated = true;
                        } else {
                            remaining_bytes =
                                remaining_bytes.saturating_sub(section.text.len() + 2);
                        }
                        blocks.push(section.text.trim_end().to_string());
                    }
                }
                Err(ToolError::Execution(msg)) if !single => {
                    let err_block = format_section_header(&format!("path={label} | error={msg}"));
                    remaining_bytes = remaining_bytes.saturating_sub(err_block.len() + 2);
                    blocks.push(err_block);
                }
                Err(e) => return Err(e),
            }
        }

        let sections = blocks.len();
        let mut out = if single {
            blocks.into_iter().next().unwrap_or_default()
        } else {
            let mut joined = blocks.join("\n\n");
            joined.push('\n');
            joined
        };
        if !single && truncated && sections < args.items.len() {
            let footer = format_truncation_footer(&[
                ("shown", sections.to_string()),
                ("total", args.items.len().to_string()),
                ("reason", "budget".to_string()),
            ]);
            let _ = writeln!(out, "\n{footer}");
        }
        let badge_text = single_badge.unwrap_or_else(|| {
            let sec_word = if sections == 1 { "section" } else { "sections" };
            format!("{sections} {sec_word} · {lines_emitted} lines")
        });
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("read")
            },
        ))
    }

    fn inspect_related(
        &self,
        repo_sel: Option<&str>,
        path: &str,
        max_results: usize,
    ) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(repo_sel)?;
        let target = resolve_public_repo_path(repo, path)?;
        if !target.is_file() {
            return Err(ToolError::Execution(format!(
                "File does not exist: {}",
                repo.relative_display(&target)
            )));
        }
        let rel = repo.relative_display(&target);
        let max_results = max_results.clamp(1, 50);

        let content = read_bounded_file(repo, &target).unwrap_or_default();
        let outbound = find_outbound_references(repo, &target, &content);
        let inbound = find_inbound_references(repo, &target, &rel, max_results);
        let cochanged = find_git_cochanged(repo, &rel, max_results);

        let mut out = format!("path={rel}\n");

        let _ = writeln!(out, "\n{}", format_section_header("imports"));
        if outbound.is_empty() {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        } else {
            for p in outbound.iter().take(max_results) {
                let _ = writeln!(out, "{p}");
            }
        }

        let _ = writeln!(out, "\n{}", format_section_header("references"));
        if inbound.is_empty() {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        } else {
            for (p, cnt) in inbound.iter().take(max_results) {
                let _ = writeln!(out, "{p} ({cnt})");
            }
        }

        let _ = writeln!(out, "\n{}", format_section_header("cochanged"));
        if cochanged.is_empty() {
            let _ = writeln!(out, "{EMPTY_OUTPUT}");
        } else {
            for (p, cnt) in cochanged.iter().take(max_results) {
                let _ = writeln!(out, "{p} ({cnt})");
            }
        }

        Ok(out)
    }
}

fn try_record_public_ref(
    repo: &RepoContext,
    cand: &Path,
    seen: &mut HashSet<String>,
    found: &mut Vec<String>,
) {
    if cand.is_file()
        && let Ok(canon) = std::fs::canonicalize(cand)
        && canon.starts_with(&repo.root)
        && !repo.is_forbidden_repo_path(&canon)
    {
        let r = repo.relative_display(&canon);
        if seen.insert(r.clone()) {
            found.push(r);
        }
    }
}

fn find_outbound_references(repo: &RepoContext, target: &Path, content: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let parent = target.parent().unwrap_or(&repo.root);

    static QUOTE_RE: LazyLock<Regex> =
        LazyLock::new(|| constant_re(r#"["'](\.\.?/[^"'\s]+|[^"'\s]+\.[A-Za-z0-9]{1,5})["']"#));
    static RUST_MOD_RE: LazyLock<Regex> =
        LazyLock::new(|| constant_re(r"^\s*(?:pub\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"));
    static PY_REL_RE: LazyLock<Regex> =
        LazyLock::new(|| constant_re(r"^\s*from\s+(\.+[A-Za-z0-9_.]*)\s+import"));

    for line in content.lines().take(300) {
        if let Some(caps) = RUST_MOD_RE.captures(line) {
            let m = &caps[1];
            for cand in [
                parent.join(format!("{m}.rs")),
                parent.join(m).join("mod.rs"),
            ] {
                try_record_public_ref(repo, &cand, &mut seen, &mut found);
            }
        }
        if let Some(caps) = PY_REL_RE.captures(line) {
            let mod_spec = &caps[1];
            let dots = mod_spec.chars().take_while(|&c| c == '.').count();
            let rest = mod_spec.trim_start_matches('.');
            let mut base = parent.to_path_buf();
            let mut escaped = false;
            for _ in 1..dots {
                if base == repo.root {
                    escaped = true;
                    break;
                }
                match base.parent() {
                    Some(p) if p.starts_with(&repo.root) => base = p.to_path_buf(),
                    _ => {
                        escaped = true;
                        break;
                    }
                }
            }
            if !escaped && !rest.is_empty() {
                let rel_mod = rest.replace('.', "/");
                for cand in [
                    base.join(format!("{rel_mod}.py")),
                    base.join(&rel_mod).join("__init__.py"),
                ] {
                    try_record_public_ref(repo, &cand, &mut seen, &mut found);
                }
            }
        }
        for caps in QUOTE_RE.captures_iter(line) {
            let spec = &caps[1];
            for base in [parent, &repo.root] {
                for cand in resolve_candidate_variants(base, spec) {
                    try_record_public_ref(repo, &cand, &mut seen, &mut found);
                }
            }
        }
    }
    found
}

fn resolve_candidate_variants(base: &Path, spec: &str) -> Vec<PathBuf> {
    let direct = base.join(spec);
    let mut variants = vec![direct.clone()];
    if direct.extension().is_none() {
        for ext in ["rs", "ts", "tsx", "js", "jsx", "py", "go", "h", "hpp"] {
            variants.push(base.join(format!("{spec}.{ext}")));
        }
        variants.push(direct.join("index.ts"));
        variants.push(direct.join("index.js"));
        variants.push(direct.join("mod.rs"));
    }
    variants
}

fn find_inbound_references(
    repo: &RepoContext,
    target: &Path,
    target_rel: &str,
    max_results: usize,
) -> Vec<(String, usize)> {
    let Some(stem) = target.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    if stem.len() < 2 || matches!(stem, "mod" | "index" | "__init__" | "lib" | "main") {
        let parent_name = target
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if parent_name.len() < 2 {
            return Vec::new();
        }
        return grep_file_hits(repo, parent_name, target_rel, max_results);
    }
    grep_file_hits(repo, stem, target_rel, max_results)
}

fn grep_file_hits(
    repo: &RepoContext,
    token: &str,
    exclude_rel: &str,
    max_results: usize,
) -> Vec<(String, usize)> {
    let pattern = format!(r"\b{}\b", regex::escape(token));
    let Ok(matcher) = RegexMatcherBuilder::new().build(&pattern) else {
        return Vec::new();
    };
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .build();

    const MAX_GREP_SCAN_FILES: usize = 1_000;
    const MAX_GREP_SCAN_BYTES: usize = 32 * 1024 * 1024;
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut scanned_files = 0usize;
    let mut scanned_bytes = 0usize;
    for entry in WalkBuilder::new(&repo.root)
        .hidden(false)
        .filter_entry(|e| !crate::repo::is_forbidden_component(e.file_name()))
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if scanned_files >= MAX_GREP_SCAN_FILES || scanned_bytes >= MAX_GREP_SCAN_BYTES {
            break;
        }
        let rel = repo.relative_display(entry.path());
        if rel == exclude_rel {
            continue;
        }
        let Ok(file) = repo.open_public_file(entry.path(), None) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if meta.len() > MAX_READ_FILE_BYTES {
            continue;
        }
        scanned_files += 1;
        scanned_bytes = scanned_bytes.saturating_add(meta.len() as usize);
        let mut sink = CountSink(0);
        if searcher.search_reader(&matcher, file, &mut sink).is_ok() && sink.0 > 0 {
            counts.push((rel, sink.0));
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts.truncate(max_results);
    counts
}

fn find_git_cochanged(
    repo: &RepoContext,
    target_rel: &str,
    max_results: usize,
) -> Vec<(String, usize)> {
    if !repo.is_git {
        return Vec::new();
    }
    let Ok(raw) = repo.run_git(&[
        "log",
        "-n",
        "50",
        "--name-only",
        "--pretty=format:--COMMIT--",
        "--",
        target_rel,
    ]) else {
        return Vec::new();
    };
    let mut co_counts: HashMap<String, usize> = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "--COMMIT--" || trimmed == target_rel {
            continue;
        }
        *co_counts.entry(trimmed.to_string()).or_insert(0) += 1;
    }
    let mut ranked: Vec<(String, usize)> = co_counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(max_results);
    ranked
}

struct CountSink(usize);

impl Sink for CountSink {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.0 += 1;
        Ok(true)
    }
}

struct MatchCollector {
    files_only: bool,
    global_limit: usize,
    per_file_cap: Option<usize>,
    skip_remaining: usize,
    skipped: usize,
    match_count: usize,
    hit_global_cap: bool,
    hit_byte_cap: bool,
    last_match_kept: bool,
    pending_break: bool,
    pending_before: Vec<String>,
    byte_budget: usize,
    bytes_used: usize,
    must_fit_one: bool,
    lines: Vec<String>,
    display_hits: Vec<(u64, String)>,
}

impl Sink for MatchCollector {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.files_only {
            if self.match_count >= self.global_limit {
                return Ok(false);
            }
            self.match_count += 1;
            return Ok(true);
        }
        if self
            .per_file_cap
            .is_some_and(|cap| self.skipped.saturating_add(self.match_count) >= cap)
        {
            self.pending_before.clear();
            self.last_match_kept = false;
            return Ok(false);
        }
        if self.skip_remaining > 0 {
            self.skip_remaining -= 1;
            self.skipped += 1;
            self.pending_before.clear();
            self.last_match_kept = false;
            return Ok(true);
        }
        if self.match_count >= self.global_limit {
            self.pending_before.clear();
            self.last_match_kept = false;
            self.hit_global_cap = true;
            return Ok(false);
        }
        let line_no = mat.line_number().unwrap_or(0);
        let raw = String::from_utf8_lossy(mat.bytes());
        let text = raw.trim_end_matches(&['\r', '\n'][..]);
        let bounded = truncate_long_line(text, 400);
        let match_line = format!("{line_no}:{bounded}");

        let need_break = self.pending_break && !self.lines.is_empty();
        let mut cost = 0usize;
        let mut has_prior = !self.lines.is_empty();
        if need_break {
            cost = cost.saturating_add(usize::from(has_prior) + 2);
            has_prior = true;
        }
        for ctx in &self.pending_before {
            cost = cost.saturating_add(usize::from(has_prior) + ctx.len());
            has_prior = true;
        }
        cost = cost.saturating_add(usize::from(has_prior) + match_line.len());

        if self.bytes_used.saturating_add(cost) > self.byte_budget {
            if self.must_fit_one && self.match_count == 0 {
                self.pending_before.clear();
                self.pending_break = false;
                let single_cost = usize::from(!self.lines.is_empty()) + match_line.len();
                self.bytes_used = self.bytes_used.saturating_add(single_cost);
                self.lines.push(match_line);
                self.match_count += 1;
                self.last_match_kept = true;
                if self.display_hits.len() < MAX_DISPLAY_ROWS {
                    self.display_hits
                        .push((line_no, sanitize_single_line(bounded.trim())));
                }
                return Ok(true);
            }
            self.pending_before.clear();
            self.last_match_kept = false;
            self.hit_byte_cap = true;
            return Ok(false);
        }

        if need_break {
            self.lines.push("--".to_string());
        }
        self.pending_break = false;
        self.lines.append(&mut self.pending_before);
        self.lines.push(match_line);
        self.bytes_used = self.bytes_used.saturating_add(cost);
        self.match_count += 1;
        self.last_match_kept = true;
        if self.display_hits.len() < MAX_DISPLAY_ROWS {
            self.display_hits
                .push((line_no, sanitize_single_line(bounded.trim())));
        }
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        if self.files_only {
            return Ok(true);
        }
        let line_no = context.line_number().unwrap_or(0);
        let raw = String::from_utf8_lossy(context.bytes());
        let text = raw.trim_end_matches(&['\r', '\n'][..]);
        let bounded = truncate_long_line(text, 400);
        let line = format!("{line_no}-{bounded}");
        match context.kind() {
            SinkContextKind::Before => {
                if self.skip_remaining == 0
                    && self.match_count < self.global_limit
                    && self
                        .per_file_cap
                        .is_none_or(|cap| self.skipped.saturating_add(self.match_count) < cap)
                {
                    self.pending_before.push(line);
                }
            }
            SinkContextKind::After | SinkContextKind::Other => {
                if self.last_match_kept {
                    let cost = usize::from(!self.lines.is_empty()) + line.len();
                    if self.bytes_used.saturating_add(cost) <= self.byte_budget {
                        self.bytes_used = self.bytes_used.saturating_add(cost);
                        self.lines.push(line);
                    }
                }
            }
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        self.pending_before.clear();
        if !self.files_only && !self.lines.is_empty() {
            self.pending_break = true;
        }
        Ok(true)
    }
}

#[derive(Debug, Clone, Copy)]
struct SymbolFilter<'a> {
    query: Option<&'a str>,
    kind: Option<&'a str>,
}

impl SymbolFilter<'_> {
    fn is_empty(self) -> bool {
        self.query.is_none() && self.kind.is_none()
    }

    fn matches(self, sym: &SymbolInfo) -> bool {
        let q_ok = self
            .query
            .is_none_or(|q| sym.name.to_lowercase().contains(q));
        let k_ok = self.kind.is_none_or(|k| sym.kind.eq_ignore_ascii_case(k));
        q_ok && k_ok
    }
}

fn symbols_match_filter(syms: &[SymbolInfo], filter: SymbolFilter<'_>) -> bool {
    syms.iter()
        .any(|s| filter.matches(s) || symbols_match_filter(&s.children, filter))
}

fn contains_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let needle_bytes = needle_lower.as_bytes();
        return haystack
            .as_bytes()
            .windows(needle_bytes.len())
            .any(|w| w.eq_ignore_ascii_case(needle_bytes));
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn format_symbols_output(
    files: &[(String, Vec<SymbolInfo>)],
    filter: SymbolFilter<'_>,
    max_depth: usize,
    truncated_at: Option<(usize, &'static str)>,
) -> String {
    if files.is_empty() || files.iter().all(|(_, syms)| syms.is_empty()) {
        return EMPTY_OUTPUT.to_string();
    }
    let mut out = String::new();
    for (file, syms) in files {
        let mut file_buf = String::new();
        format_symbol_list(syms, filter, 0, max_depth, &mut file_buf);
        if !file_buf.is_empty() {
            let _ = writeln!(out, "{}", format_section_header(file));
            out.push_str(&file_buf);
        }
    }
    if out.is_empty() {
        return EMPTY_OUTPUT.to_string();
    }
    if let Some((limit, reason)) = truncated_at {
        let footer = format_truncation_footer(&[
            ("shown", limit.to_string()),
            ("reason", reason.to_string()),
        ]);
        let _ = writeln!(out, "{footer}");
    }
    const MAX_SYMBOL_OUTPUT_LINES: usize = 800;
    truncate_output_lines(out, MAX_SYMBOL_OUTPUT_LINES)
}

fn format_symbol_list(
    syms: &[SymbolInfo],
    filter: SymbolFilter<'_>,
    depth: usize,
    max_depth: usize,
    out: &mut String,
) {
    if depth >= max_depth {
        return;
    }
    let indent = "  ".repeat(depth);
    for sym in syms {
        let self_matches = filter.matches(sym);
        let child_matches = !filter.is_empty() && symbols_match_filter(&sym.children, filter);
        if !self_matches && !child_matches {
            continue;
        }
        let _ = writeln!(
            out,
            "{indent}[{kind}] {name} (L{start}-L{end}): {sig}",
            kind = sym.kind,
            name = sym.name,
            start = sym.start_line,
            end = sym.end_line,
            sig = sym.signature
        );
        if !sym.children.is_empty() {
            format_symbol_list(&sym.children, filter, depth + 1, max_depth, out);
        }
    }
}

struct ReadSectionParams<'a> {
    rev: Option<&'a str>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    symbol: Option<&'a str>,
    context_lines: usize,
    max_lines: usize,
    max_bytes: usize,
    explicit_continuation_hint: bool,
    multi_header: bool,
}

struct ReadSectionResult {
    text: String,
    start_line: usize,
    end_line: usize,
    last_emitted: usize,
    total_lines: usize,
    empty_file: bool,
    byte_capped: bool,
}

impl ReadSectionResult {
    fn lines_emitted(&self) -> usize {
        if self.empty_file || self.last_emitted < self.start_line {
            0
        } else {
            self.last_emitted - self.start_line + 1
        }
    }
}

struct BatchReadCacheEntry {
    content: String,
    symbols: Option<Vec<SymbolInfo>>,
}

type BatchReadCache = HashMap<(PathBuf, Option<String>), BatchReadCacheEntry>;

fn load_read_content(
    repo: &RepoContext,
    target: &Path,
    rel_path: &str,
    display_label: &str,
    rev: Option<&str>,
) -> Result<String, ToolError> {
    if let Some(rev) = rev {
        RepoContext::validate_git_rev(rev).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if rev.contains(':') {
            return Err(ToolError::InvalidArgs(
                "Invalid git revision: ':' object syntax is not allowed".to_string(),
            ));
        }
        let spec = format!("{rev}:{rel_path}");
        let obj_type = repo
            .run_git(&["cat-file", "-t", &spec])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let obj_type = obj_type.trim();
        if obj_type != "blob" {
            return Err(ToolError::Execution(format!(
                "Git object '{display_label}' at '{rev}' is a {obj_type}, not a file (blob)"
            )));
        }
        let obj_size_str = repo
            .run_git(&["cat-file", "-s", &spec])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        if let Ok(obj_size) = obj_size_str.trim().parse::<u64>()
            && obj_size > MAX_READ_FILE_BYTES
        {
            return Err(ToolError::Execution(format!(
                "File '{display_label}' ({obj_size} bytes) exceeds maximum read limit of {MAX_READ_FILE_BYTES} bytes"
            )));
        }
        let raw = repo
            .run_git(&["show", "--no-ext-diff", "--no-textconv", &spec])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        if raw.len() as u64 > MAX_READ_FILE_BYTES {
            return Err(ToolError::Execution(format!(
                "File '{display_label}' ({} bytes) exceeds maximum read limit of {MAX_READ_FILE_BYTES} bytes",
                raw.len()
            )));
        }
        Ok(raw)
    } else {
        read_bounded_file(repo, target)
    }
}

fn read_context_section(
    repo: &RepoContext,
    target: &Path,
    rel_path: &str,
    display_label: &str,
    params: &ReadSectionParams<'_>,
    cache: Option<&mut BatchReadCache>,
) -> Result<ReadSectionResult, ToolError> {
    let mut local_entry: Option<BatchReadCacheEntry> = None;
    let entry: &mut BatchReadCacheEntry = if let Some(map) = cache {
        let key = (target.to_path_buf(), params.rev.map(str::to_string));
        match map.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                let content = load_read_content(repo, target, rel_path, display_label, params.rev)?;
                vac.insert(BatchReadCacheEntry {
                    content,
                    symbols: None,
                })
            }
        }
    } else {
        let content = load_read_content(repo, target, rel_path, display_label, params.rev)?;
        local_entry.insert(BatchReadCacheEntry {
            content,
            symbols: None,
        })
    };
    let lines: Vec<&str> = entry.content.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        let hdr = format!("path={display_label} | lines=0 (empty)");
        let text = if params.multi_header {
            format_section_header(&hdr)
        } else {
            hdr
        };
        return Ok(ReadSectionResult {
            text,
            start_line: 0,
            end_line: 0,
            last_emitted: 0,
            total_lines: 0,
            empty_file: true,
            byte_capped: false,
        });
    }

    let max_lines = params.max_lines.max(1);
    let ctx = params.context_lines;
    let (start_1, end_1, note) =
        if let Some(sym_name) = params.symbol.map(str::trim).filter(|s| !s.is_empty()) {
            let syms = entry
                .symbols
                .get_or_insert_with(|| extract_file_symbols(target, &entry.content));
            let matches = find_symbols_in_extracted(syms, sym_name);
            let Some((_, sym)) = matches.first() else {
                return Err(ToolError::Execution(format!(
                    "Symbol '{sym_name}' not found in {display_label}"
                )));
            };
            let s = sym.start_line.saturating_sub(ctx).max(1);
            let e = (sym.end_line + ctx).min(total_lines);
            let clamped_e = e.min(s + max_lines - 1);
            let mut note = format!(
                "lines={s}-{clamped_e}/{total_lines} | symbol={} ({} {}-{})",
                sym.name, sym.kind, sym.start_line, sym.end_line
            );
            if matches.len() > 1 {
                let extras: Vec<String> = matches
                    .iter()
                    .skip(1)
                    .take(5)
                    .map(|(q, m)| format!("{q} (L{}-L{})", m.start_line, m.end_line))
                    .collect();
                let more = matches.len().saturating_sub(6);
                let suffix = if more > 0 {
                    format!(", +{more} more")
                } else {
                    String::new()
                };
                let _ = write!(note, " | also={}{suffix}", extras.join(", "));
            }
            (s, clamped_e, note)
        } else {
            let s = params.start_line.unwrap_or(1).max(1).min(total_lines);
            let raw_end = params.end_line.unwrap_or(s + max_lines - 1).max(s);
            let e = raw_end.min(total_lines).min(s + max_lines - 1);
            (s, e, format!("lines={s}-{e}/{total_lines}"))
        };

    let mut out = String::new();
    let meta = format!("path={display_label} | {note}");
    if params.multi_header {
        let _ = writeln!(out, "{}", format_section_header(&meta));
    } else {
        let _ = writeln!(out, "{meta}");
    }
    let mut last_emitted = start_1.saturating_sub(1);
    let mut byte_capped = false;
    for (idx, text) in lines.iter().enumerate().take(end_1).skip(start_1 - 1) {
        let line_no = idx + 1;
        let trimmed = truncate_long_line(text, MAX_OUTPUT_LINE_CHARS);
        let formatted = format!("{line_no}|{trimmed}\n");
        if last_emitted >= start_1 && out.len() + formatted.len() > params.max_bytes {
            byte_capped = true;
            break;
        }
        out.push_str(&formatted);
        last_emitted = line_no;
    }
    if byte_capped {
        let shown = last_emitted.saturating_sub(start_1) + 1;
        let footer = format_truncation_footer(&[
            ("shown", shown.to_string()),
            ("total", total_lines.to_string()),
            ("reason", "bytes".to_string()),
            ("next_start_line", (last_emitted + 1).to_string()),
        ]);
        let _ = writeln!(out, "{footer}");
    } else if params.explicit_continuation_hint
        && end_1 < total_lines
        && params.symbol.is_none()
        && params.end_line.is_none()
    {
        let shown = end_1.saturating_sub(start_1) + 1;
        let footer = format_truncation_footer(&[
            ("shown", shown.to_string()),
            ("total", total_lines.to_string()),
            ("reason", "lines".to_string()),
            ("next_start_line", (end_1 + 1).to_string()),
        ]);
        let _ = writeln!(out, "{footer}");
    }
    Ok(ReadSectionResult {
        text: out,
        start_line: start_1,
        end_line: end_1,
        last_emitted,
        total_lines,
        empty_file: false,
        byte_capped,
    })
}

fn read_bounded_file(repo: &RepoContext, path: &Path) -> Result<String, ToolError> {
    repo.read_public_file_bounded(path, MAX_READ_FILE_BYTES)
        .map_err(|e| ToolError::Execution(e.to_string()))
}

pub(super) fn build_tree(
    repo: &RepoContext,
    base: &Path,
    max_depth: usize,
    glob: Option<&str>,
    max_entries: usize,
) -> Result<String, ToolError> {
    let mut builder = WalkBuilder::new(base);
    builder
        .max_depth(Some(max_depth))
        .hidden(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| !crate::repo::is_forbidden_component(e.file_name()));

    if let Some(g) = glob {
        let mut ov = OverrideBuilder::new(base);
        ov.add(g)
            .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob '{g}': {e}")))?;
        let built = ov
            .build()
            .map_err(|e| ToolError::InvalidArgs(format!("Invalid glob '{g}': {e}")))?;
        builder.overrides(built);
    }

    let mut lines = Vec::new();
    let mut truncated = false;
    for entry in builder.build().flatten() {
        if entry.depth() == 0 {
            continue;
        }
        if lines.len() >= max_entries {
            truncated = true;
            break;
        }
        let rel = repo.relative_display(entry.path());
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        if is_dir {
            lines.push(format!("{rel}/"));
        } else {
            lines.push(rel);
        }
    }

    if lines.is_empty() {
        return Ok(format!("{EMPTY_OUTPUT}\n"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    if truncated {
        let footer = format_truncation_footer(&[
            ("shown", max_entries.to_string()),
            ("reason", "entries".to_string()),
        ]);
        let _ = writeln!(out, "{footer}");
    }
    Ok(out)
}
