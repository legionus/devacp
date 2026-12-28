// SPDX-License-Identifier: GPL-2.0-or-later

//! `Containerfile` rendering and streaming `podman build` execution for ACP agents.

use crate::agents::build_config::AgentBuildConfig;
use crate::agents::recipes::{AgentRecipe, InstallMethod, format_env_assignments};
pub(crate) use crate::container_image::{
    ContainerfileSource, RenderedContainerfile, build_log_path,
};
#[cfg(test)]
use crate::container_image::{
    MAX_BUILD_LOG_LINE_BYTES, TempBuildDir, open_build_log, pump_build_stream,
};
use crate::container_image::{
    PodmanBuildSpec, load_custom_containerfile, render_install_step, run_podman_build_streaming,
};
use crate::sandbox::ssh::posix_shell_quote;
use crate::util::sha256_hex;
use crate::validate::validate_env_map;
use anyhow::Result;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub(crate) struct BuildOptions {
    pub upgrade: bool,
    pub config_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct BuildOutcome {
    pub image: String,
    pub log_path: PathBuf,
    pub source: ContainerfileSource,
}

fn split_pkg_tokens(raw: &str) -> impl Iterator<Item = String> + '_ {
    raw.split_whitespace().map(str::to_string)
}

fn render_agent_install_run(recipe: &AgentRecipe, cfg: &AgentBuildConfig) -> Result<String> {
    match recipe.install {
        InstallMethod::Npm { package } => {
            let quoted = posix_shell_quote(package);
            Ok(cfg.run_npm.replace("{link}", &quoted))
        }
        InstallMethod::Pip { package } => {
            let quoted_pkg = posix_shell_quote(package);
            let quoted_venv = posix_shell_quote(&cfg.pip_venv);
            Ok(cfg
                .run_pip
                .replace("{link}", &quoted_pkg)
                .replace("{venv}", &quoted_venv))
        }
        InstallMethod::Scr { url, env } => {
            if !env.is_empty() {
                let env_map: HashMap<String, String> = env
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect();
                validate_env_map(&env_map, &format!("recipe '{}'", recipe.id))?;
            }
            let quoted_url = posix_shell_quote(url);
            let env_str = format_env_assignments(env);
            let raw = cfg
                .run_scr
                .replace("{link}", &quoted_url)
                .replace("{env}", &env_str);
            // Collapse redundant spaces when `{env}` is empty (e.g. `|  bash`).
            Ok(raw.split_whitespace().collect::<Vec<_>>().join(" "))
        }
    }
}

