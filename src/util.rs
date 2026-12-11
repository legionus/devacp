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

/// Format a UNIX timestamp (seconds) in UTC as `"YYYY-MM-DD HH:MM"`.
pub fn format_unix_datetime(ts: u64) -> String {
    let (year, month, day, hour, min) = unix_to_utc_parts(ts);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}")
}

/// Format a UNIX timestamp (seconds) in UTC as `"YYYY-MM-DD"`.
#[allow(dead_code)]
pub fn format_unix_date(ts: u64) -> String {
    let (year, month, day, _, _) = unix_to_utc_parts(ts);
    format!("{year:04}-{month:02}-{day:02}")
}

fn unix_to_utc_parts(ts: u64) -> (i64, u32, u32, u64, u64) {
    // Howard Hinnant's civil-from-days algorithm in UTC.
    let days = (ts / 86_400) as i64;
    let rem = ts % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32, hour, min)
}

/// Reusable `SIGTERM` watcher that registers the OS signal handler once.
pub struct SigtermWatcher {
    #[cfg(unix)]
    inner: Option<tokio::signal::unix::Signal>,
}

impl SigtermWatcher {
    pub fn new() -> Self {
        #[cfg(unix)]
        let inner =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        Self {
            #[cfg(unix)]
            inner,
        }
    }

    pub async fn recv(&mut self) {
        #[cfg(unix)]
        if let Some(sig) = self.inner.as_mut() {
            sig.recv().await;
            return;
        }
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
#[path = "../tests/unit/util.rs"]
mod tests;
