// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::keybindings::BindContext;
use crate::rc::commands::CommandId;
use ratatui::style::Color;

#[test]
fn evaluates_all_directives_and_default_description() {
    let dir = tempfile::tempdir().unwrap();
    let theme_path = dir.path().join("theme.rc");
    std::fs::write(&theme_path, "color ui_divider \"#112233\"\n").unwrap();

    let rc = r#"
# Comment line
set default_agent = "opencode"
set sessions_enabled
unset show_thoughts
bind index "X" "%mark-delete; %expunge"
bind chat "Ctrl+Y" "%copy code" "Copy last code block"
command forget "%permissions reset" "Revoke MCP rules"
command raw "%message-format raw"
source "theme.rc"
ref add linux trees/linux --mount-in-sandbox --desc "Mainline tree"
sandbox-allow cargo test
"#;

    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    eval_rc_str(&mut cfg, rc, "devacprc", Some(dir.path()), &mut stack).unwrap();

    assert_eq!(cfg.default_agent.as_deref(), Some("opencode"));
    assert!(cfg.sessions.enabled);
    assert!(!cfg.show_thoughts);
    assert_eq!(cfg.theme.ui_divider.color(), Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(cfg.refs["linux"].path, dir.path().join("trees/linux"));
    assert!(cfg.refs["linux"].mount_in_sandbox);
    assert_eq!(
        cfg.refs["linux"].description.as_deref(),
        Some("Mainline tree")
    );
    assert_eq!(cfg.sandbox_allow_commands, vec![vec!["cargo", "test"]]);

    let x_binding = cfg
        .keymap
        .entries_for(BindContext::Index)
        .iter()
        .find(|b| b.chord.to_string() == "X")
        .unwrap();
    assert_eq!(x_binding.description, DEFAULT_DESCRIPTION);
    assert_eq!(x_binding.commands.0.len(), 2);

    let y_binding = cfg
        .keymap
        .entries_for(BindContext::Chat)
        .iter()
        .find(|b| b.chord.to_string() == "Ctrl+y")
        .unwrap();
    assert_eq!(y_binding.description, "Copy last code block");
    assert_eq!(y_binding.commands.0[0].id, CommandId::Copy);
    assert_eq!(y_binding.commands.0[0].args, vec!["code"]);

    assert_eq!(
        cfg.commands.get("forget").unwrap().description,
        "Revoke MCP rules"
    );
    assert_eq!(
        cfg.commands.get("raw").unwrap().description,
        DEFAULT_DESCRIPTION
    );
}

#[test]
fn detects_circular_source_and_enforces_depth_limit() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rc");
    let b = dir.path().join("b.rc");
    std::fs::write(&a, "source \"b.rc\"\n").unwrap();
    std::fs::write(&b, "source \"a.rc\"\n").unwrap();

    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    let err = eval_rc_file(&mut cfg, &a, &mut stack).unwrap_err();
    assert!(
        format!("{err:#}").contains("Circular source"),
        "got: {err:#}"
    );

    let mut prev = dir.path().join("d0.rc");
    std::fs::write(&prev, "set show_thoughts\n").unwrap();
    for i in 1..=(MAX_SOURCE_DEPTH + 1) {
        let next = dir.path().join(format!("d{i}.rc"));
        std::fs::write(&next, format!("source \"{}\"\n", prev.display())).unwrap();
        prev = next;
    }
    let mut cfg2 = AppConfig::default();
    let mut stack2 = Vec::new();
    let err2 = eval_rc_file(&mut cfg2, &prev, &mut stack2).unwrap_err();
    assert!(
        format!("{err2:#}").contains("Maximum source depth"),
        "got: {err2:#}"
    );
}

#[test]
fn glob_source_loads_sorted_files_and_ignores_empty_or_missing_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    std::fs::create_dir_all(&agents).unwrap();

    std::fs::write(
        agents.join("02-b.rc"),
        "agent shared {\n  set image = \"localhost/s:latest\"\n  set command = \"second\"\n}\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("01-a.rc"),
        "agent shared {\n  set image = \"localhost/s:latest\"\n  set command = \"first\"\n}\nagent alpha {\n  set image = \"localhost/a:latest\"\n  set command = \"alpha\"\n}\n",
    )
    .unwrap();
    std::fs::write(agents.join("ignored.txt"), "not valid rc !!!\n").unwrap();

    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    eval_rc_str(
        &mut cfg,
        "source \"agents/*.rc\"\nsource \"missing-dir/*.rc\"\nsource \"agents/none-*.rc\"\n",
        "devacprc",
        Some(dir.path()),
        &mut stack,
    )
    .unwrap();

    assert!(cfg.agents.contains_key("alpha"));
    assert_eq!(cfg.agents["shared"].command, "second");

    // Non-glob missing path remains a hard error.
    let err = eval_rc_str(
        &mut cfg,
        "source \"agents/missing.rc\"\n",
        "devacprc",
        Some(dir.path()),
        &mut stack,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("missing.rc"), "got: {err:#}");

    // Character class and '?' matching work.
    assert!(wildcard_match("0?-a.rc", "01-a.rc"));
    assert!(wildcard_match("0[12]-*.rc", "02-b.rc"));
    assert!(!wildcard_match("0[34]-*.rc", "02-b.rc"));
}

#[test]
fn rejects_malformed_directives_and_handles_unbind_uncommand_and_ref_remove() {
    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    let rc = r#"
bind chat "Ctrl+Y" "%copy"
unbind chat "Ctrl+Y"
command custom "%help"
uncommand custom
ref add docs /tmp/docs
ref remove docs
"#;
    eval_rc_str(&mut cfg, rc, "t.rc", None, &mut stack).unwrap();
    assert!(!cfg.refs.contains_key("docs"));
    assert!(cfg.commands.get("custom").is_none());

    for bad in [
        "unknown_directive foo",
        "set",
        "unset",
        "reset",
        "source",
        "bind chat",
        "unbind chat",
        "command",
        "uncommand",
        "color ui_divider",
        "ref bad_sub foo",
        "sandbox-allow",
    ] {
        assert!(
            eval_rc_str(&mut cfg, bad, "bad.rc", None, &mut stack).is_err(),
            "expected error for: {bad}"
        );
    }
}

#[test]
fn source_checks_glob_only_in_raw_path_and_sandbox_allow_keeps_flag_equals() {
    let dir = tempfile::tempdir().unwrap();
    let tricky_base = dir.path().join("dir[1]");
    std::fs::create_dir_all(&tricky_base).unwrap();

    // Missing literal `sub.rc` under a base_dir with `[1]` must fail instead of
    // being treated as a glob pattern.
    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    let err = eval_rc_str(
        &mut cfg,
        "source \"sub.rc\"\n",
        "devacprc",
        Some(&tricky_base),
        &mut stack,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("sub.rc"), "got: {err:#}");

    std::fs::write(
        tricky_base.join("sub.rc"),
        "sandbox-allow cargo test --color=never\n",
    )
    .unwrap();
    eval_rc_str(
        &mut cfg,
        "source \"sub.rc\"\n",
        "devacprc",
        Some(&tricky_base),
        &mut stack,
    )
    .unwrap();
    assert_eq!(
        cfg.sandbox_allow_commands,
        vec![vec!["cargo", "test", "--color=never"]]
    );
}
