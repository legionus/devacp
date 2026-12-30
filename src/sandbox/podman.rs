// SPDX-License-Identifier: GPL-2.0-or-later

//! Podman container build and test environment driver.

use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::{
    CommandRunOptions, ExecOutput, ExecRequest, PrepareStep, SandboxConfig, SandboxExecUser,
    SandboxGitProtection, SandboxMountMode, SandboxShell, format_command_failure, format_exit_code,
    host_arch, inspect, normalize_sandbox_arch, normalize_sandbox_os, prepared_cache_key,
    resolve_effective_build_dir, run_command_bounded, run_command_with_options,
};
use crate::validate::validate_host_bind_path;
use anyhow::{Context, Result, anyhow};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const CONTAINER_WORKDIR: &str = "/work";
const CONTAINER_BUILD_DIR: &str = "/build";

/// Compute a deterministic image tag `localhost/devacp-prepared:<hash16>` from
/// the base image id, effective shell, and `sandbox_prepare` steps.
pub(crate) fn prepared_image_tag(
    base_image_id: &str,
    shell: &SandboxShell,
    steps: &[PrepareStep],
) -> String {
    format!(
        "localhost/devacp-prepared:{}",
        prepared_cache_key(base_image_id, shell, steps)
    )
}

fn is_root_user_spec(user: Option<&str>) -> bool {
    match user.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(u) => u == "0" || u == "root" || u.starts_with("0:") || u.starts_with("root:"),
    }
}

/// Render a minimal Containerfile that runs each `sandbox_prepare` step via
/// the configured `SandboxShell` using JSON exec-form `RUN [...]` instructions,
/// switching to `USER 0` for `root` steps and restoring `base_user` for `user`
/// steps and at the end of the image.
pub(crate) fn render_prepare_containerfile(
    base_image: &str,
    base_user: Option<&str>,
    shell: &SandboxShell,
    steps: &[PrepareStep],
) -> Result<String> {
    let base_user_clean = base_user.map(str::trim).filter(|s| !s.is_empty());
    let base_is_root = is_root_user_spec(base_user_clean);
    let mut current_is_root = base_is_root;

    let mut out = format!("FROM {base_image}\nLABEL devacp.prepared=\"true\"\n");
    for step in steps {
        match step.user {
            SandboxExecUser::Root if !current_is_root => {
                out.push_str("USER 0\n");
                current_is_root = true;
            }
            SandboxExecUser::User if current_is_root => {
                if let Some(u) = base_user_clean
                    && !base_is_root
                {
                    out.push_str("USER ");
                    out.push_str(u);
                    out.push('\n');
                    current_is_root = false;
                }
            }
            _ => {}
        }
        let argv = shell.argv_for_command(&step.command);
        let json_argv = serde_json::to_string(&argv)
            .context("Failed to serialize sandbox_prepare command for Containerfile")?;
        out.push_str("RUN ");
        out.push_str(&json_argv);
        out.push('\n');
    }
    if current_is_root
        && let Some(u) = base_user_clean
        && !base_is_root
    {
        out.push_str("USER ");
        out.push_str(u);
        out.push('\n');
    }
    Ok(out)
}

/// Compute the `--platform` argument for Podman when `os` or `arch` is
/// explicitly configured on a Podman sandbox.
pub(crate) fn podman_platform_arg(cfg: &SandboxConfig) -> Option<String> {
    match (cfg.os.as_deref(), cfg.arch.as_deref()) {
        (Some(os), Some(arch)) => Some(format!("{os}/{arch}")),
        (None, Some(arch)) => Some(format!("linux/{arch}")),
        (Some(os), None) => Some(format!("{os}/{}", host_arch())),
        (None, None) => None,
    }
}

/// Parse the two-line `{{.Os}}\n{{.Architecture}}` output from `podman image inspect`.
pub(crate) fn parse_inspect_platform(stdout: &str) -> (Option<String>, Option<String>) {
    let mut lines = stdout.lines();
    let parse_line = |line: Option<&str>, norm: fn(&str) -> Result<String>| {
        line.map(str::trim)
            .filter(|s| !s.is_empty() && *s != "<no value>")
            .and_then(|s| norm(s).ok())
    };
    let os = parse_line(lines.next(), normalize_sandbox_os);
    let arch = parse_line(lines.next(), normalize_sandbox_arch);
    (os, arch)
}

