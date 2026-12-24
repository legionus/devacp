// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

const KNOWN: &[&str] = &["alpha", "beta"];

#[test]
fn parses_literals_and_placeholders() {
    let tpl = Template::parse("{alpha} | {beta} done", KNOWN).unwrap();
    let out = tpl.render(&|name| match name {
        "alpha" => "A".to_string(),
        _ => "B".to_string(),
    });
    assert_eq!(out, "A | B done");
}

#[test]
fn expands_escape_sequences() {
    let tpl = Template::parse("{alpha}\\t{beta}\\n{{lit}}\\\\", KNOWN).unwrap();
    let out = tpl.render(&|name| match name {
        "alpha" => "1".to_string(),
        _ => "2".to_string(),
    });
    assert_eq!(out, "1\t2\n{lit}\\");
}

#[test]
fn rejects_unknown_placeholder_with_known_names() {
    let err = Template::parse("{gamma}", KNOWN).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("Unknown format placeholder '{gamma}'"),
        "got: {msg}"
    );
    assert!(msg.contains("alpha, beta"), "got: {msg}");
}

#[test]
fn rejects_unknown_escape() {
    let err = Template::parse("{alpha}\\q", KNOWN).unwrap_err();
    assert!(
        err.to_string().contains("Unknown escape '\\q'"),
        "got: {err}"
    );
}

#[test]
fn rejects_unclosed_placeholder_and_trailing_backslash() {
    assert!(
        Template::parse("{alpha", KNOWN)
            .unwrap_err()
            .to_string()
            .contains("Unclosed")
    );
    assert!(
        Template::parse("{alpha}\\", KNOWN)
            .unwrap_err()
            .to_string()
            .contains("Trailing backslash")
    );
}

#[test]
fn accepts_brace_escapes_only() {
    assert!(
        Template::parse("{{", KNOWN)
            .unwrap()
            .render(&|_| String::new())
            == "{"
    );
    assert!(
        Template::parse("}}", KNOWN)
            .unwrap()
            .render(&|_| String::new())
            == "}"
    );
}