/// Resolve either a user-provided `<containerfiles_dir>/Containerfile.<id>` or
/// render a `Containerfile` from `recipe` and `cfg`.
pub(crate) fn resolve_containerfile(
    recipe: &AgentRecipe,
    cfg: &AgentBuildConfig,
    config_dir: Option<&Path>,
) -> Result<RenderedContainerfile> {
    cfg.validate()?;
    if let Some(dir) = cfg.effective_containerfiles_dir(config_dir)
        && let Some(custom) = load_custom_containerfile(&dir, recipe.id)?
    {
        return Ok(custom);
    }

    let core_pkgs: BTreeSet<String> = split_pkg_tokens(&cfg.packages).collect();
    let method_pkgs_raw = match recipe.install {
        InstallMethod::Npm { .. } => cfg.packages_npm.as_str(),
        InstallMethod::Pip { .. } => cfg.packages_pip.as_str(),
        InstallMethod::Scr { .. } => cfg.packages_scr.as_str(),
    };
    let mut agent_pkgs: BTreeSet<String> = split_pkg_tokens(method_pkgs_raw)
        .chain(recipe.extra_packages.iter().map(|s| (*s).to_string()))
        .chain(split_pkg_tokens(&cfg.extra_packages))
        .filter(|p| !core_pkgs.contains(p))
        .collect();

    // Ensure `bash` stays available for our `SHELL` directive even if customized.
    if !core_pkgs.contains("bash") && !agent_pkgs.contains("bash") {
        agent_pkgs.insert("bash".to_string());
    }

    let venv_bin = format!("{}/bin", cfg.pip_venv.trim_end_matches('/'));
    let quoted_bin = posix_shell_quote(recipe.bin);
    let quoted_target_bin = posix_shell_quote(&format!("/usr/local/bin/{}", recipe.bin));
    let quoted_venv = posix_shell_quote(&cfg.pip_venv);
    let install_run = render_agent_install_run(recipe, cfg)?;

    let mut out = String::new();
    out.push_str(&format!("FROM {}\n\n", cfg.base_image));
    out.push_str("ENV DEBIAN_FRONTEND=noninteractive\n");
    out.push_str(&format!(
        "ENV PATH={venv_bin}:/root/bin:/root/.local/bin:$PATH\n"
    ));
    out.push_str("SHELL [\"/bin/bash\", \"-eo\", \"pipefail\", \"-c\"]\n\n");
    if !core_pkgs.is_empty() {
        out.push_str(&render_install_step(&cfg.install_cmd, &core_pkgs)?);
    }
    if !agent_pkgs.is_empty() {
        out.push_str(&render_install_step(&cfg.install_cmd, &agent_pkgs)?);
    }
    out.push_str(&format!("\nRUN {install_run}\n\n"));
    // Use an interactive bash shell so `/root/.bashrc` is sourced and
    // installer-added PATH entries (e.g. `$HOME/.opencode/bin`) are visible.
    out.push_str("SHELL [\"/bin/bash\", \"-eio\", \"pipefail\", \"-c\"]\n");
    out.push_str(&format!(
        "RUN bin=\"$(command -v {quoted_bin})\" && [ -x \"$bin\" ] && \\\n    {{ [ \"$bin\" = {quoted_target_bin} ] || [ -e {quoted_target_bin} ] || ln -vs -- \"$bin\" {quoted_target_bin}; }} && \\\n    {{ [ \"$bin\" = \"/usr/local/bin/agent\" ] || [ -e \"/usr/local/bin/agent\" ] || ln -vs -- \"$bin\" \"/usr/local/bin/agent\"; }} && \\\n    {{ [ ! -d {quoted_venv} ] || chmod -R a+rX {quoted_venv}; }}\n"
    ));
    out.push_str("SHELL [\"/bin/bash\", \"-eo\", \"pipefail\", \"-c\"]\n\n");
    out.push_str("ENTRYPOINT [\"/usr/local/bin/agent\"]\n");

    let hash = sha256_hex(out.as_bytes());
    Ok(RenderedContainerfile {
        content: out,
        source: ContainerfileSource::Generated,
        hash,
    })
}

/// Build the Podman image for `recipe` using an empty isolated context
/// directory, streaming sanitized output lines to `line_tx` and writing raw
/// output to [`build_log_path`].
pub(crate) async fn build_agent_image(
    recipe: &'static AgentRecipe,
    cfg: &AgentBuildConfig,
    opts: BuildOptions,
    line_tx: mpsc::UnboundedSender<String>,
    cancel_rx: Option<oneshot::Receiver<()>>,
) -> Result<BuildOutcome> {
    let rendered = resolve_containerfile(recipe, cfg, opts.config_dir.as_deref())?;
    let image = recipe.image_name(cfg);
    let log_path = build_log_path(recipe.id);
    let spec = PodmanBuildSpec {
        tag: &image,
        containerfile_content: &rendered.content,
        labels: vec![
            ("local.devacp.agent".to_string(), recipe.id.to_string()),
            ("local.devacp.recipe.hash".to_string(), rendered.hash),
        ],
        context_prefix: recipe.id,
        log_path: &log_path,
        pull_always: opts.upgrade,
        pull_never: false,
        no_cache: opts.upgrade,
        layers: true,
        force_rm: true,
        format_docker: true,
        platform: None,
    };
    run_podman_build_streaming(&spec, line_tx, cancel_rx).await?;

    Ok(BuildOutcome {
        image,
        log_path,
        source: rendered.source,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/agents_builder.rs"]
mod tests;
