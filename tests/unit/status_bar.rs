// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn sample_ctx() -> StatusBarContext<'static> {
    StatusBarContext {
        is_generating: false,
        spinner: "⠋",
        cancel_label: "Esc",
        help_label: Some("F1"),
        agent_name: "OpenCode",
        agent_version: "2.4.5",
        model: "opencode/big-pickle",
        mode: "build",
        repo_name: "ya-agent",
        is_git: true,
        git_branch: Some("master"),
        git_status: Some("+2/-1"),
        sandbox_name: Some("rust"),
        sandbox_state: SandboxLiveState::Active,
        sandbox_os: Some("linux"),
        sandbox_arch: Some("amd64"),
        refs_count: 1,
        mcp_mode: "http",
        mcp_calls: Some(2),
        mcp_access: "edit",
        checkpoint_count: 3,
        plan_summary: None,
        usage_used: 9_300,
        usage_size: 1_000_000,
        usage_cost: Some("$0.04"),
        session_title: Some("Review"),
        show_thoughts: true,
    }
}

#[test]
fn parses_default_format_and_renders_sections() {
    let fmt = ChatStatusBarFormat::default();
    let ctx = sample_ctx();
    let sections = fmt.render_sections(&ctx, &Theme::default());
    assert_eq!(sections.len(), 2);

    let left: String = sections[0].iter().map(|s| s.content.as_ref()).collect();
    let right: String = sections[1].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        left,
        " OpenCode | opencode/big-pickle | mode:build | ya-agent (git:master +2/-1) | MCP:devacp-repo(http:2) [edit] | sandbox:rust (active) | refs:1 | cp:3 | ctx:9.3k/1.0M (0.9%)"
    );
    assert_eq!(right, " F1:help");

    let cfg = crate::config::AppConfig::from_rc_str(
        &format!(
            "set chat_format = \"{}\"\n",
            DEFAULT_CHAT_STATUS_BAR_FORMAT.replace('"', "\\\"")
        ),
        None,
    )
    .unwrap();
    assert_eq!(cfg.status_bar.chat_format, fmt);
    assert_eq!(cfg.status_bar.index_format, IndexStatusBarFormat::default());

    let cockpit_fmt = ChatStatusBarFormat::parse(
        "#{git_status}|#{sandbox_name}:#{sandbox_state}|#{sandbox_os}/#{sandbox_arch}|#{refs_count}|#{access}|#{checkpoints}",
    )
    .unwrap();
    let rendered_cockpit: String = cockpit_fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(
        rendered_cockpit,
        "+2/-1|rust:active|linux/amd64|1|edit|cp:3"
    );

    let empty_plat_ctx = StatusBarContext {
        sandbox_os: None,
        sandbox_arch: None,
        ..ctx
    };
    let cond_fmt = ChatStatusBarFormat::parse(
        "#{?sandbox_os,#{sandbox_os},none}/#{?sandbox_arch,#{sandbox_arch},none}",
    )
    .unwrap();
    let rendered_empty: String = cond_fmt.render_sections(&empty_plat_ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(rendered_empty, "none/none");
}

