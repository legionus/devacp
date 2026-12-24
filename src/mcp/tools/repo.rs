// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only repository navigation, search, symbol extraction, and cross-reference tools.

use super::*;
use crate::mcp::constant_re;
use crate::mcp::symbols::{
    SymbolInfo, extract_file_symbols, find_symbols_in_file, is_supported_symbol_file,
};
use crate::tool_display::{
    DisplayTone, MAX_DISPLAY_ROWS, ToolBadge, ToolDisplay, ToolDisplayBody, ToolDisplaySpan,
};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct RepoRefsListArgs {}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct RepoOverviewArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoTreeArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Subdirectory relative to repository root (defaults to repository root).
    #[serde(default)]
    pub path: Option<String>,
    /// Maximum directory traversal depth (default: 3).
    #[serde(default = "default_tree_depth")]
    pub max_depth: usize,
    /// Optional glob filter (e.g. "*.rs", "src/**").
    #[serde(default)]
    pub glob: Option<String>,
    /// Maximum number of entries to return (default: 200).
    #[serde(default = "default_tree_entries")]
    pub max_entries: usize,
}

fn default_tree_depth() -> usize {
    3
}
fn default_tree_entries() -> usize {
    200
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoSearchArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// Search pattern (literal text by default, or regex when is_regex=true).
    pub query: String,
    /// Treat query as a regular expression (default: false).
    #[serde(default)]
    pub is_regex: bool,
    /// Case-sensitive matching (default: false).
    #[serde(default)]
    pub case_sensitive: bool,
    /// Match whole words only (default: false).
    #[serde(default)]
    pub whole_word: bool,
    /// Subdirectory or file relative to repository root.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional glob filter (e.g. "*.rs", "src/**").
    #[serde(default)]
    pub glob: Option<String>,
    /// Optional glob pattern to exclude (e.g. "*.lock", "tests/**").
    #[serde(default)]
    pub exclude_glob: Option<String>,
    /// Number of context lines around each match (default: 2).
    #[serde(default = "default_context_lines")]
    pub context_lines: usize,
    /// Maximum number of matching lines to return (or files when files_only=true; default: 50).
    #[serde(default = "default_max_matches")]
    pub max_matches: usize,
    /// Optional limit on matching lines collected per file in content mode (1..=500).
    #[serde(default)]
    pub max_per_file: Option<usize>,
    /// Number of matching lines (or files when files_only=true) to skip for pagination (default: 0).
    #[serde(default)]
    pub offset: usize,
    /// Only return matching file paths instead of matching lines (default: false).
    #[serde(default)]
    pub files_only: bool,
}

fn default_context_lines() -> usize {
    2
}
fn default_max_matches() -> usize {
    50
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoSymbolsArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// File or directory path relative to repository root.
    pub path: String,
    /// Optional case-insensitive filter for symbol names.
    #[serde(default)]
    pub query: Option<String>,
    /// Optional glob filter when `path` is a directory (e.g. "*.rs", "*.h").
    #[serde(default)]
    pub glob: Option<String>,
    /// Optional case-insensitive symbol kind filter (e.g. "fn", "struct", "union", "typedef", "decl", "macro").
    #[serde(default)]
    pub kind: Option<String>,
    /// Maximum symbol nesting depth to print (default: 2).
    #[serde(default = "default_symbol_depth")]
    pub max_depth: usize,
    /// Maximum number of files to scan when `path` is a directory (default: 25, max: 100).
    #[serde(default = "default_symbol_max_files")]
    pub max_files: usize,
}

fn default_symbol_depth() -> usize {
    2
}

