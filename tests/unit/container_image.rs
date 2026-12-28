// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn resolves_default_and_custom_mcp_worker_containerfiles_and_tags() {
    let default_cfg = AgentBuildConfig::default();
    let r_default = resolve_mcp_worker_containerfile(&default_cfg, None).unwrap();
    assert_eq!(r_default.source, ContainerfileSource::Generated);
    assert!(
        r_default
            .content
            .starts_with(&format!("FROM {}\n", default_cfg.base_image))
    );
    assert!(r_default.content.contains("apt-get"));
    assert!(r_default.content.contains("git"));

    let tag_default = mcp_worker_image_tag(&r_default);
    let tag_default_again = mcp_worker_image_tag(&r_default);
    assert_eq!(tag_default, tag_default_again);
    assert!(tag_default.starts_with(&format!("{MCP_WORKER_IMAGE_REPO}:")));
    assert_eq!(tag_default.len(), MCP_WORKER_IMAGE_REPO.len() + 1 + 16);

    // Changing base image or install_cmd produces a new deterministic hash tag.
    let fedora_cfg = AgentBuildConfig {
        base_image: "registry.fedoraproject.org/fedora:latest".to_string(),
        install_cmd: "dnf -y install {packages} && dnf clean all".to_string(),
        ..Default::default()
    };
    let r_fedora = resolve_mcp_worker_containerfile(&fedora_cfg, None).unwrap();
    assert!(
        r_fedora
            .content
            .contains("FROM registry.fedoraproject.org/fedora:latest")
    );
    assert!(
        r_fedora
            .content
            .contains("RUN dnf -y install git && dnf clean all")
    );
    assert_ne!(mcp_worker_image_tag(&r_fedora), tag_default);

    // Custom Containerfile.mcp-worker overrides generated content.
    let tmp = tempfile::tempdir().unwrap();
    let containers_dir = tmp.path().join("containers");
    std::fs::create_dir_all(&containers_dir).unwrap();
    let custom_path = containers_dir.join("Containerfile.mcp-worker");
    let custom_body = "FROM alpine:3.20\nRUN apk add --no-cache git\n";
    std::fs::write(&custom_path, custom_body).unwrap();
    let r_custom = resolve_mcp_worker_containerfile(&default_cfg, Some(tmp.path())).unwrap();
    assert_eq!(
        r_custom.source,
        ContainerfileSource::Custom(custom_path.clone())
    );
    assert_eq!(r_custom.content, custom_body);
    assert_ne!(mcp_worker_image_tag(&r_custom), tag_default);

    // Oversized custom Containerfile is rejected.
    let huge = vec![b'#'; (MAX_CONTAINERFILE_BYTES as usize) + 1];
    std::fs::write(&custom_path, huge).unwrap();
    assert!(resolve_mcp_worker_containerfile(&default_cfg, Some(tmp.path())).is_err());
}

#[test]
fn build_podman_build_args_covers_all_options() {
    let cf = Path::new("/tmp/ctx/Containerfile");
    let dir = Path::new("/tmp/ctx");
    let spec = PodmanBuildSpec {
        tag: "localhost/devacp-mcp-worker:0123456789abcdef",
        containerfile_content: "FROM scratch\n",
        labels: vec![
            (MCP_WORKER_LABEL_KEY.to_string(), "true".to_string()),
            (
                "local.devacp.recipe.hash".to_string(),
                "deadbeef".to_string(),
            ),
        ],
        context_prefix: "mcp-worker",
        log_path: Path::new("/tmp/mcp-worker.log"),
        pull_always: true,
        pull_never: false,
        no_cache: true,
        layers: true,
        force_rm: true,
        format_docker: true,
        platform: Some("linux/arm64"),
    };
    let args = build_podman_build_args(&spec, cf, dir);
    assert_eq!(
        args,
        vec![
            "build",
            "--pull=always",
            "--no-cache",
            "--platform",
            "linux/arm64",
            "--tag",
            "localhost/devacp-mcp-worker:0123456789abcdef",
            "--label",
            "local.devacp.mcp_worker=true",
            "--label",
            "local.devacp.recipe.hash=deadbeef",
            "--file",
            "/tmp/ctx/Containerfile",
            "--layers",
            "--force-rm",
            "--format=docker",
            "/tmp/ctx",
        ]
    );

    let never_spec = PodmanBuildSpec {
        pull_always: false,
        pull_never: true,
        no_cache: false,
        layers: false,
        force_rm: false,
        format_docker: false,
        platform: None,
        labels: Vec::new(),
        ..spec
    };
    let never_args = build_podman_build_args(&never_spec, cf, dir);
    assert!(never_args.contains(&"--pull=never".to_string()));
    assert!(!never_args.contains(&"--pull=always".to_string()));
    assert!(!never_args.contains(&"--no-cache".to_string()));
    assert!(!never_args.contains(&"--layers".to_string()));
    assert!(!never_args.contains(&"--format=docker".to_string()));
    assert!(!never_args.contains(&"--platform".to_string()));
}
