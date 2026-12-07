// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use std::path::PathBuf;

/// Generate `num_bytes` random bytes encoded as lowercase hex.
pub fn random_hex(num_bytes: usize) -> Result<String> {
    let mut raw = vec![0u8; num_bytes];
    getrandom::fill(&mut raw).map_err(|e| anyhow!("Failed to generate random bytes: {e}"))?;
    let mut hex = String::with_capacity(num_bytes * 2);
    for b in raw {
        hex.push(hex_nibble(b >> 4));
        hex.push(hex_nibble(b & 0x0f));
    }
    Ok(hex)
}

fn hex_nibble(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'a' + (v - 10)) as char,
        _ => '0',
    }
}

/// Truncate a string cleanly along Unicode scalar boundaries, appending `"..."` if cut.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else if max_chars <= 3 {
        s.chars().take(max_chars).collect()
    } else {
        let cut: String = s.chars().take(max_chars - 3).collect();
        format!("{cut}...")
    }
}

/// Return the longest valid UTF-8 prefix of `s` with byte length `<= max_bytes`.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Resolve an XDG path using `env_var`, falling back to `$HOME/<home_fallback...>/<suffix...>`.
pub fn xdg_path(env_var: &str, home_fallback: &[&str], suffix: &[&str]) -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var(env_var)
        && !xdg.is_empty()
    {
        let mut p = PathBuf::from(xdg);
        for part in suffix {
            p.push(part);
        }
        return Some(p);
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let mut p = PathBuf::from(home);
        for part in home_fallback {
            p.push(part);
        }
        for part in suffix {
            p.push(part);
        }
        return Some(p);
    }
    None
}

#[cfg(test)]
#[path = "../tests/unit/util.rs"]
mod tests;
