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
    assert_eq!(theme.thinking_text.color(), Color::Reset);
    assert_eq!(theme.divider.color(), Color::DarkGray);
    assert_eq!(theme.selected_gutter.color(), Color::Yellow);

    let serialized = toml::to_string(&theme).unwrap();
    let round_trip: Theme = toml::from_str(&serialized).unwrap();
    assert_eq!(theme, round_trip);
}
