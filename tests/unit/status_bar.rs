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
        mcp_mode: "http",
        mcp_calls: Some(2),
        usage_used: 9_300,
        usage_size: 1_000_000,
        session_title: Some("Review"),
        show_thoughts: true,
    }
}

#[test]
fn parses_default_format_and_renders_sections() {
    let fmt = StatusBarFormat::default();
    let ctx = sample_ctx();
    let sections = fmt.render_sections(&ctx, &Theme::default());
    assert_eq!(sections.len(), 2);

    let left: String = sections[0].iter().map(|s| s.content.as_ref()).collect();
    let right: String = sections[1].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(
        left,
        " ● OpenCode | opencode/big-pickle | mode:build | ya-agent (git:master) | MCP:devacp-repo(http:2) | ctx:9.3k/1.0M (0.9%)"
    );
    assert_eq!(right, " F1:help");

    let serialized = toml::to_string(&StatusBarConfig::default()).unwrap();
    let decoded: StatusBarConfig = toml::from_str(&serialized).unwrap();
    assert_eq!(decoded.format, fmt);
}

#[test]
fn evaluates_conditionals_negation_nesting_and_escapes() {
    let fmt = StatusBarFormat::parse(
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
    ctx.usage_size = 0;
    ctx.mcp_calls = Some(0);
    let sections2 = fmt.render_sections(&ctx, &Theme::default());
    let left2: String = sections2[0].iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(left2, "RUN#100% none a,b}");

    // Shorthand conditional without else branch + mcp_calls truthiness (0 is falsy, 2 is truthy)
    let mcp_fmt = StatusBarFormat::parse("calls=#{?mcp_calls,#{mcp_calls},none}").unwrap();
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
            StatusBarFormat::parse(bad).is_err(),
            "expected error for invalid format {bad:?}"
        );
    }
}