pub(crate) async fn inspect_image_platform(
    image: &str,
) -> Result<(Option<String>, Option<String>)> {
    let mut cmd = Command::new("podman");
    cmd.args([
        "image",
        "inspect",
        "--format",
        "{{.Os}}\n{{.Architecture}}",
        "--",
        image,
    ]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(15), 4096).await?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to inspect platform for Podman image '{image}': {}",
            out.stderr.trim()
        ));
    }
    Ok(parse_inspect_platform(&out.stdout))
}

pub(crate) async fn inspect_container_platform(
    container: &str,
) -> Result<(Option<String>, Option<String>)> {
    let mut cmd = Command::new("podman");
    cmd.args([
        "container",
        "inspect",
        "--format",
        "{{.Image}}",
        "--",
        container,
    ]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(15), 4096).await?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to inspect image for Podman container '{container}': {}",
            out.stderr.trim()
        ));
    }
    let image_id = out.stdout.trim();
    if image_id.is_empty() {
        return Err(anyhow!(
            "Podman returned empty image id for container '{container}'"
        ));
    }
    inspect_image_platform(image_id).await
}

pub(crate) async fn inspect_image_user(image: &str) -> Result<Option<String>> {
    let mut cmd = Command::new("podman");
    cmd.args([
        "image",
        "inspect",
        "--format",
        "{{.Config.User}}",
        "--",
        image,
    ]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(15), 4096).await?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to inspect default user for Podman image '{image}': {}",
            out.stderr.trim()
        ));
    }
    let user = out.stdout.trim();
    if user.is_empty() || user == "<no value>" {
        Ok(None)
    } else {
        Ok(Some(user.to_string()))
    }
}

pub(crate) async fn inspect_image_id(image: &str) -> Result<String> {
    let mut cmd = Command::new("podman");
    cmd.args(["image", "inspect", "--format", "{{.Id}}", "--", image]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(30), 16 * 1024).await?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to inspect Podman base image '{image}' (ensure it is pulled locally): {}",
            out.stderr.trim()
        ));
    }
    let id = out.stdout.trim().to_string();
    if id.is_empty() {
        return Err(anyhow!("Podman returned empty image id for '{image}'"));
    }
    Ok(id)
}

pub(crate) async fn image_exists(tag: &str) -> bool {
    let mut cmd = Command::new("podman");
    cmd.args(["image", "exists", "--", tag])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    run_command_bounded(&mut cmd, Duration::from_secs(15), 1024)
        .await
        .is_ok_and(|o| o.exit_code == Some(0))
}

pub(crate) async fn pull_image(
    image: &str,
    platform: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    let mut cmd = Command::new("podman");
    let mut args = vec!["pull", "--quiet"];
    if let Some(p) = platform {
        args.push("--platform");
        args.push(p);
    }
    args.push("--");
    args.push(image);
    cmd.args(&args);
    let out = run_command_bounded(&mut cmd, timeout, 64 * 1024).await?;
    if out.timed_out {
        return Err(anyhow!(
            "Timed out after {}s pulling Podman base image '{image}'",
            timeout.as_secs()
        ));
    }
    if out.exit_code != Some(0) {
        let code = format_exit_code(out.exit_code);
        return Err(anyhow!(
            "{}",
            format_command_failure(
                &format!("Failed to pull Podman base image '{image}' (exit {code})"),
                &out
            )
        ));
    }
    Ok(())
}

