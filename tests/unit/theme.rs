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
    assert_eq!(
        ThemeColor::parse("purple").unwrap().color(),
        Color::Magenta
    );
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
        "",
        "   ",
        "banana",
        "#12345",
        "#zzzzzz",
        "256",
        "-1",
        "red\n",
    ] {
        assert!(
            ThemeColor::parse(bad).is_err(),
            "expected error for invalid color {bad:?}"
        );
    }
}

#[test]
fn partial_theme_toml_preserves_defaults_and_round_trips() {
    let theme: Theme = toml::from_str(
        r##"
chat_user_gutter = "#112233"
chat_agent_gutter = "magenta"
chat_thinking_gutter = 240
"##,
    )
    .unwrap();
    assert_eq!(
        theme.chat_user_gutter.color(),
        Color::Rgb(0x11, 0x22, 0x33)
    );
    assert_eq!(theme.chat_agent_gutter.color(), Color::Magenta);
    assert_eq!(theme.chat_thinking_gutter.color(), Color::Indexed(240));
    // Unspecified fields fall back to the built-in Catppuccin Muted defaults.
    assert_eq!(
        theme.chat_thinking_text.color(),
        Color::Rgb(0x93, 0x99, 0xb2)
    );
    assert_eq!(theme.ui_divider.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert_eq!(
        theme.ui_selected_gutter.color(),
        Color::Rgb(0xf9, 0xe2, 0xaf)
    );

    let serialized = toml::to_string(&theme).unwrap();
    let round_trip: Theme = toml::from_str(&serialized).unwrap();
    assert_eq!(theme, round_trip);
}

#[test]
fn default_theme_is_catppuccin_muted_with_backgrounds() {
    let theme = Theme::default();
    assert_eq!(theme, Theme::catppuccin_muted());
    assert_eq!(theme.chat_bg.color(), Color::Rgb(0x1e, 0x1e, 0x2e));
    assert_eq!(theme.ui_panel_bg.color(), Color::Rgb(0x31, 0x32, 0x44));
    assert_eq!(theme.chat_input_bg.color(), Color::Rgb(0x28, 0x28, 0x3a));
    assert_eq!(theme.status_bar_bg.color(), Color::Rgb(0x18, 0x18, 0x25));
    assert_eq!(theme.ui_selected_bg.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert_eq!(theme.modal_bg.color(), Color::Rgb(0x31, 0x32, 0x44));
}

#[test]
fn legacy_theme_toml_without_backgrounds_loads() {
    // A partial config with only a subset of keys must still parse;
    // omitted background and UI keys fall back to the built-in defaults.
    let theme: Theme = toml::from_str(
        r##"
ui_divider = "dark_gray"
ui_text = "white"
ui_selected_fg = "black"
"##,
    )
    .unwrap();
    assert_eq!(theme.ui_divider.color(), Color::DarkGray);
    assert_eq!(theme.ui_text.color(), Color::White);
    assert_eq!(theme.ui_selected_fg.color(), Color::Black);
    // Background fields absent from the partial config keep their defaults.
    assert_eq!(theme.chat_bg.color(), Theme::default().chat_bg.color());
    assert_eq!(theme.modal_bg.color(), Theme::default().modal_bg.color());
}
