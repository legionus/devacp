// SPDX-License-Identifier: GPL-2.0-or-later

//! Read-only MCP tools exposing configured `devacp` skills (`skill_list`, `skill_read`).

use super::*;
use crate::sandbox::SandboxDriverKind;
use crate::skills::SANDBOX_SKILLS_MOUNT;

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub(crate) struct SkillListArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
pub(crate) struct SkillReadArgs {
    /// Skill identifier returned by skill_list.
    pub name: String,
    /// Optional path relative to the skill directory (defaults to SKILL.md).
    #[serde(default)]
    pub path: Option<String>,
}

impl ToolRegistry {
    fn active_sandbox_driver(&self) -> Option<SandboxDriverKind> {
        self.sandbox
            .try_read()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.driver))
    }

    pub(super) fn skill_list(&self, _args: SkillListArgs) -> Result<String, ToolError> {
        let driver = self.active_sandbox_driver();
        let mut out = format!("Skills ({}):\n", self.skills.len());
        for (name, entry) in self.skills.iter() {
            if entry.description.is_empty() {
                let _ = writeln!(out, "- {name}");
            } else {
                let _ = writeln!(out, "- {name}: {}", entry.description);
            }
            if let Some(sb_path) = self.skills.sandbox_path_for(name, driver) {
                let _ = writeln!(out, "  sandbox_path: {sb_path}");
            } else if driver == Some(SandboxDriverKind::Ssh) {
                let _ = writeln!(out, "  sandbox_path: (not mounted in ssh sandbox)");
            } else {
                let _ = writeln!(
                    out,
                    "  sandbox_path: {SANDBOX_SKILLS_MOUNT}/{name} (when podman/qemu sandbox is active)"
                );
            }
            if let Ok(files) = self.skills.list_skill_files(name)
                && !files.is_empty()
            {
                let _ = writeln!(out, "  files: {}", files.join(", "));
            }
        }
        Ok(out)
    }

    pub(super) fn skill_read(&self, args: SkillReadArgs) -> Result<String, ToolError> {
        let name = args.name.trim();
        let (rel_path, content, truncated) = self
            .skills
            .read_skill_file(name, args.path.as_deref())
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let driver = self.active_sandbox_driver();
        let mut out = match self.skills.sandbox_path_for(name, driver) {
            Some(sb_path) => format!("skill={name} | file={rel_path} | sandbox_path={sb_path}\n\n"),
            None => format!("skill={name} | file={rel_path}\n\n"),
        };
        out.push_str(&content);
        if truncated {
            let _ = writeln!(
                out,
                "\n\n... [truncated at {} bytes]",
                crate::skills::MAX_SKILL_FILE_BYTES
            );
        }
        Ok(out)
    }
}