/// Build `podman build ...` arguments for creating a cached prepared image.
///
/// Uses `--no-cache` because `ensure_prepared_image` already caches the final
/// image tag (`localhost/devacp-prepared:<hash16>`); on a cache miss, reusing
/// stale intermediate `RUN` layers (e.g. an outdated `apt-get update` list)
/// causes package installation failures such as 404 Not Found.
pub(crate) fn build_prepare_args(
    tag: &str,
    containerfile_path: &Path,
    build_dir: &Path,
    platform: Option<&str>,
) -> Vec<String> {
    let mut build_args = vec![
        "build".to_string(),
        "--pull=never".to_string(),
        "--no-cache".to_string(),
    ];
    if let Some(p) = platform {
        build_args.push("--platform".to_string());
        build_args.push(p.to_string());
    }
    build_args.extend([
        "-t".to_string(),
        tag.to_string(),
        "-f".to_string(),
        containerfile_path.to_string_lossy().into_owned(),
        build_dir.to_string_lossy().into_owned(),
    ]);
    build_args
}

/// Ensure a cached prepared Podman image exists for `(cfg.image, cfg.sandbox_shell,
/// cfg.sandbox_prepare)` and return its `localhost/devacp-prepared:<hash>` tag.
pub(crate) async fn ensure_prepared_image(env_name: &str, cfg: &SandboxConfig) -> Result<String> {
    let base_image = cfg
        .image
        .as_deref()
        .ok_or_else(|| anyhow!("Podman environment requires an image"))?;
    let platform = podman_platform_arg(cfg);
    let exists = image_exists(base_image).await;
    let platform_matches = if exists && platform.is_some() {
        match inspect_image_platform(base_image).await {
            Ok((img_os, img_arch)) => {
                cfg.os
                    .as_deref()
                    .is_none_or(|want| img_os.as_deref() == Some(want))
                    && cfg
                        .arch
                        .as_deref()
                        .is_none_or(|want| img_arch.as_deref() == Some(want))
            }
            Err(_) => false,
        }
    } else {
        true
    };
    if !exists || !platform_matches {
        if cfg.auto_pull {
            let pull_timeout = cfg.bounded_infra_timeout(60, 3600, 1800);
            pull_image(base_image, platform.as_deref(), pull_timeout).await?;
        } else if !exists {
            return Err(anyhow!(
                "Podman base image '{base_image}' is not present locally and auto_pull = false; pull it manually first"
            ));
        } else {
            return Err(anyhow!(
                "Local Podman base image '{base_image}' does not match requested platform '{}' and auto_pull = false",
                platform.as_deref().unwrap_or("")
            ));
        }
    }
    let shell = cfg.effective_shell();
    let base_id = inspect_image_id(base_image).await?;
    let tag = prepared_image_tag(&base_id, &shell, &cfg.sandbox_prepare);
    if image_exists(&tag).await {
        return Ok(tag);
    }

    let temp_dir = crate::container_image::TempBuildDir::create("prepare")?;
    let base_user = inspect_image_user(base_image).await.unwrap_or(None);
    let containerfile_path = temp_dir.path().join("Containerfile");
    let contents = render_prepare_containerfile(
        base_image,
        base_user.as_deref(),
        &shell,
        &cfg.sandbox_prepare,
    )?;
    std::fs::write(&containerfile_path, contents).with_context(|| {
        format!(
            "Failed to write temporary Containerfile '{}'",
            containerfile_path.display()
        )
    })?;

    let state_dir = inspect::ensure_sandbox_state_dir(env_name)?;
    let prepare_log = inspect::sandbox_prepare_log(&state_dir);
    let _ = inspect::reset_log_file(&prepare_log);
    inspect::append_log_header(
        &prepare_log,
        &format!("=== podman build {tag} (from {base_image}) ==="),
    );

    let total_timeout = cfg
        .prepare_step_timeout()
        .map(|d| d.saturating_mul(cfg.sandbox_prepare.len().max(1) as u32));
    let mut cmd = Command::new("podman");
    let build_args = build_prepare_args(
        &tag,
        &containerfile_path,
        temp_dir.path(),
        platform.as_deref(),
    );
    cmd.args(&build_args);
    let out = run_command_with_options(
        &mut cmd,
        CommandRunOptions {
            timeout: total_timeout,
            max_output_bytes: 64 * 1024,
            log_file: Some(&prepare_log),
        },
    )
    .await?;
    if out.timed_out {
        return Err(anyhow!(
            "Timed out after {}s preparing Podman image '{tag}' from '{base_image}' (log: {})",
            total_timeout.map_or(0, |d| d.as_secs()),
            prepare_log.display()
        ));
    }
    if out.exit_code != Some(0) {
        let code = format_exit_code(out.exit_code);
        return Err(anyhow!(
            "{}",
            format_command_failure(
                &format!(
                    "Failed to build prepared Podman image '{tag}' from '{base_image}' (exit {code}, log: {})",
                    prepare_log.display()
                ),
                &out
            )
        ));
    }
    Ok(tag)
}

