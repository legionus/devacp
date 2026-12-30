// SPDX-License-Identifier: GPL-2.0-or-later

//! Replay context composition and cross-agent handoff prompt builders.

use super::memory::{MemoryEntry, MemorySummary};
use super::schema::{ReplayRole, ReplayTurn};
use crate::config::{AgentRuntime, McpAccessMode};
use crate::sandbox::SandboxDriverKind;
use crate::sanitize::sanitize_single_line;
use crate::tui::app::ChatItem;
use crate::util::{truncate_chars, truncate_utf8_bytes};

fn build_replay_context_from_iter<'a>(
    rev_turns: impl Iterator<Item = (ReplayRole, &'a str)>,
    max_bytes: usize,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    const HEADER: &str = "<previous_session_context>\n";
    const FOOTER: &str = "</previous_session_context>";
    let budget = max_bytes.saturating_sub(HEADER.len() + FOOTER.len());
    if budget == 0 {
        return None;
    }

    let mut chosen: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;

    for (role, text) in rev_turns {
        let label = match role {
            ReplayRole::User => "User",
            ReplayRole::Assistant => "Assistant",
        };
        let entry = format!("[{label}]\n{}\n\n", text.trim());
        if used_bytes + entry.len() <= budget {
            used_bytes += entry.len();
            chosen.push(entry);
        } else if chosen.is_empty() {
            let slice = truncate_utf8_bytes(&entry, budget);
            if !slice.is_empty() {
                chosen.push(slice.to_string());
            }
            break;
        } else {
            break;
        }
    }

    if chosen.is_empty() {
        return None;
    }
    chosen.reverse();
    let mut out = String::with_capacity(HEADER.len() + used_bytes + FOOTER.len());
    out.push_str(HEADER);
    for chunk in chosen {
        out.push_str(&chunk);
    }
    out.push_str(FOOTER);
    Some(out)
}

pub(crate) fn build_replay_context(turns: &[ReplayTurn], max_bytes: usize) -> Option<String> {
    build_replay_context_from_iter(
        turns.iter().rev().map(|t| (t.role, t.text.as_str())),
        max_bytes,
    )
}

pub(crate) fn build_replay_context_from_items(
    items: &[ChatItem],
    max_bytes: usize,
) -> Option<String> {
    build_replay_context_from_iter(
        items.iter().rev().filter_map(|item| match item {
            ChatItem::UserMessage {
                excluded: false,
                text,
                ..
            } => Some((ReplayRole::User, text.as_str())),
            ChatItem::AssistantMessage {
                excluded: false,
                text,
                ..
            } => Some((ReplayRole::Assistant, text.as_str())),
            _ => None,
        }),
        max_bytes,
    )
}

pub(crate) fn prepend_replay_context(replay: &str, prompt: &str) -> String {
    format!("{replay}\n\n{prompt}")
}

/// Build a one-time workspace hint for isolated agents (`podman` or `ssh`)
/// whose local disk inside the runtime does not contain the repository source
/// tree or git history, directing them to use the attached `devacp-repo` MCP
/// tools on the first prompt of a session.
pub(crate) fn build_isolated_workspace_hint(
    runtime: AgentRuntime,
    access: McpAccessMode,
    has_refs: bool,
    has_skills: bool,
    has_env: bool,
) -> Option<String> {
    let runtime_desc = match runtime {
        AgentRuntime::Ollama => return None,
        AgentRuntime::Podman => "an isolated container",
        AgentRuntime::Ssh => "a remote SSH host",
    };

    let mut extras = Vec::new();
    if has_refs {
        extras.push(
            "Reference repos are listed in repo_inspect(op=\"overview\"); pass repo=\"<name>\" to inspect them."
                .to_string(),
        );
    }
    if has_skills {
        extras.push(
            "Use skill() to list or skill(name=\"...\") to read configured devacp skills (mounted read-only at /skills/<name> inside podman/qemu sandboxes)."
                .to_string(),
        );
    }
    if access == McpAccessMode::Edit {
        let mut write_tools = String::from(
            "Use repo_edit(op=\"edit\"|\"write\"|\"delete\"|\"move\") for repository edits and git_commit for git commits",
        );
        if has_env {
            write_tools.push_str(
                ", and sandbox_exec/sandbox_job for build/test commands in the configured sandbox",
            );
        }
        write_tools.push('.');
        extras.push(write_tools);
    }
    let extra_line = if extras.is_empty() {
        String::new()
    } else {
        format!("\n{}", extras.join(" "))
    };

    Some(format!(
        "<workspace_environment>\n\
You are running inside {runtime_desc} where the repository source tree and git history are NOT present on local disk.\n\
Do NOT use local shell/filesystem tools (bash, ls, git, find, cat) to browse or query the repository.\n\
Inspect code and git history via the attached `devacp-repo` MCP server tools: \
repo_inspect, repo_search, repo_symbols, repo_read, repo_git.{extra_line}\n\
</workspace_environment>"
    ))
}

