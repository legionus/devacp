// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz ACP v1 and v2 wire decoders and incoming RPC dispatch on arbitrary
//! JSON payloads and method names.

#![no_main]

use devacp::fuzz_hooks::exercise_acp_wire;
use devacp_fuzz::{assert_sanitized_multiline, assert_sanitized_single_line};
use libfuzzer_sys::fuzz_target;
use serde_json::{Value, json};

const KNOWN_METHODS: &[&str] = &[
    "session/update",
    "session/request_permission",
    "elicitation/create",
    "elicitation/complete",
    "$/cancel_request",
    "session/state",
    "quota/status_update",
    "quota/update",
];

fn run_and_check(dialect_v2: bool, is_request: bool, method: &str, id: Value, payload: Value) {
    let audit = exercise_acp_wire(dialect_v2, is_request, method, id, payload);
    assert_ne!(
        audit.negotiated_v1_or_v2,
        Some(false),
        "ACP dialect round-trip mismatch"
    );
    for line in &audit.sanitized_single_lines {
        assert_sanitized_single_line(line, "acp_wire single-line");
    }
    for text in &audit.sanitized_multilines {
        assert_sanitized_multiline(text, "acp_wire multiline");
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 || data.len() > 64 * 1024 {
        return;
    }

    let flags = data[0];
    let is_request = (flags & 1) != 0;
    let use_custom_method = (flags & 2) != 0;
    let id = match (flags >> 2) & 3 {
        0 => json!(1),
        1 => json!("req-1"),
        2 => Value::Null,
        _ => json!(-1),
    };
    let rest = &data[1..];

    let (method_owned, json_bytes) = if use_custom_method {
        if let Some(nul) = rest.iter().position(|&b| b == 0) {
            (
                String::from_utf8_lossy(&rest[..nul]).into_owned(),
                &rest[nul + 1..],
            )
        } else {
            (String::from_utf8_lossy(rest).into_owned(), &[][..])
        }
    } else {
        let idx = usize::from(flags >> 4) % KNOWN_METHODS.len();
        (KNOWN_METHODS[idx].to_string(), rest)
    };

    let Ok(payload) = serde_json::from_slice::<Value>(json_bytes) else {
        return;
    };

    run_and_check(
        false,
        is_request,
        &method_owned,
        id.clone(),
        payload.clone(),
    );
    run_and_check(true, is_request, &method_owned, id, payload);
});
