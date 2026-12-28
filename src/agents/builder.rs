// SPDX-License-Identifier: GPL-2.0-or-later

//! `Containerfile` rendering and streaming `podman build` execution for ACP agents.

use crate::agents::build_config::AgentBuildConfig;
use crate::agents::recipes::{AgentRecipe, InstallMethod, format_env_assignments};
use crate::io_util::{BoundedReadError, read_bounded_line};
use crate::sandbox::ssh::posix_shell_quote;
use crate::sanitize::sanitize_single_line;
use crate::util::{sha256_hex, xdg_path};
use crate::validate::{validate_env_map, validate_safe_token};
use anyhow::{Context, Result, anyhow};
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

const MAX_CONTAINERFILE_BYTES: u64 = 256 * 1024;
const MAX_BUILD_LOG_LINE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainerfileSource {
    Generated,
    Custom(PathBuf),
}

impl ContainerfileSource {
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Generated => "generated from recipe".to_string(),
            Self::Custom(path) => format!("custom ({})", path.display()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenderedContainerfile {
    pub content: String,
    pub source: ContainerfileSource,
    pub hash: String,
}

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

/// Destination log file for streaming `podman build` output.
pub(crate) fn build_log_path(recipe_id: &str) -> PathBuf {
    xdg_path(
        "XDG_STATE_HOME",
        &[".local", "state"],
        &["devacp", "agent-builds", &format!("{recipe_id}.log")],
    )
    .unwrap_or_else(|| PathBuf::from(format!("/tmp/devacp-agent-build-{recipe_id}.log")))
}

fn split_pkg_tokens(raw: &str) -> impl Iterator<Item = String> + '_ {
    raw.split_whitespace().map(str::to_string)
}

fn render_install_step(install_cmd: &str, packages: &BTreeSet<String>) -> Result<String> {
    let mut pkg_list = Vec::with_capacity(packages.len());
    for pkg in packages {
        validate_safe_token(pkg, "container package")?;
        pkg_list.push(pkg.as_str());
    }
    let joined = pkg_list.join(" ");
    let cmd = install_cmd.replace("{packages}", &joined);
    Ok(format!("RUN {cmd}\n"))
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
    if let Some(dir) = cfg.effective_containerfiles_dir(config_dir) {
        let custom = dir.join(format!("Containerfile.{}", recipe.id));
        if custom.is_file() {
            let meta = std::fs::metadata(&custom).with_context(|| {
                format!("Failed to stat custom Containerfile '{}'", custom.display())
            })?;
            if meta.len() > MAX_CONTAINERFILE_BYTES {
                return Err(anyhow!(
                    "Custom Containerfile '{}' exceeds maximum size ({MAX_CONTAINERFILE_BYTES} bytes)",
                    custom.display()
                ));
            }
            let content = std::fs::read_to_string(&custom).with_context(|| {
                format!("Failed to read custom Containerfile '{}'", custom.display())
            })?;
            let hash = sha256_hex(content.as_bytes());
            return Ok(RenderedContainerfile {
                content,
                source: ContainerfileSource::Custom(custom),
                hash,
            });
        }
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

struct TempBuildDir(PathBuf);

impl TempBuildDir {
    fn create(recipe_id: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "devacp-build-{}-{}",
            recipe_id,
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).with_context(|| {
            format!(
                "Failed to create temporary build context '{}'",
                dir.display()
            )
        })?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_build_log(path: &Path) -> Option<Arc<Mutex<std::fs::File>>> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .ok()
        .map(|f| Arc::new(Mutex::new(f)))
}

async fn pump_build_stream<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    log: Option<Arc<Mutex<std::fs::File>>>,
    line_tx: mpsc::UnboundedSender<String>,
) {
    let mut buf = BufReader::new(reader);
    loop {
        match read_bounded_line(&mut buf, MAX_BUILD_LOG_LINE_BYTES).await {
            Ok(Some(raw)) => {
                if let Some(ref f) = log
                    && let Ok(mut guard) = f.lock()
                {
                    let _ = guard.write_all(raw.as_bytes());
                    let _ = guard.flush();
                }
                let clean = sanitize_single_line(&raw);
                if !clean.is_empty() {
                    let _ = line_tx.send(clean);
                }
            }
            Ok(None) => break,
            Err(BoundedReadError::TooLong { max_bytes }) => {
                let _ = line_tx.send(format!(
                    "[output line exceeded {max_bytes} bytes; truncated]"
                ));
                continue;
            }
            Err(BoundedReadError::Io(err)) => {
                let _ = line_tx.send(format!("[output read error: {err}]"));
                break;
            }
        }
    }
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
    let temp = TempBuildDir::create(recipe.id)?;
    let containerfile_path = temp.path().join("Containerfile");
    std::fs::write(&containerfile_path, &rendered.content).with_context(|| {
        format!(
            "Failed to write Containerfile to '{}'",
            containerfile_path.display()
        )
    })?;

    let log_path = build_log_path(recipe.id);
    let log_file = open_build_log(&log_path);

    let mut args = vec![
        "build".to_string(),
        "--tag".to_string(),
        image.clone(),
        "--label".to_string(),
        format!("local.devacp.agent={}", recipe.id),
        "--label".to_string(),
        format!("local.devacp.recipe.hash={}", rendered.hash),
        "--file".to_string(),
        containerfile_path.to_string_lossy().into_owned(),
        "--layers".to_string(),
        "--force-rm".to_string(),
        "--format=docker".to_string(),
    ];
    if opts.upgrade {
        args.push("--pull=always".to_string());
        args.push("--no-cache".to_string());
    }
    args.push(temp.path().to_string_lossy().into_owned());

    let mut child = Command::new("podman")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Failed to spawn 'podman build' (is podman installed?)")?;

    let stdout_task = child
        .stdout
        .take()
        .map(|s| tokio::spawn(pump_build_stream(s, log_file.clone(), line_tx.clone())));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| tokio::spawn(pump_build_stream(s, log_file.clone(), line_tx.clone())));

    let status = if let Some(cancel) = cancel_rx {
        tokio::select! {
            res = child.wait() => res.context("Failed waiting for podman build")?,
            _ = cancel => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                if let Some(t) = stdout_task {
                    t.abort();
                }
                if let Some(t) = stderr_task {
                    t.abort();
                }
                return Err(anyhow!("Build cancelled by user"));
            }
        }
    } else {
        child
            .wait()
            .await
            .context("Failed waiting for podman build")?
    };

    let drain = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let out = async {
            if let Some(mut t) = stdout_task
                && tokio::time::timeout_at(deadline, &mut t).await.is_err()
            {
                t.abort();
            }
        };
        let err = async {
            if let Some(mut t) = stderr_task
                && tokio::time::timeout_at(deadline, &mut t).await.is_err()
            {
                t.abort();
            }
        };
        tokio::join!(out, err);
    };
    drain.await;

    if !status.success() {
        return Err(anyhow!(
            "podman build for '{}' failed (exit {}). Log: {}",
            recipe.id,
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string()),
            log_path.display()
        ));
    }

    Ok(BuildOutcome {
        image,
        log_path,
        source: rendered.source,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/agents_builder.rs"]
mod tests;
