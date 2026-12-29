// SPDX-License-Identifier: GPL-2.0-or-later

//! Validated discovery and metadata parsing for Agent Skills in `skills_dir`.

use crate::repo::{RepoContext, is_forbidden_component};
use crate::sandbox::SandboxDriverKind;
use crate::sanitize::sanitize_single_line;
use crate::util::truncate_chars;
use crate::validate::{
    expand_tilde_path, validate_host_bind_path, validate_identifier, validate_no_control_chars,
};
use anyhow::{Context, Result, anyhow};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub(crate) const MAX_SKILLS: usize = 64;
pub(crate) const MAX_SKILL_MD_BYTES: usize = 64 * 1024;
pub(crate) const MAX_SKILL_FILE_BYTES: usize = 256 * 1024;
pub(crate) const MAX_SKILL_LIST_FILES: usize = 64;
pub(crate) const MAX_SKILL_WALK_DEPTH: usize = 4;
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

            let Ok(child_meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if child_meta.file_type().is_symlink() {
                tracing::warn!("Skipping symlinked skill directory '{}'", child.display());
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

            let Ok(skill_cap_dir) =
                cap_std::fs::Dir::open_ambient_dir(&canon_dir, cap_std::ambient_authority())
            else {
                continue;
            };
            let Ok(md_file) = RepoContext::open_file_no_symlink_in_dir(
                &skill_cap_dir,
                Path::new("SKILL.md"),
                None,
            ) else {
                continue;
            };

            if entries.len() >= MAX_SKILLS {
                tracing::warn!(
                    "Reached maximum skill count ({MAX_SKILLS}) in '{}'; ignoring remaining skills",
                    root.display()
                );
                break;
            }

            let (content, _) = match read_bounded_utf8_file(md_file, "SKILL.md", MAX_SKILL_MD_BYTES)
            {
                Ok(pair) => pair,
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

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get(&self, name: &str) -> Option<&SkillEntry> {
        self.entries.get(name)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &SkillEntry)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Return the path where `name` is visible inside the active sandbox, if mounted.
    pub(crate) fn sandbox_path_for(
        &self,
        name: &str,
        driver: Option<SandboxDriverKind>,
    ) -> Option<String> {
        let entry = self.get(name)?;
        match driver {
            Some(SandboxDriverKind::Podman | SandboxDriverKind::Qemu) => {
                Some(format!("{SANDBOX_SKILLS_MOUNT}/{}", entry.name))
            }
            Some(SandboxDriverKind::Ssh) | None => None,
        }
    }

    /// List auxiliary files inside skill `name` (excluding `SKILL.md`), bounded
    /// by depth and entry count and rejecting symlinks escaping the skill directory.
    pub(crate) fn list_skill_files(&self, name: &str) -> Result<Vec<String>> {
        let entry = self
            .get(name)
            .ok_or_else(|| anyhow!("Unknown skill '{name}'"))?;
        let mut files = Vec::new();
        let mut seen_files: HashSet<String> = HashSet::new();
        let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
        visited_dirs.insert(entry.dir.clone());
        let mut stack: Vec<(PathBuf, usize)> = vec![(entry.dir.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if files.len() >= MAX_SKILL_LIST_FILES {
                break;
            }
            let Ok(read_dir) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
            children.sort();
            for child in children {
                let Some(fname) = child.file_name() else {
                    continue;
                };
                if is_forbidden_component(fname) {
                    continue;
                }
                let Ok(canon) = std::fs::canonicalize(&child) else {
                    continue;
                };
                let Ok(rel) = canon.strip_prefix(&entry.dir) else {
                    continue;
                };
                if rel
                    .components()
                    .any(|c| matches!(c, Component::Normal(s) if is_forbidden_component(s)))
                {
                    continue;
                }
                if canon.is_dir() {
                    if depth + 1 < MAX_SKILL_WALK_DEPTH && visited_dirs.insert(canon.clone()) {
                        stack.push((canon, depth + 1));
                    }
                } else if canon.is_file() {
                    let rel_posix = format_posix_rel(rel);
                    if !rel_posix.is_empty()
                        && rel_posix != "SKILL.md"
                        && seen_files.insert(rel_posix.clone())
                    {
                        files.push(rel_posix);
                        if files.len() >= MAX_SKILL_LIST_FILES {
                            break;
                        }
                    }
                }
            }
        }
        files.sort();
        Ok(files)
    }

    /// Read `SKILL.md` (or a validated relative file) strictly inside skill `name`.
    pub(crate) fn read_skill_file(
        &self,
        name: &str,
        rel_path: Option<&str>,
    ) -> Result<(String, String, bool)> {
        let entry = self
            .get(name)
            .ok_or_else(|| anyhow!("Unknown skill '{name}'"))?;
        let raw_rel = rel_path.unwrap_or("SKILL.md").trim();
        validate_no_control_chars(raw_rel, "skill file path")?;
        if raw_rel.is_empty() {
            return Err(anyhow!("Skill file path cannot be empty"));
        }
        let rel = Path::new(raw_rel);
        if rel.is_absolute() {
            return Err(anyhow!(
                "Skill file path '{raw_rel}' must be relative to the skill directory"
            ));
        }
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) if seg == ".git" => {
                    return Err(anyhow!("Access to .git internals is not permitted"));
                }
                Component::Normal(seg) if is_forbidden_component(seg) => {
                    return Err(anyhow!(
                        "Access to sensitive directory (.ssh/.gnupg) is not permitted"
                    ));
                }
                Component::Normal(_) | Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(anyhow!(
                        "Skill file path '{raw_rel}' must stay inside the skill directory"
                    ));
                }
            }
        }

        let skill_dir =
            cap_std::fs::Dir::open_ambient_dir(&entry.dir, cap_std::ambient_authority())
                .with_context(|| format!("Failed to open skill '{name}' directory"))?;
        let file = RepoContext::open_file_no_symlink_in_dir(&skill_dir, rel, None)
            .with_context(|| format!("Failed to open '{raw_rel}' in skill '{name}'"))?;
        let clean_rel = format_posix_rel(rel);
        if clean_rel.is_empty() {
            return Err(anyhow!("Skill file path '{raw_rel}' is not a regular file"));
        }
        let (content, truncated) = read_bounded_utf8_file(file, &clean_rel, MAX_SKILL_FILE_BYTES)?;
        Ok((clean_rel, content, truncated))
    }

    /// If `raw_prompt` starts with `/<skill-name>`, load that skill's `SKILL.md`
    /// and expand it into a `<skill>` XML block for the outgoing wire prompt.
    /// Returns `None` when the leading token is not a registered `devacp` skill.
    pub(crate) fn expand_slash_prompt(
        &self,
        raw_prompt: &str,
        sandbox_driver: Option<SandboxDriverKind>,
    ) -> Option<Result<String>> {
        let trimmed = raw_prompt.trim_start();
        let after_slash = trimmed.strip_prefix('/')?;
        let (name, rest) = match after_slash.find(char::is_whitespace) {
            Some(idx) => (
                after_slash.get(..idx).unwrap_or(after_slash),
                after_slash.get(idx..).unwrap_or("").trim(),
            ),
            None => (after_slash, ""),
        };
        if name.is_empty() || self.get(name).is_none() {
            return None;
        }
        let result = self
            .read_skill_file(name, None)
            .map(|(_, content, truncated)| {
                let sandbox_attr = self
                    .sandbox_path_for(name, sandbox_driver)
                    .map(|p| format!(" sandbox_path=\"{p}\""))
                    .unwrap_or_default();
                let mut out = format!("<skill name=\"{name}\"{sandbox_attr}>\n{content}");
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                if truncated {
                    out.push_str(&format!(
                        "\n... [truncated at {MAX_SKILL_FILE_BYTES} bytes]\n"
                    ));
                }
                out.push_str("</skill>\n\n");
                if rest.is_empty() {
                    out.push_str("Follow the instructions in the <skill> block above.");
                } else {
                    out.push_str(rest);
                }
                out
            });
        Some(result)
    }
}

fn format_posix_rel(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn read_bounded_utf8_file(
    file: std::fs::File,
    label: &str,
    max_bytes: usize,
) -> Result<(String, bool)> {
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read '{label}'"))?;
    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
        let safe_len = crate::util::trim_incomplete_utf8_tail(&buf);
        buf.truncate(safe_len);
    }
    if buf.contains(&0) {
        return Err(anyhow!("file '{label}' appears to be binary"));
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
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

#[cfg(test)]
#[path = "../tests/unit/skills.rs"]
mod tests;
