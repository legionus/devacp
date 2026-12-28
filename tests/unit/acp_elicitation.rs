// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use serde_json::json;

#[test]
fn parses_form_request_with_all_supported_field_types() {
    let params = json!({
        "sessionId": "s-1",
        "toolCallId": "tc-42",
        "requestId": 7,
        "mode": "form",
        "message": "Provide \x1b[31mconfig\x1b[0m details",
        "requestedSchema": {
            "type": "object",
            "required": ["email", "strategy"],
            "properties": {
                "email": {
                    "type": "string",
                    "title": "Email \x1b[32mAddr\x1b[0m",
                    "description": "Primary contact\naddress",
                    "format": "email",
                    "minLength": 5,
                    "maxLength": 64,
                    "default": "a@example.com"
                },
                "strategy": {
                    "type": "string",
                    "title": "Strategy",
                    "oneOf": [
                        { "const": "safe", "title": "Safe\x1b[0m Mode" },
                        { "const": "fast", "title": "Fast Mode" }
                    ],
                    "default": "fast"
                },
                "env": {
                    "type": "string",
                    "enum": ["dev", "prod"],
                    "enumNames": ["Development", "Production"]
                },
                "retries": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 10,
                    "default": 3
                },
                "ratio": {
                    "type": "number",
                    "minimum": 0.0,
                    "maximum": 1.0,
                    "default": 0.5
                },
                "confirm": {
                    "type": "boolean",
                    "default": true
                },
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 2,
                    "items": {
                        "anyOf": [
                            { "const": "a", "title": "Alpha" },
                            { "const": "b", "title": "Beta" },
                            { "const": "c", "title": "Gamma" }
                        ]
                    },
                    "default": ["b", "invalid"]
                },
                "scopes": {
                    "type": "array",
                    "items": {
                        "enum": ["read", "write"]
                    }
                }
            }
        }
    });

    let req = parse_elicitation_request(params).unwrap();
    assert_eq!(req.session_id.as_deref(), Some("s-1"));
    assert_eq!(req.tool_call_id.as_deref(), Some("tc-42"));
    assert_eq!(req.request_id, Some(json!(7)));
    assert_eq!(req.message, "Provide config details");

    let ElicitationMode::Form { fields } = req.mode else {
        panic!("expected form mode");
    };
    assert_eq!(fields.len(), 8);

    let find = |name: &str| fields.iter().find(|f| f.name == name).unwrap();
    let email = find("email");
    assert!(email.required);
    assert_eq!(email.title, "Email Addr");
    assert!(!email.description.as_deref().unwrap().contains('\n'));
    assert!(matches!(
        &email.kind,
        ElicitationFieldKind::Text {
            format: Some(ElicitationStringFormat::Email),
            min_length: Some(5),
            max_length: Some(64),
            default: Some(d),
        } if d == "a@example.com"
    ));

    let strategy = find("strategy");
    assert!(strategy.required);
    assert!(matches!(
        &strategy.kind,
        ElicitationFieldKind::SingleSelect { options, default: Some(d) }
            if options.len() == 2 && options[0].label == "Safe Mode" && d == "fast"
    ));

    let env = find("env");
    assert!(matches!(
        &env.kind,
        ElicitationFieldKind::SingleSelect { options, default: None }
            if options[0].label == "Development" && options[1].value == "prod"
    ));

    let tags = find("tags");
    assert!(matches!(
        &tags.kind,
        ElicitationFieldKind::MultiSelect { options, min_items: Some(1), max_items: Some(2), default }
            if options.len() == 3 && default == &vec!["b".to_string()]
    ));
}

#[test]
fn parses_empty_form_schema() {
    let req = parse_elicitation_request(json!({
        "mode": "form",
        "message": "Confirm empty form",
        "requestedSchema": {
            "type": "object",
            "properties": {}
        }
    }))
    .unwrap();
    assert!(matches!(req.mode, ElicitationMode::Form { fields } if fields.is_empty()));
}

