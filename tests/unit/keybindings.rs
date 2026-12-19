// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn parses_modifiers_aliases_and_special_keys() {
    let c = KeyCombo::parse("ctrl+m").unwrap();
    assert_eq!(c.code, KeyCode::Char('m'));
    assert_eq!(c.modifiers, KeyModifiers::CONTROL);
    assert_eq!(c.to_string(), "Ctrl+M");

    let c2 = KeyCombo::parse("Control+O").unwrap();
    assert_eq!(c2, KeyCombo::parse("Ctrl+o").unwrap());

    let pgup = KeyCombo::parse("PageUp").unwrap();
    assert_eq!(pgup, KeyCombo::parse("pgup").unwrap());
    assert_eq!(pgup.to_string(), "PgUp");

    let pgdn = KeyCombo::parse("Page-Down").unwrap();
    assert_eq!(pgdn, KeyCombo::parse("pgdn").unwrap());
    assert_eq!(pgdn.to_string(), "PgDn");

    let esc = KeyCombo::parse("Escape").unwrap();
    assert_eq!(esc.code, KeyCode::Esc);
    assert_eq!(esc.to_string(), "Esc");

    let shift_tab = KeyCombo::parse("Shift+Tab").unwrap();
    assert_eq!(shift_tab.code, KeyCode::BackTab);
    assert_eq!(shift_tab.modifiers, KeyModifiers::NONE);
    assert_eq!(shift_tab.to_string(), "Shift+Tab");

    let f12 = KeyCombo::parse("f12").unwrap();
    assert_eq!(f12.code, KeyCode::F(12));
    assert_eq!(f12.to_string(), "F12");

    let space = KeyCombo::parse("Alt+Space").unwrap();
    assert_eq!(space.code, KeyCode::Char(' '));
    assert_eq!(space.modifiers, KeyModifiers::ALT);
    assert_eq!(space.to_string(), "Alt+Space");

    let plus = KeyCombo::parse("+").unwrap();
    assert_eq!(plus.code, KeyCode::Char('+'));
    assert_eq!(plus.modifiers, KeyModifiers::NONE);

    let ctrl_plus = KeyCombo::parse("Ctrl++").unwrap();
    assert_eq!(ctrl_plus.code, KeyCode::Char('+'));
    assert_eq!(ctrl_plus.modifiers, KeyModifiers::CONTROL);
}

#[test]
fn rejects_invalid_key_strings_with_clear_errors() {
    for bad in [
        "",
        "   ",
        "Ctrl+",
        "+A",
        "Ctrl++A",
        "Ctrl+Ctrl+A",
        "Ctrl+Banana",
        "Bogus+A",
        "F0",
        "F25",
        "Ctrl+\n",
    ] {
        assert!(
            KeyCombo::parse(bad).is_err(),
            "expected error for invalid keybinding {bad:?}"
        );
    }
}

#[test]
fn matches_key_events_accurately() {
    let kb = KeyBindings::default();

    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Some(KeyAction::QuitOrCancel)
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::CONTROL)),
        Some(KeyAction::ModePicker)
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        None
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(KeyAction::Submit)
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
        Some(KeyAction::Newline)
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        Some(KeyAction::Newline)
    );
    assert_eq!(
        kb.resolve(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
        Some(KeyAction::Newline)
    );

    let custom: KeyBindings = toml::from_str(
        r#"
        submit = "Ctrl+Enter"
        newline = "Enter"
        scroll_up = ["PgUp", "Shift+Tab"]
        toggle_thoughts = []
        "#,
    )
    .unwrap();
    custom.validate().unwrap();
    assert_eq!(
        custom.resolve(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
        Some(KeyAction::Submit)
    );
    assert_eq!(
        custom.resolve(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(KeyAction::Newline)
    );
    assert_eq!(
        custom.resolve(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        Some(KeyAction::ScrollUp)
    );
    assert_eq!(
        custom.resolve(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)),
        None
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)),
        Some(KeyAction::SessionsIndex)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
        Some(KeyAction::ExternalEditor)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        Some(KeyAction::AgentPicker)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
        Some(KeyAction::SandboxPicker)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
        Some(KeyAction::RefsPicker)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
        Some(KeyAction::ViewDiff)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)),
        Some(KeyAction::RollbackCheckpoint)
    );
    assert_eq!(
        KeyBindings::default().resolve(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
        Some(KeyAction::EditBrief)
    );
    assert_eq!(custom.toggle_thoughts.display_joined(), "(unbound)");
}

