// SPDX-License-Identifier: GPL-2.0-or-later

//! Validated discovery and metadata parsing for Agent Skills in `skills_dir`.

use crate::sanitize::sanitize_single_line;
use crate::util::truncate_chars;
use crate::validate::{expand_tilde_path, validate_host_bind_path, validate_identifier};
use anyhow::{Context, Result, anyhow};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const MAX_SKILLS: usize = 64;
pub(crate) const MAX_SKILL_MD_BYTES: usize = 64 * 1024;
pub(crate) const SANDBOX_SKILLS_MOUNT: &str = "/skills";
const MAX_SKILL_DESC_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillEntry {
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SkillRegistry {
    root: Option<PathBuf>,
    entries: BTreeMap<String, SkillEntry>,
}

impl SkillRegistry {
    /// Discover `<root>/<name>/SKILL.md` skills beneath `skills_dir`.
    /// Missing directories log a warning and yield an empty registry; non-directory
    /// paths or invalid mount paths return an error.
    pub(crate) fn discover(skills_dir: Option<&Path>) -> Result<Self> {
        let Some(raw_dir) = skills_dir else {
            return Ok(Self::default());
        };
        let expanded = expand_tilde_path(raw_dir);
        validate_host_bind_path(&expanded, "skills_dir")?;
        if !expanded.exists() {
            tracing::warn!(
                "Configured skills_dir '{}' does not exist",
                expanded.display()
            );
            return Ok(Self::default());
        }
        if !expanded.is_dir() {
            return Err(anyhow!(
                "Configured skills_dir '{}' is not a directory",
                expanded.display()
            ));
        }

        let root = std::fs::canonicalize(&expanded).with_context(|| {
            format!("Failed to canonicalize skills_dir '{}'", expanded.display())
        })?;
        validate_host_bind_path(&root, "skills_dir")?;

        let read_dir = std::fs::read_dir(&root)
            .with_context(|| format!("Failed to read skills_dir '{}'", root.display()))?;
        let mut child_paths: Vec<PathBuf> = Vec::new();
        for item in read_dir {
            let entry = item.with_context(|| {
                format!(
                    "Failed to read entry inside skills_dir '{}'",
                    root.display()
                )
            })?;
            child_paths.push(entry.path());
        }
        child_paths.sort();

        let mut entries: BTreeMap<String, SkillEntry> = BTreeMap::new();
        for child in child_paths {
            let Some(raw_name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if raw_name.starts_with('.') {
                continue;
            }
            if let Err(err) = validate_identifier(raw_name, "skill name") {
                tracing::warn!("Skipping invalid skill directory '{raw_name}': {err}");
                continue;
            }

            let Ok(canon_dir) = std::fs::canonicalize(&child) else {
                tracing::warn!("Skipping unreadable skill directory '{}'", child.display());
                continue;
            };
            if !canon_dir.starts_with(&root) || !canon_dir.is_dir() {
                tracing::warn!(
                    "Skipping skill directory '{}' (not a directory contained inside skills_dir)",
                    child.display()
                );
                continue;
            }

            let md_path = canon_dir.join("SKILL.md");
            let Ok(canon_md) = std::fs::canonicalize(&md_path) else {
                continue;
            };
            if !canon_md.starts_with(&canon_dir) || !canon_md.is_file() {
                tracing::warn!(
                    "Skipping skill '{raw_name}': SKILL.md escapes skill directory or is not a file"
                );
                continue;
            }

            if entries.len() >= MAX_SKILLS {
                tracing::warn!(
                    "Reached maximum skill count ({MAX_SKILLS}) in '{}'; ignoring remaining skills",
                    root.display()
                );
                break;
            }

            let content = match read_bounded_utf8(&canon_md, MAX_SKILL_MD_BYTES) {
                Ok(text) => text,
                Err(err) => {
                    tracing::warn!("Skipping skill '{raw_name}': {err}");
                    continue;
                }
            };
            let description = extract_skill_description(&content);
            entries.insert(
                raw_name.to_string(),
                SkillEntry {
                    name: raw_name.to_string(),
                    description,
                    dir: canon_dir,
                },
            );
        }

        Ok(Self {
            root: Some(root),
            entries,
        })
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &SkillEntry)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Result<String> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open '{}'", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes as u64)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read '{}'", path.display()))?;
    if buf.contains(&0) {
        return Err(anyhow!("file '{}' appears to be binary", path.display()));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn strip_matching_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed.get(1..trimmed.len() - 1).unwrap_or(trimmed)
    } else {
        trimmed
    }
}

fn parse_frontmatter_and_body(content: &str) -> (Option<&str>, &str) {
    let mut rest = content.strip_prefix('\u{feff}').unwrap_or(content);
    if let Some(after) = rest.strip_prefix("---\r\n") {
        rest = after;
    } else if let Some(after) = rest.strip_prefix("---\n") {
        rest = after;
    } else {
        return (None, content);
    }

    let mut offset = 0usize;
    for segment in rest.split_inclusive('\n') {
        let trimmed = segment.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            let fm = rest.get(..offset).unwrap_or("");
            let body = rest.get(offset + segment.len()..).unwrap_or("");
            return (Some(fm), body);
        }
        offset += segment.len();
    }
    (None, content)
}

fn parse_frontmatter_description(frontmatter: &str) -> Option<String> {
    let lines: Vec<&str> = frontmatter.lines().collect();
    let mut idx = 0usize;
    while let Some(line) = lines.get(idx) {
        idx += 1;
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(after_key) = trimmed.strip_prefix("description:") else {
            continue;
        };
        let value = after_key.trim();
        let is_block = matches!(value, ">" | "|" | ">-" | "|-" | ">+" | "|+");
        if is_block {
            let mut parts: Vec<&str> = Vec::new();
            while let Some(next_line) = lines.get(idx) {
                let starts_indented = next_line.starts_with([' ', '\t']);
                let next_trimmed = next_line.trim();
                if !starts_indented && !next_trimmed.is_empty() {
                    break;
                }
                idx += 1;
                if !next_trimmed.is_empty() {
                    parts.push(next_trimmed);
                }
            }
            if !parts.is_empty() {
                return Some(parts.join(" "));
            }
        } else if !value.is_empty() {
            return Some(strip_matching_quotes(value).to_string());
        }
    }
    None
}

fn extract_skill_description(content: &str) -> String {
    let (frontmatter, body) = parse_frontmatter_and_body(content);
    let raw = frontmatter
        .and_then(parse_frontmatter_description)
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
        })
        .unwrap_or_default();
    truncate_chars(&sanitize_single_line(&raw), MAX_SKILL_DESC_CHARS)
}
