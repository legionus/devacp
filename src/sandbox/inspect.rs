// SPDX-License-Identifier: GPL-2.0-or-later

//! Persistent per-sandbox logs and live runtime metadata for inspection and shell access.

use crate::sandbox::SandboxExecUser;
use crate::util::xdg_path;
use crate::validate::validate_identifier;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "driver", rename_all = "lowercase")]
pub(crate) enum SandboxEndpoint {
    Qemu {
        ssh_port: u16,
        ssh_user: String,
        identity_path: PathBuf,
        #[serde(default)]
        root_identity_path: Option<PathBuf>,
        known_hosts_path: PathBuf,
        workdir: Option<String>,
    },
    Podman {
        container_name: String,
        workdir: String,
    },
    Ssh {
        host: String,
        workdir: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SandboxRuntimeInfo {
    pub name: String,
    pub pid: u32,
    pub phase: String,
    pub repo_root: PathBuf,
    pub state_dir: PathBuf,
    pub endpoint: SandboxEndpoint,
}

/// Root directory storing persistent per-sandbox logs and active `runtime.json`.
pub(crate) fn sandboxes_state_root() -> PathBuf {
    xdg_path(
        "XDG_STATE_HOME",
        &[".local", "state"],
        &["devacp", "sandboxes"],
    )
    .unwrap_or_else(|| std::env::temp_dir().join("devacp-sandboxes"))
}

pub(crate) fn sandbox_state_dir(name: &str) -> Result<PathBuf> {
    validate_identifier(name, "Sandbox name")?;
    Ok(sandboxes_state_root().join(name))
}

/// Create `dir` (with parents) and restrict permissions to `0700` on Unix.
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create directory '{}'", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn ensure_sandbox_state_dir(name: &str) -> Result<PathBuf> {
    let dir = sandbox_state_dir(name)?;
    ensure_private_dir(&dir)?;
    Ok(dir)
}

pub(crate) fn sandbox_console_log(state_dir: &Path) -> PathBuf {
    state_dir.join("console.log")
}

pub(crate) fn sandbox_prepare_log(state_dir: &Path) -> PathBuf {
    state_dir.join("prepare.log")
}

pub(crate) fn sandbox_qemu_stderr_log(state_dir: &Path) -> PathBuf {
    state_dir.join("qemu.stderr.log")
}

pub(crate) fn sandbox_runtime_file(state_dir: &Path) -> PathBuf {
    state_dir.join("runtime.json")
}

pub(crate) fn set_file_mode_0600(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Create or truncate a log file with owner-only `0600` permissions.
pub(crate) fn reset_log_file(path: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("Failed to create log file '{}'", path.display()))?;
    let _ = set_file_mode_0600(path);
    Ok(file)
}

/// Append a header line to a persistent log file (best-effort).
pub(crate) fn append_log_header(path: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = set_file_mode_0600(path);
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

/// Ownership guard for a sandbox's active `runtime.json` descriptor.
pub(crate) struct RuntimeInfoGuard {
    path: PathBuf,
    pid: u32,
}

impl RuntimeInfoGuard {
    pub(crate) fn register(info: &SandboxRuntimeInfo) -> Result<Self> {
        ensure_private_dir(&info.state_dir)?;
        let path = sandbox_runtime_file(&info.state_dir);
        let tmp = path.with_file_name(format!(".runtime.{}.tmp", Uuid::new_v4()));
        let json = serde_json::to_vec_pretty(info)?;
        {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp)
                .with_context(|| format!("Failed to write runtime metadata '{}'", tmp.display()))?;
            set_file_mode_0600(&tmp)?;
            file.write_all(&json)?;
            file.flush()?;
        }
        if let Err(err) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err).with_context(|| {
                format!(
                    "Failed to persist sandbox runtime metadata '{}'",
                    path.display()
                )
            });
        }
        Ok(Self {
            path,
            pid: info.pid,
        })
    }
}