#[test]
fn parses_valid_url_requests_and_extracts_host() {
    let req = parse_elicitation_request(json!({
        "mode": "url",
        "elicitationId": "el-1",
        "url": "https://auth.example.com:8443/oauth/start?state=xyz",
        "message": "Sign in to continue",
        "toolCallId": "\x1b[33mtc-9\x1b[0m"
    }))
    .unwrap();
    assert_eq!(req.tool_call_id.as_deref(), Some("tc-9"));
    assert!(matches!(
        req.mode,
        ElicitationMode::Url { elicitation_id, host_display, .. }
            if elicitation_id == "el-1" && host_display == "auth.example.com:8443"
    ));

    assert_eq!(
        validate_elicitation_url("http://[::1]:8080/cb").unwrap(),
        "[::1]:8080"
    );
    assert_eq!(
        validate_elicitation_url("https://example.org").unwrap(),
        "example.org"
    );
}

#[test]
fn rejects_invalid_elicitation_requests_and_schemas() {
    // Missing or unknown mode
    assert!(parse_elicitation_request(json!({ "message": "hi" })).is_err());
    assert!(parse_elicitation_request(json!({ "mode": "popup", "message": "hi" })).is_err());
    // Empty message
    assert!(
        parse_elicitation_request(
            json!({ "mode": "form", "message": "   ", "requestedSchema": {} })
        )
        .is_err()
    );
    // Nested object field
    assert!(
        parse_elicitation_request(json!({
            "mode": "form",
            "message": "hi",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "nested": { "type": "object", "properties": {} }
                }
            }
        }))
        .is_err()
    );
    // Inverted ranges
    assert!(
        parse_elicitation_request(json!({
            "mode": "form",
            "message": "hi",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "s": { "type": "string", "minLength": 10, "maxLength": 2 }
                }
            }
        }))
        .is_err()
    );
    assert!(
        parse_elicitation_request(json!({
            "mode": "form",
            "message": "hi",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "n": { "type": "number", "minimum": 5, "maximum": 1 }
                }
            }
        }))
        .is_err()
    );
    assert!(parse_elicitation_request(json!({
        "mode": "form",
        "message": "hi",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "a": { "type": "array", "minItems": 3, "maxItems": 1, "items": { "enum": ["x"] } }
            }
        }
    })).is_err());

    // Too many fields
    let mut props = serde_json::Map::new();
    for i in 0..=MAX_ELICITATION_FIELDS {
        props.insert(format!("f{i}"), json!({ "type": "boolean" }));
    }
    assert!(
        parse_elicitation_request(json!({
            "mode": "form",
            "message": "too many",
            "requestedSchema": { "type": "object", "properties": props }
        }))
        .is_err()
    );

    // Too many enum options
    let many: Vec<String> = (0..=MAX_ELICITATION_ENUM_OPTIONS)
        .map(|i| format!("opt-{i}"))
        .collect();
    assert!(
        parse_elicitation_request(json!({
            "mode": "form",
            "message": "too many opts",
            "requestedSchema": {
                "type": "object",
                "properties": { "c": { "type": "string", "enum": many } }
            }
        }))
        .is_err()
    );

    // Unsafe / malformed URLs and missing elicitationId
    for bad_url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
        "https://trusted.com@evil.com/login",
        "https://example.com/a b",
        "https://example.com/\x1b[31m",
        "https:///path",
        "https://example.com:0/path",
        "https://example.com:abc/path",
        "https://[::1/path",
    ] {
        assert!(
            validate_elicitation_url(bad_url).is_err(),
            "expected URL to be rejected: {bad_url:?}"
        );
    }
    assert!(
        parse_elicitation_request(json!({
            "mode": "url",
            "url": "https://example.com",
            "message": "missing id"
        }))
        .is_err()
    );
    assert!(
        parse_elicitation_request(json!({
            "mode": "url",
            "elicitationId": "bad\x07id",
            "url": "https://example.com",
            "message": "ctrl in id"
        }))
        .is_err()
    );
}

