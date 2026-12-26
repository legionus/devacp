// SPDX-License-Identifier: GPL-2.0-or-later

//! Built-in registry of verified ACP-compatible coding agent recipes.

use crate::agents::build_config::AgentBuildConfig;
use crate::config::{AgentDirMount, AgentPreset, AgentRuntime};
use crate::sandbox::ssh::posix_shell_quote;
use std::collections::HashMap;
use std::path::PathBuf;

/// How an agent is installed inside a generated container image (and shown as a
/// manual installation hint for host runtimes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallMethod {
    Scr {
        url: &'static str,
        env: &'static [(&'static str, &'static str)],
    },
    Npm {
        package: &'static str,
    },
    Pip {
        package: &'static str,
    },
}

impl InstallMethod {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Scr { .. } => "scr",
            Self::Npm { .. } => "npm",
            Self::Pip { .. } => "pip",
        }
    }
}

/// Relative directory under `$HOME` prepared before agent launch and mounted
/// into Podman agent containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AgentDirSpec {
    pub path: &'static str,
    pub read_only: bool,
}

/// Declarative recipe for an ACP-compatible coding agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AgentRecipe {
    pub id: &'static str,
    pub description: &'static str,
    pub install: InstallMethod,
    pub extra_packages: &'static [&'static str],
    pub bin: &'static str,
    pub acp_args: &'static [&'static str],
    pub login_args: &'static [&'static str],
    pub dirs: &'static [AgentDirSpec],
    pub skill_dirs: &'static [&'static str],
}

static OPENCODE_DIRS: &[AgentDirSpec] = &[
    AgentDirSpec {
        path: ".local/share/opencode",
        read_only: false,
    },
    AgentDirSpec {
        path: ".config/opencode",
        read_only: true,
    },
    AgentDirSpec {
        path: ".local/state/opencode",
        read_only: false,
    },
];

static AGY_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".gemini",
    read_only: false,
}];

static CLAUDE_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".claude",
    read_only: false,
}];

static CODEX_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".codex",
    read_only: false,
}];

static GEMINI_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".gemini",
    read_only: false,
}];

static GOOSE_DIRS: &[AgentDirSpec] = &[
    AgentDirSpec {
        path: ".config/goose",
        read_only: false,
    },
    AgentDirSpec {
        path: ".local/share/goose",
        read_only: false,
    },
    AgentDirSpec {
        path: ".local/state/goose",
        read_only: false,
    },
];

static QWEN_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".qwen",
    read_only: false,
}];

static KIMI_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".kimi-code",
    read_only: false,
}];

static COPILOT_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".copilot",
    read_only: false,
}];

static VIBE_DIRS: &[AgentDirSpec] = &[AgentDirSpec {
    path: ".vibe",
    read_only: false,
}];

/// Built-in catalog of ACP-capable agent recipes.
pub(crate) static ACP_RECIPES: &[AgentRecipe] = &[
    AgentRecipe {
        id: "opencode",
        description: "OpenCode CLI",
        install: InstallMethod::Scr {
            url: "https://opencode.ai/install",
            env: &[],
        },
        extra_packages: &[],
        bin: "opencode",
        acp_args: &["acp"],
        login_args: &["auth", "login"],
        dirs: OPENCODE_DIRS,
        skill_dirs: &[
            ".config/opencode/skills",
            ".config/opencode/commands",
            ".local/share/opencode/skills",
            ".agents/skills",
        ],
    },
    AgentRecipe {
        id: "agy",
        description: "Antigravity CLI",
        install: InstallMethod::Scr {
            url: "https://antigravity.google/cli/install.sh",
            env: &[],
        },
        extra_packages: &["xdg-utils"],
        bin: "agy",
        acp_args: &["acp"],
        login_args: &["acp", "--login"],
        dirs: AGY_DIRS,
        skill_dirs: &[
            ".gemini/config/skills",
            ".gemini/antigravity/skills",
            ".gemini/skills",
            ".agents/skills",
        ],
    },
    AgentRecipe {
        id: "claude",
        description: "Claude Code (ACP adapter)",
        install: InstallMethod::Npm {
            package: "@agentclientprotocol/claude-agent-acp",
        },
        extra_packages: &[],
        bin: "claude-agent-acp",
        acp_args: &[],
        login_args: &[],
        dirs: CLAUDE_DIRS,
        skill_dirs: &[".claude/skills", ".claude/commands", ".agents/skills"],
    },
    AgentRecipe {
        id: "codex",
        description: "OpenAI Codex (ACP adapter)",
        install: InstallMethod::Npm {
            package: "@agentclientprotocol/codex-acp",
        },
        extra_packages: &[],
        bin: "codex-acp",
        acp_args: &[],
        login_args: &[],
        dirs: CODEX_DIRS,
        skill_dirs: &[".codex/skills", ".agents/skills"],
    },
    AgentRecipe {
        id: "gemini",
        description: "Gemini CLI",
        install: InstallMethod::Npm {
            package: "@google/gemini-cli",
        },
        extra_packages: &[],
        bin: "gemini",
        acp_args: &["--acp"],
        login_args: &[],
        dirs: GEMINI_DIRS,
        skill_dirs: &[".gemini/skills", ".gemini/commands", ".agents/skills"],
    },
    AgentRecipe {
        id: "goose",
        description: "Goose AI agent",
        install: InstallMethod::Scr {
            url: "https://github.com/aaif-goose/goose/releases/download/stable/download_cli.sh",
            env: &[("CONFIGURE", "false")],
        },
        extra_packages: &["bzip2"],
        bin: "goose",
        acp_args: &["acp"],
        login_args: &[],
        dirs: GOOSE_DIRS,
        skill_dirs: &[".config/goose/skills", ".agents/skills"],
    },
    AgentRecipe {
        id: "qwen",
        description: "Qwen Code CLI",
        install: InstallMethod::Npm {
            package: "@qwen-code/qwen-code",
        },
        extra_packages: &[],
        bin: "qwen",
        acp_args: &["--acp"],
        login_args: &[],
        dirs: QWEN_DIRS,
        skill_dirs: &[".qwen/skills", ".agents/skills"],
    },
    AgentRecipe {
        id: "kimi",
        description: "Kimi Code CLI",
        install: InstallMethod::Npm {
            package: "@moonshot-ai/kimi-code@latest",
        },
        extra_packages: &[],
        bin: "kimi",
        acp_args: &["acp"],
        login_args: &[],
        dirs: KIMI_DIRS,
        skill_dirs: &[".kimi-code/skills", ".agents/skills"],
    },
    AgentRecipe {
        id: "copilot",
        description: "GitHub Copilot CLI",
        install: InstallMethod::Scr {
            url: "https://gh.io/copilot-install",
            env: &[],
        },
        extra_packages: &[],
        bin: "copilot",
        acp_args: &["--acp"],
        login_args: &[],
        dirs: COPILOT_DIRS,
        skill_dirs: &[".copilot/skills", ".agents/skills"],
    },
    AgentRecipe {
        id: "vibe",
        description: "Mistral Vibe CLI",
        install: InstallMethod::Pip {
            package: "mistral-vibe",
        },
        extra_packages: &[],
        bin: "vibe-acp",
        acp_args: &[],
        login_args: &[],
        dirs: VIBE_DIRS,
        skill_dirs: &[".vibe/skills", ".agents/skills"],
    },
];

