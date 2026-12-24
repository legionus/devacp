// SPDX-License-Identifier: GPL-2.0-or-later

//! Customizable configuration for building containerized ACP agent images.

use crate::validate::{validate_no_control_chars, validate_safe_token};
use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};

pub(crate) const DEFAULT_CONTAINER_BASE_IMAGE: &str = "docker.io/library/ubuntu:latest";
pub(crate) const DEFAULT_CONTAINER_IMAGE_PREFIX: &str = "localhost/devacp-agent";
pub(crate) const DEFAULT_CONTAINER_INSTALL_CMD: &str = "apt-get -y -qqq update && apt-get -y -qqq --no-install-recommends install {packages} && apt-get -y -qqq clean && rm -rf /var/lib/apt/lists/*";
pub(crate) const DEFAULT_CONTAINER_PACKAGES: &str = "ca-certificates curl bash tar";
pub(crate) const DEFAULT_CONTAINER_PACKAGES_NPM: &str = "nodejs npm";
pub(crate) const DEFAULT_CONTAINER_PACKAGES_PIP: &str = "python3 python3-venv";
pub(crate) const DEFAULT_CONTAINER_PACKAGES_SCR: &str = "bash curl";
pub(crate) const DEFAULT_CONTAINER_PIP_VENV: &str = "/opt/devacp/agent";
pub(crate) const DEFAULT_CONTAINER_RUN_NPM: &str =
    "npm install -g {link} --omit=dev && rm -rf /root/.npm /root/.cache";
pub(crate) const DEFAULT_CONTAINER_RUN_PIP: &str = "python3 -m venv {venv} && {venv}/bin/python -m pip install -q --no-cache-dir {link} && {venv}/bin/python -m pip check";
pub(crate) const DEFAULT_CONTAINER_RUN_SCR: &str = "curl -fsSL {link} | {env} bash";

/// Flat `set container_*` / `set containerfiles_dir` configuration controlling
/// how `devacp` renders and builds Podman images for ACP agent recipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentBuildConfig {
    pub base_image: String,
    pub image_prefix: String,
    pub install_cmd: String,
    pub packages: String,
    pub packages_npm: String,
    pub packages_pip: String,
    pub packages_scr: String,
    pub extra_packages: String,
    pub pip_venv: String,
    pub run_npm: String,
    pub run_pip: String,
    pub run_scr: String,
    pub containerfiles_dir: Option<PathBuf>,
}

impl Default for AgentBuildConfig {
    fn default() -> Self {
        Self {
            base_image: DEFAULT_CONTAINER_BASE_IMAGE.to_string(),
            image_prefix: DEFAULT_CONTAINER_IMAGE_PREFIX.to_string(),
            install_cmd: DEFAULT_CONTAINER_INSTALL_CMD.to_string(),
            packages: DEFAULT_CONTAINER_PACKAGES.to_string(),
            packages_npm: DEFAULT_CONTAINER_PACKAGES_NPM.to_string(),
            packages_pip: DEFAULT_CONTAINER_PACKAGES_PIP.to_string(),
            packages_scr: DEFAULT_CONTAINER_PACKAGES_SCR.to_string(),
            extra_packages: String::new(),
            pip_venv: DEFAULT_CONTAINER_PIP_VENV.to_string(),
            run_npm: DEFAULT_CONTAINER_RUN_NPM.to_string(),
            run_pip: DEFAULT_CONTAINER_RUN_PIP.to_string(),
            run_scr: DEFAULT_CONTAINER_RUN_SCR.to_string(),
            containerfiles_dir: None,
        }
    }
}

impl AgentBuildConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_safe_token(&self.base_image, "container_base_image")?;
        validate_safe_token(&self.image_prefix, "container_image_prefix")?;
        if self.image_prefix.ends_with('/') || self.image_prefix.contains(':') {
            return Err(anyhow!(
                "container_image_prefix '{}' must not end with '/' or contain ':'",
                self.image_prefix
            ));
        }
        for (label, val) in [
            ("container_install_cmd", self.install_cmd.as_str()),
            ("container_packages", self.packages.as_str()),
            ("container_packages_npm", self.packages_npm.as_str()),
            ("container_packages_pip", self.packages_pip.as_str()),
            ("container_packages_scr", self.packages_scr.as_str()),
            ("container_extra_packages", self.extra_packages.as_str()),
            ("container_pip_venv", self.pip_venv.as_str()),
            ("container_run_npm", self.run_npm.as_str()),
            ("container_run_pip", self.run_pip.as_str()),
            ("container_run_scr", self.run_scr.as_str()),
        ] {
            validate_no_control_chars(val, label)?;
        }
        if self.install_cmd.trim().is_empty() {
            return Err(anyhow!("container_install_cmd cannot be empty"));
        }
        if !self.pip_venv.starts_with('/') || self.pip_venv.trim().len() <= 1 {
            return Err(anyhow!(
                "container_pip_venv ('{}') must be a non-root absolute path",
                self.pip_venv
            ));
        }
        if let Some(dir) = self.containerfiles_dir.as_deref() {
            let raw = dir
                .to_str()
                .ok_or_else(|| anyhow!("containerfiles_dir must be valid UTF-8"))?;
            validate_no_control_chars(raw, "containerfiles_dir")?;
        }
        Ok(())
    }

    /// Resolve the directory searched for custom `Containerfile.<agent>` overrides.
    pub(crate) fn effective_containerfiles_dir(
        &self,
        config_dir: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(dir) = self.containerfiles_dir.as_ref() {
            return Some(dir.clone());
        }
        config_dir.map(|d| d.join("containers"))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/agents_build_config.rs"]
mod tests;