#[test]
fn partial_toml_preserves_defaults_and_rejects_cross_action_conflicts() {
    let kb: KeyBindings = toml::from_str(
        r#"
        help = "F2"
        "#,
    )
    .unwrap();
    kb.validate().unwrap();
    assert_eq!(kb.help.display_joined(), "F2");
    assert_eq!(kb.quit_or_cancel.display_joined(), "Ctrl+C");
    assert_eq!(
        kb.newline.display_joined(),
        "Shift+Enter / Alt+Enter / Ctrl+J"
    );

    let conflict: KeyBindings = toml::from_str(
        r#"
        help = "Ctrl+M"
        mode_picker = "Ctrl+m"
        "#,
    )
    .unwrap();
    let err = conflict.validate().unwrap_err().to_string();
    assert!(err.contains("Ctrl+M"), "err: {err}");
    assert!(err.contains("help"), "err: {err}");
    assert!(err.contains("mode_picker"), "err: {err}");
}

#[test]
fn parses_chord_bindings() {
    let chord = KeyChord::parse("Ctrl+D N").unwrap();
    assert_eq!(chord.0.len(), 2);
    assert_eq!(chord.to_string(), "Ctrl+D N");

    let single = KeyChord::parse("Ctrl+C").unwrap();
    assert_eq!(single.0.len(), 1);
    assert!(single.matches_solo(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL
    )));
    assert!(!chord.matches_solo(KeyEvent::new(
        KeyCode::Char('d'),
        KeyModifiers::CONTROL
    )));

    let custom: KeyBindings = toml::from_str(
        r#"
        view_diff = "Ctrl+D N"
        "#,
    )
    .unwrap();
    custom.validate().unwrap();
    assert_eq!(custom.view_diff.display_joined(), "Ctrl+D N");
    assert_eq!(
        custom.resolve_chord(&[
            KeyCombo::parse("Ctrl+D").unwrap(),
            KeyCombo::parse("N").unwrap(),
        ]),
        Some(KeyAction::ViewDiff)
    );
    assert!(custom.has_chord_start(&KeyCombo::parse("Ctrl+D").unwrap()));
    assert!(custom.has_chord_prefix(&[KeyCombo::parse("Ctrl+D").unwrap()]));
}

#[test]
fn chord_matcher_tracks_sequence_and_resets_on_timeout() {
    // Use a chord whose first key is not a solo binding so the matcher's
    // solo-first policy does not short-circuit it.
    let kb = KeyBindings {
        view_diff: KeyBindingList(vec![KeyChord::parse("F9 N").unwrap()]),
        ..Default::default()
    };
    kb.validate().unwrap();

    let mut matcher = ChordMatcher::new(Duration::from_millis(50));
    let f9 = KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE);
    let n = KeyEvent::new(KeyCode::Char('N'), KeyModifiers::NONE);

    let chord = KeyChord::parse("F9 N").unwrap();
    assert_eq!(chord.0.len(), 2);
    assert_eq!(chord.0[0], KeyCombo::new(KeyCode::F(9), KeyModifiers::NONE));
    assert_eq!(chord.0[1], KeyCombo::new(KeyCode::Char('N'), KeyModifiers::NONE));
    assert!(kb.has_chord_start(&KeyCombo::new(KeyCode::F(9), KeyModifiers::NONE)));
    assert!(kb.resolve(f9).is_none());

    assert_eq!(matcher.feed(f9, &kb), ChordFeedResult::Consumed);
    assert_eq!(matcher.feed(n, &kb), ChordFeedResult::Fired(KeyAction::ViewDiff));

    matcher.feed(f9, &kb);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(matcher.feed(n, &kb), ChordFeedResult::Passthrough);
}
