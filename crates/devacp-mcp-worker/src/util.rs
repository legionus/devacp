// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared pure utilities used by both `devacp-mcp-worker` and the host cockpit.

use anyhow::Result;
use regex::Regex;
use serde_json::Value;
use sha2::Digest;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

pub(crate) fn hex_nibble(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'a' + (v - 10)) as char,
        _ => '0',
    }
}

/// Streaming FIPS 180-4 SHA-256 hasher backed by `sha2::Sha256`.
#[derive(Debug, Default)]
pub struct Sha256(sha2::Sha256);

impl Sha256 {
    pub fn new() -> Self {
        Self(sha2::Sha256::new())
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize_bytes(self) -> [u8; 32] {
        self.0.finalize().into()
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.finalize_bytes();
        let mut out = String::with_capacity(64);
        for byte in digest {
            out.push(hex_nibble(byte >> 4));
            out.push(hex_nibble(byte & 0x0f));
        }
        out
    }
}

/// Compute standard FIPS 180-4 SHA-256 digest encoded as 64 lowercase hex chars.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

/// Compute streaming SHA-256 hex digest of a file on disk in 64 KiB chunks.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    Ok(hasher.finalize_hex())
}

/// Return the byte length of the longest prefix of `bytes` that does not end
/// in an incomplete trailing UTF-8 scalar sequence (inspecting at most 3 bytes).
pub fn trim_incomplete_utf8_tail(bytes: &[u8]) -> usize {
    let len = bytes.len();
    let max_back = len.min(3);
    for back in 1..=max_back {
        let Some(&b) = bytes.get(len - back) else {
            return len;
        };
        if (b & 0xC0) == 0x80 {
            continue;
        }
        let expected = match b {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return len,
        };
        return if back < expected { len - back } else { len };
    }
    len
}

/// Truncate a string cleanly along Unicode scalar boundaries, appending `"..."` if cut.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let cut_limit = if max_chars <= 3 {
        max_chars
    } else {
        max_chars - 3
    };
    let mut cut_byte = 0usize;
    for (seen, (byte_idx, _)) in s.char_indices().enumerate() {
        if seen == cut_limit {
            cut_byte = byte_idx;
        }
        if seen == max_chars {
            let head = s.get(..cut_byte).unwrap_or("");
            return if max_chars <= 3 {
                head.to_string()
            } else {
                format!("{head}...")
            };
        }
    }
    s.to_string()
}

/// Format a UNIX timestamp (seconds) in UTC as `"YYYY-MM-DD HH:MM"`.
pub fn format_unix_datetime(ts: u64) -> String {
    let (year, month, day, hour, min) = unix_to_utc_parts(ts);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}")
}

pub fn unix_to_utc_parts(ts: u64) -> (i64, u32, u32, u64, u64) {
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

/// Compile a regular expression from a compile-time-constant pattern.
///
/// Callers must pass literal patterns only: `Regex::new` cannot fail for a
/// valid constant pattern, and a failure would be a programming error rather
/// than runtime data.
pub fn constant_re(pattern: &'static str) -> Regex {
    #[expect(
        clippy::expect_used,
        reason = "callers pass compile-time constant regex literals"
    )]
    Regex::new(pattern).expect("compile-time constant regex must be valid")
}

/// Recursively sort JSON object keys so semantically identical values produce
/// identical serialized representations.
pub fn canonicalize_json(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), canonicalize_json(v)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}
