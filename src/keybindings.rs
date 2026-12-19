// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyCombo {
    pub fn new(mut code: KeyCode, mut modifiers: KeyModifiers) -> Self {
        modifiers &= KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
            code = KeyCode::BackTab;
            modifiers.remove(KeyModifiers::SHIFT);
        } else if code == KeyCode::BackTab {
            modifiers.remove(KeyModifiers::SHIFT);
        } else if let KeyCode::Char(c) = code
            && modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
            && c.is_ascii_alphabetic()
        {
            code = KeyCode::Char(c.to_ascii_lowercase());
        }
        Self { code, modifiers }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Keybinding cannot be empty"));
        }
        if trimmed.chars().any(|c| c.is_control()) {
            return Err(anyhow!(
                "Invalid keybinding: control characters are not allowed"
            ));
        }

        let (mods_part, key_part) = if trimmed == "+" {
            (None, "+")
        } else if let Some(prefix) = trimmed.strip_suffix("++") {
            if prefix.is_empty() {
                return Err(anyhow!("Invalid keybinding '{raw}': empty modifier before '+'"));
            }
            (Some(prefix), "+")
        } else if let Some((mods, key)) = trimmed.rsplit_once('+') {
            if mods.is_empty() {
                return Err(anyhow!("Invalid keybinding '{raw}': empty modifier before '+'"));
            }
            if key.is_empty() {
                return Err(anyhow!("Invalid keybinding '{raw}': missing key after '+'"));
            }
            (Some(mods), key)
        } else {
            (None, trimmed)
        };

        let mut modifiers = KeyModifiers::NONE;
        if let Some(mods) = mods_part {
            for token in mods.split('+') {
                let norm = token.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    return Err(anyhow!("Invalid keybinding '{raw}': empty modifier token"));
                }
                let flag = match norm.as_str() {
                    "ctrl" | "control" => KeyModifiers::CONTROL,
                    "alt" | "meta" | "option" => KeyModifiers::ALT,
                    "shift" => KeyModifiers::SHIFT,
                    _ => {
                        return Err(anyhow!(
                            "Invalid keybinding '{raw}': unknown modifier '{token}'"
                        ));
                    }
                };
                if modifiers.contains(flag) {
                    return Err(anyhow!(
                        "Invalid keybinding '{raw}': duplicate modifier '{token}'"
                    ));
                }
                modifiers |= flag;
            }
        }

        let code = parse_key_code(raw, key_part)?;
        Ok(Self::new(code, modifiers))
    }

    pub fn matches(&self, event: KeyEvent) -> bool {
        let normalized = Self::new(event.code, event.modifiers);
        self == &normalized
    }
}

fn parse_key_code(raw: &str, key_part: &str) -> Result<KeyCode> {
    let lower = key_part.to_ascii_lowercase();
    let code = match lower.as_str() {
        "enter" | "return" | "ret" | "cr" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "backspace" | "bs" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pgup" | "pageup" | "page_up" | "page-up" => KeyCode::PageUp,
        "pgdn" | "pgdown" | "pagedown" | "page_down" | "page-down" => KeyCode::PageDown,
        "space" => KeyCode::Char(' '),
        _ => {
            if let Some(rest) = lower.strip_prefix('f')
                && !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_digit())
            {
                let num: u8 = rest
                    .parse()
                    .map_err(|_| anyhow!("Invalid keybinding '{raw}': unknown function key '{key_part}'"))?;
                if (1..=24).contains(&num) {
                    return Ok(KeyCode::F(num));
                }
                return Err(anyhow!(
                    "Invalid keybinding '{raw}': function key '{key_part}' out of range (F1..F24)"
                ));
            }
            let mut chars = key_part.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_control() => {
                    // Preserve the case of a bare single character so that
                    // config strings like "N" and "n" are distinct bindings.
                    KeyCode::Char(c)
                }
                _ => {
                    return Err(anyhow!(
                        "Invalid keybinding '{raw}': unknown key '{key_part}'"
                    ));
                }
            }
        }
    };
    Ok(code)
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            f.write_str("Ctrl+")?;
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            f.write_str("Alt+")?;
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            f.write_str("Shift+")?;
        }

        match self.code {
            KeyCode::Enter => f.write_str("Enter"),
            KeyCode::Esc => f.write_str("Esc"),
            KeyCode::Tab => f.write_str("Tab"),
            KeyCode::BackTab => f.write_str("Shift+Tab"),
            KeyCode::Backspace => f.write_str("Backspace"),
            KeyCode::Delete => f.write_str("Delete"),
            KeyCode::Insert => f.write_str("Insert"),
            KeyCode::Up => f.write_str("Up"),
            KeyCode::Down => f.write_str("Down"),
            KeyCode::Left => f.write_str("Left"),
            KeyCode::Right => f.write_str("Right"),
            KeyCode::Home => f.write_str("Home"),
            KeyCode::End => f.write_str("End"),
            KeyCode::PageUp => f.write_str("PgUp"),
            KeyCode::PageDown => f.write_str("PgDn"),
            KeyCode::F(n) => write!(f, "F{n}"),
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => {
                if self
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && c.is_ascii_alphabetic()
                {
                    write!(f, "{}", c.to_ascii_uppercase())
                } else {
                    write!(f, "{c}")
                }
            }
            other => write!(f, "{other:?}"),
        }
    }
}

