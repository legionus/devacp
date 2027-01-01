// SPDX-License-Identifier: GPL-2.0-or-later

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SanitizerState {
    #[default]
    Normal,
    Esc,
    Csi,
    StringTerm {
        allow_bel: bool,
        saw_esc: bool,
    },
}

/// Stateful sanitizer that strips ANSI/VT escape sequences (CSI, OSC, DCS, SOS, PM, APC,
/// 2-byte ESC, 8-bit C1 sequences), dangerous C0/C1 control characters, and Unicode BiDi
/// spoofing characters across chunk boundaries.
/// Expands `\t` to 4 spaces, normalizes `\r\n` to `\n`, and preserves safe UTF-8 text.
#[derive(Debug, Clone, Default)]
pub struct TerminalSanitizer {
    state: SanitizerState,
}

impl TerminalSanitizer {
    pub fn new() -> Self {
        Self {
            state: SanitizerState::Normal,
        }
    }

    pub fn reset(&mut self) {
        self.state = SanitizerState::Normal;
    }

    pub fn push(&mut self, input: &str) -> String {
        self.push_inner(input, false)
    }

    pub fn push_single_line(&mut self, input: &str) -> String {
        self.push_inner(input, true)
    }

    fn push_inner(&mut self, input: &str, single_line: bool) -> String {
        let mut out = String::with_capacity(input.len());

        for ch in input.chars() {
            match self.state {
                SanitizerState::Normal => match ch {
                    '\x1b' => self.state = SanitizerState::Esc,
                    // 8-bit C1 equivalents: DCS (0x90), SOS (0x98), CSI (0x9B), OSC (0x9D), PM (0x9E), APC (0x9F)
                    '\u{009B}' => self.state = SanitizerState::Csi,
                    '\u{009D}' => {
                        self.state = SanitizerState::StringTerm {
                            allow_bel: true,
                            saw_esc: false,
                        };
                    }
                    '\u{0090}' | '\u{0098}' | '\u{009E}' | '\u{009F}' => {
                        self.state = SanitizerState::StringTerm {
                            allow_bel: false,
                            saw_esc: false,
                        };
                    }
                    '\n' => out.push(if single_line { ' ' } else { '\n' }),
                    '\t' => out.push_str("    "),
                    '\r' => {}
                    c if is_stripped_control_or_bidi(c) => {}
                    c => out.push(c),
                },
                SanitizerState::Esc => match ch {
                    '[' => self.state = SanitizerState::Csi,
                    ']' => {
                        self.state = SanitizerState::StringTerm {
                            allow_bel: true,
                            saw_esc: false,
                        };
                    }
                    'P' | 'X' | '^' | '_' => {
                        self.state = SanitizerState::StringTerm {
                            allow_bel: false,
                            saw_esc: false,
                        };
                    }
                    c if ('@'..='_').contains(&c) => {
                        self.state = SanitizerState::Normal;
                    }
                    // Unrecognized follow-up after lone ESC: recover to Normal and re-process char.
                    other => {
                        self.state = SanitizerState::Normal;
                        if other == '\n' {
                            out.push(if single_line { ' ' } else { '\n' });
                        } else if other == '\t' {
                            out.push_str("    ");
                        } else if other == '\x1b' {
                            self.state = SanitizerState::Esc;
                        } else if !is_stripped_control_or_bidi(other) && other != '\r' {
                            out.push(other);
                        }
                    }
                },
                SanitizerState::Csi => {
                    if ('@'..='~').contains(&ch) {
                        self.state = SanitizerState::Normal;
                    }
                }
                SanitizerState::StringTerm { allow_bel, saw_esc } => {
                    if saw_esc {
                        if ch == '\\' {
                            self.state = SanitizerState::Normal;
                        } else if ch == '\x1b' {
                            self.state = SanitizerState::StringTerm {
                                allow_bel,
                                saw_esc: true,
                            };
                        } else {
                            self.state = SanitizerState::StringTerm {
                                allow_bel,
                                saw_esc: false,
                            };
                        }
                    } else if (allow_bel && ch == '\x07') || ch == '\u{009C}' {
                        self.state = SanitizerState::Normal;
                    } else if ch == '\x1b' {
                        self.state = SanitizerState::StringTerm {
                            allow_bel,
                            saw_esc: true,
                        };
                    }
                }
            }
        }

        out
    }
}

pub fn is_stripped_control_or_bidi(ch: char) -> bool {
    let code = ch as u32;
    if code <= 0x1F || code == 0x7F || (0x80..=0x9F).contains(&code) {
        return true;
    }
    matches!(
        ch,
        // Zero-width / format characters that terminals may render as garbage
        // or invisible glyphs while ratatui counts them as width-1 cells.
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'
        // BiDi control / embedding / override / isolate characters.
        | '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        // Line/paragraph separators: not Cc controls, but terminals may
        // interpret them as newlines or render them as invisible, causing
        // visual misalignment that looks like scrollbar-column corruption.
        | '\u{2028}' | '\u{2029}'
    )
}

/// Strip ANSI/VT escape sequences, dangerous controls, and Unicode BiDi spoofing characters.
/// Preserves `\n`, expands `\t` to 4 spaces, and preserves valid UTF-8 text.
pub fn sanitize_terminal_text(input: &str) -> String {
    TerminalSanitizer::new().push(input)
}

/// Sanitize text intended for single-line UI/CLI fields (headers, status bars, labels, options)
/// by stripping escape/control/BiDi sequences and replacing newlines with spaces.
pub fn sanitize_single_line(input: &str) -> String {
    TerminalSanitizer::new().push_single_line(input)
}

#[cfg(test)]
#[path = "../../../tests/unit/sanitize.rs"]
mod tests;