#[test]
fn evaluates_conditionals_negation_nesting_and_escapes() {
    let fmt = ChatStatusBarFormat::parse(
        "#{?!busy,OK,RUN}##100%% #{?ctx,used=#{ctx_used}#{?git_branch, on #{git_branch},},none} a#,b#}%=#{help_key}",
    )
    .unwrap();

    let mut ctx = sample_ctx();
    let sections = fmt.render_sections(&ctx, &Theme::default());
    let left: String = sections[0].iter().map(|s| s.content.as_ref()).collect();
    let right: String = sections[1].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(left, "OK#100% used=9.3k on master a,b}");
    assert_eq!(right, "F1");

    ctx.is_generating = true;
    ctx.usage_used = 0;
    ctx.usage_size = 0;
    ctx.mcp_calls = Some(0);
    let sections2 = fmt.render_sections(&ctx, &Theme::default());
    let left2: String = sections2[0].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(left2, "RUN#100% none a,b}");

    // Shorthand conditional without else branch + mcp_calls truthiness (0 is falsy, 2 is truthy)
    let mcp_fmt = ChatStatusBarFormat::parse("calls=#{?mcp_calls,#{mcp_calls},none}").unwrap();
    assert_eq!(
        mcp_fmt.render_sections(&ctx, &Theme::default())[0]
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>(),
        "calls=none"
    );
    ctx.mcp_calls = Some(3);
    assert_eq!(
        mcp_fmt.render_sections(&ctx, &Theme::default())[0]
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>(),
        "calls=3"
    );

    let theme = Theme::default();

    ctx.sandbox_state = SandboxLiveState::Active;
    let s_fmt = ChatStatusBarFormat::parse("#{sandbox}|#{sandbox_state}").unwrap();
    let active_spans = &s_fmt.render_sections(&ctx, &theme)[0];
    assert_eq!(
        active_spans[0].style,
        fg_style(theme.status_ok.color()).add_modifier(Modifier::BOLD)
    );
    assert_eq!(
        active_spans[2].style,
        fg_style(theme.status_ok.color()).add_modifier(Modifier::BOLD)
    );

    ctx.sandbox_state = SandboxLiveState::Starting;
    let starting_spans = &s_fmt.render_sections(&ctx, &theme)[0];
    let starting: String = starting_spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(starting, "sandbox:rust (starting)|starting");
    assert_eq!(
        starting_spans[0].style,
        fg_style(theme.status_running.color())
    );
    assert_eq!(
        starting_spans[2].style,
        fg_style(theme.status_running.color())
    );

    ctx.sandbox_state = SandboxLiveState::Idle;
    let idle_spans = &s_fmt.render_sections(&ctx, &theme)[0];
    assert_eq!(idle_spans[0].style, fg_style(theme.status_pending.color()));
    assert_eq!(idle_spans[2].style, fg_style(theme.status_pending.color()));

    ctx.sandbox_state = SandboxLiveState::Error;
    let err_spans = &s_fmt.render_sections(&ctx, &theme)[0];
    let err_text: String = err_spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(err_text, "sandbox:rust (error)|error");
    assert_eq!(
        err_spans[0].style,
        fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD)
    );
    assert_eq!(
        err_spans[2].style,
        fg_style(theme.status_error.color()).add_modifier(Modifier::BOLD)
    );
}

#[test]
fn rejects_invalid_format_strings_clearly() {
    for bad in [
        "#{bogus}",
        "#{agent",
        "#{}",
        "#{?ctx,a",
        "#{?ctx}",
        "#{?bogus,a,b}",
        "#{?ctx,a,b,c}",
        "#{?ctx,%=,}",
        "hello\nworld",
        "hello\x1b[31m",
        "#{?a,#{?b,#{?c,#{?d,#{?e,#{?f,#{?g,#{?h,#{?i,x,y},y},y},y},y},y},y},y},y}",
    ] {
        assert!(
            ChatStatusBarFormat::parse(bad).is_err(),
            "expected error for invalid format {bad:?}"
        );
    }
}

fn sample_index_ctx() -> IndexStatusBarContext<'static> {
    IndexStatusBarContext {
        mode: "Sessions",
        folder_name: "All",
        messages: 4,
        sort: "threads",
        marked_delete: 0,
        limit_query: "",
        agent_name: "opencode",
        agent_status: "idle",
        help_label: Some("F1"),
    }
}

#[test]
fn parses_and_renders_index_status_bar_format() {
    let fmt = IndexStatusBarFormat::default();
    let mut ctx = sample_index_ctx();
    let sections = fmt.render_sections(&ctx, &Theme::default());
    assert_eq!(sections.len(), 2);

    let left: String = sections[0].iter().map(|s| s.content.as_ref()).collect();
    let right: String = sections[1].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        left,
        " Sessions | All | 4 | sort:threads | agent:opencode (idle)"
    );
    assert_eq!(right, " F1:help");

    ctx.mode = "Memories";
    ctx.folder_name = "devacp";
    ctx.messages = 0;
    ctx.sort = "date-desc";
    ctx.marked_delete = 2;
    ctx.limit_query = "~t sqlite";
    let sections2 = fmt.render_sections(&ctx, &Theme::default());
    let left2: String = sections2[0].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        left2,
        " Memories | devacp | 0 | sort:date-desc | del:2 | limit:~t sqlite | agent:opencode (idle)"
    );

    let cond_fmt = IndexStatusBarFormat::parse(
        "#{mode} (#{agent}):#{?messages,#{messages} items,empty}%=#{help_key}",
    )
    .unwrap();
    let c0: String = cond_fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(c0, "Memories (opencode):empty");
    ctx.messages = 3;
    let c3: String = cond_fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(c3, "Memories (opencode):3 items");

    for bad in ["#{ctx}", "#{spinner}", "#{bogus}", "#{?model,a,b}"] {
        assert!(
            IndexStatusBarFormat::parse(bad).is_err(),
            "expected error for invalid index format {bad:?}"
        );
    }
}

