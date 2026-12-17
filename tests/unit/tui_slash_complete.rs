// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn popup_active_only_when_slash_is_first_char() {
    assert!(popup_active("/mo", 3));
    assert!(popup_active("/", 1));
    assert!(popup_active("/model foo", 6));
    // `/` after whitespace must NOT trigger (opencode issue #50604).
    assert!(!popup_active("hello /world", 12));
    assert!(!popup_active("no slash here", 5));
}

#[test]
fn popup_active_respects_cursor_past_whitespace() {
    // Cursor moved past the first word: popup should close.
    assert!(!popup_active("/model foo", 7));
    assert!(!popup_active("/model foo", 9));
    // Cursor still within the command word: popup stays.
    assert!(popup_active("/model foo", 6));
}

#[test]
fn extract_query_strips_leading_slash_and_stops_at_whitespace() {
    assert_eq!(extract_query("/mo", 3), "mo");
    assert_eq!(extract_query("/", 1), "");
    assert_eq!(extract_query("/model foo", 6), "model");
    // Cursor clipped to whitespace boundary: query is still the command word.
    assert_eq!(extract_query("/model foo", 9), "model");
}

#[test]
fn matcher_returns_all_for_empty_query() {
    let cmds = local_commands();
    let mut matcher = SlashMatcher::new(cmds.clone());
    let indices = matcher.match_indices("");
    assert_eq!(indices.len(), cmds.len());
    assert_eq!(indices, (0..cmds.len()).collect::<Vec<_>>());
}

#[test]
fn matcher_lists_commands_alphabetically() {
    use crate::acp::types::AvailableCommand;

    // Mixed-case agent commands must interleave case-insensitively with the
    // local commands instead of being appended in announcement order.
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
    let cmds = all_commands(&agent_cmds);
    let mut matcher = SlashMatcher::new(cmds);

    // Empty query: the full list comes back in alphabetical order.
    let names: Vec<String> = matcher
        .match_indices("")
        .into_iter()
        .map(|i| matcher.command(i).unwrap().name.trim_start_matches('/').to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "popup list is not sorted: {names:?}");

    // The prefix tier preserves the alphabetical order as well.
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
    let cmds = local_commands();
    let mut matcher = SlashMatcher::new(cmds);
    let indices = matcher.match_indices("mo");
    // Verify /model and /mode are in the results.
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
    let cmds = local_commands();
    let mut matcher = SlashMatcher::new(cmds);
    // The query is typed after the leading `/`, so it never contains one.
    let indices = matcher.match_indices("model");
    assert!(!indices.is_empty());
    // The first match should be /model (exact prefix).
    assert_eq!(matcher.command(indices[0]).unwrap().name, "/model");
}

#[test]
fn matcher_prefix_tier_matches_commands_without_leading_slash() {
    let cmds = all_commands(&[]);
    let mut matcher = SlashMatcher::new(cmds);

    // Regression: the prefix tier compared `cmd.name` (with `/`) against the
    // query (typed after `/`), so it never matched and everything fell through
    // to fuzzy scoring. When any prefix match exists, *only* prefix matches
    // are returned — fuzzy noise like /memory for 'mo' must not leak in.
    let indices = matcher.match_indices("mo");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/mode", "/model"]);

    // `me` keeps /memory and /message_format (both are literal prefixes).
    let indices = matcher.match_indices("me");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/memory", "/message_format"]);

    // `mem` must NOT list /message_format via scattered m…e…m fuzzy letters.
    let indices = matcher.match_indices("mem");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/memory"]);
}

#[test]
fn all_commands_excludes_mode_and_model_entries() {
    let cmds = all_commands(&[]);
    // The bare /mode and /model commands remain (they open the picker modals)...
    assert!(cmds.iter().any(|c| c.name == "/mode"));
    assert!(cmds.iter().any(|c| c.name == "/model"));
    // ...but per-mode/per-model entries are no longer listed: modes and models
    // are chosen through the picker modals, not the command autocomplete.
    assert!(!cmds.iter().any(|c| c.name.starts_with("/mode ")));
    assert!(!cmds.iter().any(|c| c.name.starts_with("/model ")));
    // Local commands still present.
    assert!(cmds.iter().any(|c| c.name == "/help"));
}

#[test]
fn matcher_prefix_tier_wins_and_fuzzy_matches_base_name() {
    let cmds = all_commands(&[]);
    let mut matcher = SlashMatcher::new(cmds);

    // `/cl` must match only /clear — the prefix tier returns only prefix matches.
    let indices = matcher.match_indices("cl");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names, vec!["/clear"]);

    // Prefix tier comes first; fuzzy results follow after prefix matches.
    let indices = matcher.match_indices("mo");
    let names: Vec<&str> = indices
        .iter()
        .map(|&i| matcher.command(i).unwrap().name.as_str())
        .collect();
    assert_eq!(names[0], "/mode");
    assert_eq!(names[1], "/model");

    // Fuzzy still works on base names: "mdel" fuzzy-matches "/model".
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
    let cmds = all_commands(&agent_cmds);
    let review = cmds.iter().find(|c| c.name == "/review").unwrap();
    assert!(review.is_agent);
    assert_eq!(review.args_hint, "<target>");

    // Collision with local `/help` gets exposed as `//help`.
    let agent_help = cmds
        .iter()
        .find(|c| c.is_agent && c.description == "Agent help")
        .unwrap();
    assert_eq!(agent_help.name, "//help");
}