/// Build `podman run -d ...` arguments for starting a clean build/test container.
pub(crate) fn build_start_args(
    container_name: &str,
    cfg: &SandboxConfig,
    repo: &RepoContext,
    refs: &RefRepoRegistry,
    skills_dir: Option<&Path>,
    image_override: Option<&str>,
) -> Result<Vec<String>> {
    let image = image_override
        .or(cfg.image.as_deref())
        .ok_or_else(|| anyhow!("Podman environment requires an image"))?;
    let network = cfg.network.as_deref().unwrap_or("none");

    validate_host_bind_path(&repo.root, "repository root")?;

    let mut args = vec![
        "run".to_string(),
        "-d".to_string(),
        "--rm".to_string(),
        "--init".to_string(),
    ];
    if !cfg.auto_pull || image_override.is_some() {
        args.push("--pull=never".to_string());
    }
    if image_override.is_none()
        && let Some(platform) = podman_platform_arg(cfg)
    {
        args.push("--platform".to_string());
        args.push(platform);
    }
    args.extend([
        "--name".to_string(),
        container_name.to_string(),
        "--network".to_string(),
        network.to_string(),
        "-w".to_string(),
        CONTAINER_WORKDIR.to_string(),
        "-v".to_string(),
        format!(
            "{}:{CONTAINER_WORKDIR}:{}",
            repo.root.display(),
            cfg.mount.as_str()
        ),
    ]);

    append_git_protection_args(&mut args, cfg, repo)?;

    if let Some(build_dir) = resolve_effective_build_dir(cfg, repo) {
        validate_host_bind_path(&build_dir, "environment build_dir")?;
        args.push("-v".to_string());
        args.push(format!("{}:{CONTAINER_BUILD_DIR}:rw", build_dir.display()));
    }

    for cache in &cfg.cache_dirs {
        validate_host_bind_path(&cache.host, "environment cache_dirs.host")?;
        let mode = if cache.read_only { "ro" } else { "rw" };
        args.push("-v".to_string());
        args.push(format!(
            "{}:{}:{mode}",
            cache.host.display(),
            cache.container.display()
        ));
    }

    for (_, entry) in refs.iter() {
        if !entry.mount_in_sandbox {
            continue;
        }
        validate_host_bind_path(&entry.context().root, &format!("ref '{}'", entry.name))?;
        args.push("-v".to_string());
        args.push(format!(
            "{}:/refs/{}:ro",
            entry.context().root.display(),
            entry.name
        ));
    }

    if let Some(dir) = skills_dir {
        validate_host_bind_path(dir, "skills_dir")?;
        args.push("-v".to_string());
        args.push(format!(
            "{}:{}:ro",
            dir.display(),
            crate::skills::SANDBOX_SKILLS_MOUNT
        ));
    }

    let mut env_pairs: Vec<(&String, &String)> = cfg.env.iter().collect();
    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in env_pairs {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    // Clear any image ENTRYPOINT: `podman run <image> sleep infinity` appends
    // the command to the image entrypoint instead of replacing it, so an image
    // with its own ENTRYPOINT would run that program with `sleep infinity` as
    // arguments and likely exit right after start.
    args.push("--entrypoint".to_string());
    args.push(String::new());
    args.push(image.to_string());
    args.push("sleep".to_string());
    args.push("infinity".to_string());
    Ok(args)
}

fn inspect_repo_dot_git(repo: &RepoContext) -> Result<Option<(PathBuf, std::fs::Metadata)>> {
    let dot_git = repo.root.join(".git");
    let meta = match std::fs::symlink_metadata(&dot_git) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(anyhow!(
                "Failed to inspect repository .git '{}': {e}",
                dot_git.display()
            ));
        }
    };
    if meta.file_type().is_symlink() {
        return Err(anyhow!(
            "Refusing to mount symlinked '.git' into Podman container"
        ));
    }
    Ok(Some((dot_git, meta)))
}

