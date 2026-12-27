// SPDX-License-Identifier: GPL-2.0-or-later

use crate::sandbox::SandboxLiveState;
use crate::theme::Theme;
use anyhow::{Result, anyhow};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) const DEFAULT_CHAT_STATUS_BAR_FORMAT: &str = " #{agent} | #{model} | mode:#{mode} | #{repo} (#{branch}#{?git_status, #{git_status},}) | #{mcp} [#{access}]#{?sandbox, | #{sandbox},}#{?refs, | #{refs},}#{?checkpoints, | #{checkpoints},}#{?plan, | #{plan},}#{?ctx, | #{ctx},}%= #{help}";
pub(crate) const DEFAULT_INDEX_STATUS_BAR_FORMAT: &str = " #{mode} | #{folder} | #{messages} | sort:#{sort}#{?del, | del:#{del},}#{?limit, | limit:#{limit},} | agent:#{agent} (#{agent_status})%= #{help}";

const MAX_PARSE_DEPTH: usize = 8;

/// Template variable contract shared by chat and index status bar formats.
pub(crate) trait FormatVar: Copy + Eq + std::fmt::Debug {
    const DEFAULT_FORMAT: &'static str;
    fn parse_var(name: &str) -> Result<Self>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusVar {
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
    GitStatus,
    Sandbox,
    SandboxName,
    SandboxState,
    SandboxOs,
    SandboxArch,
    Refs,
    RefsCount,
    Mcp,
    McpMode,
    McpCalls,
    Access,
    Checkpoints,
    Plan,
    Ctx,
    CtxUsed,
    CtxSize,
    CtxPct,
    CtxBar,
    Cost,
    Help,
    HelpKey,
    CancelKey,
    Session,
    Thoughts,
}

impl StatusVar {
    pub(crate) fn parse(name: &str) -> Result<Self> {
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
            "git_status" => Ok(Self::GitStatus),
            "sandbox" => Ok(Self::Sandbox),
            "sandbox_name" => Ok(Self::SandboxName),
            "sandbox_state" => Ok(Self::SandboxState),
            "sandbox_os" => Ok(Self::SandboxOs),
            "sandbox_arch" => Ok(Self::SandboxArch),
            "refs" => Ok(Self::Refs),
            "refs_count" => Ok(Self::RefsCount),
            "mcp" => Ok(Self::Mcp),
            "mcp_mode" => Ok(Self::McpMode),
            "mcp_calls" => Ok(Self::McpCalls),
            "access" => Ok(Self::Access),
            "checkpoints" => Ok(Self::Checkpoints),
            "plan" => Ok(Self::Plan),
            "ctx" => Ok(Self::Ctx),
            "ctx_used" => Ok(Self::CtxUsed),
            "ctx_size" => Ok(Self::CtxSize),
            "ctx_pct" => Ok(Self::CtxPct),
            "ctx_bar" => Ok(Self::CtxBar),
            "cost" => Ok(Self::Cost),
            "help" => Ok(Self::Help),
            "help_key" => Ok(Self::HelpKey),
            "cancel_key" => Ok(Self::CancelKey),
            "session" => Ok(Self::Session),
            "thoughts" => Ok(Self::Thoughts),
            other => Err(anyhow!("Unknown status bar variable '#{{{other}}}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexStatusVar {
    Mode,
    Messages,
    Folder,
    Sort,
    Del,
    Limit,
    Agent,
    AgentStatus,
    Help,
    HelpKey,
}

impl IndexStatusVar {
    pub(crate) fn parse(name: &str) -> Result<Self> {
        match name.trim() {
            "mode" => Ok(Self::Mode),
            "messages" => Ok(Self::Messages),
            "folder" => Ok(Self::Folder),
            "sort" => Ok(Self::Sort),
            "del" => Ok(Self::Del),
            "limit" => Ok(Self::Limit),
            "agent" => Ok(Self::Agent),
            "agent_status" => Ok(Self::AgentStatus),
            "help" => Ok(Self::Help),
            "help_key" => Ok(Self::HelpKey),
            other => Err(anyhow!("Unknown index status bar variable '#{{{other}}}'")),
        }
    }
}

impl FormatVar for StatusVar {
    const DEFAULT_FORMAT: &'static str = DEFAULT_CHAT_STATUS_BAR_FORMAT;

    fn parse_var(name: &str) -> Result<Self> {
        Self::parse(name)
    }
}

impl FormatVar for IndexStatusVar {
    const DEFAULT_FORMAT: &'static str = DEFAULT_INDEX_STATUS_BAR_FORMAT;

    fn parse_var(name: &str) -> Result<Self> {
        Self::parse(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormatNode<V> {
    Literal(String),
    Var(V),
    Conditional {
        var: V,
        negated: bool,
        then_branch: Vec<FormatNode<V>>,
        else_branch: Vec<FormatNode<V>>,
    },
    AlignSplit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormatTemplate<V> {
    raw: String,
    nodes: Vec<FormatNode<V>>,
}

pub(crate) type ChatStatusBarFormat = FormatTemplate<StatusVar>;
pub(crate) type IndexStatusBarFormat = FormatTemplate<IndexStatusVar>;

impl<V: FormatVar> FormatTemplate<V> {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        if raw.chars().any(|c| c.is_control()) {
            return Err(anyhow!(
                "Invalid status bar format: control characters are not allowed"
            ));
        }
        let mut parser = Parser { src: raw, pos: 0 };
        let (nodes, delim) = parser.parse_nodes::<V>(0, false)?;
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

    pub(crate) fn render_sections_with<F>(&self, theme: &Theme, eval: F) -> Vec<Vec<Span<'static>>>
    where
        F: Fn(V) -> (String, Style),
    {
        let mut sections: Vec<Vec<Span<'static>>> = vec![Vec::new()];
        let sep_style = fg_style(theme.status_bar_separator.color());
        eval_nodes(&self.nodes, &eval, sep_style, &mut sections);
        sections
    }
}

impl ChatStatusBarFormat {
    pub(crate) fn render_sections(
        &self,
        ctx: &StatusBarContext<'_>,
        theme: &Theme,
    ) -> Vec<Vec<Span<'static>>> {
        self.render_sections_with(theme, |var| eval_var(var, ctx, theme))
    }
}

impl IndexStatusBarFormat {
    pub(crate) fn render_sections(
        &self,
        ctx: &IndexStatusBarContext<'_>,
        theme: &Theme,
    ) -> Vec<Vec<Span<'static>>> {
        self.render_sections_with(theme, |var| eval_index_var(var, ctx, theme))
    }
}

impl<V: FormatVar> Default for FormatTemplate<V> {
    fn default() -> Self {
        #[expect(
            clippy::expect_used,
            reason = "V::DEFAULT_FORMAT is a statically valid template constant"
        )]
        Self::parse(V::DEFAULT_FORMAT).expect("valid default status bar format")
    }
}

impl<V> Serialize for FormatTemplate<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de, V: FormatVar> Deserialize<'de> for FormatTemplate<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        FormatTemplate::<V>::parse(&s).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub(crate) struct StatusBarConfig {
    #[serde(default)]
    pub chat_format: ChatStatusBarFormat,
    #[serde(default)]
    pub index_format: IndexStatusBarFormat,
}

pub(crate) struct StatusBarContext<'a> {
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
    pub git_status: Option<&'a str>,
    pub sandbox_name: Option<&'a str>,
    pub sandbox_state: SandboxLiveState,
    pub sandbox_os: Option<&'a str>,
    pub sandbox_arch: Option<&'a str>,
    pub refs_count: usize,
    pub mcp_mode: &'a str,
    pub mcp_calls: Option<u64>,
    pub mcp_access: &'a str,
    pub checkpoint_count: usize,
    pub plan_summary: Option<&'a str>,
    pub usage_used: u64,
    pub usage_size: u64,
    pub usage_cost: Option<&'a str>,
    pub session_title: Option<&'a str>,
    pub show_thoughts: bool,
}

pub(crate) struct IndexStatusBarContext<'a> {
    pub mode: &'a str,
    pub folder_name: &'a str,
    pub messages: usize,
    pub sort: &'a str,
    pub marked_delete: usize,
    pub limit_query: &'a str,
    pub agent_name: &'a str,
    pub agent_status: &'a str,
    pub help_label: Option<&'a str>,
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
        self.src.get(self.pos..).unwrap_or_default()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.rest().chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn push_lit_char<V>(nodes: &mut Vec<FormatNode<V>>, ch: char) {
        if let Some(FormatNode::Literal(last)) = nodes.last_mut() {
            last.push(ch);
        } else {
            nodes.push(FormatNode::Literal(ch.to_string()));
        }
    }

