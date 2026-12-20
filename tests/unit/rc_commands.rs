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
fn slash_command_table_registers_overrides_and_unregisters() {
    let mut table = SlashCommandTable::default();
    let seq = parse_command_seq("%permissions reset", "devacprc", 1).unwrap();
    table
        .register("/forget", seq.clone(), "Revoke rules".into())
        .unwrap();
    assert!(table.contains_bare("forget"));
    assert!(table.contains_bare("FORGET"));
    assert_eq!(table.get_bare("forget").unwrap().commands, seq);
    assert!(table.unregister("/forget").unwrap());
    assert!(!table.contains_bare("forget"));

    assert!(table.register("noslash", seq.clone(), "bad".into()).is_err());
    assert!(table.register("//double", seq, "bad".into()).is_err());
}
