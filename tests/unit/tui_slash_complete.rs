// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::AppConfig;

fn default_local_commands() -> Vec<SlashCommand> {
    all_commands(&AppConfig::default().slash_commands, &[])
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
fn extract_query_strips_leading_slash_and_stops_at_whitespace() {
    assert_eq!(extract_query("/mo", 3), "mo");
    assert_eq!(extract_query("/", 1), "");
    assert_eq!(extract_query("/model foo", 6), "model");
    assert_eq!(extract_query("/model foo", 9), "model");
}

#[test]
fn matcher_returns_all_for_empty_query() {
    let cmds = default_local_commands();
    let mut matcher = SlashMatcher::new(cmds.clone());
    let indices = matcher.match_indices("");
    assert_eq!(indices.len(), cmds.len());
    assert_eq!(indices, (0..cmds.len()).collect::<Vec<_>>());
}

#[test]
fn matcher_lists_commands_alphabetically() {
    use crate::acp::types::AvailableCommand;

    let agent_cmds = vec![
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
    ];
    let cmds = all_commands(&AppConfig::default().slash_commands, &agent_cmds);
    let mut matcher = SlashMatcher::new(cmds);

    let names: Vec<String> = matcher
        .match_indices("")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.trim_start_matches('/').to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "popup list is not sorted: {names:?}");

    let names: Vec<String> = matcher
        .match_indices("m")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.trim_start_matches('/').to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "prefix tier is not sorted: {names:?}");
}

#[test]
fn matcher_finds_model_and_mode_for_mo() {
    let cmds = default_local_commands();
    let mut matcher = SlashMatcher::new(cmds);
    let indices = matcher.match_indices("mo");
    let found_model = indices
        .iter()
        .any(|&i| matcher.command(i).is_some_and(|c| c.name == "/model"));
    let found_mode = indices
        .iter()
        .any(|&i| matcher.command(i).is_some_and(|c| c.name == "/mode"));
    assert!(found_model, "expected /model in matches for 'mo'");
    assert!(found_mode, "expected /mode in matches for 'mo'");
}

#[test]
fn matcher_ranks_exact_prefix_higher() {
    let cmds = default_local_commands();
    let mut matcher = SlashMatcher::new(cmds);
    let indices = matcher.match_indices("model");
    assert!(!indices.is_empty());
    assert_eq!(matcher.command(indices[0]).unwrap().name, "/model");
}

#[test]
fn matcher_prefix_tier_matches_commands_without_leading_slash() {
    let cmds = default_local_commands();
    let mut matcher = SlashMatcher::new(cmds);

    let indices = matcher.match_indices("mo");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/mode", "/model"]);

    let indices = matcher.match_indices("me");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/memories", "/memory", "/message_format"]);

    let indices = matcher.match_indices("mem");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/memories", "/memory"]);
}

#[test]
fn all_commands_excludes_mode_and_model_entries() {
    let cmds = default_local_commands();
    assert!(cmds.iter().any(|c| c.name == "/mode"));
    assert!(cmds.iter().any(|c| c.name == "/model"));
    assert!(!cmds.iter().any(|c| c.name.starts_with("/mode ")));
    assert!(!cmds.iter().any(|c| c.name.starts_with("/model ")));
    assert!(cmds.iter().any(|c| c.name == "/help"));
}

#[test]
fn matcher_prefix_tier_wins_and_fuzzy_matches_base_name() {
    let cmds = default_local_commands();
    let mut matcher = SlashMatcher::new(cmds);

    let indices = matcher.match_indices("cl");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/clear"]);

    let indices = matcher.match_indices("mo");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names[0], "/mode");
    assert_eq!(names[1], "/model");

    let indices = matcher.match_indices("mdel");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert!(names.contains(&"/model"), "got: {names:?}");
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
fn all_commands_includes_agent_commands_hints_and_double_slash_collisions() {
    use crate::acp::types::{AvailableCommand, AvailableCommandInput};

    let agent_cmds = vec![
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
    ];
    let mut table = AppConfig::default().slash_commands;
    let cmds = all_commands(&table, &agent_cmds);
    let review = cmds.iter().find(|c| c.name == "/review").unwrap();
    assert!(review.is_agent);
    assert_eq!(review.args_hint, "<target>");

    let agent_help = cmds
        .iter()
        .find(|c| c.is_agent && c.description == "Agent help")
        .unwrap();
    assert_eq!(agent_help.name, "//help");

    // After uncommand /help, the agent's /help surfaces unescaped.
    table.unregister("/help").unwrap();
    let cmds2 = all_commands(&table, &agent_cmds);
    let agent_help2 = cmds2
        .iter()
        .find(|c| c.is_agent && c.description == "Agent help")
        .unwrap();
    assert_eq!(agent_help2.name, "/help");
}
