// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::AppConfig;

#[test]
fn default_build_config_validates_and_resolves_containerfiles_dir() {
    let cfg = AgentBuildConfig::default();
    cfg.validate().unwrap();
    assert_eq!(
        cfg.effective_containerfiles_dir(Some(Path::new("/home/alice/.config/devacp"))),
        Some(PathBuf::from("/home/alice/.config/devacp/containers"))
    );
    assert_eq!(cfg.effective_containerfiles_dir(None), None);
}

#[test]
fn rc_options_parse_and_resolve_containerfiles_dir_relative_to_devacprc() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        r#"
set container_base_image = "docker.io/library/debian:stable"
set container_image_prefix = "localhost/custom-agents"
set container_install_cmd = "apt-get update && apt-get install -y {packages}"
set container_packages = "ca-certificates curl"
set container_packages_npm = "nodejs npm"
set container_packages_pip = "python3 python3-venv"
set container_packages_scr = "bash curl"
set container_extra_packages = "jq"
set container_pip_venv = "/opt/my-agent"
set container_run_npm = "npm install -g {link}"
set container_run_pip = "{venv}/bin/pip install {link}"
set container_run_scr = "curl -fsSL {link} | {env} sh"
set containerfiles_dir = "my-containers"
"#,
    )
    .unwrap();

    let cfg = AppConfig::from_file(&cfg_path).unwrap();
    assert_eq!(
        cfg.container_build.base_image,
        "docker.io/library/debian:stable"
    );
    assert_eq!(cfg.container_build.image_prefix, "localhost/custom-agents");
    assert_eq!(cfg.container_build.extra_packages, "jq");
    assert_eq!(cfg.container_build.pip_venv, "/opt/my-agent");
    assert_eq!(
        cfg.container_build.containerfiles_dir,
        Some(dir.path().join("my-containers"))
    );
    assert_eq!(
        cfg.container_build
            .effective_containerfiles_dir(Some(Path::new("/ignored"))),
        Some(dir.path().join("my-containers"))
    );
}

#[test]
fn rejects_invalid_container_build_config() {
    let bad_prefix = AgentBuildConfig {
        image_prefix: "localhost/agents:bad".to_string(),
        ..Default::default()
    };
    assert!(bad_prefix.validate().is_err());

    let bad_base = AgentBuildConfig {
        base_image: "-evil".to_string(),
        ..Default::default()
    };
    assert!(bad_base.validate().is_err());

    let bad_venv = AgentBuildConfig {
        pip_venv: "relative/venv".to_string(),
        ..Default::default()
    };
    assert!(bad_venv.validate().is_err());

    let bad_cmd = AgentBuildConfig {
        install_cmd: "   ".to_string(),
        ..Default::default()
    };
    assert!(bad_cmd.validate().is_err());
}
