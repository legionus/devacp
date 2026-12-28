// SPDX-License-Identifier: GPL-2.0-or-later

//! Async user-approval gate and session/config permission policy for mutating
//! and execution MCP tools.

use crate::sandbox::ssh::posix_shell_quote;
use crate::sandbox::{SandboxDriverKind, SandboxExecUser};
use crate::validate::validate_no_control_chars;
use anyhow::{Result, anyhow};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum McpApprovalTarget {
    SandboxExec {
        sandbox_name: String,
        driver: SandboxDriverKind,
        run_as: SandboxExecUser,
        rel_cwd: String,
        argv: Vec<String>,
    },
    RepoEdit {
        rel_paths: Vec<String>,
    },
    #[default]
    Generic,
}

#[derive(Debug, Clone)]
pub(crate) struct McpApprovalRequest {
    pub tool_name: String,
    pub title: String,
    pub preview: String,
    pub target: McpApprovalTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpApprovalDecision {
    Approved,
    Denied(String),
}

fn format_shell_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | '-' | '/' | ':' | '=' | '@' | '+' | ',')
        })
    {
        arg.to_string()
    } else {
        posix_shell_quote(arg)
    }
}

/// Render an argv slice cleanly as a single shell-escaped command line for UI
/// prompts and rule descriptions.
pub(crate) fn format_argv_inline(argv: &[String]) -> String {
    argv.iter()
        .map(|a| format_shell_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Return `true` when `token` invokes a shell, command wrapper, or scripting
/// interpreter whose arguments could smuggle arbitrary subcommands past an
/// argv prefix allowlist.
pub(crate) fn is_shell_or_interpreter_bin(token: &str) -> bool {
    let base = Path::new(token.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(token)
        .to_ascii_lowercase();
    if base.starts_with("python")
        || base.starts_with("perl")
        || base.starts_with("ruby")
        || base.starts_with("php")
    {
        return true;
    }
    matches!(
        base.as_str(),
        "sh" | "bash"
            | "dash"
            | "ash"
            | "zsh"
            | "ksh"
            | "csh"
            | "tcsh"
            | "fish"
            | "env"
            | "sudo"
            | "su"
            | "doas"
            | "xargs"
            | "find"
            | "nohup"
            | "timeout"
            | "nice"
            | "ionice"
            | "stdbuf"
            | "setsid"
            | "chroot"
            | "strace"
            | "ltrace"
            | "node"
            | "deno"
            | "bun"
            | "awk"
            | "gawk"
            | "mawk"
            | "lua"
            | "tclsh"
    )
}

/// Validate `sandbox_allow_commands` prefix entries read from trusted configs.
pub(crate) fn validate_sandbox_allow_commands(
    prefixes: &[Vec<String>],
    context: &str,
) -> Result<()> {
    for (idx, entry) in prefixes.iter().enumerate() {
        let Some(executable) = entry.first().filter(|exe| !exe.trim().is_empty()) else {
            return Err(anyhow!(
                "{context} entry #{idx} cannot be empty or have an empty executable"
            ));
        };
        for token in entry {
            validate_no_control_chars(token, context)?;
        }
        if is_shell_or_interpreter_bin(executable) {
            return Err(anyhow!(
                "{context} entry '{}' cannot start with a shell or interpreter wrapper; specify the direct command prefix instead",
                format_argv_inline(entry)
            ));
        }
    }
    Ok(())
}

/// Suggest a safe non-shell command prefix for session-scoped prefix approval.
/// Returns `None` when the command invokes a shell/wrapper/interpreter.
pub(crate) fn suggest_safe_command_prefix(argv: &[String]) -> Option<Vec<String>> {
    let first = argv.first()?;
    if first.trim().is_empty() || is_shell_or_interpreter_bin(first) {
        return None;
    }
    let base = Path::new(first.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    let is_multi_subcommand = matches!(
        base.as_str(),
        "cargo"
            | "git"
            | "npm"
            | "pnpm"
            | "yarn"
            | "go"
            | "rustup"
            | "uv"
            | "pip"
            | "pip3"
            | "poetry"
            | "meson"
            | "cmake"
            | "docker"
            | "podman"
            | "systemctl"
            | "apt"
            | "apt-get"
            | "dnf"
            | "yum"
            | "pacman"
            | "zypper"
            | "gh"
            | "kubectl"
            | "helm"
    );
    if is_multi_subcommand {
        return match argv.get(1) {
            Some(sub) if !sub.trim().is_empty() && !sub.starts_with('-') => {
                Some(vec![first.clone(), sub.clone()])
            }
            _ => None,
        };
    }
    Some(vec![first.clone()])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionPermissionRule {
    SandboxExact {
        sandbox_name: String,
        driver: SandboxDriverKind,
        run_as: SandboxExecUser,
        rel_cwd: String,
        argv: Vec<String>,
    },
    SandboxPrefix {
        sandbox_name: String,
        driver: SandboxDriverKind,
        run_as: SandboxExecUser,
        prefix: Vec<String>,
    },
    SandboxAll {
        sandbox_name: String,
        driver: SandboxDriverKind,
        run_as: SandboxExecUser,
    },
    RepoEditPath {
        rel_path: String,
    },
    RepoEditAll,
}

impl SessionPermissionRule {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::SandboxExact {
                sandbox_name,
                driver,
                run_as,
                rel_cwd,
                argv,
            } => format!(
                "sandbox_exec[{}] exact in '{}' ({}, cwd={}): {}",
                run_as.as_str(),
                sandbox_name,
                driver.as_str(),
                rel_cwd,
                format_argv_inline(argv)
            ),
            Self::SandboxPrefix {
                sandbox_name,
                driver,
                run_as,
                prefix,
            } => format!(
                "sandbox_exec[{}] prefix in '{}' ({}): {} *",
                run_as.as_str(),
                sandbox_name,
                driver.as_str(),
                format_argv_inline(prefix)
            ),
            Self::SandboxAll {
                sandbox_name,
                driver,
                run_as,
            } => format!(
                "sandbox_exec[{}] all commands in '{}' ({})",
                run_as.as_str(),
                sandbox_name,
                driver.as_str()
            ),
            Self::RepoEditPath { rel_path } => {
                format!("repo_edit/write file: {rel_path}")
            }
            Self::RepoEditAll => "repo_edit/write all files in repository".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct McpPermissionPolicy {
    configured_sandbox_prefixes: Vec<Vec<String>>,
    session_rules: Vec<SessionPermissionRule>,
}

impl McpPermissionPolicy {
    pub(crate) fn new(configured_sandbox_prefixes: Vec<Vec<String>>) -> Self {
        Self {
            configured_sandbox_prefixes,
            session_rules: Vec::new(),
        }
    }

    pub(crate) fn set_configured_prefixes(&mut self, prefixes: Vec<Vec<String>>) {
        self.configured_sandbox_prefixes = prefixes;
    }

    pub(crate) fn configured_prefixes(&self) -> &[Vec<String>] {
        &self.configured_sandbox_prefixes
    }

    pub(crate) fn session_rules(&self) -> &[SessionPermissionRule] {
        &self.session_rules
    }

    pub(crate) fn add_session_rule(&mut self, rule: SessionPermissionRule) {
        if !self.session_rules.contains(&rule) {
            self.session_rules.push(rule);
        }
    }

    pub(crate) fn clear_session_rules(&mut self) -> usize {
        let count = self.session_rules.len();
        self.session_rules.clear();
        count
    }

    pub(crate) fn remove_session_rule(
        &mut self,
        one_based_index: usize,
    ) -> Option<SessionPermissionRule> {
        let idx = one_based_index.checked_sub(1)?;
        if idx < self.session_rules.len() {
            Some(self.session_rules.remove(idx))
        } else {
            None
        }
    }

    pub(crate) fn check(&self, target: &McpApprovalTarget) -> Option<String> {
        match target {
            McpApprovalTarget::SandboxExec {
                sandbox_name,
                driver,
                run_as,
                rel_cwd,
                argv,
            } => {
                // Never auto-approve root execution via config or blanket rules.
                if *run_as == SandboxExecUser::Root {
                    return None;
                }
                if *driver != SandboxDriverKind::Local
                    && let Some(prefix) = self
                        .configured_sandbox_prefixes
                        .iter()
                        .find(|p| argv_matches_prefix(argv, p))
                {
                    return Some(format!("config: {} *", format_argv_inline(prefix)));
                }
                for rule in &self.session_rules {
                    match rule {
                        SessionPermissionRule::SandboxAll {
                            sandbox_name: s,
                            driver: d,
                            run_as: r,
                        } if *driver != SandboxDriverKind::Local
                            && s == sandbox_name
                            && d == driver
                            && r == run_as =>
                        {
                            return Some(rule.describe());
                        }
                        SessionPermissionRule::SandboxExact {
                            sandbox_name: s,
                            driver: d,
                            run_as: r,
                            rel_cwd: c,
                            argv: a,
                        } if s == sandbox_name
                            && d == driver
                            && r == run_as
                            && c == rel_cwd
                            && a == argv =>
                        {
                            return Some(rule.describe());
                        }
                        SessionPermissionRule::SandboxPrefix {
                            sandbox_name: s,
                            driver: d,
                            run_as: r,
                            prefix,
                        } if s == sandbox_name
                            && d == driver
                            && r == run_as
                            && argv_matches_prefix(argv, prefix) =>
                        {
                            return Some(rule.describe());
                        }
                        _ => {}
                    }
                }
                None
            }
            McpApprovalTarget::RepoEdit { rel_paths } => {
                if self
                    .session_rules
                    .iter()
                    .any(|r| matches!(r, SessionPermissionRule::RepoEditAll))
                {
                    return Some("repo_edit/write all files in repository".to_string());
                }
                if !rel_paths.is_empty()
                    && rel_paths.iter().all(|p| {
                        self.session_rules.iter().any(|r| {
                            matches!(r, SessionPermissionRule::RepoEditPath { rel_path } if rel_path == p)
                        })
                    })
                {
                    return Some(format!("repo_edit/write files: {}", rel_paths.join(", ")));
                }
                None
            }
            McpApprovalTarget::Generic => None,
        }
    }
}

fn argv_matches_prefix(argv: &[String], prefix: &[String]) -> bool {
    prefix
        .first()
        .is_some_and(|exe| !is_shell_or_interpreter_bin(exe))
        && argv.starts_with(prefix)
}

pub(crate) trait McpPermissionGate: Send + Sync {
    fn request_approval<'a>(
        &'a self,
        req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>>;
}

/// Fail-closed default permission gate for non-interactive contexts.
#[derive(Debug, Default)]
pub(crate) struct DenyAllGate;

impl McpPermissionGate for DenyAllGate {
    fn request_approval<'a>(
        &'a self,
        _req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async {
            McpApprovalDecision::Denied(
                "Interactive user approval is required for this tool".to_string(),
            )
        })
    }
}

/// Channel-backed permission gate forwarding approval prompts to the TUI event loop.
pub(crate) type McpApprovalEnvelope = (McpApprovalRequest, oneshot::Sender<McpApprovalDecision>);

pub(crate) struct ChannelPermissionGate {
    tx: mpsc::UnboundedSender<McpApprovalEnvelope>,
    policy: Arc<RwLock<McpPermissionPolicy>>,
}

impl ChannelPermissionGate {
    #[cfg(test)]
    pub(crate) fn new(tx: mpsc::UnboundedSender<McpApprovalEnvelope>) -> Self {
        Self::with_policy(tx, Arc::new(RwLock::new(McpPermissionPolicy::default())))
    }

    pub(crate) fn with_policy(
        tx: mpsc::UnboundedSender<McpApprovalEnvelope>,
        policy: Arc<RwLock<McpPermissionPolicy>>,
    ) -> Self {
        Self { tx, policy }
    }
}

impl McpPermissionGate for ChannelPermissionGate {
    fn request_approval<'a>(
        &'a self,
        req: McpApprovalRequest,
    ) -> Pin<Box<dyn Future<Output = McpApprovalDecision> + Send + 'a>> {
        Box::pin(async move {
            if let Ok(guard) = self.policy.read()
                && guard.check(&req.target).is_some()
            {
                return McpApprovalDecision::Approved;
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            if self.tx.send((req, reply_tx)).is_err() {
                return McpApprovalDecision::Denied("TUI approval channel is closed".to_string());
            }
            reply_rx
                .await
                .unwrap_or_else(|_| McpApprovalDecision::Denied("Approval cancelled".to_string()))
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/mcp_gate.rs"]
mod tests;