impl AgentRecipe {
    pub(crate) fn all() -> &'static [AgentRecipe] {
        ACP_RECIPES
    }

    pub(crate) fn find(id: &str) -> Option<&'static AgentRecipe> {
        ACP_RECIPES.iter().find(|r| r.id == id)
    }

    pub(crate) fn preset_name(&self, runtime: AgentRuntime) -> String {
        format!("{}-{}", self.id, runtime.as_str())
    }

    pub(crate) fn image_name(&self, cfg: &AgentBuildConfig) -> String {
        format!("{}-{}:latest", cfg.image_prefix, self.id)
    }

    pub(crate) fn to_preset(self, runtime: AgentRuntime, cfg: &AgentBuildConfig) -> AgentPreset {
        let description = match runtime {
            AgentRuntime::Podman => format!("{} (podman)", self.description),
            AgentRuntime::Host => format!("{} (host)", self.description),
            AgentRuntime::Ssh => format!("{} (ssh)", self.description),
            AgentRuntime::Ollama => format!("{} (ollama)", self.description),
        };
        AgentPreset {
            description: Some(description),
            runtime,
            image: (runtime == AgentRuntime::Podman).then(|| self.image_name(cfg)),
            host: None,
            command: self.bin.to_string(),
            args: self.acp_args.iter().map(|s| (*s).to_string()).collect(),
            login_args: self.login_args.iter().map(|s| (*s).to_string()).collect(),
            env: HashMap::new(),
            dirs: self
                .dirs
                .iter()
                .map(|d| AgentDirMount {
                    path: PathBuf::from(d.path),
                    read_only: d.read_only,
                })
                .collect(),
            skill_dirs: self.skill_dirs.iter().map(PathBuf::from).collect(),
            network: None,
            message_format: None,
            acp_version: None,
            ollama: crate::config::OllamaAgentConfig::default(),
        }
    }

    /// Human-readable command users can run manually to install this agent on
    /// the host without `devacp` executing arbitrary remote scripts.
    pub(crate) fn host_install_hint(&self) -> String {
        match self.install {
            InstallMethod::Scr { url, env } => {
                let env_prefix = format_env_assignments(env);
                if env_prefix.is_empty() {
                    format!("curl -fsSL {} | bash", posix_shell_quote(url))
                } else {
                    format!("curl -fsSL {} | {env_prefix} bash", posix_shell_quote(url))
                }
            }
            InstallMethod::Npm { package } => {
                format!("npm install -g {}", posix_shell_quote(package))
            }
            InstallMethod::Pip { package } => {
                format!("pip install {}", posix_shell_quote(package))
            }
        }
    }
}

pub(crate) fn format_env_assignments(env: &[(&str, &str)]) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={}", posix_shell_quote(v)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
#[path = "../../tests/unit/agents_recipes.rs"]
mod tests;