/// Build a one-time notice telling the agent that the user hot-swapped or
/// disabled the active build/test sandbox mid-session.
pub(crate) fn build_sandbox_changed_notice(
    prev: Option<&str>,
    next: Option<(&str, SandboxDriverKind, Option<&str>)>,
) -> String {
    match next {
        Some((name, driver, platform)) => {
            let from = prev.map(|p| format!(" from '{p}'")).unwrap_or_default();
            let detail = match platform {
                Some(plat) => format!("driver: {}, platform: {plat}", driver.as_str()),
                None => format!("driver: {}", driver.as_str()),
            };
            format!(
                "<sandbox_environment>\n\
The active build/test sandbox has changed{from} to '{name}' ({detail}).\n\
Previous sandbox container/VM state and background jobs were terminated.\n\
Subsequent `sandbox_exec` calls will run inside '{name}'.\n\
</sandbox_environment>"
            )
        }
        None => {
            let from = prev.map(|p| format!(" '{p}'")).unwrap_or_default();
            format!(
                "<sandbox_environment>\n\
The build/test sandbox{from} has been disabled.\n\
Previous sandbox container/VM state and background jobs were terminated.\n\
`sandbox_exec` is unavailable until another sandbox preset is selected.\n\
</sandbox_environment>"
            )
        }
    }
}

/// Join two optional prompt prefixes (such as workspace instructions and a
/// hot-swap sandbox notice) with a blank line when both are present.
pub(crate) fn combine_prompt_prefixes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{x}\n\n{y}")),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// Compose the outgoing ACP prompt from optional one-time isolated workspace
/// instructions, optional session replay context, and the user's message.
pub(crate) fn compose_wire_prompt(
    workspace_hint: Option<String>,
    replay_context: Option<String>,
    user_prompt: String,
) -> String {
    let with_replay = match replay_context {
        Some(replay) => prepend_replay_context(&replay, &user_prompt),
        None => user_prompt,
    };
    match workspace_hint {
        Some(hint) => format!("{hint}\n\n{with_replay}"),
        None => with_replay,
    }
}

/// Parameters for building a structured agent-to-agent handoff brief.
pub(crate) struct HandoffContextParams<'a> {
    pub from_agent: &'a str,
    pub to_agent: &'a str,
    pub repo_name: &'a str,
    pub git_branch: Option<&'a str>,
    pub task_brief: Option<&'a MemoryEntry>,
    pub key_memories: &'a [MemorySummary],
    pub git_diff_stat: Option<&'a str>,
    pub recent_turns: &'a [ReplayTurn],
}

/// Build a compact structured handoff brief for agent switching without dumping
/// the entire raw conversation transcript.
pub(crate) fn build_handoff_context(
    p: &HandoffContextParams<'_>,
    max_bytes: usize,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let other_notes: Vec<&MemorySummary> = p
        .key_memories
        .iter()
        .filter(|m| m.key != "task-brief")
        .take(5)
        .collect();
    let has_brief = p.task_brief.is_some_and(|b| !b.content.trim().is_empty());
    let has_diff = p.git_diff_stat.is_some_and(|d| !d.trim().is_empty());
    if !has_brief && other_notes.is_empty() && !has_diff && p.recent_turns.is_empty() {
        return None;
    }

    let branch = p
        .git_branch
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());
    let header = format!(
        "<agent_handoff_context from=\"{}\" to=\"{}\" repo=\"{}\" branch=\"{}\">\n",
        sanitize_single_line(p.from_agent),
        sanitize_single_line(p.to_agent),
        sanitize_single_line(p.repo_name),
        branch,
    );
    const FOOTER: &str = "</agent_handoff_context>";
    let budget = max_bytes.saturating_sub(header.len() + FOOTER.len());
    if budget == 0 {
        return None;
    }

    let mut sections: Vec<String> = Vec::new();
    if let Some(brief) = p.task_brief {
        let trimmed = brief.content.trim();
        if !trimmed.is_empty() {
            let cap = (budget / 2).max(256);
            let body = if trimmed.len() > cap {
                format!("{}...", truncate_utf8_bytes(trimmed, cap.saturating_sub(3)))
            } else {
                trimmed.to_string()
            };
            sections.push(format!("## Task Brief\n{body}\n\n"));
        }
    }

    if !other_notes.is_empty() {
        let mut s = String::from("## Key Repository Notes\n");
        for note in &other_notes {
            let title = if note.title.is_empty() {
                String::new()
            } else {
                format!(" ({})", sanitize_single_line(&note.title))
            };
            let snip = truncate_chars(&sanitize_single_line(&note.snippet), 96);
            s.push_str(&format!("- `{}`{title}: {snip}\n", note.key));
        }
        s.push('\n');
        sections.push(s);
    }

    if let Some(diff_stat) = p.git_diff_stat
        && !diff_stat.trim().is_empty()
    {
        sections.push(format!(
            "## Working Tree (git diff --stat)\n{}\n\n",
            diff_stat.trim()
        ));
    }

    if !p.recent_turns.is_empty() {
        let mut s = String::from("## Recent Steps\n");
        let start = p.recent_turns.len().saturating_sub(6);
        for turn in p.recent_turns.iter().skip(start) {
            let role = match turn.role {
                ReplayRole::User => "User",
                ReplayRole::Assistant => "Assistant",
            };
            let summary = truncate_chars(&sanitize_single_line(&turn.text), 240);
            s.push_str(&format!("- **{role}**: {summary}\n"));
        }
        s.push('\n');
        sections.push(s);
    }

    let mut body = String::new();
    for sec in sections {
        let remaining = budget.saturating_sub(body.len());
        if remaining == 0 {
            break;
        }
        if sec.len() <= remaining {
            body.push_str(&sec);
        } else {
            let slice = truncate_utf8_bytes(&sec, remaining);
            if !slice.is_empty() {
                body.push_str(slice);
            }
            break;
        }
    }

    if body.trim().is_empty() {
        return None;
    }

    Some(format!("{header}{body}{FOOTER}"))
}