#[test]
fn renders_used_tokens_even_when_context_size_is_unknown() {
    let mut ctx = sample_ctx();
    ctx.usage_used = 9_300;
    ctx.usage_size = 0;

    let fmt =
        ChatStatusBarFormat::parse("#{ctx}|#{ctx_used}|#{ctx_size}|#{ctx_pct}|#{?ctx,yes,no}")
            .unwrap();
    let rendered: String = fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(rendered, "ctx:9.3k|9.3k|||yes");
}

#[test]
fn renders_cost_variable_and_conditional() {
    let mut ctx = sample_ctx();
    let fmt = ChatStatusBarFormat::parse("#{?cost,cost=#{cost},free}").unwrap();
    let with_cost: String = fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(with_cost, "cost=$0.04");

    ctx.usage_cost = None;
    let without_cost: String = fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(without_cost, "free");
}

#[test]
fn renders_plan_variable_and_conditional() {
    let mut ctx = sample_ctx();
    let fmt = ChatStatusBarFormat::parse("#{?plan, | #{plan},}").unwrap();
    let empty: String = fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(empty, "");

    ctx.plan_summary = Some("plan:2/5(+1)");
    let active: String = fmt.render_sections(&ctx, &Theme::default())[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(active, " | plan:2/5(+1)");
}

#[test]
fn renders_ctx_bar_and_applies_usage_thresholds() {
    use ratatui::style::Modifier;

    let theme = Theme::default();
    let fmt = ChatStatusBarFormat::parse("#{ctx}|#{ctx_pct}|#{ctx_bar}").unwrap();
    let mut ctx = sample_ctx();

    // Unknown window size hides pct and bar.
    ctx.usage_size = 0;
    ctx.usage_used = 1_000;
    let unknown: String = fmt.render_sections(&ctx, &theme)[0]
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(unknown, "ctx:1.0k||");
    assert_eq!(format_ctx_bar(1_000, 0), "");

    // Exact bar rendering across 0%, 50%, and 100%.
    assert_eq!(format_ctx_bar(0, 100), "[░░░░░░░░]");
    assert_eq!(format_ctx_bar(50, 100), "[████░░░░]");
    assert_eq!(format_ctx_bar(100, 100), "[████████]");

    // Below 70%: normal ctx color, not bold.
    ctx.usage_size = 100_000;
    ctx.usage_used = 50_000;
    let low_spans = &fmt.render_sections(&ctx, &theme)[0];
    assert_eq!(low_spans[0].style.fg, Some(theme.status_bar_ctx.color()));
    assert!(!low_spans[0].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(low_spans[2].content.as_ref(), "50.0%");
    assert_eq!(low_spans[2].style.fg, Some(theme.status_bar_ctx.color()));
    assert_eq!(low_spans[4].content.as_ref(), "[████░░░░]");
    assert_eq!(low_spans[4].style.fg, Some(theme.status_bar_ctx.color()));

    // 70–84%: bold warning style.
    ctx.usage_used = 75_000;
    let warn_spans = &fmt.render_sections(&ctx, &theme)[0];
    for idx in [0, 2, 4] {
        assert_eq!(warn_spans[idx].style.fg, Some(theme.status_warning.color()));
        assert!(warn_spans[idx].style.add_modifier.contains(Modifier::BOLD));
    }

    // >=85%: bold error style.
    ctx.usage_used = 90_000;
    let err_spans = &fmt.render_sections(&ctx, &theme)[0];
    for idx in [0, 2, 4] {
        assert_eq!(err_spans[idx].style.fg, Some(theme.status_error.color()));
        assert!(err_spans[idx].style.add_modifier.contains(Modifier::BOLD));
    }
}
