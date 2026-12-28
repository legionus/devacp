// SPDX-License-Identifier: GPL-2.0-or-later

use crate::rc::commands::{CommandId, CommandSeq};
use anyhow::{Result, anyhow};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct KeyCombo {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyCombo {
    pub(crate) fn new(mut code: KeyCode, mut modifiers: KeyModifiers) -> Self {
        modifiers &= KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
            code = KeyCode::BackTab;
            modifiers.remove(KeyModifiers::SHIFT);
        } else if code == KeyCode::BackTab {
            modifiers.remove(KeyModifiers::SHIFT);
        } else if let KeyCode::Char(c) = code {
            if modifiers == KeyModifiers::SHIFT && c != ' ' {
                if c.is_ascii_alphabetic() {
                    code = KeyCode::Char(c.to_ascii_uppercase());
                }
                modifiers.remove(KeyModifiers::SHIFT);
            } else if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && c.is_ascii_alphabetic()
            {
                code = KeyCode::Char(c.to_ascii_lowercase());
            }
        }
        Self { code, modifiers }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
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
                return Err(anyhow!(
                    "Invalid keybinding '{raw}': empty modifier before '+'"
                ));
            }
            (Some(prefix), "+")
        } else if let Some((mods, key)) = trimmed.rsplit_once('+') {
            if mods.is_empty() {
                return Err(anyhow!(
                    "Invalid keybinding '{raw}': empty modifier before '+'"
                ));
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

    pub(crate) fn matches(&self, event: KeyEvent) -> bool {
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
                let num: u8 = rest.parse().map_err(|_| {
                    anyhow!("Invalid keybinding '{raw}': unknown function key '{key_part}'")
                })?;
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
            // Render the character exactly as the engine stores it. Modified
            // character combos are normalized to lowercase in `KeyCombo::new`,
            // so the help overlay shows what the matcher actually keys on;
            // bare characters keep their configured case ("M" vs "m").
            KeyCode::Char(c) => write!(f, "{c}"),
            other => write!(f, "{other:?}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct KeyChord(pub Vec<KeyCombo>);

impl KeyChord {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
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

    pub(crate) fn matches_solo(&self, key: KeyEvent) -> bool {
        matches!(self.0.as_slice(), [only] if only.matches(key))
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        write!(f, "{}", parts.join(" "))
    }
}

/// Binding contexts checked in order: active context -> `Global`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum BindContext {
    Chat,
    Transcript,
    Index,
    Memories,
    Global,
}

impl BindContext {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Transcript => "transcript",
            Self::Index => "index",
            Self::Memories => "memories",
            Self::Global => "global",
        }
    }
}

/// Parse a comma-separated list of binding contexts (`all` expands to all view contexts).
pub(crate) fn parse_context_list(raw: &str) -> Result<Vec<BindContext>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let norm = part.trim().to_ascii_lowercase();
        let expanded: &[BindContext] = match norm.as_str() {
            "chat" => &[BindContext::Chat],
            "transcript" => &[BindContext::Transcript],
            "index" => &[BindContext::Index],
            "memories" => &[BindContext::Memories],
            "global" => &[BindContext::Global],
            "all" => &[
                BindContext::Chat,
                BindContext::Transcript,
                BindContext::Index,
                BindContext::Memories,
            ],
            "" => return Err(anyhow!("Empty context name in '{raw}'")),
            other => {
                return Err(anyhow!(
                    "Unknown binding context '{other}': expected chat, transcript, index, memories, global, or all"
                ));
            }
        };
        for &ctx in expanded {
            if !out.contains(&ctx) {
                out.push(ctx);
            }
        }
    }
    if out.is_empty() {
        return Err(anyhow!("Binding context list cannot be empty"));
    }
    Ok(out)
}

/// A single key or chord binding inside a [`BindContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyBinding {
    pub chord: KeyChord,
    pub commands: CommandSeq,
    pub description: String,
}

/// Context-aware keymap holding all bindings and chord timeout configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyMap {
    bindings: BTreeMap<BindContext, Vec<KeyBinding>>,
    pub chord_timeout_ms: u64,
}

impl Default for KeyMap {
    fn default() -> Self {
        Self {
            bindings: BTreeMap::new(),
            chord_timeout_ms: 1000,
        }
    }
}

impl KeyMap {
    pub(crate) fn bind(
        &mut self,
        ctx: BindContext,
        chord: KeyChord,
        commands: CommandSeq,
        description: String,
    ) {
        let list = self.bindings.entry(ctx).or_default();
        if let Some(existing) = list.iter_mut().find(|b| b.chord == chord) {
            existing.commands = commands;
            existing.description = description;
        } else {
            list.push(KeyBinding {
                chord,
                commands,
                description,
            });
        }
    }

    pub(crate) fn unbind(&mut self, ctx: BindContext, chord: &KeyChord) {
        if let Some(list) = self.bindings.get_mut(&ctx) {
            list.retain(|b| &b.chord != chord);
        }
    }

    pub(crate) fn unbind_all(&mut self, ctx: BindContext) {
        self.bindings.remove(&ctx);
    }

    pub(crate) fn entries_for(&self, ctx: BindContext) -> &[KeyBinding] {
        self.bindings.get(&ctx).map(Vec::as_slice).unwrap_or(&[])
    }

