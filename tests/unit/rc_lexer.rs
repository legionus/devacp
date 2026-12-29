// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn splits_quotes_escapes_and_preserves_rc_operators() {
    assert_eq!(
        split_words(r#"my-agent --flag "hello world" 'x y' a=b c;d #hash"#).unwrap(),
        vec![
            "my-agent",
            "--flag",
            "hello world",
            "x y",
            "a=b",
            "c;d",
            "#hash"
        ]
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
fn tokenizes_rc_operators_and_comments_and_joins_continuations() {
    let toks = tokenize_line(r#"set a="x;y" # comment"#, "devacprc", 3, true).unwrap();
    assert_eq!(toks.len(), 4);
    assert_eq!(toks[0].kind, TokenKind::Word("set".into()));
    assert_eq!(toks[1].kind, TokenKind::Word("a".into()));
    assert_eq!(toks[2].kind, TokenKind::Equals);
    assert_eq!(toks[3].kind, TokenKind::Quoted("x;y".into()));
    assert_eq!(toks[0].span.line, 3);

    let chain = tokenize_line(r#"%mark-delete; %expunge"#, "devacprc", 1, true).unwrap();
    assert_eq!(chain.len(), 3);
    assert_eq!(chain[1].kind, TokenKind::Semicolon);

    let blk = tokenize_line(
        r#"agent opencode { command = "opencode" }"#,
        "devacprc",
        1,
        true,
    )
    .unwrap();
    assert_eq!(blk[2].kind, TokenKind::LBrace);
    assert_eq!(blk[6].kind, TokenKind::RBrace);

    // Braces inside quotes stay literal (status bar #{var} and advertise_url {port}).
    let quoted = tokenize_line(r##"set chat_format = "#{agent}""##, "devacprc", 1, true).unwrap();
    assert_eq!(quoted[3].kind, TokenKind::Quoted("#{agent}".into()));

    let joined = join_continuation_lines("set a = \\\n  1\nset b = 2\n");
    assert_eq!(joined[0], (1, "set a =   1".to_string()));
    assert_eq!(joined[1], (3, "set b = 2".to_string()));
    assert_eq!(joined[2], (4, String::new()));

    // Comments ending with `\` must NOT join the next line, while quoted `#` still continues.
    let comment_lines = join_continuation_lines("# comment\\\nset x = 1 # note\\\nset y = 2\n");
    assert_eq!(comment_lines[0], (1, "# comment\\".to_string()));
    assert_eq!(comment_lines[1], (2, "set x = 1 # note\\".to_string()));
    assert_eq!(comment_lines[2], (3, "set y = 2".to_string()));

    let quoted_hash = join_continuation_lines("set s = \"a # b\" \\\n  tail\n");
    assert_eq!(quoted_hash[0], (1, "set s = \"a # b\"   tail".to_string()));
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

// Property-based tests (proptest): the rc lexer and word splitter must never
// panic on arbitrary input and must be deterministic.
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn tokenize_line_never_panics(s in "(?s).*", split_operators in any::<bool>()) {
            let _ = tokenize_line(&s, "fuzz", 1, split_operators);
        }

        #[test]
        fn split_words_is_deterministic(s in "(?s).*") {
            let first = split_words(&s);
            let second = split_words(&s);
            prop_assert_eq!(first.is_ok(), second.is_ok());
            prop_assert_eq!(first.ok(), second.ok());
        }

        #[test]
        fn join_continuation_lines_never_panics(s in "(?s).*") {
            let _ = join_continuation_lines(&s);
        }
    }
}