impl Drop for RuntimeInfoGuard {
    fn drop(&mut self) {
        let should_remove = match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<SandboxRuntimeInfo>(&bytes)
                .map(|info| info.pid == self.pid)
                .unwrap_or(true),
            Err(_) => false,
        };
        if should_remove {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_status_is_zombie(content: &str) -> bool {
    content.lines().any(|line| {
        line.strip_prefix("State:")
            .is_some_and(|rest| rest.trim_start().starts_with('Z'))
    })
}

pub(crate) fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let status_path = format!("/proc/{pid}/status");
        match std::fs::read_to_string(status_path) {
            Ok(content) => !parse_proc_status_is_zombie(&content),
            Err(_) => false,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn load_live_runtime_info(name: &str) -> Result<Option<SandboxRuntimeInfo>> {
    let dir = sandbox_state_dir(name)?;
    Ok(load_live_runtime_info_from_dir(&dir))
}

pub(crate) fn load_live_runtime_info_from_dir(dir: &Path) -> Option<SandboxRuntimeInfo> {
    let runtime_path = sandbox_runtime_file(dir);
    let bytes = std::fs::read(&runtime_path).ok()?;
    let info = serde_json::from_slice::<SandboxRuntimeInfo>(&bytes).ok()?;
    if !pid_is_alive(info.pid) {
        return None;
    }
    if let SandboxEndpoint::Qemu { identity_path, .. } = &info.endpoint
        && !identity_path.is_file()
    {
        return None;
    }
    Some(info)
}

pub(crate) fn list_sandbox_entries() -> Vec<(String, PathBuf, Option<SandboxRuntimeInfo>)> {
    let root = sandboxes_state_root();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if validate_identifier(&name, "Sandbox name").is_err() {
            continue;
        }
        let live = load_live_runtime_info_from_dir(&path);
        out.push((name, path, live));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Build `(program, argv)` to open an interactive shell inside a live sandbox
/// without spawning a host intermediate shell. `shell` is the optional
/// user-configured guest shell (e.g. `/bin/bash -l`); when unset, the guest's
/// `$SHELL` (falling back to `/bin/sh`) is used.
pub(crate) fn build_interactive_shell_command(
    endpoint: &SandboxEndpoint,
    shell: Option<&str>,
    run_as: SandboxExecUser,
) -> Result<(String, Vec<String>)> {
    use crate::sandbox::ssh::posix_shell_quote;
    let (exec_cmd, has_explicit_shell) = match shell.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cmd) => {
            let words = crate::rc::lexer::split_words(cmd)
                .with_context(|| format!("Invalid sandbox shell command '{cmd}'"))?;
            if let Some((prog, rest)) = words.split_first() {
                let built = if rest.is_empty() {
                    format!("exec {} -l", posix_shell_quote(prog))
                } else {
                    let quoted: Vec<String> = words.iter().map(|w| posix_shell_quote(w)).collect();
                    format!("exec {}", quoted.join(" "))
                };
                (built, true)
            } else {
                ("exec \"${SHELL:-/bin/sh}\" -l".to_string(), false)
            }
        }
        None => ("exec \"${SHELL:-/bin/sh}\" -l".to_string(), false),
    };
    match endpoint {
        SandboxEndpoint::Qemu {
            ssh_port,
            ssh_user,
            identity_path,
            root_identity_path,
            known_hosts_path,
            workdir,
        } => {
            let (login_user, key_path) = match run_as {
                SandboxExecUser::User => (ssh_user.as_str(), identity_path.as_path()),
                SandboxExecUser::Root => {
                    let root_key = root_identity_path.as_deref().ok_or_else(|| {
                        anyhow!(
                            "Running QEMU sandbox does not expose a root SSH identity (restart the sandbox to enable --root)"
                        )
                    })?;
                    ("root", root_key)
                }
            };
            let mut args = vec![
                "-t".to_string(),
                "-o".to_string(),
                "StrictHostKeyChecking=yes".to_string(),
                "-o".to_string(),
                format!("UserKnownHostsFile={}", known_hosts_path.display()),
                "-o".to_string(),
                "IdentitiesOnly=yes".to_string(),
                "-o".to_string(),
                "ConnectTimeout=5".to_string(),
                "-p".to_string(),
                ssh_port.to_string(),
                "-i".to_string(),
                key_path.to_string_lossy().into_owned(),
                "-l".to_string(),
                login_user.to_string(),
                "--".to_string(),
                "127.0.0.1".to_string(),
            ];
            if let Some(wd) = workdir.as_deref().filter(|s| !s.trim().is_empty()) {
                args.push(format!(
                    "cd -- {} 2>/dev/null || true; {}",
                    posix_shell_quote(wd),
                    exec_cmd
                ));
            } else if has_explicit_shell {
                args.push(exec_cmd);
            }
            Ok(("ssh".to_string(), args))
        }
        SandboxEndpoint::Podman {
            container_name,
            workdir,
        } => {
            let mut args = vec!["exec".to_string(), "-it".to_string()];
            if run_as.is_root() {
                args.push("-u".to_string());
                args.push("0".to_string());
            }
            args.extend([
                "-w".to_string(),
                workdir.clone(),
                "--".to_string(),
                container_name.clone(),
                "/bin/sh".to_string(),
                "-lc".to_string(),
                exec_cmd,
            ]);
            Ok(("podman".to_string(), args))
        }
        SandboxEndpoint::Ssh { host, workdir } => {
            if run_as.is_root() {
                return Err(anyhow!(
                    "SSH sandbox does not support --root interactive shell"
                ));
            }
            let mut args = vec!["-t".to_string(), "--".to_string(), host.clone()];
            if let Some(wd) = workdir.as_deref().filter(|s| !s.trim().is_empty()) {
                args.push(format!(
                    "cd -- {} 2>/dev/null || true; {}",
                    posix_shell_quote(wd),
                    exec_cmd
                ));
            } else if has_explicit_shell {
                args.push(exec_cmd);
            }
            Ok(("ssh".to_string(), args))
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_inspect.rs"]
mod tests;
