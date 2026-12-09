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
prompt_gutter = "#112233"
agent_gutter = "magenta"
thinking_gutter = 240
"##,
    )
    .unwrap();
    assert_eq!(theme.prompt_gutter.color(), Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(theme.agent_gutter.color(), Color::Magenta);
    assert_eq!(theme.thinking_gutter.color(), Color::Indexed(240));
    // Unspecified fields fall back to the built-in Catppuccin Muted defaults.
    assert_eq!(theme.thinking_text.color(), Color::Rgb(0x93, 0x99, 0xb2));
    assert_eq!(theme.divider.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert_eq!(theme.selected_gutter.color(), Color::Rgb(0xf9, 0xe2, 0xaf));

    let serialized = toml::to_string(&theme).unwrap();
    let round_trip: Theme = toml::from_str(&serialized).unwrap();
    assert_eq!(theme, round_trip);
}

#[test]
fn default_theme_is_catppuccin_muted_with_backgrounds() {
    let theme = Theme::default();
    assert_eq!(theme, Theme::catppuccin_muted());
    assert_eq!(theme.bg_base.color(), Color::Rgb(0x1e, 0x1e, 0x2e));
    assert_eq!(theme.bg_panel.color(), Color::Rgb(0x31, 0x32, 0x44));
    assert_eq!(theme.bg_input.color(), Color::Rgb(0x28, 0x28, 0x3a));
    assert_eq!(theme.bg_status_bar.color(), Color::Rgb(0x18, 0x18, 0x25));
    assert_eq!(theme.bg_selected.color(), Color::Rgb(0x45, 0x47, 0x5a));
    assert_eq!(theme.bg_popup.color(), Color::Rgb(0x31, 0x32, 0x44));
}

#[test]
fn legacy_theme_toml_without_backgrounds_loads() {
    // A config written before background fields existed must still parse;
    // missing bg keys fall back to the built-in defaults.
    let theme: Theme = toml::from_str(
        r##"
divider = "dark_gray"
user_text = "white"
modal_selected_fg = "black"
"##,
    )
    .unwrap();
    assert_eq!(theme.divider.color(), Color::DarkGray);
    assert_eq!(theme.user_text.color(), Color::White);
    // Background fields absent from the legacy config keep their defaults.
    assert_eq!(theme.bg_base.color(), Theme::default().bg_base.color());
    assert_eq!(theme.bg_popup.color(), Theme::default().bg_popup.color());
}
