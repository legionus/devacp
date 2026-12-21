// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::validate::validate_identifier;

#[test]
fn all_recipes_are_valid_and_produce_valid_presets() {
    let build_cfg = AgentBuildConfig::default();
    let mut ids = std::collections::HashSet::new();

    assert!(AgentRecipe::all().len() >= 10);
    for recipe in AgentRecipe::all() {
        assert!(
            ids.insert(recipe.id),
            "duplicate recipe id '{}'",
            recipe.id
        );
        validate_identifier(recipe.id, "recipe id").unwrap();
        assert!(!recipe.description.trim().is_empty());
        assert!(!recipe.bin.trim().is_empty());
        assert!(!recipe.host_install_hint().trim().is_empty());

        let podman = recipe.to_preset(AgentRuntime::Podman, &build_cfg);
        podman
            .validate(&recipe.preset_name(AgentRuntime::Podman))
            .unwrap();
        assert_eq!(
            podman.image.as_deref(),
            Some(format!("localhost/devacp-agent-{}:latest", recipe.id).as_str())
        );

        let host = recipe.to_preset(AgentRuntime::Host, &build_cfg);
        host.validate(&recipe.preset_name(AgentRuntime::Host))
            .unwrap();
        assert!(host.image.is_none());
    }
}

#[test]
fn recipe_lookup_and_host_install_hints_match_install_methods() {
    let opencode = AgentRecipe::find("opencode").unwrap();
    assert!(opencode.host_install_hint().contains("opencode.ai/install"));
    assert_eq!(opencode.preset_name(AgentRuntime::Podman), "opencode-podman");

    let claude = AgentRecipe::find("claude").unwrap();
    assert_eq!(claude.bin, "claude-agent-acp");
    assert!(
        claude
            .host_install_hint()
            .contains("@agentclientprotocol/claude-agent-acp")
    );

    let goose = AgentRecipe::find("goose").unwrap();
    assert!(goose.host_install_hint().contains("CONFIGURE='false'"));

    let vibe = AgentRecipe::find("vibe").unwrap();
    assert_eq!(vibe.bin, "vibe-acp");
    assert!(vibe.host_install_hint().contains("pip install"));

    assert!(AgentRecipe::find("does-not-exist").is_none());
}