impl Serialize for KeyCombo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for KeyCombo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        KeyCombo::parse(&s).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord(pub Vec<KeyCombo>);

impl KeyChord {
    pub fn parse(raw: &str) -> Result<Self> {
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        if tokens.is_empty() {
            return Err(anyhow!("Keybinding cannot be empty"));
        }
        let mut combos = Vec::with_capacity(tokens.len());
        for token in tokens {
            combos.push(KeyCombo::parse(token)?);
        }
        Ok(Self(combos))
    }

    pub fn matches_solo(&self, key: KeyEvent) -> bool {
        self.0.len() == 1 && self.0[0].matches(key)
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        write!(f, "{}", parts.join(" "))
    }
}

impl Serialize for KeyChord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for KeyChord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        KeyChord::parse(&s).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindingList(pub Vec<KeyChord>);

impl KeyBindingList {
    pub fn matches(&self, key: KeyEvent) -> bool {
        self.0.iter().any(|chord| chord.matches_solo(key))
    }

    pub fn primary_label(&self) -> Option<String> {
        self.0.first().map(ToString::to_string)
    }

    pub fn display_joined(&self) -> String {
        if self.0.is_empty() {
            "(unbound)".to_string()
        } else {
            self.0
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" / ")
        }
    }

    fn from_deduped(chords: Vec<KeyChord>) -> Self {
        let mut out = Vec::with_capacity(chords.len());
        for chord in chords {
            if !out.contains(&chord) {
                out.push(chord);
            }
        }
        Self(out)
    }
}

impl Serialize for KeyBindingList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0.len() == 1 {
            self.0[0].serialize(serializer)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for KeyBindingList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyBindingListVisitor;

        impl<'de> Visitor<'de> for KeyBindingListVisitor {
            type Value = KeyBindingList;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a keybinding string or list of keybinding strings")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let chord = KeyChord::parse(v).map_err(de::Error::custom)?;
                Ok(KeyBindingList(vec![chord]))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut chords = Vec::new();
                while let Some(elem) = seq.next_element::<KeyChord>()? {
                    chords.push(elem);
                }
                Ok(KeyBindingList::from_deduped(chords))
            }
        }

        deserializer.deserialize_any(KeyBindingListVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    QuitOrCancel,
    Cancel,
    Help,
    Submit,
    Newline,
    ScrollUp,
    ScrollDown,
    HistoryPrev,
    HistoryNext,
    ModePicker,
    ModelPicker,
    AgentPicker,
    SandboxPicker,
    RefsPicker,
    ToggleThoughts,
    SessionsIndex,
    ExternalEditor,
    ViewDiff,
    RollbackCheckpoint,
    EditBrief,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyBindings {
    #[serde(default = "default_quit_or_cancel")]
    pub quit_or_cancel: KeyBindingList,
    #[serde(default = "default_cancel")]
    pub cancel: KeyBindingList,
    #[serde(default = "default_help")]
    pub help: KeyBindingList,
    #[serde(default = "default_submit")]
    pub submit: KeyBindingList,
    #[serde(default = "default_newline")]
    pub newline: KeyBindingList,
    #[serde(default = "default_scroll_up")]
    pub scroll_up: KeyBindingList,
    #[serde(default = "default_scroll_down")]
    pub scroll_down: KeyBindingList,
    #[serde(default = "default_history_prev")]
    pub history_prev: KeyBindingList,
    #[serde(default = "default_history_next")]
    pub history_next: KeyBindingList,
    #[serde(default = "default_mode_picker")]
    pub mode_picker: KeyBindingList,
    #[serde(default = "default_model_picker")]
    pub model_picker: KeyBindingList,
    #[serde(default = "default_agent_picker")]
    pub agent_picker: KeyBindingList,
    #[serde(default = "default_sandbox_picker")]
    pub sandbox_picker: KeyBindingList,
    #[serde(default = "default_refs_picker")]
    pub refs_picker: KeyBindingList,
    #[serde(default = "default_toggle_thoughts")]
    pub toggle_thoughts: KeyBindingList,
    #[serde(default = "default_sessions_index")]
    pub sessions_index: KeyBindingList,
    #[serde(default = "default_external_editor")]
    pub external_editor: KeyBindingList,
    #[serde(default = "default_view_diff")]
    pub view_diff: KeyBindingList,
    #[serde(default = "default_rollback_checkpoint")]
    pub rollback_checkpoint: KeyBindingList,
    #[serde(default = "default_edit_brief")]
    pub edit_brief: KeyBindingList,
    #[serde(default = "default_chord_timeout_ms")]
    pub chord_timeout_ms: u64,
}

fn combo(code: KeyCode, modifiers: KeyModifiers) -> KeyCombo {
    KeyCombo::new(code, modifiers)
}

fn solo(code: KeyCode, modifiers: KeyModifiers) -> KeyChord {
    KeyChord(vec![combo(code, modifiers)])
}

fn default_quit_or_cancel() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('c'), KeyModifiers::CONTROL)])
}