#[test]
fn validates_string_formats_numbers_and_select_constraints() {
    assert!(validate_string_format(ElicitationStringFormat::Email, "user@example.com").is_ok());
    assert!(validate_string_format(ElicitationStringFormat::Email, "bad@domain").is_err());
    assert!(validate_string_format(ElicitationStringFormat::Email, "a b@example.com").is_err());

    assert!(validate_string_format(ElicitationStringFormat::Uri, "https://example.com/x").is_ok());
    assert!(validate_string_format(ElicitationStringFormat::Uri, "not-a-uri").is_err());

    assert!(validate_string_format(ElicitationStringFormat::Date, "2024-02-29").is_ok());
    assert!(validate_string_format(ElicitationStringFormat::Date, "2025-02-29").is_err());
    assert!(validate_string_format(ElicitationStringFormat::Date, "2025-13-01").is_err());

    assert!(
        validate_string_format(ElicitationStringFormat::DateTime, "2026-01-15T12:30:00Z").is_ok()
    );
    assert!(
        validate_string_format(
            ElicitationStringFormat::DateTime,
            "2026-01-15T12:30:00.123+02:00"
        )
        .is_ok()
    );
    assert!(
        validate_string_format(ElicitationStringFormat::DateTime, "2026-01-15 12:30:00").is_err()
    );

    let int_field = ElicitationField {
        name: "count".into(),
        title: "Count".into(),
        description: None,
        required: true,
        kind: ElicitationFieldKind::Number {
            integer_only: true,
            minimum: Some(1.0),
            maximum: Some(5.0),
            default: None,
        },
    };
    assert!(validate_text_input(&int_field, "").is_err());
    assert!(validate_text_input(&int_field, "2.5").is_err());
    assert!(validate_text_input(&int_field, "0").is_err());
    assert!(validate_text_input(&int_field, "6").is_err());
    assert_eq!(
        validate_text_input(&int_field, "4").unwrap(),
        Some(ElicitationValue::Integer(4))
    );

    let opt_text = ElicitationField {
        name: "note".into(),
        title: "Note".into(),
        description: None,
        required: false,
        kind: ElicitationFieldKind::Text {
            format: None,
            min_length: Some(3),
            max_length: Some(5),
            default: None,
        },
    };
    assert_eq!(validate_text_input(&opt_text, "").unwrap(), None);
    assert!(validate_text_input(&opt_text, "ab").is_err());
    assert!(validate_text_input(&opt_text, "abcdef").is_err());
    assert_eq!(
        validate_text_input(&opt_text, "abc").unwrap(),
        Some(ElicitationValue::String("abc".into()))
    );

    let multi = ElicitationField {
        name: "items".into(),
        title: "Items".into(),
        description: None,
        required: false,
        kind: ElicitationFieldKind::MultiSelect {
            options: vec![
                ElicitationOption {
                    value: "a".into(),
                    label: "A".into(),
                },
                ElicitationOption {
                    value: "b".into(),
                    label: "B".into(),
                },
                ElicitationOption {
                    value: "c".into(),
                    label: "C".into(),
                },
            ],
            min_items: Some(1),
            max_items: Some(2),
            default: vec![],
        },
    };
    assert!(validate_multi_select(&multi, &[false, false, false]).is_err());
    assert!(validate_multi_select(&multi, &[true, true, true]).is_err());
    assert_eq!(
        validate_multi_select(&multi, &[true, false, true]).unwrap(),
        Some(ElicitationValue::StringArray(vec!["a".into(), "c".into()]))
    );

    let single = ElicitationField {
        name: "env".into(),
        title: "Env".into(),
        description: None,
        required: true,
        kind: ElicitationFieldKind::SingleSelect {
            options: vec![ElicitationOption {
                value: "dev".into(),
                label: "Dev".into(),
            }],
            default: None,
        },
    };
    assert!(validate_single_select(&single, None).is_err());
    assert_eq!(
        validate_single_select(&single, Some(0)).unwrap(),
        Some(ElicitationValue::String("dev".into()))
    );
}

#[test]
fn encodes_elicitation_outcomes() {
    let mut content = BTreeMap::new();
    content.insert("name".into(), ElicitationValue::String("alice".into()));
    content.insert("ok".into(), ElicitationValue::Bool(true));
    assert_eq!(
        encode_elicitation_outcome(&ElicitationOutcome::Accept {
            content: Some(content)
        }),
        json!({ "action": "accept", "content": { "name": "alice", "ok": true } })
    );
    assert_eq!(
        encode_elicitation_outcome(&ElicitationOutcome::Accept { content: None }),
        json!({ "action": "accept" })
    );
    assert_eq!(
        encode_elicitation_outcome(&ElicitationOutcome::Decline),
        json!({ "action": "decline" })
    );
    assert_eq!(
        encode_elicitation_outcome(&ElicitationOutcome::Cancel),
        json!({ "action": "cancel" })
    );
}

