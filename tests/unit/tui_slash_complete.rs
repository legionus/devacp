// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::acp::types::{AvailableCommand, AvailableCommandInput};
use crate::config::AppConfig;

fn sample_agent_commands() -> Vec<AvailableCommand> {
    vec![
        AvailableCommand {
            name: "review".into(),
            description: "Review changes".into(),
            input: Some(AvailableCommandInput {
                hint: "<target>".into(),
            }),
        },
        AvailableCommand {
            name: "help".into(),
            description: "Agent help".into(),
            input: None,
        },
        AvailableCommand {
            name: "Zeta".into(),
            description: "Agent Z".into(),
            input: None,
        },
        AvailableCommand {
            name: "alpha".into(),
            description: "Agent A".into(),
            input: None,
        },
    ]
}

#[test]
fn popup_active_only_when_slash_is_first_char() {
    assert!(popup_active("/mo", 3));
    assert!(popup_active("/", 1));
    assert!(popup_active("/model foo", 6));
    assert!(!popup_active("hello /world", 12));
    assert!(!popup_active("no slash here", 5));
}

#[test]
fn popup_active_respects_cursor_past_whitespace() {
    assert!(!popup_active("/model foo", 7));
    assert!(!popup_active("/model foo", 9));
    assert!(popup_active("/model foo", 6));
}

#[test]
fn popup_active_handles_multibyte_utf8_commands() {
    // "/привет" is 7 chars (13 bytes); whitespace is at char index 7.
    assert!(popup_active("/привет arg", 7));
    assert!(!popup_active("/привет arg", 8));
    assert!(!popup_active("/привет arg", 10));
    assert!(popup_active("/привет", 7));
}

#[test]
fn extract_query_strips_leading_slash_and_stops_at_whitespace() {
    assert_eq!(extract_query("/mo", 3), "mo");
    assert_eq!(extract_query("/", 1), "");
    assert_eq!(extract_query("/model foo", 6), "model");
    assert_eq!(extract_query("/model foo", 9), "model");
}

#[test]
fn extract_query_handles_empty_zero_cursor_and_leading_whitespace() {
    assert_eq!(extract_query("", 0), "");
    assert_eq!(extract_query("/", 0), "");
    assert_eq!(extract_query(" /foo", 3), "");
    assert_eq!(extract_query("/foo", 2), "f");
}

#[test]
fn command_popup_active_and_extract_query_work_for_colon_commands() {
    assert!(!command_popup_active("", 0));
    assert!(!command_popup_active("  foo", 2));
    assert!(command_popup_active("mem", 3));
    assert!(command_popup_active("%exp", 4));
    assert!(command_popup_active("set foo = bar", 3));
    assert!(!command_popup_active("set foo = bar", 4));
    assert_eq!(extract_command_query("mem", 3), "mem");
    assert_eq!(extract_command_query("set foo", 3), "set");
    assert_eq!(extract_command_query("set foo", 5), "set");
}

#[test]
fn agent_commands_do_not_escape_with_double_slash() {
    let cmds = all_commands(&sample_agent_commands(), &SkillRegistry::default());
    let help = cmds.iter().find(|c| c.name == "/help").unwrap();
    assert_eq!(help.source, SlashCommandSource::Agent);
    assert_eq!(help.description, "Agent help");
    assert!(!cmds.iter().any(|c| c.name.starts_with("//")));

    let review = cmds.iter().find(|c| c.name == "/review").unwrap();
    assert_eq!(review.source, SlashCommandSource::Agent);
    assert_eq!(review.args_hint, "<target>");
}

#[test]
fn matcher_lists_agent_commands_alphabetically() {
    let cmds = all_commands(&sample_agent_commands(), &SkillRegistry::default());
    let mut matcher = SlashMatcher::new(cmds);

    let names: Vec<String> = matcher
        .match_indices("")
        .into_iter()
        .map(|i| {
            matcher
                .command(i)
                .unwrap()
                .name
                .trim_start_matches('/')
                .to_lowercase()
        })
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "popup list is not sorted: {names:?}");
}

#[test]
fn command_line_entries_match_bare_aliases_directives_and_percent_commands() {
    let cmds = command_line_entries(&AppConfig::default().commands);
    let mut matcher = SlashMatcher::new(cmds.clone());
    assert_eq!(matcher.match_indices("").len(), cmds.len());

    // Bare prefix match omits redundant %memories when bare alias matches.
    let mem_names: Vec<&str> = matcher
        .match_indices("mem")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(mem_names, vec!["memories"]);

    // Leading '%' prefix-matches internal %-commands.
    let pct_names: Vec<&str> = matcher
        .match_indices("%mem")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(pct_names, vec!["%memories"]);

    // No bare prefix for "exp" -> fuzzy/submatch surfaces %expunge.
    let exp_names: Vec<&str> = matcher
        .match_indices("exp")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert!(exp_names.contains(&"%expunge"), "got: {exp_names:?}");

    // rc directives are present in the catalog.
    let ref_names: Vec<&str> = matcher
        .match_indices("ref")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert!(ref_names.contains(&"ref"), "got: {ref_names:?}");
    assert!(ref_names.contains(&"refs-popup"), "got: {ref_names:?}");

    // Fuzzy fallback works.
    let fuzzy: Vec<&str> = matcher
        .match_indices("mdel")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert!(fuzzy.contains(&"model-popup"), "got: {fuzzy:?}");
}

#[test]
fn visible_count_capped() {
    let state = SlashCompleteState {
        query: String::new(),
        selected: 0,
        matches: (0..20).collect(),
    };
    assert_eq!(state.visible_count(), MAX_POPUP_ROWS);
}

#[test]
fn devacp_skills_appear_as_skill_source_and_override_colliding_agent_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let review_dir = tmp.path().join("review");
    let lint_dir = tmp.path().join("lint");
    std::fs::create_dir_all(&review_dir).unwrap();
    std::fs::create_dir_all(&lint_dir).unwrap();
    std::fs::write(
        review_dir.join("SKILL.md"),
        "---\ndescription: Local skill review\n---\nBody\n",
    )
    .unwrap();
    std::fs::write(
        lint_dir.join("SKILL.md"),
        "---\ndescription: Run repo lint\n---\nBody\n",
    )
    .unwrap();
    let skills = SkillRegistry::discover(Some(tmp.path())).unwrap();

    let cmds = all_commands(&sample_agent_commands(), &skills);
    let review_matches: Vec<&SlashCommand> = cmds.iter().filter(|c| c.name == "/review").collect();
    assert_eq!(review_matches.len(), 1);
    assert_eq!(review_matches[0].source, SlashCommandSource::Skill);
    assert_eq!(review_matches[0].description, "Local skill review");

    let lint = cmds.iter().find(|c| c.name == "/lint").unwrap();
    assert_eq!(lint.source, SlashCommandSource::Skill);

    let help = cmds.iter().find(|c| c.name == "/help").unwrap();
    assert_eq!(help.source, SlashCommandSource::Agent);

    let mut matcher = SlashMatcher::new(cmds);
    let hits: Vec<&str> = matcher
        .match_indices("li")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(hits, vec!["/lint"]);
}