/// Mount `repo.root/.git` read-only at `<container_workdir>/.git` when present,
/// rejecting symlinked `.git` entries to protect repository metadata.
fn append_git_ro_mount(
    args: &mut Vec<String>,
    repo: &RepoContext,
    container_workdir: &str,
) -> Result<()> {
    let Some((dot_git, _)) = inspect_repo_dot_git(repo)? else {
        return Ok(());
    };
    validate_host_bind_path(&dot_git, "repository .git path")?;
    args.push("-v".to_string());
    args.push(format!("{}:{container_workdir}/.git:ro", dot_git.display()));
    Ok(())
}

/// Mask `repo.root/.git` at `<container_workdir>/.git` when present using an
/// empty read-only `tmpfs` (directory) or `/dev/null:ro` (file/worktree),
/// rejecting symlinked `.git` entries to protect repository metadata.
pub(crate) fn append_git_mask_mount(
    args: &mut Vec<String>,
    repo: &RepoContext,
    container_workdir: &str,
) -> Result<()> {
    let Some((dot_git, meta)) = inspect_repo_dot_git(repo)? else {
        return Ok(());
    };
    if meta.is_dir() {
        args.push("--tmpfs".to_string());
        args.push(format!(
            "{container_workdir}/.git:ro,noexec,nosuid,notmpcopyup,size=1m,mode=0555"
        ));
    } else if meta.is_file() {
        args.push("-v".to_string());
        args.push(format!("/dev/null:{container_workdir}/.git:ro"));
    } else {
        return Err(anyhow!(
            "Refusing to mask unsupported '.git' entry '{}'",
            dot_git.display()
        ));
    }
    Ok(())
}

fn append_git_protection_args(
    args: &mut Vec<String>,
    cfg: &SandboxConfig,
    repo: &RepoContext,
) -> Result<()> {
    let mode = cfg.effective_protect_git();
    if mode == SandboxGitProtection::Off || !repo.is_git {
        return Ok(());
    }
    match mode {
        SandboxGitProtection::Off => {}
        SandboxGitProtection::Ro => {
            if cfg.mount == SandboxMountMode::Rw {
                append_git_ro_mount(args, repo, CONTAINER_WORKDIR)?;
            }
        }
        SandboxGitProtection::Mask => {
            append_git_mask_mount(args, repo, CONTAINER_WORKDIR)?;
        }
    }
    Ok(())
}

/// Build `podman exec ...` arguments for running a command inside the container.
pub(crate) fn build_exec_args(
    container_name: &str,
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    run_as: SandboxExecUser,
    argv: &[String],
) -> Vec<String> {
    let workdir = join_posix_rel(CONTAINER_WORKDIR, rel_cwd);
    let mut args = vec!["exec".to_string()];
    if run_as.is_root() {
        args.push("-u".to_string());
        args.push("0".to_string());
    }
    args.push("-w".to_string());
    args.push(workdir);

    let mut env_pairs: Vec<(&String, &String)> = cfg.env.iter().collect();
    env_pairs.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in env_pairs {
        args.push("-e".to_string());
        args.push(format!("{k}={v}"));
    }

    args.push(container_name.to_string());
    args.extend(argv.iter().cloned());
    args
}

fn join_posix_rel(base: &str, rel: Option<&Path>) -> String {
    let mut out = base.trim_end_matches('/').to_string();
    if let Some(rel_path) = rel {
        for comp in rel_path.components() {
            if let Component::Normal(seg) = comp {
                out.push('/');
                out.push_str(&seg.to_string_lossy());
            }
        }
    }
    if out.is_empty() { "/".to_string() } else { out }
}

