// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn parses_named_hex_and_indexed_colors() {
    assert_eq!(ThemeColor::parse("cyan").unwrap().color(), Color::Cyan);
    assert_eq!(
        ThemeColor::parse("dark_gray").unwrap().color(),
        Color::DarkGray
    );
    assert_eq!(
        ThemeColor::parse("dark-grey").unwrap().color(),
        Color::DarkGray
    );
    assert_eq!(
        ThemeColor::parse("bright_cyan").unwrap().color(),
        Color::LightCyan
    );
    assert_eq!(ThemeColor::parse("purple").unwrap().color(), Color::Magenta);
    assert_eq!(ThemeColor::parse("reset").unwrap().color(), Color::Reset);
    assert_eq!(ThemeColor::parse("default").unwrap().color(), Color::Reset);

    assert_eq!(
        ThemeColor::parse("#1a2b3c").unwrap().color(),
        Color::Rgb(0x1a, 0x2b, 0x3c)
    );
    assert_eq!(
        ThemeColor::parse("#abc").unwrap().color(),
        Color::Rgb(0xaa, 0xbb, 0xcc)
    );
    assert_eq!(
        ThemeColor::parse("208").unwrap().color(),
        Color::Indexed(208)
    );
    assert_eq!(
        ThemeColor::parse("color208").unwrap().color(),
        Color::Indexed(208)
    );
    assert_eq!(
        ThemeColor::parse("indexed(208)").unwrap().color(),
        Color::Indexed(208)
    );
}

#[test]
fn rejects_invalid_colors_cleanly() {
    for bad in [
        "", "   ", "banana", "#12345", "#zzzzzz", "256", "-1", "red\n",
    ] {
        assert!(
            ThemeColor::parse(bad).is_err(),
            "expected error for invalid color {bad:?}"
        );
    }
}

#[test]
fn set_color_updates_theme_fields_and_rejects_unknown_keys() {
    let mut theme = Theme::default();
    theme
        .set_color("chat_user_gutter", ThemeColor::parse("#112233").unwrap())
        .unwrap();
    theme
        .set_color("chat_agent_gutter", ThemeColor::parse("magenta").unwrap())
        .unwrap();
    theme
        .set_color("chat_thinking_gutter", ThemeColor::parse("240").unwrap())
        .unwrap();
    theme
        .set_color("ui_command_gutter", ThemeColor::parse("#abcdef").unwrap())
        .unwrap();
    theme
        .set_color("ui_search_match_fg", ThemeColor::parse("#223344").unwrap())
        .unwrap();
    theme
        .set_color("ui_search_match", ThemeColor::parse("#123456").unwrap())
        .unwrap();
    theme
        .set_color("chat_selected_bg", ThemeColor::parse("#334455").unwrap())
        .unwrap();
    theme
        .set_color("modal_selected_fg", ThemeColor::parse("#445566").unwrap())
        .unwrap();

    assert_eq!(theme.chat_user_gutter.color(), Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(theme.chat_agent_gutter.color(), Color::Magenta);
    assert_eq!(theme.chat_thinking_gutter.color(), Color::Indexed(240));
    assert_eq!(
        theme.ui_command_gutter.color(),
        Color::Rgb(0xab, 0xcd, 0xef)
    );
    assert_eq!(
        theme.ui_search_match_fg.color(),
        Color::Rgb(0x22, 0x33, 0x44)
    );
    assert_eq!(theme.ui_search_match.color(), Color::Rgb(0x12, 0x34, 0x56));
    assert_eq!(theme.chat_selected_bg.color(), Color::Rgb(0x33, 0x44, 0x55));
    assert_eq!(
        theme.modal_selected_fg.color(),
        Color::Rgb(0x44, 0x55, 0x66)
    );
    assert_eq!(theme.ui_divider.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert!(
        theme
            .set_color("nonexistent_key", ThemeColor::parse("red").unwrap())
            .is_err()
    );
}

#[test]
fn default_theme_is_catppuccin_muted_with_backgrounds() {
    let theme = Theme::default();
    assert_eq!(theme, Theme::catppuccin_muted());
    assert_eq!(theme.chat_bg.color(), Color::Rgb(0x1e, 0x1e, 0x2e));
    assert_eq!(theme.chat_system_text.color(), Color::Rgb(0xc1, 0xc6, 0xd6));
    assert_eq!(theme.ui_panel_bg.color(), Color::Rgb(0x31, 0x32, 0x44));
    assert_eq!(theme.chat_input_bg.color(), Color::Rgb(0x28, 0x28, 0x3a));
    assert_eq!(theme.status_bar_bg.color(), Color::Rgb(0x18, 0x18, 0x25));
    assert_eq!(theme.ui_selected_bg.color(), Color::Rgb(0x89, 0xb4, 0xfa));
    assert_eq!(theme.chat_selected_bg.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert_eq!(theme.modal_bg.color(), Color::Rgb(0x31, 0x32, 0x44));
    assert_eq!(
        theme.modal_selected_fg.color(),
        Color::Rgb(0x1e, 0x1e, 0x2e)
    );
    assert_eq!(
        theme.ui_command_gutter.color(),
        Color::Rgb(0xf5, 0xc2, 0xe7)
    );
    assert_eq!(
        theme.ui_search_match_fg.color(),
        Color::Rgb(0x1e, 0x1e, 0x2e)
    );
    assert_eq!(theme.ui_search_match.color(), Color::Rgb(0xf9, 0xe2, 0xaf));
}

#[test]
fn partial_theme_rc_preserves_default_backgrounds() {
    let cfg = crate::config::AppConfig::from_rc_str(
        r#"
color ui_divider "dark_gray"
color ui_text "white"
color ui_selected_fg "black"
"#,
        None,
    )
    .unwrap();
    let theme = cfg.theme;
    assert_eq!(theme.ui_divider.color(), Color::DarkGray);
    assert_eq!(theme.ui_text.color(), Color::White);
    assert_eq!(theme.ui_selected_fg.color(), Color::Black);
    assert_eq!(theme.chat_bg.color(), Theme::default().chat_bg.color());
    assert_eq!(theme.modal_bg.color(), Theme::default().modal_bg.color());
}
