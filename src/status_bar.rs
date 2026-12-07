// SPDX-License-Identifier: GPL-2.0-or-later

use crate::theme::Theme;
use anyhow::{Result, anyhow};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const DEFAULT_STATUS_BAR_FORMAT: &str =
    " #{status} #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}) | #{mcp}#{?ctx, | #{ctx},}%= #{help}";

const MAX_PARSE_DEPTH: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusVar {
    Status,
    Spinner,
    Busy,
    Agent,
    AgentVersion,
    Model,
    Mode,
    Repo,
    Branch,
    GitBranch,
    Mcp,
    McpMode,
    McpCalls,
    Ctx,
    CtxUsed,
    CtxSize,
    CtxPct,
    Help,
    HelpKey,
    CancelKey,
    Session,
    Thoughts,
}

impl StatusVar {
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim() {
            "status" => Ok(Self::Status),
            "spinner" => Ok(Self::Spinner),
            "busy" => Ok(Self::Busy),
            "agent" => Ok(Self::Agent),
            "agent_version" => Ok(Self::AgentVersion),
            "model" => Ok(Self::Model),
            "mode" => Ok(Self::Mode),
            "repo" => Ok(Self::Repo),
            "branch" => Ok(Self::Branch),
            "git_branch" => Ok(Self::GitBranch),
            "mcp" => Ok(Self::Mcp),
            "mcp_mode" => Ok(Self::McpMode),
            "mcp_calls" => Ok(Self::McpCalls),
            "ctx" => Ok(Self::Ctx),
            "ctx_used" => Ok(Self::CtxUsed),
            "ctx_size" => Ok(Self::CtxSize),
            "ctx_pct" => Ok(Self::CtxPct),
            "help" => Ok(Self::Help),
            "help_key" => Ok(Self::HelpKey),
            "cancel_key" => Ok(Self::CancelKey),
            "session" => Ok(Self::Session),
            "thoughts" => Ok(Self::Thoughts),
            other => Err(anyhow!("Unknown status bar variable '#{{{other}}}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatNode {
    Literal(String),
    Var(StatusVar),
    Conditional {
        var: StatusVar,
        negated: bool,
        then_branch: Vec<FormatNode>,
        else_branch: Vec<FormatNode>,
    },
    AlignSplit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarFormat {
    raw: String,
    nodes: Vec<FormatNode>,
}

impl StatusBarFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        if raw.chars().any(|c| c.is_control()) {
            return Err(anyhow!(
                "Invalid status bar format: control characters are not allowed"
            ));
        }
        let mut parser = Parser { src: raw, pos: 0 };
        let (nodes, delim) = parser.parse_nodes(0, false)?;
        if delim.is_some() {
            return Err(anyhow!(
                "Invalid status bar format: unexpected delimiter in '{raw}'"
            ));
        }
        Ok(Self {
            raw: raw.to_string(),
            nodes,
        })
    }

    pub fn render_sections(
        &self,
        ctx: &StatusBarContext<'_>,
        theme: &Theme,
    ) -> Vec<Vec<Span<'static>>> {
        let mut sections: Vec<Vec<Span<'static>>> = vec![Vec::new()];
        let sep_style = fg_style(theme.status_separator.color());
        eval_nodes(&self.nodes, ctx, theme, sep_style, &mut sections);
        sections
    }
}

impl Default for StatusBarFormat {
    fn default() -> Self {
        Self::parse(DEFAULT_STATUS_BAR_FORMAT).expect("valid default status bar format")
    }
}

impl Serialize for StatusBarFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for StatusBarFormat {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        StatusBarFormat::parse(&s).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct StatusBarConfig {
    #[serde(default)]
    pub format: StatusBarFormat,
}

pub struct StatusBarContext<'a> {
    pub is_generating: bool,
    pub spinner: &'a str,
    pub cancel_label: &'a str,
    pub help_label: Option<&'a str>,
    pub agent_name: &'a str,
    pub agent_version: &'a str,
    pub model: &'a str,
    pub mode: &'a str,
    pub repo_name: &'a str,
    pub is_git: bool,
    pub git_branch: Option<&'a str>,
    pub mcp_mode: &'a str,
    pub mcp_calls: Option<u64>,
    pub usage_used: u64,
    pub usage_size: u64,
    pub session_title: Option<&'a str>,
    pub show_thoughts: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopDelim {
    Comma,
    CloseBrace,
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn push_lit_char(nodes: &mut Vec<FormatNode>, ch: char) {
        if let Some(FormatNode::Literal(last)) = nodes.last_mut() {
            last.push(ch);
        } else {
            nodes.push(FormatNode::Literal(ch.to_string()));
        }
    }

    fn parse_nodes(
        &mut self,
        depth: usize,
        in_conditional: bool,
    ) -> Result<(Vec<FormatNode>, Option<StopDelim>)> {
        if depth > MAX_PARSE_DEPTH {
            return Err(anyhow!(
                "Status bar format exceeds maximum nesting depth ({MAX_PARSE_DEPTH})"
            ));
        }

        let mut nodes = Vec::new();
        while !self.rest().is_empty() {
            if in_conditional {
                if self.rest().starts_with(',') {
                    self.pos += 1;
                    return Ok((nodes, Some(StopDelim::Comma)));
                }
                if self.rest().starts_with('}') {
                    self.pos += 1;
                    return Ok((nodes, Some(StopDelim::CloseBrace)));
                }
            }

            if self.rest().starts_with("%%") {
                self.pos += 2;
                Self::push_lit_char(&mut nodes, '%');
                continue;
            }
            if self.rest().starts_with("%=") {
                if in_conditional {
                    return Err(anyhow!(
                        "Alignment separator '%=' cannot appear inside a conditional '#{{?...}}'"
                    ));
                }
                self.pos += 2;
                nodes.push(FormatNode::AlignSplit);
                continue;
            }
            if self.rest().starts_with("##") {
                self.pos += 2;
                Self::push_lit_char(&mut nodes, '#');
                continue;
            }
            if self.rest().starts_with("#,") {
                self.pos += 2;
                Self::push_lit_char(&mut nodes, ',');
                continue;
            }
            if self.rest().starts_with("#}") {
                self.pos += 2;
                Self::push_lit_char(&mut nodes, '}');
                continue;
            }
            if self.rest().starts_with("#{?") {
                self.pos += 3;
                nodes.push(self.parse_conditional(depth + 1)?);
                continue;
            }
            if self.rest().starts_with("#{") {
                self.pos += 2;
                nodes.push(self.parse_variable()?);
                continue;
            }

            if let Some(ch) = self.next_char() {
                Self::push_lit_char(&mut nodes, ch);
            }
        }

        if in_conditional {
            return Err(anyhow!(
                "Unclosed conditional in status bar format (expected '}}')"
            ));
        }
        Ok((nodes, None))
    }

    fn parse_variable(&mut self) -> Result<FormatNode> {
        let Some(end_rel) = self.rest().find('}') else {
            return Err(anyhow!(
                "Unclosed variable interpolation '#{{...' in status bar format"
            ));
        };
        let name = &self.rest()[..end_rel];
        self.pos += end_rel + 1;
        if name.trim().is_empty() {
            return Err(anyhow!("Empty variable name '#{{}}' in status bar format"));
        }
        let var = StatusVar::parse(name)?;
        Ok(FormatNode::Var(var))
    }

    fn parse_conditional(&mut self, depth: usize) -> Result<FormatNode> {
        let mut cond_end = None;
        for (idx, ch) in self.rest().char_indices() {
            if ch == ',' {
                cond_end = Some(idx);
                break;
            }
            if ch == '}' {
                return Err(anyhow!(
                    "Invalid conditional in status bar format: expected ',' after condition variable"
                ));
            }
        }
        let Some(comma_idx) = cond_end else {
            return Err(anyhow!(
                "Unclosed conditional '#{{?...' in status bar format"
            ));
        };
        let cond_raw = self.rest()[..comma_idx].trim();
        self.pos += comma_idx + 1;

        let (negated, var_name) = if let Some(stripped) = cond_raw.strip_prefix('!') {
            (true, stripped.trim())
        } else {
            (false, cond_raw)
        };
        if var_name.is_empty() {
            return Err(anyhow!(
                "Empty condition variable in status bar format '#{{?...}}'"
            ));
        }
        let var = StatusVar::parse(var_name)?;

        let (then_branch, delim) = self.parse_nodes(depth, true)?;
        let else_branch = match delim {
            Some(StopDelim::CloseBrace) => Vec::new(),
            Some(StopDelim::Comma) => {
                let (els, delim2) = self.parse_nodes(depth, true)?;
                match delim2 {
                    Some(StopDelim::CloseBrace) => els,
                    _ => {
                        return Err(anyhow!(
                            "Invalid conditional in status bar format: unexpected extra ','"
                        ));
                    }
                }
            }
            None => {
                return Err(anyhow!(
                    "Unclosed conditional in status bar format (expected '}}')"
                ));
            }
        };

        Ok(FormatNode::Conditional {
            var,
            negated,
            then_branch,
            else_branch,
        })
    }
}

fn eval_nodes(
    nodes: &[FormatNode],
    ctx: &StatusBarContext<'_>,
    theme: &Theme,
    sep_style: Style,
    sections: &mut Vec<Vec<Span<'static>>>,
) {
    for node in nodes {
        match node {
            FormatNode::Literal(text) => {
                if !text.is_empty()
                    && let Some(cur) = sections.last_mut()
                {
                    cur.push(Span::styled(text.clone(), sep_style));
                }
            }
            FormatNode::Var(var) => {
                let (text, style) = eval_var(*var, ctx, theme);
                if !text.is_empty()
                    && let Some(cur) = sections.last_mut()
                {
                    cur.push(Span::styled(text, style));
                }
            }
            FormatNode::Conditional {
                var,
                negated,
                then_branch,
                else_branch,
            } => {
                let (val, _) = eval_var(*var, ctx, theme);
                let truthy = !val.is_empty() && val != "0";
                let pick_then = if *negated { !truthy } else { truthy };
                let branch = if pick_then { then_branch } else { else_branch };
                eval_nodes(branch, ctx, theme, sep_style, sections);
            }
            FormatNode::AlignSplit => {
                sections.push(Vec::new());
            }
        }
    }
}

fn eval_var(var: StatusVar, ctx: &StatusBarContext<'_>, theme: &Theme) -> (String, Style) {
    match var {
        StatusVar::Status => {
            if ctx.is_generating {
                (
                    format!("{} {}:stop", ctx.spinner, ctx.cancel_label),
                    fg_style(theme.status_busy.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                ("●".to_string(), fg_style(theme.status_idle.color()))
            }
        }
        StatusVar::Spinner => {
            if ctx.is_generating {
                (
                    ctx.spinner.to_string(),
                    fg_style(theme.status_busy.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Busy => {
            if ctx.is_generating {
                (
                    "busy".to_string(),
                    fg_style(theme.status_busy.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Agent => (
            ctx.agent_name.to_string(),
            fg_style(theme.status_agent.color()).add_modifier(Modifier::BOLD),
        ),
        StatusVar::AgentVersion => (
            ctx.agent_version.to_string(),
            fg_style(theme.status_agent.color()),
        ),
        StatusVar::Model => {
            let label = if ctx.model.is_empty() {
                "default-model"
            } else {
                ctx.model
            };
            (label.to_string(), fg_style(theme.status_model.color()))
        }
        StatusVar::Mode => (
            ctx.mode.to_string(),
            fg_style(theme.status_mode.color()),
        ),
        StatusVar::Repo => (
            ctx.repo_name.to_string(),
            fg_style(theme.status_repo.color()),
        ),
        StatusVar::Branch => {
            let label = if ctx.is_git {
                format!("git:{}", ctx.git_branch.unwrap_or("HEAD"))
            } else {
                "dir".to_string()
            };
            (label, fg_style(theme.status_repo.color()))
        }
        StatusVar::GitBranch => {
            let label = if ctx.is_git {
                ctx.git_branch.unwrap_or("HEAD").to_string()
            } else {
                String::new()
            };
            (label, fg_style(theme.status_repo.color()))
        }
        StatusVar::Mcp => {
            let label = if ctx.mcp_mode == "off" {
                "MCP:off".to_string()
            } else if let Some(calls) = ctx.mcp_calls {
                format!("MCP:devacp-repo({}:{calls})", ctx.mcp_mode)
            } else {
                format!("MCP:devacp-repo({})", ctx.mcp_mode)
            };
            let style = if ctx.mcp_calls.unwrap_or(0) > 0 {
                fg_style(theme.status_mcp.color()).add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.status_mcp.color())
            };
            (label, style)
        }
        StatusVar::McpMode => (
            ctx.mcp_mode.to_string(),
            fg_style(theme.status_mcp.color()),
        ),
        StatusVar::McpCalls => {
            let label = ctx
                .mcp_calls
                .map(|c| c.to_string())
                .unwrap_or_default();
            let style = if ctx.mcp_calls.unwrap_or(0) > 0 {
                fg_style(theme.status_mcp.color()).add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.status_mcp.color())
            };
            (label, style)
        }
        StatusVar::Ctx => {
            if ctx.usage_size > 0 {
                let pct = (ctx.usage_used as f64 / ctx.usage_size as f64) * 100.0;
                (
                    format!(
                        "ctx:{}/{} ({pct:.1}%)",
                        format_compact_tokens(ctx.usage_used),
                        format_compact_tokens(ctx.usage_size)
                    ),
                    fg_style(theme.status_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxUsed => {
            if ctx.usage_size > 0 {
                (
                    format_compact_tokens(ctx.usage_used),
                    fg_style(theme.status_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxSize => {
            if ctx.usage_size > 0 {
                (
                    format_compact_tokens(ctx.usage_size),
                    fg_style(theme.status_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxPct => {
            if ctx.usage_size > 0 {
                let pct = (ctx.usage_used as f64 / ctx.usage_size as f64) * 100.0;
                (format!("{pct:.1}%"), fg_style(theme.status_ctx.color()))
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Help => {
            let label = match ctx.help_label {
                Some(key) => format!("{key}:help"),
                None => "/help".to_string(),
            };
            (
                label,
                fg_style(theme.status_help.color()).add_modifier(Modifier::BOLD),
            )
        }
        StatusVar::HelpKey => (
            ctx.help_label.unwrap_or("").to_string(),
            fg_style(theme.status_help.color()).add_modifier(Modifier::BOLD),
        ),
        StatusVar::CancelKey => (
            ctx.cancel_label.to_string(),
            fg_style(theme.status_busy.color()),
        ),
        StatusVar::Session => (
            ctx.session_title.unwrap_or("").to_string(),
            fg_style(theme.status_ctx.color()),
        ),
        StatusVar::Thoughts => (
            if ctx.show_thoughts { "on" } else { "" }.to_string(),
            fg_style(theme.status_ctx.color()),
        ),
    }
}

pub fn fg_style(color: Color) -> Style {
    if color == Color::Reset {
        Style::default()
    } else {
        Style::default().fg(color)
    }
}

pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
#[path = "../tests/unit/status_bar.rs"]
mod tests;