pub(crate) async fn start_container(
    container_name: &str,
    cfg: &SandboxConfig,
    repo: &RepoContext,
    refs: &RefRepoRegistry,
    skills_dir: Option<&Path>,
    image_override: Option<&str>,
) -> Result<()> {
    if repo.is_worktree
        && let Some(build_dir) = resolve_effective_build_dir(cfg, repo)
    {
        std::fs::create_dir_all(&build_dir).with_context(|| {
            format!(
                "Failed to create worktree build_dir '{}'",
                build_dir.display()
            )
        })?;
    }
    if image_override.is_none()
        && let Some(base_image) = cfg.image.as_deref()
        && cfg.auto_pull
    {
        let platform = podman_platform_arg(cfg);
        let exists = image_exists(base_image).await;
        let platform_matches = if exists && platform.is_some() {
            match inspect_image_platform(base_image).await {
                Ok((img_os, img_arch)) => {
                    cfg.os
                        .as_deref()
                        .is_none_or(|want| img_os.as_deref() == Some(want))
                        && cfg
                            .arch
                            .as_deref()
                            .is_none_or(|want| img_arch.as_deref() == Some(want))
                }
                Err(_) => false,
            }
        } else {
            true
        };
        if !exists || !platform_matches {
            let pull_timeout = cfg.bounded_infra_timeout(60, 3600, 1800);
            pull_image(base_image, platform.as_deref(), pull_timeout).await?;
        }
    }
    let args = build_start_args(container_name, cfg, repo, refs, skills_dir, image_override)?;
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    let start_timeout = cfg.bounded_infra_timeout(60, 600, 120);
    let out = run_command_bounded(&mut cmd, start_timeout, 64 * 1024).await?;
    if out.timed_out {
        stop_container(container_name).await;
        return Err(anyhow!("Timed out starting Podman environment container"));
    }
    if out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to start Podman environment container (code {:?}): {}",
            out.exit_code,
            out.stderr.trim()
        ));
    }
    Ok(())
}

pub(crate) async fn exec(
    container_name: &str,
    cfg: &SandboxConfig,
    rel_cwd: Option<&Path>,
    req: ExecRequest<'_>,
) -> Result<ExecOutput> {
    let args = build_exec_args(container_name, cfg, rel_cwd, req.run_as, req.argv);
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    run_command_bounded(&mut cmd, req.timeout, req.max_output_bytes).await
}

pub(crate) async fn exec_prepare(
    container_name: &str,
    cfg: &SandboxConfig,
    run_as: SandboxExecUser,
    argv: &[String],
    opts: CommandRunOptions<'_>,
) -> Result<ExecOutput> {
    let args = build_exec_args(container_name, cfg, None, run_as, argv);
    let mut cmd = Command::new("podman");
    cmd.args(&args);
    run_command_with_options(&mut cmd, opts).await
}

pub(crate) async fn stop_container(container_name: &str) {
    let mut cmd = Command::new("podman");
    cmd.args(["rm", "-f", container_name]);
    let _ = run_command_bounded(&mut cmd, Duration::from_secs(10), 16 * 1024).await;
}

/// Check whether a container exists and is currently running.
/// Returns `true` only when podman reports the container as running;
/// any other outcome (missing, stopped, podman error) yields `false`.
pub(crate) async fn container_running(container_name: &str) -> bool {
    let mut cmd = Command::new("podman");
    cmd.args(["inspect", "-f", "{{.State.Running}}", container_name])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(out) = run_command_bounded(&mut cmd, Duration::from_secs(10), 64).await else {
        return false;
    };
    out.exit_code == Some(0) && out.stdout.trim() == "true"
}

/// Check whether a podman error message indicates the container no longer
/// exists. Used to trigger transparent recreation of owned containers after
/// an exec fails with exit 125 "no such container".
pub(crate) fn is_missing_container_error(stderr: &str) -> bool {
    stderr.contains("no such container") || stderr.contains("no container with name or ID")
}

/// Spawn `podman wait <container_name>` as a detached child and return its
/// handle. The child exits as soon as the container stops (or is removed),
/// which lets the session observe container death event-driven instead of
/// polling. Callers must abort the returned handle when done with it.
pub(crate) fn spawn_container_waiter(container_name: &str) -> Result<tokio::process::Child> {
    let mut cmd = Command::new("podman");
    cmd.args(["wait", container_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd.spawn()
        .context("Failed to spawn Podman container waiter")
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_podman.rs"]
mod tests;