fn default_cancel() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Esc, KeyModifiers::NONE)])
}

fn default_help() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::F(1), KeyModifiers::NONE)])
}

fn default_submit() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Enter, KeyModifiers::NONE)])
}

fn default_newline() -> KeyBindingList {
    KeyBindingList(vec![
        KeyChord(vec![
            combo(KeyCode::Enter, KeyModifiers::SHIFT),
        ]),
        KeyChord(vec![
            combo(KeyCode::Enter, KeyModifiers::ALT),
        ]),
        KeyChord(vec![
            combo(KeyCode::Char('j'), KeyModifiers::CONTROL),
        ]),
    ])
}

fn default_scroll_up() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::PageUp, KeyModifiers::NONE)])
}

fn default_scroll_down() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::PageDown, KeyModifiers::NONE)])
}

fn default_history_prev() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Up, KeyModifiers::NONE)])
}

fn default_history_next() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Down, KeyModifiers::NONE)])
}

fn default_mode_picker() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('m'), KeyModifiers::CONTROL)])
}

fn default_model_picker() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('o'), KeyModifiers::CONTROL)])
}

fn default_agent_picker() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('g'), KeyModifiers::CONTROL)])
}

fn default_sandbox_picker() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('s'), KeyModifiers::CONTROL)])
}

fn default_refs_picker() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('r'), KeyModifiers::CONTROL)])
}

fn default_toggle_thoughts() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('t'), KeyModifiers::CONTROL)])
}

fn default_sessions_index() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('b'), KeyModifiers::CONTROL)])
}

fn default_external_editor() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('e'), KeyModifiers::CONTROL)])
}

fn default_view_diff() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('d'), KeyModifiers::CONTROL)])
}

fn default_rollback_checkpoint() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('z'), KeyModifiers::CONTROL)])
}

fn default_edit_brief() -> KeyBindingList {
    KeyBindingList(vec![solo(KeyCode::Char('n'), KeyModifiers::CONTROL)])
}

fn default_chord_timeout_ms() -> u64 {
    1000
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            quit_or_cancel: default_quit_or_cancel(),
            cancel: default_cancel(),
            help: default_help(),
            submit: default_submit(),
            newline: default_newline(),
            scroll_up: default_scroll_up(),
            scroll_down: default_scroll_down(),
            history_prev: default_history_prev(),
            history_next: default_history_next(),
            mode_picker: default_mode_picker(),
            model_picker: default_model_picker(),
            agent_picker: default_agent_picker(),
            sandbox_picker: default_sandbox_picker(),
            refs_picker: default_refs_picker(),
            toggle_thoughts: default_toggle_thoughts(),
            sessions_index: default_sessions_index(),
            external_editor: default_external_editor(),
            view_diff: default_view_diff(),
            rollback_checkpoint: default_rollback_checkpoint(),
            edit_brief: default_edit_brief(),
            chord_timeout_ms: default_chord_timeout_ms(),
        }
    }
}

