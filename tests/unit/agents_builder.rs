// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::agents::recipes::AgentRecipe;

#[test]
fn renders_scr_npm_and_pip_containerfiles_with_deduped_packages() {
    let cfg = AgentBuildConfig {
        extra_packages: "curl jq".to_string(),
        ..Default::default()
    };

    let opencode = AgentRecipe::find("opencode").unwrap();
    let r_scr = resolve_containerfile(opencode, &cfg, None).unwrap();
    assert_eq!(r_scr.source, ContainerfileSource::Generated);
    assert!(
        r_scr
            .content
            .contains("FROM docker.io/library/ubuntu:latest")
    );
    assert!(
        r_scr
            .content
            .contains("curl -fsSL 'https://opencode.ai/install' | bash")
    );
    assert!(!r_scr.content.contains("|  bash"));
    assert!(
        r_scr
            .content
            .contains("SHELL [\"/bin/bash\", \"-eio\", \"pipefail\", \"-c\"]")
    );
    assert!(r_scr.content.contains(
        "[ -e '/usr/local/bin/opencode' ] || ln -vs -- \"$bin\" '/usr/local/bin/opencode'"
    ));
    assert!(r_scr.content.contains(
        "[ -e \"/usr/local/bin/agent\" ] || ln -vs -- \"$bin\" \"/usr/local/bin/agent\""
    ));
    assert!(
        r_scr
            .content
            .ends_with("SHELL [\"/bin/bash\", \"-eo\", \"pipefail\", \"-c\"]\n\nENTRYPOINT [\"/usr/local/bin/agent\"]\n")
    );
    assert!(r_scr.content.contains("tar"));
    // Core packages stay separated from agent packages; `curl` is not duplicated in layer 2.
    let run_lines: Vec<&str> = r_scr
        .content
        .lines()
        .filter(|l| l.starts_with("RUN apt-get"))
        .collect();
    assert_eq!(run_lines.len(), 2);
    assert!(run_lines[0].contains("curl"));
    assert!(run_lines[1].contains("jq"));
    assert!(!run_lines[1].contains("curl"));

    let claude = AgentRecipe::find("claude").unwrap();
    let r_npm = resolve_containerfile(claude, &cfg, None).unwrap();
    assert!(r_npm.content.contains("nodejs npm"));
    assert!(
        r_npm
            .content
            .contains("npm install -g '@agentclientprotocol/claude-agent-acp' --omit=dev")
    );
    assert!(r_npm.content.contains("/usr/local/bin/claude-agent-acp"));

    let vibe = AgentRecipe::find("vibe").unwrap();
    let r_pip = resolve_containerfile(vibe, &cfg, None).unwrap();
    assert!(r_pip.content.contains("python3 python3-venv"));
    assert!(
        r_pip
            .content
            .contains("python3 -m venv '/opt/devacp/agent'")
    );
    assert!(r_pip.content.contains("'mistral-vibe'"));
    assert!(r_pip.content.contains("/usr/local/bin/vibe-acp"));

    let goose = AgentRecipe::find("goose").unwrap();
    let r_goose = resolve_containerfile(goose, &cfg, None).unwrap();
    assert!(r_goose.content.contains("bzip2"));
    assert!(r_goose.content.contains("CONFIGURE='false' bash"));

    // Hash is deterministic.
    let r_scr2 = resolve_containerfile(opencode, &cfg, None).unwrap();
    assert_eq!(r_scr.hash, r_scr2.hash);
}

#[test]
fn prefers_custom_containerfile_override_when_present() {
    let tmp = tempfile::tempdir().unwrap();
    let custom_dir = tmp.path().join("containers");
    std::fs::create_dir_all(&custom_dir).unwrap();
    let custom_file = custom_dir.join("Containerfile.opencode");
    std::fs::write(&custom_file, "FROM alpine:latest\nRUN echo custom\n").unwrap();

    let opencode = AgentRecipe::find("opencode").unwrap();
    let cfg = AgentBuildConfig::default();
    let rendered = resolve_containerfile(opencode, &cfg, Some(tmp.path())).unwrap();
    assert_eq!(rendered.source, ContainerfileSource::Custom(custom_file));
    assert!(rendered.content.contains("echo custom"));
}
