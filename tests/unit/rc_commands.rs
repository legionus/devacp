// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn parses_single_and_chained_command_sequences() {
    let single = parse_command_seq("%sessions", "devacprc", 1).unwrap();
    assert_eq!(single.single_id(), Some(CommandId::Sessions));

    let chain = parse_command_seq(
        r#"%mark-delete; %expunge; %send "hello; world""#,
        "devacprc",
        2,
    )
    .unwrap();
    assert_eq!(chain.0.len(), 3);
    assert_eq!(chain.0[0].id, CommandId::MarkDelete);
    assert_eq!(chain.0[1].id, CommandId::Expunge);
    assert_eq!(chain.0[2].id, CommandId::Send);
    assert_eq!(chain.0[2].args, vec!["hello; world"]);

    assert!(parse_command_seq("", "devacprc", 1).is_err());
    assert!(parse_command_seq(";;", "devacprc", 1).is_err());
    assert!(parse_command_seq("sessions", "devacprc", 1).is_err());
    assert!(parse_command_seq("%no-such-cmd", "devacprc", 1).is_err());
}

#[test]
fn command_table_registers_bare_names_and_rejects_prefixes() {
    let mut table = CommandTable::default();
    let seq = parse_command_seq("%permissions reset", "devacprc", 1).unwrap();
    table
        .register("forget", seq.clone(), "Revoke rules".into())
        .unwrap();
    assert!(table.contains("forget"));
    assert!(table.contains("FORGET"));
    assert_eq!(table.get("forget").unwrap().commands, seq);
    assert!(table.unregister("forget").unwrap());
    assert!(!table.contains("forget"));

    assert!(table.register("/slash", seq.clone(), "bad".into()).is_err());
    assert!(table.register(":colon", seq.clone(), "bad".into()).is_err());
    assert!(table.register("%pct", seq.clone(), "bad".into()).is_err());
    assert!(table.register("has space", seq, "bad".into()).is_err());
    assert!(table.unregister("/forget").is_err());
}

#[test]
fn parse_command_line_handles_rc_directives_percent_chains_aliases_and_pickers() {
    let mut table = CommandTable::default();
    table
        .register(
            "agent-popup",
            parse_command_seq("%agent-popup", "t", 1).unwrap(),
            "Open agent picker".into(),
        )
        .unwrap();
    table
        .register(
            "sandbox-popup",
            parse_command_seq("%sandbox-popup", "t", 1).unwrap(),
            "Open sandbox picker".into(),
        )
        .unwrap();
    table
        .register(
            "title",
            parse_command_seq("%title", "t", 1).unwrap(),
            "Set title".into(),
        )
        .unwrap();
    table
        .register(
            "forget",
            parse_command_seq("%permissions reset", "t", 1).unwrap(),
            "Revoke rules".into(),
        )
        .unwrap();
    table
        .register(
            "copy",
            parse_command_seq("%copy", "t", 1).unwrap(),
            "Copy".into(),
        )
        .unwrap();

    assert_eq!(
        parse_command_line("   ", &table).unwrap(),
        CommandLineAction::Empty
    );

    // Percent command chain
    match parse_command_line("%mark-delete; %expunge", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.0.len(), 2);
            assert_eq!(seq.0[0].id, CommandId::MarkDelete);
            assert_eq!(seq.0[1].id, CommandId::Expunge);
        }
        other => panic!("expected RunCommands, got {other:?}"),
    }

    // Direct devacprc directives
    assert_eq!(
        parse_command_line("set message_format raw", &table).unwrap(),
        CommandLineAction::EvalRc(r#"set "message_format" = "raw""#.to_string())
    );
    assert_eq!(
        parse_command_line("set message_format = raw", &table).unwrap(),
        CommandLineAction::EvalRc("set message_format = raw".to_string())
    );
    assert_eq!(
        parse_command_line("set show_thoughts", &table).unwrap(),
        CommandLineAction::EvalRc("set show_thoughts".to_string())
    );
    assert_eq!(
        parse_command_line("color ui_accent cyan", &table).unwrap(),
        CommandLineAction::EvalRc("color ui_accent cyan".to_string())
    );
    assert_eq!(
        parse_command_line("agent remove old", &table).unwrap(),
        CommandLineAction::EvalRc("agent remove old".to_string())
    );

    // :agent-popup and :sandbox-popup open pickers while :agent remove stays EvalRc
    match parse_command_line("agent-popup", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.single_id(), Some(CommandId::AgentPopup));
        }
        other => panic!("expected AgentPopup, got {other:?}"),
    }
    match parse_command_line("sandbox-popup", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.single_id(), Some(CommandId::SandboxPopup));
        }
        other => panic!("expected SandboxPopup, got {other:?}"),
    }

    // Alias with raw rest arg (keeps semicolon)
    match parse_command_line("title Fix a; b", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.0[0].id, CommandId::Title);
            assert_eq!(seq.0[0].args, vec!["Fix a; b"]);
        }
        other => panic!("expected RunCommands, got {other:?}"),
    }

    // Alias with word args
    match parse_command_line("copy code", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.0[0].id, CommandId::Copy);
            assert_eq!(seq.0[0].args, vec!["code"]);
        }
        other => panic!("expected RunCommands, got {other:?}"),
    }

    // Alias with preset args
    match parse_command_line("forget", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.0[0].id, CommandId::Permissions);
            assert_eq!(seq.0[0].args, vec!["reset"]);
        }
        other => panic!("expected RunCommands, got {other:?}"),
    }

    // Bare internal CommandId without explicit table alias
    match parse_command_line("toggle-index-mode", &table).unwrap() {
        CommandLineAction::RunCommands(seq) => {
            assert_eq!(seq.single_id(), Some(CommandId::ToggleIndexMode));
        }
        other => panic!("expected ToggleIndexMode, got {other:?}"),
    }

    assert!(parse_command_line("no-such-cmd", &table).is_err());
}

#[test]
fn default_commands_use_popup_suffix_and_reject_old_names() {
    let cfg = crate::config::AppConfig::default();

    let expected = [
        ("mode-popup", "%mode-popup", CommandId::ModePopup),
        ("model-popup", "%model-popup", CommandId::ModelPopup),
        ("agent-popup", "%agent-popup", CommandId::AgentPopup),
        ("sandbox-popup", "%sandbox-popup", CommandId::SandboxPopup),
        ("refs-popup", "%refs-popup", CommandId::RefsPopup),
        ("config-popup", "%config-popup", CommandId::ConfigPopup),
        ("folder-popup", "%folder-popup", CommandId::FolderPopup),
        ("plan-popup", "%plan-popup", CommandId::PlanPopup),
        ("plan-toggle", "%plan-toggle", CommandId::PlanToggle),
        ("help", "%help", CommandId::Help),
        ("login", "%login", CommandId::Login),
        ("auth", "%login", CommandId::Login),
    ];
    for (alias, pct, id) in expected {
        assert_eq!(CommandId::parse(pct), Some(id), "expected {pct}");
        match parse_command_line(alias, &cfg.commands).unwrap() {
            CommandLineAction::RunCommands(seq) => assert_eq!(seq.single_id(), Some(id)),
            other => panic!("expected RunCommands for :{alias}, got {other:?}"),
        }
    }

    let removed = [
        "mode", "model", "agent", "sandbox", "refs", "config", "folder", "plan", "plans",
    ];
    for old in removed {
        assert!(
            CommandId::parse(&format!("%{old}")).is_none(),
            "old %{old} should be removed"
        );
        assert!(
            parse_command_line(old, &cfg.commands).is_err(),
            "old :{old} should be rejected"
        );
    }
}