#[test]
fn validates_all_string_formats_and_number_integer_boolean_edge_cases() {
    for (fmt, good, bad) in [
        (ElicitationStringFormat::Email, "a@b.co", "not-an-email"),
        (
            ElicitationStringFormat::Uri,
            "https://example.com/x",
            "not a uri",
        ),
        (ElicitationStringFormat::Date, "2026-12-26", "2026-13-40"),
        (
            ElicitationStringFormat::DateTime,
            "2026-12-26T10:00:00Z",
            "not-a-datetime",
        ),
    ] {
        assert!(validate_string_format(fmt, good).is_ok(), "good {good}");
        assert!(validate_string_format(fmt, bad).is_err(), "bad {bad}");
    }

    let text_field = ElicitationField {
        name: "t".into(),
        title: "T".into(),
        description: None,
        required: true,
        kind: ElicitationFieldKind::Text {
            min_length: Some(3),
            max_length: Some(5),
            format: None,
            default: None,
        },
    };
    assert!(validate_text_input(&text_field, "").is_err());
    assert!(validate_text_input(&text_field, "ab").is_err());
    assert!(validate_text_input(&text_field, "abcdef").is_err());
    assert!(validate_text_input(&text_field, "abcd").is_ok());

    let int_field = ElicitationField {
        name: "n".into(),
        title: "N".into(),
        description: None,
        required: true,
        kind: ElicitationFieldKind::Number {
            integer_only: true,
            minimum: Some(1.0),
            maximum: Some(10.0),
            default: None,
        },
    };
    assert!(validate_text_input(&int_field, "3.5").is_err());
    assert!(validate_text_input(&int_field, "0").is_err());
    assert!(validate_text_input(&int_field, "11").is_err());
    assert_eq!(
        validate_text_input(&int_field, "5").unwrap(),
        Some(ElicitationValue::Integer(5))
    );

    let float_field = ElicitationField {
        name: "f".into(),
        title: "F".into(),
        description: None,
        required: false,
        kind: ElicitationFieldKind::Number {
            integer_only: false,
            minimum: Some(-1.0),
            maximum: Some(2.0),
            default: None,
        },
    };
    assert_eq!(validate_text_input(&float_field, " ").unwrap(), None);
    assert!(validate_text_input(&float_field, "nan").is_err());
    assert!(validate_text_input(&float_field, "1.5").is_ok());
}

#[test]
fn rejects_bidi_zero_width_unicode_whitespace_and_backslash_urls() {
    for bad in [
        "https://example.com/\u{202E}txt.exe",
        "https://example.com/\u{200B}auth",
        "https://example.com/\u{2028}next",
        "https://example.com/\u{00A0}space",
        "https://evil.com\\trusted.example.com/auth",
        "https://evil.com\\trusted.com:443",
    ] {
        assert!(
            validate_elicitation_url(bad).is_err(),
            "expected URL rejection for {bad:?}"
        );
        let req = json!({
            "mode": "url",
            "message": "Open link",
            "elicitationId": "e-1",
            "url": bad
        });
        assert!(
            parse_elicitation_request(req).is_err(),
            "expected request rejection for {bad:?}"
        );
    }
}

#[test]
fn deduplicates_multiselect_default_values_in_order() {
    let mut repeated = Vec::new();
    for _ in 0..500 {
        repeated.push(json!("b"));
        repeated.push(json!("a"));
        repeated.push(json!("invalid"));
    }
    let req = json!({
        "mode": "form",
        "message": "Pick items",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "tags": {
                    "type": "array",
                    "items": {
                        "enum": ["a", "b", "c"]
                    },
                    "default": repeated
                }
            }
        }
    });
    let parsed = parse_elicitation_request(req).unwrap();
    let ElicitationMode::Form { fields } = parsed.mode else {
        panic!("expected form mode");
    };
    let ElicitationFieldKind::MultiSelect {
        options, default, ..
    } = &fields[0].kind
    else {
        panic!("expected multiselect");
    };
    assert_eq!(default, &vec!["b".to_string(), "a".to_string()]);
    assert!(default.len() <= options.len());
}