    fn parse_nodes<V: FormatVar>(
        &mut self,
        depth: usize,
        in_conditional: bool,
    ) -> Result<(Vec<FormatNode<V>>, Option<StopDelim>)> {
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
                nodes.push(self.parse_conditional::<V>(depth + 1)?);
                continue;
            }
            if self.rest().starts_with("#{") {
                self.pos += 2;
                nodes.push(self.parse_variable::<V>()?);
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

    fn parse_variable<V: FormatVar>(&mut self) -> Result<FormatNode<V>> {
        let Some((name, _)) = self.rest().split_once('}') else {
            return Err(anyhow!(
                "Unclosed variable interpolation '#{{...' in status bar format"
            ));
        };
        let end_rel = name.len();
        self.pos += end_rel + 1;
        if name.trim().is_empty() {
            return Err(anyhow!("Empty variable name '#{{}}' in status bar format"));
        }
        let var = V::parse_var(name)?;
        Ok(FormatNode::Var(var))
    }

    fn parse_conditional<V: FormatVar>(&mut self, depth: usize) -> Result<FormatNode<V>> {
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
        let cond_raw = self.rest().get(..comma_idx).unwrap_or_default().trim();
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
        let var = V::parse_var(var_name)?;

        let (then_branch, delim) = self.parse_nodes::<V>(depth, true)?;
        let else_branch = match delim {
            Some(StopDelim::CloseBrace) => Vec::new(),
            Some(StopDelim::Comma) => {
                let (els, delim2) = self.parse_nodes::<V>(depth, true)?;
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

fn eval_nodes<V: FormatVar, F>(
    nodes: &[FormatNode<V>],
    eval: &F,
    sep_style: Style,
    sections: &mut Vec<Vec<Span<'static>>>,
) where
    F: Fn(V) -> (String, Style),
{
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
                let (text, style) = eval(*var);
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
                let (val, _) = eval(*var);
                let truthy = !val.is_empty() && val != "0";
                let pick_then = if *negated { !truthy } else { truthy };
                let branch = if pick_then { then_branch } else { else_branch };
                eval_nodes(branch, eval, sep_style, sections);
            }
            FormatNode::AlignSplit => {
                sections.push(Vec::new());
            }
        }
    }
}

fn eval_help_var(help_label: Option<&str>, theme: &Theme) -> (String, Style) {
    let label = match help_label {
        Some(key) => format!("{key}:help"),
        None => "/help".to_string(),
    };
    (
        label,
        fg_style(theme.status_bar_help.color()).add_modifier(Modifier::BOLD),
    )
}

fn eval_help_key_var(help_label: Option<&str>, theme: &Theme) -> (String, Style) {
    (
        help_label.unwrap_or("").to_string(),
        fg_style(theme.status_bar_help.color()).add_modifier(Modifier::BOLD),
    )
}

fn sandbox_state_style(state: SandboxLiveState, theme: &Theme) -> Style {
    match state {
        SandboxLiveState::Active => fg_style(theme.status_ok.color()).add_modifier(Modifier::BOLD),
        SandboxLiveState::Starting => fg_style(theme.status_running.color()),
        SandboxLiveState::Idle => fg_style(theme.status_pending.color()),
        SandboxLiveState::Error => {
            fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD)
        }
    }
}

fn eval_index_var(
    var: IndexStatusVar,
    ctx: &IndexStatusBarContext<'_>,
    theme: &Theme,
) -> (String, Style) {
    match var {
        IndexStatusVar::Mode => (
            ctx.mode.to_string(),
            fg_style(theme.status_bar_mode.color()).add_modifier(Modifier::BOLD),
        ),
        IndexStatusVar::Messages => (
            ctx.messages.to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        IndexStatusVar::Folder => (
            ctx.folder_name.to_string(),
            fg_style(theme.status_bar_repo.color()),
        ),
        IndexStatusVar::Sort => (
            ctx.sort.to_string(),
            fg_style(theme.status_bar_model.color()),
        ),
        IndexStatusVar::Del => {
            if ctx.marked_delete > 0 {
                (
                    ctx.marked_delete.to_string(),
                    fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        IndexStatusVar::Limit => (
            ctx.limit_query.to_string(),
            fg_style(theme.status_bar_mode.color()),
        ),
        IndexStatusVar::Agent => (
            ctx.agent_name.to_string(),
            fg_style(theme.status_bar_agent.color()).add_modifier(Modifier::BOLD),
        ),
        IndexStatusVar::AgentStatus => (
            ctx.agent_status.to_string(),
            fg_style(theme.status_bar_agent.color()),
        ),
        IndexStatusVar::Help => eval_help_var(ctx.help_label, theme),
        IndexStatusVar::HelpKey => eval_help_key_var(ctx.help_label, theme),
    }
}

fn eval_var(var: StatusVar, ctx: &StatusBarContext<'_>, theme: &Theme) -> (String, Style) {
    match var {
        StatusVar::Status => {
            if ctx.is_generating {
                (
                    format!("{} {}:stop", ctx.spinner, ctx.cancel_label),
                    fg_style(theme.status_running.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                ("●".to_string(), fg_style(theme.status_ok.color()))
            }
        }
        StatusVar::Spinner => {
            if ctx.is_generating {
                (
                    ctx.spinner.to_string(),
                    fg_style(theme.status_running.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Busy => {
            if ctx.is_generating {
                (
                    "busy".to_string(),
                    fg_style(theme.status_running.color()).add_modifier(Modifier::BOLD),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Agent => (
            ctx.agent_name.to_string(),
            fg_style(theme.status_bar_agent.color()).add_modifier(Modifier::BOLD),
        ),
        StatusVar::AgentVersion => (
            ctx.agent_version.to_string(),
            fg_style(theme.status_bar_agent.color()),
        ),
        StatusVar::Model => {
            let label = if ctx.model.is_empty() {
                "default-model"
            } else {
                ctx.model
            };
            (label.to_string(), fg_style(theme.status_bar_model.color()))
        }
        StatusVar::Mode => (
            ctx.mode.to_string(),
            fg_style(theme.status_bar_mode.color()),
        ),
        StatusVar::Repo => (
            ctx.repo_name.to_string(),
            fg_style(theme.status_bar_repo.color()),
        ),
        StatusVar::Branch => {
            let label = if ctx.is_git {
                format!("git:{}", ctx.git_branch.unwrap_or("HEAD"))
            } else {
                "dir".to_string()
            };
            (label, fg_style(theme.status_bar_repo.color()))
        }
        StatusVar::GitBranch => {
            let label = if ctx.is_git {
                ctx.git_branch.unwrap_or("HEAD").to_string()
            } else {
                String::new()
            };
            (label, fg_style(theme.status_bar_repo.color()))
        }
        StatusVar::GitStatus => (
            ctx.git_status.unwrap_or("").to_string(),
            fg_style(theme.status_bar_mode.color()),
        ),
        StatusVar::Sandbox => {
            let label = match ctx.sandbox_name {
                Some(name) if !name.is_empty() => {
                    format!("sandbox:{name} ({})", ctx.sandbox_state.as_str())
                }
                _ => String::new(),
            };
            (label, sandbox_state_style(ctx.sandbox_state, theme))
        }
        StatusVar::SandboxName => (
            ctx.sandbox_name.unwrap_or("").to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        StatusVar::SandboxState => {
            let label = match ctx.sandbox_name {
                Some(name) if !name.is_empty() => ctx.sandbox_state.as_str().to_string(),
                _ => String::new(),
            };
            (label, sandbox_state_style(ctx.sandbox_state, theme))
        }
        StatusVar::SandboxOs => (
            ctx.sandbox_os.unwrap_or("").to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        StatusVar::SandboxArch => (
            ctx.sandbox_arch.unwrap_or("").to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        StatusVar::Refs => {
            let label = if ctx.refs_count > 0 {
                format!("refs:{}", ctx.refs_count)
            } else {
                String::new()
            };
            (label, fg_style(theme.status_bar_mcp.color()))
        }
        StatusVar::RefsCount => {
            let label = if ctx.refs_count > 0 {
                ctx.refs_count.to_string()
            } else {
                String::new()
            };
            (label, fg_style(theme.status_bar_mcp.color()))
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
                fg_style(theme.status_bar_mcp.color()).add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.status_bar_mcp.color())
            };
            (label, style)
        }
        StatusVar::McpMode => (
            ctx.mcp_mode.to_string(),
            fg_style(theme.status_bar_mcp.color()),
        ),
        StatusVar::McpCalls => {
            let label = ctx.mcp_calls.map(|c| c.to_string()).unwrap_or_default();
            let style = if ctx.mcp_calls.unwrap_or(0) > 0 {
                fg_style(theme.status_bar_mcp.color()).add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.status_bar_mcp.color())
            };
            (label, style)
        }
        StatusVar::Access => {
            let style = if ctx.mcp_access == "edit" {
                fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD)
            } else {
                fg_style(theme.status_bar_mcp.color())
            };
            (ctx.mcp_access.to_string(), style)
        }
        StatusVar::Checkpoints => {
            let label = if ctx.checkpoint_count > 0 {
                format!("cp:{}", ctx.checkpoint_count)
            } else {
                String::new()
            };
            (label, fg_style(theme.status_bar_mode.color()))
        }
        StatusVar::Plan => (
            ctx.plan_summary.unwrap_or("").to_string(),
            fg_style(theme.chat_plan_gutter.color()),
        ),
        StatusVar::Ctx => {
            if ctx.usage_size > 0 {
                let pct = (ctx.usage_used as f64 / ctx.usage_size as f64) * 100.0;
                (
                    format!(
                        "ctx:{}/{} ({pct:.1}%)",
                        format_compact_tokens(ctx.usage_used),
                        format_compact_tokens(ctx.usage_size)
                    ),
                    ctx_usage_style(pct, theme),
                )
            } else if ctx.usage_used > 0 {
                (
                    format!("ctx:{}", format_compact_tokens(ctx.usage_used)),
                    fg_style(theme.status_bar_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxUsed => {
            if ctx.usage_size > 0 || ctx.usage_used > 0 {
                (
                    format_compact_tokens(ctx.usage_used),
                    fg_style(theme.status_bar_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxSize => {
            if ctx.usage_size > 0 {
                (
                    format_compact_tokens(ctx.usage_size),
                    fg_style(theme.status_bar_ctx.color()),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxPct => {
            if ctx.usage_size > 0 {
                let pct = (ctx.usage_used as f64 / ctx.usage_size as f64) * 100.0;
                (format!("{pct:.1}%"), ctx_usage_style(pct, theme))
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::CtxBar => {
            if ctx.usage_size > 0 {
                let pct = (ctx.usage_used as f64 / ctx.usage_size as f64) * 100.0;
                (
                    format_ctx_bar(ctx.usage_used, ctx.usage_size),
                    ctx_usage_style(pct, theme),
                )
            } else {
                (String::new(), Style::default())
            }
        }
        StatusVar::Cost => (
            ctx.usage_cost.unwrap_or("").to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        StatusVar::Help => eval_help_var(ctx.help_label, theme),
        StatusVar::HelpKey => eval_help_key_var(ctx.help_label, theme),
        StatusVar::CancelKey => (
            ctx.cancel_label.to_string(),
            fg_style(theme.status_running.color()),
        ),
        StatusVar::Session => (
            ctx.session_title.unwrap_or("").to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
        StatusVar::Thoughts => (
            if ctx.show_thoughts { "on" } else { "" }.to_string(),
            fg_style(theme.status_bar_ctx.color()),
        ),
    }
}

pub(crate) fn ctx_usage_style(pct: f64, theme: &Theme) -> Style {
    if pct >= 85.0 {
        fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD)
    } else if pct >= 70.0 {
        fg_style(theme.status_warning.color()).add_modifier(Modifier::BOLD)
    } else {
        fg_style(theme.status_bar_ctx.color())
    }
}

pub(crate) fn format_pct_bar(pct: f64) -> String {
    const CELLS: usize = 8;
    let ratio = (pct / 100.0).clamp(0.0, 1.0);
    let filled = (ratio * CELLS as f64).round() as usize;
    format!("[{}{}]", "█".repeat(filled), "░".repeat(CELLS - filled))
}

pub(crate) fn format_ctx_bar(used: u64, size: u64) -> String {
    if size == 0 {
        return String::new();
    }
    format_pct_bar((used as f64 / size as f64) * 100.0)
}

pub(crate) fn fg_style(color: Color) -> Style {
    if color == Color::Reset {
        Style::default()
    } else {
        Style::default().fg(color)
    }
}

pub(crate) fn format_compact_tokens(tokens: u64) -> String {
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