    fn search_order(ctx: BindContext) -> [BindContext; 2] {
        [ctx, BindContext::Global]
    }

    fn iter_lookup(&self, ctx: BindContext) -> impl Iterator<Item = &KeyBinding> {
        let order = Self::search_order(ctx);
        let first = self.entries_for(order[0]);
        let second = if order[1] == order[0] {
            &[]
        } else {
            self.entries_for(order[1])
        };
        first.iter().chain(second.iter())
    }

    /// Resolve a single key press in `ctx`, falling back to `Global`.
    pub(crate) fn resolve_solo(&self, ctx: BindContext, key: KeyEvent) -> Option<&CommandSeq> {
        self.iter_lookup(ctx)
            .find(|b| b.chord.matches_solo(key))
            .map(|b| &b.commands)
    }

    /// Resolve a completed multi-key chord sequence in `ctx`, falling back to `Global`.
    pub(crate) fn resolve_chord(&self, ctx: BindContext, seq: &[KeyCombo]) -> Option<&CommandSeq> {
        self.iter_lookup(ctx)
            .find(|b| b.chord.0.as_slice() == seq)
            .map(|b| &b.commands)
    }

    pub(crate) fn has_chord_start(&self, ctx: BindContext, combo: &KeyCombo) -> bool {
        self.iter_lookup(ctx)
            .any(|b| b.chord.0.len() >= 2 && b.chord.0.first() == Some(combo))
    }

    pub(crate) fn has_chord_prefix(&self, ctx: BindContext, prefix: &[KeyCombo]) -> bool {
        self.iter_lookup(ctx).any(|b| {
            b.chord.0.len() >= 2 && b.chord.0.len() > prefix.len() && b.chord.0.starts_with(prefix)
        })
    }

    /// Check whether `key` is bound as a solo trigger for the single command `cmd`.
    pub(crate) fn matches_command(&self, ctx: BindContext, key: KeyEvent, cmd: CommandId) -> bool {
        self.resolve_solo(ctx, key).and_then(CommandSeq::single_id) == Some(cmd)
    }

    /// Return the primary key label bound to single command `cmd` in `ctx` or `Global`.
    /// Searches the most recently added binding first within `ctx`, then `Global`,
    /// so user overrides appended after `default.rc` take display precedence.
    pub(crate) fn primary_key_for(&self, ctx: BindContext, cmd: CommandId) -> Option<String> {
        let order = Self::search_order(ctx);
        for c in order {
            if let Some(b) = self
                .entries_for(c)
                .iter()
                .rev()
                .find(|b| b.commands.single_id() == Some(cmd))
            {
                return Some(b.chord.to_string());
            }
            if c == BindContext::Global {
                break;
            }
        }
        None
    }

    /// Return all key labels bound to single command `cmd` joined by ` / `.
    pub(crate) fn display_keys_for(&self, ctx: BindContext, cmd: CommandId) -> String {
        let labels: Vec<String> = self
            .iter_lookup(ctx)
            .filter(|b| b.commands.single_id() == Some(cmd))
            .map(|b| b.chord.to_string())
            .collect();
        if labels.is_empty() {
            "(unbound)".to_string()
        } else {
            labels.join(" / ")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChordFeedResult {
    Fired(CommandSeq),
    Consumed,
    Passthrough,
}

#[derive(Debug)]
pub(crate) struct ChordMatcher {
    active_ctx: Option<BindContext>,
    buffer: Vec<KeyCombo>,
    last: Option<Instant>,
    timeout: Duration,
}

impl ChordMatcher {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            active_ctx: None,
            buffer: Vec::new(),
            last: None,
            timeout,
        }
    }

    pub(crate) fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    pub(crate) fn reset(&mut self) {
        self.active_ctx = None;
        self.buffer.clear();
        self.last = None;
    }

    pub(crate) fn feed(&mut self, key: KeyEvent, ctx: BindContext, kb: &KeyMap) -> ChordFeedResult {
        let combo = KeyCombo::new(key.code, key.modifiers);

        if self.active_ctx != Some(ctx) {
            self.reset();
        } else if let Some(last) = self.last
            && last.elapsed() >= self.timeout
        {
            self.reset();
        }

        if self.buffer.is_empty() {
            if kb.resolve_solo(ctx, key).is_some() {
                return ChordFeedResult::Passthrough;
            }
            if kb.has_chord_start(ctx, &combo) {
                self.active_ctx = Some(ctx);
                self.buffer.push(combo);
                self.last = Some(Instant::now());
                return ChordFeedResult::Consumed;
            }
            return ChordFeedResult::Passthrough;
        }

        self.buffer.push(combo);
        self.last = Some(Instant::now());

        if let Some(seq) = kb.resolve_chord(ctx, &self.buffer) {
            let fired = seq.clone();
            self.reset();
            return ChordFeedResult::Fired(fired);
        }

        if kb.has_chord_prefix(ctx, &self.buffer) {
            return ChordFeedResult::Consumed;
        }

        self.reset();
        if kb.resolve_solo(ctx, key).is_some() {
            return ChordFeedResult::Passthrough;
        }
        if kb.has_chord_start(ctx, &combo) {
            self.active_ctx = Some(ctx);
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