fn default_symbol_max_files() -> usize {
    25
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoReadContextArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// File path relative to repository root.
    pub path: String,
    /// Optional git revision to read the file at (e.g. "HEAD", "HEAD~1", branch or commit hash; default: working tree).
    #[serde(default)]
    pub rev: Option<String>,
    /// 1-based start line (optional; ignored if symbol is specified).
    #[serde(default)]
    pub start_line: Option<usize>,
    /// 1-based inclusive end line (optional).
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Symbol name (or Parent::child) to locate and read with context.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Extra context lines before/after symbol or range (default: 5).
    #[serde(default = "default_read_context")]
    pub context_lines: usize,
    /// Maximum lines to return (default: 250).
    #[serde(default = "default_max_read_lines")]
    pub max_lines: usize,
}

fn default_read_context() -> usize {
    5
}
fn default_max_read_lines() -> usize {
    250
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoReadBatchItem {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// File path relative to repository root.
    pub path: String,
    /// Optional git revision to read the file at (e.g. "HEAD", "HEAD~1", branch or commit hash; default: working tree).
    #[serde(default)]
    pub rev: Option<String>,
    /// 1-based start line (optional; ignored if symbol is specified).
    #[serde(default)]
    pub start_line: Option<usize>,
    /// 1-based inclusive end line (optional).
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Symbol name (or Parent::child) to locate and read with context.
    #[serde(default)]
    pub symbol: Option<String>,
    /// Extra context lines before/after symbol or range (default: 5).
    #[serde(default = "default_read_context")]
    pub context_lines: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct RepoReadBatchArgs {
    /// List of targeted file ranges or symbols to read in a single call (1..=20 items).
    pub items: Vec<RepoReadBatchItem>,
    /// Maximum total lines returned across all items combined (default: 400, max: 800).
    #[serde(default = "default_batch_total_lines")]
    pub max_total_lines: usize,
}

fn default_batch_total_lines() -> usize {
    400
}

#[derive(Debug, Deserialize, JsonSchema)]

pub(crate) struct RepoRelatedFilesArgs {
    /// Optional reference repository name from repo_refs_list (defaults to primary repository; read-only).
    #[serde(default)]
    pub repo: Option<String>,
    /// File path relative to repository root.
    pub path: String,
    /// Maximum related files to return (default: 15).
    #[serde(default = "default_related_limit")]
    pub max_results: usize,
}

fn default_related_limit() -> usize {
    15
}

impl ToolRegistry {
    pub(super) fn repo_refs_list(&self, _args: RepoRefsListArgs) -> Result<String, ToolError> {
        if self.refs.is_empty() {
            return Ok("(no reference repositories attached)".to_string());
        }
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Reference repositories ({}; read-only — pass `repo: \"<name>\"` to repo_* tools):",
            self.refs.len()
        );
        for (_, entry) in self.refs.iter() {
            let ctx = entry.context();
            let git_summary = if ctx.is_git {
                format!(
                    "git branch={} HEAD={}",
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
            let _ = writeln!(
                out,
                "  - {} [ro={} | {} | env_mount={}]{}",
                entry.name,
                entry.is_read_only(),
                git_summary,
                if entry.mount_in_sandbox {
                    format!("/refs/{}", entry.name)
                } else {
                    "no".to_string()
                },
                desc
            );
        }
        Ok(out)
    }

    pub(super) fn repo_overview(&self, args: RepoOverviewArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let mut out = String::new();
        let _ = writeln!(out, "Repository: {}", repo.root.display());
        let _ = writeln!(out, "Git repo: {}", repo.is_git);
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
            let _ = writeln!(
                out,
                "Branch: {branch} | HEAD: {head} | Dirty entries: {dirty_count}"
            );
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

        for entry in WalkBuilder::new(&repo.root)
            .hidden(false)
            .filter_entry(|e| e.file_name() != ".git")
            .build()
            .flatten()
        {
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

        let _ = writeln!(out, "Indexed files: {total_files}");
        if !sorted_exts.is_empty() {
            let top_exts: Vec<String> = sorted_exts
                .into_iter()
                .take(10)
                .map(|(ext, cnt)| format!("{ext}: {cnt}"))
                .collect();
            let _ = writeln!(out, "Top extensions: {}", top_exts.join(", "));
        }
        manifests.sort();
        if !manifests.is_empty() {
            let _ = writeln!(out, "Key files: {}", manifests.join(", "));
        }

        let _ = writeln!(out, "\nTop-level structure (depth <= 2):");
        let tree = build_tree(repo, &repo.root, 2, None, 80)?;
        out.push_str(&tree);
        Ok(out)
    }

    pub(super) fn repo_tree(&self, args: RepoTreeArgs) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let base = match args.path.as_deref() {
            Some(p) => resolve_public_repo_path(repo, p)?,
            None => repo.root.clone(),
        };
        if !base.exists() {
            return Err(ToolError::Execution(format!(
                "Path does not exist: {}",
                repo.relative_display(&base)
            )));
        }
        let max_depth = args.max_depth.clamp(1, 16);
        let max_entries = args.max_entries.clamp(1, 1000);
        build_tree(repo, &base, max_depth, args.glob.as_deref(), max_entries)
    }

    pub(super) fn repo_search(&self, args: RepoSearchArgs) -> Result<ToolExecOutput, ToolError> {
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
            .filter_entry(|e| e.file_name() != ".git");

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
            if args.files_only {
                if matched_files.len() >= max_matches {
                    truncated = true;
                    break;
                }
            } else if total_matches >= max_matches {
                truncated = true;
                break;
            }
            let rel = repo.relative_display(entry.path());
            let (file_limit, file_skip) = if args.files_only {
                (MAX_FILES_ONLY_PER_FILE_COUNT, 0)
            } else {
                let remaining = max_matches - total_matches;
                let skip_rem = args.offset.saturating_sub(skipped_matches);
                let lim = max_per_file.map_or(remaining, |mpf| mpf.min(remaining));
                (lim, skip_rem)
            };
            let mut collector = MatchCollector {
                files_only: args.files_only,
                limit: file_limit,
                skip_remaining: file_skip,
                skipped: 0,
                match_count: 0,
                hit_file_cap: false,
                lines: Vec::new(),
                display_hits: Vec::new(),
            };
            if let Err(err) = searcher.search_path(&matcher, entry.path(), &mut collector) {
                tracing::debug!("Skipping {}: {}", rel, err);
                continue;
            }
            if args.files_only {
                if collector.match_count > 0 {
                    if skipped_files < args.offset {
                        skipped_files += 1;
                        continue;
                    }
                    total_matches += collector.match_count;
                    matched_files.push((rel, collector.match_count));
                }
                continue;
            }
            skipped_matches += collector.skipped;
            if collector.match_count > 0 {
                let block = format!("=== {rel} ===\n{}", collector.lines.join("\n"));
                let block_cost = block.len() + 2;
                if !output_blocks.is_empty() && output_bytes + block_cost > MAX_TOOL_OUTPUT_BYTES {
                    truncated = true;
                    truncated_by_bytes = true;
                    break;
                }
                output_bytes += block_cost;
                total_matches += collector.match_count;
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
        }

        if total_matches == 0 {
            return Ok(ToolExecOutput::simple(
                format!("No matches for '{}'.", args.query),
                ToolDisplay {
                    badge: Some(ToolBadge::new("no hits", DisplayTone::Warning)),
                    ..ToolDisplay::minimal("repo_search")
                },
            ));
        }

        let mut out = String::new();
        if args.files_only {
            let _ = writeln!(
                out,
                "Matching files ({} files, {} matches):",
                matched_files.len(),
                total_matches
            );
            for (file, count) in &matched_files {
                let _ = writeln!(out, "  {file} ({count})");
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
                "Found {total_matches} matches across {} files:",
                matched_files.len()
            );
            out.push_str(&output_blocks.join("\n\n"));
            out.push('\n');
        }

        if truncated {
            if truncated_by_bytes {
                let _ = writeln!(
                    out,
                    "\n... truncated at byte limit ({MAX_TOOL_OUTPUT_BYTES} B; narrow with path, glob, exclude_glob, or max_per_file, or paginate with offset)"
                );
            } else if args.files_only {
                let _ = writeln!(
                    out,
                    "\n... truncated at {max_matches} files (narrow with path, glob, or exclude_glob, or paginate with offset)"
                );
            } else {
                let _ = writeln!(
                    out,
                    "\n... truncated at {max_matches} matches (narrow with path, glob, exclude_glob, or max_per_file, or paginate with offset)"
                );
            }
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
                tool: "repo_search".to_string(),
                summary: None,
                stats: None,
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                body,
            },
        ))
    }

    pub(super) fn repo_symbols(&self, args: RepoSymbolsArgs) -> Result<String, ToolError> {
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
            return Ok(format_symbols_output(
                &[(rel, syms)],
                filter,
                max_depth,
                None,
            ));
        }

        let mut walker = WalkBuilder::new(&target);
        walker
            .hidden(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(|e| e.file_name() != ".git");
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

        let mut results: Vec<(String, Vec<SymbolInfo>)> = Vec::new();
        let mut truncated = false;

        for entry in walker.build().flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            if !is_supported_symbol_file(entry.path()) {
                continue;
            }
            let Ok(content) = read_bounded_file(repo, entry.path()) else {
                continue;
            };
            let syms = extract_file_symbols(entry.path(), &content);
            if syms.is_empty() {
                continue;
            }
            if !filter.is_empty() && !symbols_match_filter(&syms, filter) {
                continue;
            }
            if results.len() >= max_files {
                truncated = true;
                break;
            }
            results.push((repo.relative_display(entry.path()), syms));
        }

        Ok(format_symbols_output(
            &results,
            filter,
            max_depth,
            truncated.then_some(max_files),
        ))
    }

    pub(super) fn repo_read_context(
        &self,
        args: RepoReadContextArgs,
    ) -> Result<ToolExecOutput, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let target = resolve_public_repo_path(repo, &args.path)?;
        let rel = repo.relative_display(&target);
        let rev_opt = args.rev.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let label = match rev_opt {
            Some(rev) => format!("{rel}@{rev}"),
            None => rel.clone(),
        };
        if rev_opt.is_none() && !target.is_file() {
            return Err(ToolError::Execution(format!("File does not exist: {rel}")));
        }
        let max_lines = args.max_lines.clamp(1, 500);
        let section = read_context_section(
            repo,
            &target,
            &rel,
            &label,
            &ReadSectionParams {
                rev: rev_opt,
                start_line: args.start_line,
                end_line: args.end_line,
                symbol: args.symbol.as_deref(),
                context_lines: args.context_lines.min(50),
                max_lines,
                max_bytes: MAX_TOOL_OUTPUT_BYTES,
                explicit_continuation_hint: true,
            },
        )?;
        let badge_text = if section.empty_file {
            "empty".to_string()
        } else if args.start_line == Some(section.start_line)
            && args.end_line == Some(section.end_line)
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
        };
        Ok(ToolExecOutput::simple(
            section.text,
            ToolDisplay {
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("repo_read_context")
            },
        ))
    }

    pub(super) fn repo_read_batch(
        &self,
        args: RepoReadBatchArgs,
    ) -> Result<ToolExecOutput, ToolError> {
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

        let max_total_lines = args.max_total_lines.clamp(1, 800);
        let mut remaining_lines = max_total_lines;
        let mut remaining_bytes = MAX_TOOL_OUTPUT_BYTES;
        let mut blocks: Vec<String> = Vec::new();
        let mut lines_emitted = 0usize;
        let mut truncated = false;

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
                let err_block = format!("=== {label} [ERROR: File does not exist] ===");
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
                    explicit_continuation_hint: false,
                },
            );
            match res {
                Ok(section) => {
                    let count = section.lines_emitted();
                    lines_emitted += count;
                    remaining_lines = remaining_lines.saturating_sub(count);
                    if section.byte_capped {
                        remaining_bytes = 0;
                        truncated = true;
                    } else {
                        remaining_bytes = remaining_bytes.saturating_sub(section.text.len() + 2);
                    }
                    blocks.push(format!("=== {} ===", section.text.trim_end()));
                }
                Err(ToolError::Execution(msg)) => {
                    let err_block = format!("=== {label} [ERROR: {msg}] ===");
                    remaining_bytes = remaining_bytes.saturating_sub(err_block.len() + 2);
                    blocks.push(err_block);
                }
                Err(e) => return Err(e),
            }
        }

        let sections = blocks.len();
        let mut out = blocks.join("\n\n");
        out.push('\n');
        if truncated && sections < args.items.len() {
            let _ = writeln!(
                out,
                "\n... batch truncated after {sections} of {} items (budget: {max_total_lines} lines / {MAX_TOOL_OUTPUT_BYTES} B)",
                args.items.len()
            );
        }
        let sec_word = if sections == 1 { "section" } else { "sections" };
        let badge_text = format!("{sections} {sec_word} · {lines_emitted} lines");
        Ok(ToolExecOutput::simple(
            out,
            ToolDisplay {
                badge: Some(ToolBadge::new(badge_text, DisplayTone::Muted)),
                ..ToolDisplay::minimal("repo_read_batch")
            },
        ))
    }

    pub(super) fn repo_related_files(
        &self,
        args: RepoRelatedFilesArgs,
    ) -> Result<String, ToolError> {
        let repo = self.resolve_read_repo(args.repo.as_deref())?;
        let target = resolve_public_repo_path(repo, &args.path)?;
        if !target.is_file() {
            return Err(ToolError::Execution(format!(
                "File does not exist: {}",
                repo.relative_display(&target)
            )));
        }
        let rel = repo.relative_display(&target);
        let max_results = args.max_results.clamp(1, 50);

        let content = read_bounded_file(repo, &target).unwrap_or_default();
        let outbound = find_outbound_references(repo, &target, &content);
        let inbound = find_inbound_references(repo, &target, &rel, max_results);
        let cochanged = find_git_cochanged(repo, &rel, max_results);

        let mut out = String::new();
        let _ = writeln!(out, "Related files for {rel}:");

        let _ = writeln!(out, "\nLocal imports / referenced files:");
        if outbound.is_empty() {
            let _ = writeln!(out, "  (none detected)");
        } else {
            for p in outbound.iter().take(max_results) {
                let _ = writeln!(out, "  {p}");
            }
        }

        let _ = writeln!(out, "\nReverse references (files mentioning this module):");
        if inbound.is_empty() {
            let _ = writeln!(out, "  (none detected)");
        } else {
            for (p, cnt) in inbound.iter().take(max_results) {
                let _ = writeln!(out, "  {p} ({cnt} hits)");
            }
        }

        let _ = writeln!(out, "\nGit co-changed files (recent history):");
        if cochanged.is_empty() {
            let _ = writeln!(out, "  (none detected)");
        } else {
            for (p, cnt) in cochanged.iter().take(max_results) {
                let _ = writeln!(out, "  {p} ({cnt} shared commits)");
            }
        }

        Ok(out)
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
                if cand.is_file() {
                    let r = repo.relative_display(&cand);
                    if seen.insert(r.clone()) {
                        found.push(r);
                    }
                }
            }
        }
        if let Some(caps) = PY_REL_RE.captures(line) {
            let mod_spec = &caps[1];
            let dots = mod_spec.chars().take_while(|&c| c == '.').count();
            let rest = mod_spec.trim_start_matches('.');
            let mut base = parent.to_path_buf();
            for _ in 1..dots {
                if let Some(p) = base.parent() {
                    base = p.to_path_buf();
                }
            }
            if !rest.is_empty() {
                let rel_mod = rest.replace('.', "/");
                for cand in [
                    base.join(format!("{rel_mod}.py")),
                    base.join(&rel_mod).join("__init__.py"),
                ] {
                    if cand.is_file() {
                        let r = repo.relative_display(&cand);
                        if seen.insert(r.clone()) {
                            found.push(r);
                        }
                    }
                }
            }
        }
        for caps in QUOTE_RE.captures_iter(line) {
            let spec = &caps[1];
            for base in [parent, &repo.root] {
                for cand in resolve_candidate_variants(base, spec) {
                    if cand.is_file()
                        && let Ok(canon) = std::fs::canonicalize(&cand)
                        && canon.starts_with(&repo.root)
                    {
                        let r = repo.relative_display(&canon);
                        if seen.insert(r.clone()) {
                            found.push(r);
                        }
                    }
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

    let mut counts: Vec<(String, usize)> = Vec::new();
    for entry in WalkBuilder::new(&repo.root)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build()
        .flatten()
    {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let rel = repo.relative_display(entry.path());
        if rel == exclude_rel {
            continue;
        }
        let mut sink = CountSink(0);
        if searcher
            .search_path(&matcher, entry.path(), &mut sink)
            .is_ok()
            && sink.0 > 0
        {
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
    limit: usize,
    skip_remaining: usize,
    skipped: usize,
    match_count: usize,
    hit_file_cap: bool,
    lines: Vec<String>,
    display_hits: Vec<(u64, String)>,
}

impl Sink for MatchCollector {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if !self.files_only && self.skip_remaining > 0 {
            self.skip_remaining -= 1;
            self.skipped += 1;
            return Ok(true);
        }
        self.match_count += 1;
        if !self.files_only {
            let line_no = mat.line_number().unwrap_or(0);
            let raw = String::from_utf8_lossy(mat.bytes());
            let text = raw.trim_end_matches(&['\r', '\n'][..]);
            let bounded = truncate_long_line(text, 400);
            self.lines.push(format!("{line_no:>5}: {bounded}"));
            if self.display_hits.len() < MAX_DISPLAY_ROWS {
                self.display_hits
                    .push((line_no, sanitize_single_line(bounded.trim())));
            }
        }
        if self.match_count >= self.limit {
            self.hit_file_cap = true;
            return Ok(false);
        }
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        if !self.files_only && self.skip_remaining == 0 && !self.hit_file_cap {
            let line_no = context.line_number().unwrap_or(0);
            let raw = String::from_utf8_lossy(context.bytes());
            let text = raw.trim_end_matches(&['\r', '\n'][..]);
            let bounded = truncate_long_line(text, 400);
            self.lines.push(format!("{line_no:>5}- {bounded}"));
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        if !self.files_only && !self.lines.is_empty() {
            self.lines.push("  --".to_string());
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

fn format_symbols_output(
    files: &[(String, Vec<SymbolInfo>)],
    filter: SymbolFilter<'_>,
    max_depth: usize,
    truncated_at: Option<usize>,
) -> String {
    if files.is_empty() || files.iter().all(|(_, syms)| syms.is_empty()) {
        return "(no symbols found)".to_string();
    }
    let mut out = String::new();
    for (file, syms) in files {
        let mut file_buf = String::new();
        format_symbol_list(syms, filter, 0, max_depth, &mut file_buf);
        if !file_buf.is_empty() {
            let _ = writeln!(out, "=== {file} ===");
            out.push_str(&file_buf);
        }
    }
    if out.is_empty() {
        return "(no symbols matched filter)".to_string();
    }
    if let Some(limit) = truncated_at {
        let _ = writeln!(
            out,
            "... truncated at {limit} files (narrow `path`, `glob`, `kind`, or `query`)"
        );
    }
    out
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

fn read_context_section(
    repo: &RepoContext,
    target: &Path,
    rel_path: &str,
    display_label: &str,
    params: &ReadSectionParams<'_>,
) -> Result<ReadSectionResult, ToolError> {
    let content = if let Some(rev) = params.rev {
        RepoContext::validate_git_rev(rev).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        if rev.contains(':') {
            return Err(ToolError::InvalidArgs(
                "Invalid git revision: ':' object syntax is not allowed".to_string(),
            ));
        }
        let spec = format!("{rev}:{rel_path}");
        let raw = repo
            .run_git(&["show", "--no-ext-diff", "--no-textconv", &spec])
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        if raw.len() as u64 > MAX_READ_FILE_BYTES {
            return Err(ToolError::Execution(format!(
                "File '{display_label}' ({} bytes) exceeds maximum read limit of {MAX_READ_FILE_BYTES} bytes",
                raw.len()
            )));
        }
        raw
    } else {
        read_bounded_file(repo, target)?
    };
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    if total_lines == 0 {
        return Ok(ReadSectionResult {
            text: format!("{display_label} (empty file, 0 lines)"),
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
            let matches = find_symbols_in_file(target, &content, sym_name);
            let Some((_, sym)) = matches.first() else {
                return Err(ToolError::Execution(format!(
                    "Symbol '{sym_name}' not found in {display_label}"
                )));
            };
            let s = sym.start_line.saturating_sub(ctx).max(1);
            let e = (sym.end_line + ctx).min(total_lines);
            let clamped_e = e.min(s + max_lines - 1);
            let mut note = format!(
                "symbol {} ({}, lines {}-{})",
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
                let _ = write!(note, " | also matched: {}{suffix}", extras.join(", "));
            }
            (s, clamped_e, note)
        } else {
            let s = params.start_line.unwrap_or(1).max(1).min(total_lines);
            let raw_end = params.end_line.unwrap_or(s + max_lines - 1).max(s);
            let e = raw_end.min(total_lines).min(s + max_lines - 1);
            (s, e, format!("lines {s}-{e}"))
        };

    let mut out = String::new();
    let _ = writeln!(out, "{display_label} [{note} | total {total_lines} lines]:");
    let mut last_emitted = start_1.saturating_sub(1);
    let mut byte_capped = false;
    for (idx, text) in lines.iter().enumerate().take(end_1).skip(start_1 - 1) {
        let line_no = idx + 1;
        let trimmed = truncate_long_line(text, MAX_OUTPUT_LINE_CHARS);
        let formatted = format!("{line_no:>5} | {trimmed}\n");
        if last_emitted >= start_1 && out.len() + formatted.len() > params.max_bytes {
            byte_capped = true;
            break;
        }
        out.push_str(&formatted);
        last_emitted = line_no;
    }
    if byte_capped {
        let _ = writeln!(
            out,
            "... (output byte limit reached at line {last_emitted}; continue with start_line={})",
            last_emitted + 1
        );
    } else if params.explicit_continuation_hint
        && end_1 < total_lines
        && params.symbol.is_none()
        && params.end_line.is_none()
    {
        let _ = writeln!(
            out,
            "... ({} more lines; specify start_line/end_line to continue)",
            total_lines - end_1
        );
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
    let meta = std::fs::metadata(path)
        .map_err(|e| ToolError::Execution(format!("Failed to stat file: {e}")))?;
    if meta.len() > MAX_READ_FILE_BYTES {
        return Err(ToolError::Execution(format!(
            "File '{}' ({} bytes) exceeds maximum read limit of {} bytes",
            repo.relative_display(path),
            meta.len(),
            MAX_READ_FILE_BYTES
        )));
    }
    std::fs::read_to_string(path)
        .map_err(|e| ToolError::Execution(format!("Failed to read file: {e}")))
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
        .filter_entry(|e| e.file_name() != ".git");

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
        return Ok("(no matching entries)\n".to_string());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    if truncated {
        let _ = writeln!(
            out,
            "... truncated at {max_entries} entries (pass path/glob/max_depth to narrow)"
        );
    }
    Ok(out)
}
