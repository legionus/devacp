// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::agents::build_config::AgentBuildConfig;

#[test]
fn parses_podman_images_and_normalizes_refs() {
    let raw = "\
localhost/devacp-agent-opencode:latest
docker.io/library/ubuntu:latest
<none>:<none>
ghcr.io/anomalyco/opencode:1.2
";
    let images = parse_podman_images_output(raw);
    assert_eq!(images.len(), 3);
    assert!(image_present(
        &images,
        Some("localhost/devacp-agent-opencode:latest")
    ));
    assert!(image_present(&images, Some("devacp-agent-opencode")));
    assert!(image_present(
        &images,
        Some("localhost/devacp-agent-opencode")
    ));
    assert!(image_present(
        &images,
        Some("ghcr.io/anomalyco/opencode:1.2")
    ));
    assert!(!image_present(
        &images,
        Some("localhost/devacp-agent-agy:latest")
    ));
    assert!(!image_present(&images, Some("<none>:<none>")));
}

#[test]
fn unified_catalog_deduplicates_and_sorts_available_before_missing() {
    let build_cfg = AgentBuildConfig::default();
    let mut configured = BTreeMap::new();
    let mut custom_opencode = AgentPreset::podman(
        "localhost/devacp-agent-opencode:latest",
        "opencode",
        vec!["acp".into()],
    );
    custom_opencode.description = Some("User opencode".into());
    configured.insert("opencode-podman".to_string(), custom_opencode);

    let ssh_preset = AgentPreset::ssh("devbox", "opencode", vec!["acp".into()]);
    configured.insert("remote-box".to_string(), ssh_preset);

    let mut podman_images = HashSet::new();
    podman_images.insert("localhost/devacp-agent-agy:latest".to_string());
    let snap = ProbeSnapshot {
        podman_installed: true,
        podman_images,
    };

    let catalog = build_unified_agent_catalog(&configured, &build_cfg, Some(&snap));
    assert!(
        catalog
            .iter()
            .any(|e| e.name == "opencode-podman" && e.configured)
    );
    assert!(!catalog.iter().any(|e| e.name == "opencode-host"));

    let agy_podman = catalog.iter().find(|e| e.name == "agy-podman").unwrap();
    assert_eq!(agy_podman.status, AgentAvailability::Available);
    let remote = catalog.iter().find(|e| e.name == "remote-box").unwrap();
    assert_eq!(remote.status, AgentAvailability::Remote);

    // Entries must be sorted non-decreasing by availability status.
    for pair in catalog.windows(2) {
        assert!(
            pair[0].status <= pair[1].status,
            "unsorted: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn ollama_preset_summary_and_missing_command_status() {
    let mut preset =
        AgentPreset::ollama_cmd("definitely-missing-devacp-provider-ollama", Vec::new());
    preset.ollama.url = Some("http://127.0.0.1:11434".into());
    preset.ollama.model = Some("qwen4:35b-a3b".into());

    assert_eq!(
        preset_summary(&preset),
        "http://127.0.0.1:11434 · qwen4:35b-a3b"
    );
    let snap = ProbeSnapshot::default();
    assert_eq!(
        check_preset_availability(&preset, &snap),
        AgentAvailability::Missing
    );
}
