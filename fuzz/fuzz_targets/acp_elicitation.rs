// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz ACP elicitation parsing, URL validation, string format validation,
//! field input validators, and UI-string sanitization invariants.

#![no_main]

use devacp::fuzz_hooks::{
    ElicitationAudit, parse_and_exercise_elicitation, validate_elicitation_string_format,
    validate_elicitation_url,
};
use devacp_fuzz::{assert_sanitized_multiline, assert_sanitized_single_line};
use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;

fn check_url_contract(raw_url: &str) {
    if let Ok(host) = validate_elicitation_url(raw_url) {
        let has_http_scheme = raw_url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            || raw_url
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("http://"));
        assert!(has_http_scheme, "accepted URL lacks http(s) scheme");
        assert!(
            !raw_url
                .chars()
                .any(|c| c.is_control() || c.is_ascii_whitespace()),
            "accepted URL contains control/whitespace"
        );
        let rest = if raw_url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        {
            &raw_url[8..]
        } else {
            &raw_url[7..]
        };
        let authority = rest.split_once(['/', '?', '#']).map_or(rest, |(a, _)| a);
        assert!(!authority.contains('@'), "accepted URL contains userinfo");
        assert_sanitized_single_line(&host, "elicitation host");
    }
}

fn check_audit(audit: &ElicitationAudit) {
    assert!(!audit.message.is_empty(), "elicitation message is empty");
    assert_sanitized_multiline(&audit.message, "elicitation message");
    if let Some(sid) = &audit.session_id {
        assert_sanitized_single_line(sid, "elicitation session_id");
    }
    if let Some(tcid) = &audit.tool_call_id {
        assert_sanitized_single_line(tcid, "elicitation tool_call_id");
    }
    if let Some(eid) = &audit.elicitation_id {
        assert_sanitized_single_line(eid, "elicitation id");
    }
    if let Some(host) = &audit.host_display {
        assert_sanitized_single_line(host, "elicitation host_display");
    }
    for title in &audit.field_titles {
        assert_sanitized_single_line(title, "elicitation field title");
    }
    for desc in &audit.field_descriptions {
        assert_sanitized_single_line(desc, "elicitation field description");
    }
    for label in &audit.option_labels {
        assert_sanitized_single_line(label, "elicitation option label");
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 64 * 1024 {
        return;
    }

    // Direct raw mutations hit JSON and URL syntax efficiently.
    let raw_lossy = String::from_utf8_lossy(data);
    check_url_contract(&raw_lossy);
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(data)
        && let Ok(audit) = parse_and_exercise_elicitation(val, &raw_lossy, Some(0), &[true, false])
    {
        check_audit(&audit);
    }

    // Structured split exercises field validators alongside request parsing.
    let mut u = Unstructured::new(data);
    let Ok(raw_json) = u.arbitrary::<String>() else {
        return;
    };
    let raw_url = u.arbitrary::<String>().unwrap_or_default();
    let raw_input = u.arbitrary::<String>().unwrap_or_default();
    let format_kind = u.arbitrary::<u8>().unwrap_or(0);
    let select_idx = u.arbitrary::<Option<u8>>().unwrap_or(None).map(usize::from);
    let checked: Vec<bool> = u.arbitrary::<Vec<bool>>().unwrap_or_default();

    check_url_contract(&raw_url);
    let _ = validate_elicitation_string_format(format_kind, &raw_input);

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_json)
        && let Ok(audit) = parse_and_exercise_elicitation(val, &raw_input, select_idx, &checked)
    {
        check_audit(&audit);
    }
});
