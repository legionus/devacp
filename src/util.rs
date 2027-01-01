// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, anyhow};
use regex::Regex;
use serde_json::Value;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::Hash;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Generate `num_bytes` random bytes encoded as lowercase hex.
pub(crate) fn random_hex(num_bytes: usize) -> Result<String> {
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

/// Streaming FIPS 180-4 SHA-256 hasher backed by `sha2::Sha256`.
#[derive(Default)]
pub(crate) struct Sha256(sha2::Sha256);

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self(sha2::Sha256::new())
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub(crate) fn finalize_bytes(self) -> [u8; 32] {
        self.0.finalize().into()
    }

    pub(crate) fn finalize_hex(self) -> String {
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
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

/// Compute streaming SHA-256 hex digest of a file on disk in 64 KiB chunks.
pub(crate) fn sha256_file_hex(path: &Path) -> Result<String> {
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
pub(crate) fn trim_incomplete_utf8_tail(bytes: &[u8]) -> usize {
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
pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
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

/// Return the longest valid UTF-8 prefix of `s` with byte length `<= max_bytes`.
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or(s)
}

/// Resolve an XDG path using `env_var`, falling back to `$HOME/<home_fallback...>/<suffix...>`.
pub(crate) fn xdg_path(env_var: &str, home_fallback: &[&str], suffix: &[&str]) -> Option<PathBuf> {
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
pub(crate) fn format_unix_datetime(ts: u64) -> String {
    let (year, month, day, hour, min) = unix_to_utc_parts(ts);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}")
}

/// Format an elapsed duration concisely without collapsing sub-second runs to `0s`.
pub(crate) fn format_duration_compact(d: std::time::Duration) -> String {
    if d.is_zero() {
        return "0ms".to_string();
    }
    if d.as_millis() == 0 {
        return format!("{}us", d.as_micros().max(1));
    }
    let secs = d.as_secs();
    if secs == 0 {
        return format!("{}ms", d.as_millis());
    }
    if secs < 60 {
        let tenths = d.as_millis() / 100;
        return format!("{}.{}s", tenths / 10, tenths % 10);
    }
    if secs < 3600 {
        return format!("{}m{:02}s", secs / 60, secs % 60);
    }
    format!(
        "{}h{:02}m{:02}s",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Format a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
pub(crate) fn format_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u128); 4] = [
        ("TiB", 1024_u128 * 1024 * 1024 * 1024),
        ("GiB", 1024_u128 * 1024 * 1024),
        ("MiB", 1024_u128 * 1024),
        ("KiB", 1024_u128),
    ];
    let val = u128::from(bytes);
    if val < 1024 {
        return format!("{bytes} B");
    }
    for (idx, &(unit, scale)) in UNITS.iter().enumerate() {
        if val >= scale {
            let tenths = (val * 10 + scale / 2) / scale;
            if idx > 0
                && tenths >= 10_240
                && let Some(&(next_unit, next_scale)) = UNITS.get(idx - 1)
            {
                let next_tenths = (val * 10 + next_scale / 2) / next_scale;
                return format!("{}.{} {next_unit}", next_tenths / 10, next_tenths % 10);
            }
            return format!("{}.{} {unit}", tenths / 10, tenths % 10);
        }
    }
    format!("{bytes} B")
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

/// Format a Unix timestamp in seconds as RFC 3339 / ISO 8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub(crate) fn format_unix_iso8601(ts: u64) -> String {
    let (year, month, day, hour, min) = unix_to_utc_parts(ts);
    let sec = ts % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Encode arbitrary bytes as standard RFC 4648 base64 with `=` padding.
pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b64 = |idx: usize| TABLE.get(idx & 0x3f).map_or('=', |&b| b as char);
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let Some(&b0) = chunk.first() else {
            continue;
        };
        let b0 = b0 as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(b64(b0 >> 2));
        out.push(b64(((b0 & 0x03) << 4) | (b1 >> 4)));
        if chunk.len() > 1 {
            out.push(b64(((b1 & 0x0f) << 2) | (b2 >> 6)));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(b64(b2));
        } else {
            out.push('=');
        }
    }
    out
}

/// Reusable `SIGTERM` / `SIGHUP` watcher that registers the OS signal handlers once.
pub(crate) struct SigtermWatcher {
    #[cfg(unix)]
    inner: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sighup: Option<tokio::signal::unix::Signal>,
}

impl SigtermWatcher {
    pub(crate) fn new() -> Self {
        #[cfg(unix)]
        let inner = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        #[cfg(unix)]
        let sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
        Self {
            #[cfg(unix)]
            inner,
            #[cfg(unix)]
            sighup,
        }
    }

    pub(crate) async fn recv(&mut self) {
        #[cfg(unix)]
        match (self.inner.as_mut(), self.sighup.as_mut()) {
            (Some(term), Some(hup)) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = hup.recv() => {}
                }
                return;
            }
            (Some(term), None) => {
                term.recv().await;
                return;
            }
            (None, Some(hup)) => {
                hup.recv().await;
                return;
            }
            (None, None) => {}
        }
        std::future::pending::<()>().await;
    }
}

/// Extract the first `http://` or `https://` URL from a text line, trimming
/// surrounding quotes or trailing punctuation.
pub(crate) fn extract_http_url(line: &str) -> Option<String> {
    let start = line
        .find("https://")
        .into_iter()
        .chain(line.find("http://"))
        .min()?;
    let rest = line.get(start..)?;
    let raw: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    let trimmed = raw.trim_end_matches(['"', '\'', ')', ']', '}', '>', ',', ';', '.']);
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Fixed-capacity map that evicts the oldest inserted key (FIFO) when full.
pub(crate) struct BoundedFifoMap<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    cap: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedFifoMap<K, V> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap,
        }
    }

    pub(crate) fn insert(&mut self, key: K, val: V) {
        if self.cap == 0 {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(key.clone()) {
            e.insert(val);
            return;
        }
        while self.map.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }

    pub(crate) fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    pub(crate) fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    pub(crate) fn remove(&mut self, key: &K) -> Option<V> {
        let removed = self.map.remove(key)?;
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        Some(removed)
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

/// Fixed-capacity set that evicts the oldest inserted key (FIFO) when full.
pub(crate) struct BoundedFifoSet<K> {
    inner: BoundedFifoMap<K, ()>,
}

impl<K: Eq + Hash + Clone> BoundedFifoSet<K> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            inner: BoundedFifoMap::new(cap),
        }
    }

    pub(crate) fn insert(&mut self, key: K) -> bool {
        if self.inner.contains_key(&key) {
            return false;
        }
        self.inner.insert(key, ());
        true
    }

    pub(crate) fn clear(&mut self) {
        self.inner.clear();
    }
}

/// Compile a regular expression from a compile-time-constant pattern.
///
/// Callers must pass literal patterns only: `Regex::new` cannot fail for a
/// valid constant pattern, and a failure would be a programming error rather
/// than runtime data.
pub(crate) fn constant_re(pattern: &'static str) -> Regex {
    #[expect(
        clippy::expect_used,
        reason = "callers pass compile-time constant regex literals"
    )]
    Regex::new(pattern).expect("compile-time constant regex must be valid")
}

/// Recursively sort JSON object keys so semantically identical values produce
/// identical serialized representations.
pub(crate) fn canonicalize_json(val: &Value) -> Value {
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

#[cfg(test)]
#[path = "../tests/unit/util.rs"]
mod tests;
