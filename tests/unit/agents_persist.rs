// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::agents::recipes::AgentRecipe;

#[test]
fn format_agent_rc_roundtrips_through_parser() {
    let build_cfg = AgentBuildConfig::default();
    let opencode = AgentRecipe::find("opencode").unwrap();
    let preset = opencode.to_preset(AgentRuntime::Podman, &build_cfg);
    let rc = format_agent_rc("opencode-podman", &preset);
    assert!(rc.contains("skill-dirs"));
    let parsed = AppConfig::from_rc_str(&rc, None).unwrap();
    assert_eq!(parsed.agents.get("opencode-podman"), Some(&preset));
}

#[test]
fn creates_starter_config_and_agent_file_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("devacp").join("devacprc");
    let build_cfg = AgentBuildConfig::default();
    let agy = AgentRecipe::find("agy").unwrap();

    let (name, preset, outcome) = load_or_persist_recipe_preset(
        agy,
        AgentRuntime::Podman,
        &build_cfg,
        PersistTarget {
            config_path: Some(&cfg_path),
            sourced_globs: &[],
        },
    )
    .unwrap();
    assert_eq!(name, "agy-podman");
    let expected_agent_file = tmp.path().join("devacp/agents/agy-podman.rc");
    assert_eq!(
        outcome,
        PersistOutcome::CreatedFile(expected_agent_file.clone())
    );
    assert!(cfg_path.is_file());
    assert!(expected_agent_file.is_file());

    let loaded = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(loaded.agents.get("agy-podman"), Some(&preset));
}

#[test]
fn respects_existing_agent_file_without_overwriting_user_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("devacprc");
    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let agent_file = agents_dir.join("opencode-podman.rc");
    std::fs::write(
        &agent_file,
        r#"
agent opencode-podman {
    set description = "My custom image"
    set runtime = "podman"
    set image = "ghcr.io/anomalyco/opencode:latest"
    set command = "opencode"
    args "acp"
}
"#,
    )
    .unwrap();

    let opencode = AgentRecipe::find("opencode").unwrap();
    let (_, preset, outcome) = load_or_persist_recipe_preset(
        opencode,
        AgentRuntime::Podman,
        &AgentBuildConfig::default(),
        PersistTarget {
            config_path: Some(&cfg_path),
            sourced_globs: &[],
        },
    )
    .unwrap();
    assert_eq!(outcome, PersistOutcome::LoadedExisting(agent_file));
    assert_eq!(preset.description.as_deref(), Some("My custom image"));
    assert_eq!(
        preset.image.as_deref(),
        Some("ghcr.io/anomalyco/opencode:latest")
    );
}

#[test]
fn writes_agent_file_when_glob_sourced_or_appends_when_not() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(&cfg_path, "source \"agents/*.rc\"\n").unwrap();
    let cfg = AppConfig::from_file(&cfg_path).unwrap();

    let gemini = AgentRecipe::find("gemini").unwrap();
    let (_, _, outcome) = load_or_persist_recipe_preset(
        gemini,
        AgentRuntime::Podman,
        &AgentBuildConfig::default(),
        PersistTarget {
            config_path: Some(&cfg_path),
            sourced_globs: &cfg.sourced_globs,
        },
    )
    .unwrap();
    assert_eq!(
        outcome,
        PersistOutcome::CreatedFile(tmp.path().join("agents/gemini-podman.rc"))
    );

    // Without `source "agents/*.rc"`, appends directly to `devacprc`.
    let tmp2 = tempfile::tempdir().unwrap();
    let cfg_path2 = tmp2.path().join("devacprc");
    std::fs::write(&cfg_path2, "set show_thoughts = true\n").unwrap();
    let cfg2 = AppConfig::from_file(&cfg_path2).unwrap();
    let qwen = AgentRecipe::find("qwen").unwrap();
    let (_, preset, outcome2) = load_or_persist_recipe_preset(
        qwen,
        AgentRuntime::Podman,
        &AgentBuildConfig::default(),
        PersistTarget {
            config_path: Some(&cfg_path2),
            sourced_globs: &cfg2.sourced_globs,
        },
    )
    .unwrap();
    assert_eq!(
        outcome2,
        PersistOutcome::AppendedToConfig(cfg_path2.clone())
    );
    let reloaded = AppConfig::from_file(&cfg_path2).unwrap();
    assert!(reloaded.show_thoughts);
    assert_eq!(reloaded.agents.get("qwen-podman"), Some(&preset));

    // Re-running must detect the preset already in devacprc and avoid duplicating it.
    let (_, existing, outcome3) = load_or_persist_recipe_preset(
        qwen,
        AgentRuntime::Podman,
        &AgentBuildConfig::default(),
        PersistTarget {
            config_path: Some(&cfg_path2),
            sourced_globs: &reloaded.sourced_globs,
        },
    )
    .unwrap();
    assert_eq!(outcome3, PersistOutcome::LoadedExisting(cfg_path2.clone()));
    assert_eq!(existing, preset);
    let body = std::fs::read_to_string(&cfg_path2).unwrap();
    assert_eq!(body.matches("agent qwen-podman {").count(), 1);
}
