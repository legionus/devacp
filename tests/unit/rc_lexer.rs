// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn splits_quotes_escapes_and_preserves_rc_operators() {
    assert_eq!(
        split_words(r#"my-agent --flag "hello world" 'x y' a=b c;d #hash"#).unwrap(),
        vec!["my-agent", "--flag", "hello world", "x y", "a=b", "c;d", "#hash"]
    );
    assert_eq!(
        split_words(r#"echo "a\nb\t\"c\\d" 'raw\n'"#).unwrap(),
        vec!["echo", "a\nb\t\"c\\d", r"raw\n"]
    );
    assert_eq!(
        split_words(r#"pre"mid"'post'"#).unwrap(),
        vec!["premidpost"]
    );
    assert_eq!(split_words(r#"a\ b"#).unwrap(), vec!["a b"]);
    assert_eq!(split_words("   ").unwrap(), Vec::<String>::new());
    assert_eq!(split_words(r#"empty """#).unwrap(), vec!["empty", ""]);
}

#[test]
fn reports_unterminated_quotes_and_trailing_escapes_with_position() {
    let err = split_words(r#"cmd "unterminated"#).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unterminated"), "got: {msg}");
    assert!(msg.contains("<input>:1:"), "got: {msg}");

    let err_single = split_words("cmd 'oops").unwrap_err();
    assert!(err_single.to_string().contains("unterminated"));

    let err_bs = split_words(r#"cmd trailing\"#).unwrap_err();
    assert!(err_bs.to_string().contains("trailing backslash"));
}
