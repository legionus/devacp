// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::rc::commands::parse_command_seq;

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

#[test]
fn parses_and_displays_key_combos_and_chords() {
    assert_eq!(KeyCombo::parse("F1").unwrap().to_string(), "F1");
    assert_eq!(KeyCombo::parse("ctrl+c").unwrap().to_string(), "Ctrl+c");
    assert_eq!(
        KeyCombo::parse("Alt+Enter").unwrap().to_string(),
        "Alt+Enter"
    );
    assert_eq!(
        KeyCombo::parse("Shift+Tab").unwrap().to_string(),
        "Shift+Tab"
    );
    assert_eq!(KeyCombo::parse("Ctrl++").unwrap().to_string(), "Ctrl++");
    assert_eq!(KeyChord::parse("g g").unwrap().to_string(), "g g");
    assert!(KeyCombo::parse("").is_err());
    assert!(KeyCombo::parse("F25").is_err());
    assert!(KeyCombo::parse("Super+A").is_err());
}

#[test]
fn parses_context_lists_and_all_alias() {
    assert_eq!(
        parse_context_list("index,memories").unwrap(),
        vec![BindContext::Index, BindContext::Memories]
    );
    assert_eq!(
        parse_context_list("all").unwrap(),
        vec![
            BindContext::Chat,
            BindContext::Transcript,
            BindContext::Index,
            BindContext::Memories,
        ]
    );
    assert!(parse_context_list("bogus").is_err());
    assert!(parse_context_list("").is_err());
}

#[test]
fn resolves_active_context_before_global_and_scopes_chords() {
    let mut km = KeyMap::default();
    let global_help = parse_command_seq("%help", "t", 1).unwrap();
    let chat_sessions = parse_command_seq("%sessions", "t", 1).unwrap();
    let index_top = parse_command_seq("%index-top", "t", 1).unwrap();

    km.bind(
        BindContext::Global,
        KeyChord::parse("F1").unwrap(),
        global_help.clone(),
        "help".into(),
    );
    km.bind(
        BindContext::Chat,
        KeyChord::parse("F1").unwrap(),
        chat_sessions.clone(),
        "sessions".into(),
    );
    km.bind(
        BindContext::Index,
        KeyChord::parse("g g").unwrap(),
        index_top.clone(),
        "top".into(),
    );

    assert_eq!(
        km.resolve_solo(BindContext::Chat, key(KeyCode::F(1), KeyModifiers::NONE)),
        Some(&chat_sessions)
    );
    assert_eq!(
        km.resolve_solo(BindContext::Index, key(KeyCode::F(1), KeyModifiers::NONE)),
        Some(&global_help)
    );

    let mut matcher = ChordMatcher::new(Duration::from_millis(500));
    // Chord `g g` fires in Index, but passes straight through in Chat.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('g'), KeyModifiers::NONE),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Passthrough
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('g'), KeyModifiers::NONE),
            BindContext::Index,
            &km
        ),
        ChordFeedResult::Consumed
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('g'), KeyModifiers::NONE),
            BindContext::Index,
            &km
        ),
        ChordFeedResult::Fired(index_top)
    );

    // Switching context mid-chord resets the buffer.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('g'), KeyModifiers::NONE),
            BindContext::Index,
            &km
        ),
        ChordFeedResult::Consumed
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('g'), KeyModifiers::NONE),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Passthrough
    );

    km.unbind(BindContext::Chat, &KeyChord::parse("F1").unwrap());
    assert_eq!(
        km.resolve_solo(BindContext::Chat, key(KeyCode::F(1), KeyModifiers::NONE)),
        Some(&global_help)
    );
}

#[test]
fn active_chord_completes_over_solo_bound_followup_keys() {
    let mut km = KeyMap::default();
    let solo_end = parse_command_seq("%help", "t", 1).unwrap();
    let solo_prev = parse_command_seq("%sessions", "t", 1).unwrap();
    let solo_home = parse_command_seq("%memories", "t", 1).unwrap();
    let chord_ext = parse_command_seq("%external-editor", "t", 1).unwrap();
    let chord_cmd = parse_command_seq("%command-line", "t", 1).unwrap();

    km.bind(
        BindContext::Chat,
        KeyChord::parse("Ctrl+e").unwrap(),
        solo_end,
        "end".into(),
    );
    km.bind(
        BindContext::Chat,
        KeyChord::parse("Ctrl+p").unwrap(),
        solo_prev,
        "prev".into(),
    );
    km.bind(
        BindContext::Chat,
        KeyChord::parse("Ctrl+a").unwrap(),
        solo_home,
        "home".into(),
    );
    km.bind(
        BindContext::Chat,
        KeyChord::parse("Ctrl+x Ctrl+e").unwrap(),
        chord_ext.clone(),
        "ext".into(),
    );
    km.bind(
        BindContext::Global,
        KeyChord::parse("Ctrl+x Ctrl+p").unwrap(),
        chord_cmd.clone(),
        "cmd".into(),
    );

    let mut matcher = ChordMatcher::new(Duration::from_millis(500));

    // Standalone solo key passes through when no chord is active.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('e'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Passthrough
    );

    // Active Ctrl+x chord completes on solo-bound Ctrl+e in Chat.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('x'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Consumed
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('e'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Fired(chord_ext)
    );

    // Active Ctrl+x chord completes on global Ctrl+x Ctrl+p despite solo Ctrl+p in Chat.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('x'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Consumed
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('p'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Fired(chord_cmd)
    );

    // Mismatched follow-up key that is bound solo resets the chord and passes through.
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('x'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Consumed
    );
    assert_eq!(
        matcher.feed(
            key(KeyCode::Char('a'), KeyModifiers::CONTROL),
            BindContext::Chat,
            &km
        ),
        ChordFeedResult::Passthrough
    );
}

#[test]
fn canonicalizes_lone_shift_on_uppercase_and_punctuation() {
    let bare_upper = KeyCombo::parse("G").unwrap();
    let shift_lower = KeyCombo::parse("Shift+g").unwrap();
    let shift_upper = KeyCombo::parse("Shift+G").unwrap();

    assert_eq!(bare_upper, shift_lower);
    assert_eq!(bare_upper, shift_upper);
    assert_eq!(bare_upper.to_string(), "G");
    assert!(bare_upper.matches(key(KeyCode::Char('G'), KeyModifiers::SHIFT)));
    assert!(bare_upper.matches(key(KeyCode::Char('G'), KeyModifiers::NONE)));
    assert!(!bare_upper.matches(key(KeyCode::Char('g'), KeyModifiers::NONE)));

    for sym in ["?", ":", "|", "$"] {
        let combo = KeyCombo::parse(sym).unwrap();
        let ch = sym.chars().next().unwrap();
        assert!(combo.matches(key(KeyCode::Char(ch), KeyModifiers::SHIFT)));
        assert!(combo.matches(key(KeyCode::Char(ch), KeyModifiers::NONE)));
    }

    let ctrl_shift = KeyCombo::parse("Ctrl+Shift+c").unwrap();
    assert_eq!(ctrl_shift.to_string(), "Ctrl+Shift+c");
    assert_eq!(
        ctrl_shift.modifiers,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT
    );

    let shift_space = KeyCombo::parse("Shift+Space").unwrap();
    assert_eq!(shift_space.to_string(), "Shift+Space");
    assert_eq!(shift_space.modifiers, KeyModifiers::SHIFT);
}