impl KeyBindings {
    fn entries(&self) -> [(&'static str, KeyAction, &KeyBindingList); 20] {
        [
            ("quit_or_cancel", KeyAction::QuitOrCancel, &self.quit_or_cancel),
            ("cancel", KeyAction::Cancel, &self.cancel),
            ("help", KeyAction::Help, &self.help),
            ("submit", KeyAction::Submit, &self.submit),
            ("newline", KeyAction::Newline, &self.newline),
            ("scroll_up", KeyAction::ScrollUp, &self.scroll_up),
            ("scroll_down", KeyAction::ScrollDown, &self.scroll_down),
            ("history_prev", KeyAction::HistoryPrev, &self.history_prev),
            ("history_next", KeyAction::HistoryNext, &self.history_next),
            ("mode_picker", KeyAction::ModePicker, &self.mode_picker),
            ("model_picker", KeyAction::ModelPicker, &self.model_picker),
            ("agent_picker", KeyAction::AgentPicker, &self.agent_picker),
            ("sandbox_picker", KeyAction::SandboxPicker, &self.sandbox_picker),
            ("refs_picker", KeyAction::RefsPicker, &self.refs_picker),
            ("toggle_thoughts", KeyAction::ToggleThoughts, &self.toggle_thoughts),
            ("sessions_index", KeyAction::SessionsIndex, &self.sessions_index),
            ("external_editor", KeyAction::ExternalEditor, &self.external_editor),
            ("view_diff", KeyAction::ViewDiff, &self.view_diff),
            (
                "rollback_checkpoint",
                KeyAction::RollbackCheckpoint,
                &self.rollback_checkpoint,
            ),
            ("edit_brief", KeyAction::EditBrief, &self.edit_brief),
        ]
    }

    pub fn validate(&self) -> Result<()> {
        let mut seen: HashMap<KeyChord, &'static str> = HashMap::new();
        for (name, _, list) in self.entries() {
            for chord in &list.0 {
                if let Some(prev) = seen.insert(chord.clone(), name) {
                    return Err(anyhow!(
                        "Duplicate keybinding '{}' assigned to both '{}' and '{}'",
                        chord,
                        prev,
                        name
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn resolve(&self, key: KeyEvent) -> Option<KeyAction> {
        for (_, action, list) in self.entries() {
            if list.matches(key) {
                return Some(action);
            }
        }
        None
    }

    pub fn resolve_chord(&self, seq: &[KeyCombo]) -> Option<KeyAction> {
        for (_, action, list) in self.entries() {
            for chord in &list.0 {
                if chord.0.as_slice() == seq {
                    return Some(action);
                }
            }
        }
        None
    }

    pub fn has_chord_start(&self, combo: &KeyCombo) -> bool {
        self.entries().iter().any(|(_, _, list)| {
            list.0
                .iter()
                .any(|chord| chord.0.len() >= 2 && chord.0[0] == *combo)
        })
    }

    pub fn has_chord_prefix(&self, prefix: &[KeyCombo]) -> bool {
        self.entries().iter().any(|(_, _, list)| {
            list.0.iter().any(|chord| {
                chord.0.len() >= 2 && chord.0.len() > prefix.len() && chord.0[..prefix.len()] == *prefix
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordFeedResult {
    Fired(KeyAction),
    Consumed,
    Passthrough,
}

#[derive(Debug)]
pub struct ChordMatcher {
    buffer: Vec<KeyCombo>,
    last: Option<Instant>,
    timeout: Duration,
}

impl ChordMatcher {
    pub fn new(timeout: Duration) -> Self {
        Self {
            buffer: Vec::new(),
            last: None,
            timeout,
        }
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.last = None;
    }

    pub fn feed(&mut self, key: KeyEvent, kb: &KeyBindings) -> ChordFeedResult {
        let combo = KeyCombo::new(key.code, key.modifiers);

        if let Some(last) = self.last
            && last.elapsed() >= self.timeout
        {
            self.buffer.clear();
        }

        if kb.resolve(key).is_some() {
            self.reset();
            return ChordFeedResult::Passthrough;
        }

        if self.buffer.is_empty() {
            if kb.has_chord_start(&combo) {
                self.buffer.push(combo);
                self.last = Some(Instant::now());
                return ChordFeedResult::Consumed;
            }
            return ChordFeedResult::Passthrough;
        }

        self.buffer.push(combo);
        self.last = Some(Instant::now());

        if let Some(action) = kb.resolve_chord(&self.buffer) {
            self.reset();
            return ChordFeedResult::Fired(action);
        }

        if kb.has_chord_prefix(&self.buffer) {
            return ChordFeedResult::Consumed;
        }

        self.buffer.clear();
        if kb.has_chord_start(&combo) {
            self.buffer.push(combo);
            self.last = Some(Instant::now());
            return ChordFeedResult::Consumed;
        }

        ChordFeedResult::Passthrough
    }
}

#[cfg(test)]
#[path = "../tests/unit/keybindings.rs"]
mod tests;