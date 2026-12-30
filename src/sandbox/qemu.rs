// SPDX-License-Identifier: GPL-2.0-or-later

//! QEMU/KVM cloud VM sandbox driver with `virtiofsd`, pure-Rust `NoCloud` seed
//! ISOs, ephemeral loopback SSH, and thin `qcow2` prepare-layer caching.

use crate::io_util::read_bounded_stream_to_log;
use crate::lifecycle::{ProcessExit, ProcessWatcher};
use crate::refs::RefRepoRegistry;
use crate::repo::RepoContext;
use crate::sandbox::inspect::{self, RuntimeInfoGuard, SandboxEndpoint, SandboxRuntimeInfo};
use crate::sandbox::iso9660::build_nocloud_iso;
use crate::sandbox::ssh::{build_remote_exec_script, posix_shell_quote};
use crate::sandbox::{
    AtomicSandboxState, CommandRunOptions, ExecOutput, ExecRequest, PrepareStep, QemuAccel,
    QemuShareBackend, SandboxConfig, SandboxExecUser, SandboxGitProtection, SandboxLiveState,
    SandboxMountMode, SandboxShell, format_command_failure, format_exit_code, host_arch, host_os,
    prepared_cache_key, resolve_effective_build_dir, run_command_bounded, run_command_with_options,
};
use crate::util::{sha256_file_hex, sha256_hex, xdg_path};
use crate::validate::{expand_tilde_path, validate_host_bind_path};
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

pub(crate) const GUEST_WORKDIR: &str = "/work";
const GUEST_WORK_GIT: &str = "/work/.git";
const GUEST_BUILD_DIR: &str = "/build";
pub(crate) const DEFAULT_QEMU_DISK_SIZE_GB: u32 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuHostMount {
    pub tag: String,
    pub host_path: PathBuf,
    pub guest_path: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QemuGitOverlay {
    RoShare,
    RoFile,
    MaskDir,
    MaskFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuMountPlan {
    pub mounts: Vec<QemuHostMount>,
    pub git_overlay: Option<QemuGitOverlay>,
}

struct TempPathGuard(PathBuf, bool);

impl TempPathGuard {
    fn new(path: PathBuf) -> Self {
        Self(path, false)
    }

    fn disarm(&mut self) {
        self.1 = true;
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if !self.1 {
            if self.0.is_dir() {
                let _ = std::fs::remove_dir_all(&self.0);
            } else {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }
}

/// Supported QEMU guest operating systems controlling cloud-init/nuageinit
/// templates, share backend defaults, and prepare cleanup commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QemuGuestOs {
    Linux,
    FreeBsd,
}

impl QemuGuestOs {
    pub(crate) fn parse(os: &str) -> Option<Self> {
        match os {
            "linux" => Some(Self::Linux),
            "freebsd" => Some(Self::FreeBsd),
            _ => None,
        }
    }

    pub(crate) fn from_config(cfg: &SandboxConfig) -> Result<Self> {
        let os = cfg.effective_os().unwrap_or("linux");
        Self::parse(os)
            .ok_or_else(|| anyhow!("Unsupported QEMU os '{os}': expected 'linux' or 'freebsd'"))
    }

    pub(crate) fn effective_share_backend_for(
        self,
        configured: Option<QemuShareBackend>,
        host_os_name: &str,
    ) -> Result<QemuShareBackend> {
        match configured {
            Some(QemuShareBackend::VirtioFs) if host_os_name != "linux" => Err(anyhow!(
                "Cannot use share_backend = \"virtiofs\" on host os '{host_os_name}'; omit share_backend or set share_backend = \"9p\""
            )),
            Some(QemuShareBackend::VirtioFs) if self == Self::FreeBsd => Err(anyhow!(
                "Cannot use share_backend = \"virtiofs\" for guest os 'freebsd' (mainline FreeBSD lacks a virtiofs driver); omit share_backend or set share_backend = \"9p\""
            )),
            Some(backend) => Ok(backend),
            None if host_os_name == "linux" && self == Self::Linux => {
                Ok(QemuShareBackend::VirtioFs)
            }
            None => Ok(QemuShareBackend::Plan9),
        }
    }

    pub(crate) fn effective_share_backend(
        self,
        configured: Option<QemuShareBackend>,
    ) -> Result<QemuShareBackend> {
        self.effective_share_backend_for(configured, host_os())
    }
}

/// Supported QEMU guest architectures with built-in binary, machine, and
/// firmware discovery defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QemuArch {
    Amd64,
    Arm64,
    Riscv64,
}

impl QemuArch {
    pub(crate) fn parse(arch: &str) -> Option<Self> {
        match arch {
            "amd64" => Some(Self::Amd64),
            "arm64" => Some(Self::Arm64),
            "riscv64" => Some(Self::Riscv64),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
            Self::Riscv64 => "riscv64",
        }
    }

    pub(crate) fn default_qemu_bin(self) -> &'static str {
        match self {
            Self::Amd64 => "qemu-system-x86_64",
            Self::Arm64 => "qemu-system-aarch64",
            Self::Riscv64 => "qemu-system-riscv64",
        }
    }

    pub(crate) fn machine_base(self) -> &'static str {
        match self {
            Self::Amd64 => "q35",
            Self::Arm64 | Self::Riscv64 => "virt",
        }
    }

    #[cfg(test)]
    pub(crate) fn is_host_arch(self) -> bool {
        self.as_str() == host_arch()
    }

    pub(crate) fn from_config(cfg: &SandboxConfig) -> Result<Self> {
        let arch = cfg.effective_arch().unwrap_or(host_arch());
        Self::parse(arch).ok_or_else(|| {
            anyhow!("Unsupported QEMU arch '{arch}': expected 'amd64', 'arm64', or 'riscv64'")
        })
    }

    pub(crate) fn effective_accel_for(
        self,
        configured: Option<QemuAccel>,
        host_os_name: &str,
        host_arch_name: &str,
    ) -> Result<QemuAccel> {
        let same_arch = self.as_str() == host_arch_name;
        match configured {
            Some(QemuAccel::Kvm) if host_os_name != "linux" => Err(anyhow!(
                "Cannot use accel = \"kvm\" on host os '{host_os_name}'; omit accel or set accel = \"hvf\" / \"tcg\""
            )),
            Some(QemuAccel::Kvm) if !same_arch => Err(anyhow!(
                "Cannot use accel = \"kvm\" for guest arch '{}' on host arch '{host_arch_name}'; omit accel or set accel = \"tcg\"",
                self.as_str()
            )),
            Some(QemuAccel::Hvf) if host_os_name != "darwin" => Err(anyhow!(
                "Cannot use accel = \"hvf\" on host os '{host_os_name}'; accel = \"hvf\" is only supported on macOS"
            )),
            Some(QemuAccel::Hvf) if !same_arch => Err(anyhow!(
                "Cannot use accel = \"hvf\" for guest arch '{}' on host arch '{host_arch_name}'; omit accel or set accel = \"tcg\"",
                self.as_str()
            )),
            Some(accel) => Ok(accel),
            None if same_arch && host_os_name == "linux" => Ok(QemuAccel::Kvm),
            None if same_arch && host_os_name == "darwin" => Ok(QemuAccel::Hvf),
            None => Ok(QemuAccel::Tcg),
        }
    }

    pub(crate) fn effective_accel(self, configured: Option<QemuAccel>) -> Result<QemuAccel> {
        self.effective_accel_for(configured, host_os(), host_arch())
    }
}

/// Firmware image passed to QEMU via `-bios` or `-kernel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QemuFirmwareArg {
    Bios(PathBuf),
    Kernel(PathBuf),
}

#[derive(serde::Deserialize)]
struct QemuFirmwareDescriptor {
    #[serde(rename = "interface-types", default)]
    interface_types: Vec<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    targets: Vec<QemuFirmwareTarget>,
    mapping: Option<QemuFirmwareMapping>,
}

#[derive(serde::Deserialize)]
struct QemuFirmwareTarget {
    architecture: Option<String>,
}

#[derive(serde::Deserialize)]
struct QemuFirmwareMapping {
    executable: Option<QemuFirmwareFile>,
}

#[derive(serde::Deserialize)]
struct QemuFirmwareFile {
    filename: Option<PathBuf>,
}

pub(crate) fn discover_qemu_firmware_from_dirs(
    dirs: &[&Path],
    qemu_target_arch: &str,
) -> Option<PathBuf> {
    let mut fallback: Option<PathBuf> = None;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut json_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        json_paths.sort();

        for path in json_paths {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > 64 * 1024 {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(desc) = serde_json::from_str::<QemuFirmwareDescriptor>(&content) else {
                continue;
            };
            if !desc.interface_types.iter().any(|t| t == "uefi") {
                continue;
            }
            if !desc
                .targets
                .iter()
                .any(|t| t.architecture.as_deref() == Some(qemu_target_arch))
            {
                continue;
            }
            let Some(filename) = desc
                .mapping
                .and_then(|m| m.executable)
                .and_then(|e| e.filename)
            else {
                continue;
            };
            if !filename.is_absolute() || !filename.is_file() {
                continue;
            }
            let has_restricted_features = desc
                .features
                .iter()
                .any(|f| matches!(f.as_str(), "enrolled-keys" | "requires-smm"));
            if !has_restricted_features {
                return Some(filename);
            }
            if fallback.is_none() {
                fallback = Some(filename);
            }
        }
    }
    fallback
}

pub(crate) fn resolve_qemu_firmware(
    arch: QemuArch,
    override_path: Option<&Path>,
) -> Result<Option<QemuFirmwareArg>> {
    if let Some(raw) = override_path {
        let expanded = expand_tilde_path(raw);
        if !expanded.is_file() {
            return Err(anyhow!(
                "QEMU firmware file '{}' does not exist",
                expanded.display()
            ));
        }
        if arch == QemuArch::Riscv64 {
            let name = expanded
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.contains("uboot") || name.contains("u-boot") {
                return Ok(Some(QemuFirmwareArg::Kernel(expanded)));
            }
        }
        return Ok(Some(QemuFirmwareArg::Bios(expanded)));
    }

    let desc_dirs = [
        Path::new("/etc/qemu/firmware"),
        Path::new("/usr/share/qemu/firmware"),
        Path::new("/usr/local/share/qemu/firmware"),
        Path::new("/opt/homebrew/share/qemu/firmware"),
    ];

    match arch {
        QemuArch::Amd64 => Ok(None),
        QemuArch::Arm64 => {
            if let Some(found) = discover_qemu_firmware_from_dirs(&desc_dirs, "aarch64") {
                return Ok(Some(QemuFirmwareArg::Bios(found)));
            }
            for candidate in [
                "/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd",
                "/usr/share/AAVMF/AAVMF_CODE.fd",
                "/usr/share/edk2/aarch64/QEMU_EFI.fd",
                "/usr/share/edk2/aarch64/QEMU_EFI-silent-pflash.raw",
                "/usr/share/edk2-armvirt/aarch64/QEMU_EFI.fd",
                "/usr/share/qemu-efi-aarch64/QEMU_EFI.fd",
                "/usr/share/OVMF/AAVMF_CODE.fd",
                "/usr/share/qemu/edk2-aarch64-code.fd",
                "/usr/local/share/qemu/edk2-aarch64-code.fd",
                "/opt/homebrew/share/qemu/edk2-aarch64-code.fd",
            ] {
                let p = Path::new(candidate);
                if p.is_file() {
                    return Ok(Some(QemuFirmwareArg::Bios(p.to_path_buf())));
                }
            }
            Err(anyhow!(
                "No UEFI firmware found for QEMU arm64 (install qemu-efi-aarch64 / edk2-aarch64 or set firmware = \"/path/to/QEMU_EFI.fd\")"
            ))
        }
        QemuArch::Riscv64 => {
            for candidate in [
                "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf",
                "/usr/lib/u-boot/qemu-riscv64_smode/u-boot.bin",
                "/usr/share/uboot/qemu-riscv64_smode/u-boot.bin",
                "/usr/share/u-boot/qemu-riscv64_smode/uboot.elf",
                "/usr/share/qemu/u-boot-qemu-riscv64.bin",
                "/opt/homebrew/share/qemu/u-boot-qemu-riscv64.bin",
            ] {
                let p = Path::new(candidate);
                if p.is_file() {
                    return Ok(Some(QemuFirmwareArg::Kernel(p.to_path_buf())));
                }
            }
            if let Some(found) = discover_qemu_firmware_from_dirs(&desc_dirs, "riscv64") {
                return Ok(Some(QemuFirmwareArg::Bios(found)));
            }
            for candidate in [
                "/usr/share/edk2/riscv/RISCV_VIRT_CODE.fd",
                "/usr/share/qemu-efi-riscv64/RISCV_VIRT_CODE.fd",
                "/opt/homebrew/share/qemu/edk2-riscv-code.fd",
            ] {
                let p = Path::new(candidate);
                if p.is_file() {
                    return Ok(Some(QemuFirmwareArg::Bios(p.to_path_buf())));
                }
            }
            Err(anyhow!(
                "No firmware found for QEMU riscv64 (install u-boot-qemu / edk2-riscv64 or set firmware = \"/path/to/uboot.elf\")"
            ))
        }
    }
}

#[derive(serde::Deserialize)]
struct VhostUserDescriptor {
    #[serde(rename = "type")]
    kind: Option<String>,
    binary: Option<PathBuf>,
}

pub(crate) fn discover_virtiofsd_from_vhost_user_dirs(dirs: &[&Path]) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut json_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        json_paths.sort();

        for path in json_paths {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > 64 * 1024 {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(desc) = serde_json::from_str::<VhostUserDescriptor>(&content) else {
                continue;
            };
            if desc.kind.as_deref() == Some("fs")
                && let Some(binary) = desc.binary
                && binary.is_absolute()
                && binary.is_file()
            {
                return Some(binary);
            }
        }
    }
    None
}

pub(crate) fn resolve_virtiofsd_bin(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return expand_tilde_path(p);
    }
    if let Some(found) = discover_virtiofsd_from_vhost_user_dirs(&[
        Path::new("/etc/qemu/vhost-user"),
        Path::new("/usr/share/qemu/vhost-user"),
        Path::new("/usr/local/share/qemu/vhost-user"),
    ]) {
        return found;
    }
    for candidate in [
        "/usr/libexec/virtiofsd",
        "/usr/libexec/qemu/virtiofsd",
        "/usr/lib/virtiofsd",
        "/usr/lib/qemu/virtiofsd",
        "/usr/lib64/virtiofsd",
        "/usr/lib64/qemu/virtiofsd",
        "/usr/bin/virtiofsd",
        "/usr/sbin/virtiofsd",
    ] {
        let p = Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    PathBuf::from("virtiofsd")
}

pub(crate) fn resolve_qemu_bin(arch: QemuArch, override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return expand_tilde_path(p);
    }
    let bin_name = arch.default_qemu_bin();
    if cfg!(target_os = "macos") {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let candidate = Path::new(dir).join(bin_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(bin_name)
}

fn resolve_qemu_git_protection(
    cfg: &SandboxConfig,
    repo: &RepoContext,
    guest_os: QemuGuestOs,
) -> Result<(Option<QemuHostMount>, Option<QemuGitOverlay>)> {
    let mode = cfg.effective_protect_git();
    if mode == SandboxGitProtection::Off || !repo.is_git {
        return Ok((None, None));
    }
    if mode == SandboxGitProtection::Ro && cfg.mount == SandboxMountMode::Ro {
        return Ok((None, None));
    }
    let Some((dot_git, meta)) = crate::sandbox::inspect_repo_dot_git(repo)? else {
        return Ok((None, None));
    };
    if meta.is_dir() {
        match mode {
            SandboxGitProtection::Ro => {
                validate_host_bind_path(&dot_git, "repository .git path")?;
                Ok((
                    Some(QemuHostMount {
                        tag: "work-git".to_string(),
                        host_path: dot_git,
                        guest_path: GUEST_WORK_GIT.to_string(),
                        read_only: true,
                    }),
                    Some(QemuGitOverlay::RoShare),
                ))
            }
            SandboxGitProtection::Mask => Ok((None, Some(QemuGitOverlay::MaskDir))),
            SandboxGitProtection::Off => Ok((None, None)),
        }
    } else if meta.is_file() {
        if guest_os == QemuGuestOs::FreeBsd {
            return Err(anyhow!(
                "FreeBSD QEMU sandboxes cannot protect a linked worktree '.git' file (set mount = \"ro\" or protect_git = \"off\")"
            ));
        }
        match mode {
            SandboxGitProtection::Ro => Ok((None, Some(QemuGitOverlay::RoFile))),
            SandboxGitProtection::Mask => Ok((None, Some(QemuGitOverlay::MaskFile))),
            SandboxGitProtection::Off => Ok((None, None)),
        }
    } else {
        Err(anyhow!(
            "Refusing to protect unsupported '.git' entry '{}'",
            dot_git.display()
        ))
    }
}

pub(crate) fn collect_qemu_mounts(
    cfg: &SandboxConfig,
    repo: &RepoContext,
    refs: &RefRepoRegistry,
    skills_dir: Option<&Path>,
) -> Result<QemuMountPlan> {
    let guest_os = QemuGuestOs::from_config(cfg)?;
    validate_host_bind_path(&repo.root, "repository root")?;
    let mut mounts = vec![QemuHostMount {
        tag: "work".to_string(),
        host_path: repo.root.clone(),
        guest_path: GUEST_WORKDIR.to_string(),
        read_only: cfg.mount == SandboxMountMode::Ro,
    }];

    let (git_mount, git_overlay) = resolve_qemu_git_protection(cfg, repo, guest_os)?;
    if let Some(m) = git_mount {
        mounts.push(m);
    }

    if let Some(build_dir) = resolve_effective_build_dir(cfg, repo) {
        validate_host_bind_path(&build_dir, "environment build_dir")?;
        mounts.push(QemuHostMount {
            tag: "build".to_string(),
            host_path: build_dir,
            guest_path: GUEST_BUILD_DIR.to_string(),
            read_only: false,
        });
    }

    for (idx, (_, entry)) in refs.iter().enumerate() {
        if !entry.mount_in_sandbox {
            continue;
        }
        validate_host_bind_path(&entry.context().root, &format!("ref '{}'", entry.name))?;
        mounts.push(QemuHostMount {
            tag: format!("ref-{idx}"),
            host_path: entry.context().root.clone(),
            guest_path: format!("/refs/{}", entry.name),
            read_only: true,
        });
    }

    if let Some(dir) = skills_dir {
        validate_host_bind_path(dir, "skills_dir")?;
        mounts.push(QemuHostMount {
            tag: "skills".to_string(),
            host_path: dir.to_path_buf(),
            guest_path: crate::skills::SANDBOX_SKILLS_MOUNT.to_string(),
            read_only: true,
        });
    }

    for (idx, cache) in cfg.cache_dirs.iter().enumerate() {
        validate_host_bind_path(&cache.host, "environment cache_dirs.host")?;
        mounts.push(QemuHostMount {
            tag: format!("cache-{idx}"),
            host_path: cache.host.clone(),
            guest_path: cache.container.to_string_lossy().into_owned(),
            read_only: cache.read_only,
        });
    }

    Ok(QemuMountPlan {
        mounts,
        git_overlay,
    })
}

pub(crate) fn build_virtiofsd_args(
    socket_path: &Path,
    shared_dir: &Path,
    read_only: bool,
) -> Vec<String> {
    let mut args = vec![
        "--socket-path".to_string(),
        socket_path.to_string_lossy().into_owned(),
        "--shared-dir".to_string(),
        shared_dir.to_string_lossy().into_owned(),
        "--sandbox".to_string(),
        "namespace".to_string(),
        "--seccomp".to_string(),
        "kill".to_string(),
    ];
    if read_only {
        args.push("--readonly".to_string());
    }
    args
}

/// Build the guest command used after boot to verify that `/work/.git` is
/// mounted read-only over `/work` before accepting unprivileged commands.
pub(crate) fn git_overlay_probe_argv(guest_os: QemuGuestOs) -> Vec<String> {
    let script = match guest_os {
        QemuGuestOs::Linux => {
            "seen_work=0; while IFS=' ' read -r _ _ _ _ mp opts _; do if [ \"$mp\" = \"/work\" ]; then seen_work=1; elif [ \"$mp\" = \"/work/.git\" ] && [ \"$seen_work\" = 1 ]; then case \",$opts,\" in *,ro,*) exit 0 ;; esac; fi; done < /proc/self/mountinfo; exit 1"
        }
        QemuGuestOs::FreeBsd => {
            "mount | grep -q ' on /work (' && mount | grep -q ' on /work/\\.git (.*read-only'"
        }
    };
    vec!["sh".to_string(), "-c".to_string(), script.to_string()]
}

pub(crate) fn render_cloud_init_meta_data(instance_id: &str, hostname: &str) -> String {
    format!("instance-id: {instance_id}\nlocal-hostname: {hostname}\n")
}

fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub(crate) struct CloudInitSshKeys<'a> {
    pub client_pubkey: &'a str,
    pub root_pubkey: &'a str,
    pub host_privkey_pem: &'a str,
    pub host_pubkey: &'a str,
}

pub(crate) struct CloudInitSpec<'a> {
    pub guest_os: QemuGuestOs,
    pub share_backend: QemuShareBackend,
    pub ssh_user: &'a str,
    pub keys: &'a CloudInitSshKeys<'a>,
    pub mounts: &'a [QemuHostMount],
    pub git_overlay: Option<QemuGitOverlay>,
}

const ROOT_SSHD_DROPIN_PATH: &str = "/etc/ssh/sshd_config.d/00-devacp-root.conf";

pub(crate) fn render_cloud_init_user_data(spec: &CloudInitSpec<'_>) -> String {
    match spec.guest_os {
        QemuGuestOs::Linux => render_linux_cloud_init_user_data(spec),
        QemuGuestOs::FreeBsd => render_freebsd_nuageinit_user_data(spec),
    }
}

fn render_linux_cloud_init_user_data(spec: &CloudInitSpec<'_>) -> String {
    let mut out = String::from(
        "#cloud-config\ndisable_root: false\nssh_pwauth: false\ngrowpart:\n  mode: auto\n  devices: ['/']\n  ignore_growroot_disabled: false\nresize_rootfs: true\nusers:\n",
    );
    out.push_str("  - name: 'root'\n");
    out.push_str("    ssh_authorized_keys:\n");
    let _ = writeln!(out, "      - {}", yaml_quote(spec.keys.root_pubkey.trim()));

    let _ = writeln!(out, "  - name: {}", yaml_quote(spec.ssh_user));
    out.push_str("    sudo: false\n");
    out.push_str("    ssh_authorized_keys:\n");
    let _ = writeln!(
        out,
        "      - {}",
        yaml_quote(spec.keys.client_pubkey.trim())
    );

    out.push_str("ssh_keys:\n");
    out.push_str("  ed25519_private: |\n");
    for line in spec.keys.host_privkey_pem.lines() {
        let _ = writeln!(out, "    {line}");
    }
    let _ = writeln!(
        out,
        "  ed25519_public: {}",
        yaml_quote(spec.keys.host_pubkey.trim())
    );

    out.push_str("write_files:\n");
    let _ = writeln!(out, "  - path: {}", yaml_quote(ROOT_SSHD_DROPIN_PATH));
    out.push_str("    permissions: '0644'\n");
    out.push_str("    content: |\n");
    out.push_str("      PermitRootLogin prohibit-password\n");

    out.push_str("runcmd:\n");
    out.push_str("  - [ sh, -c, 'systemctl reload ssh 2>/dev/null || systemctl reload sshd 2>/dev/null || service ssh reload 2>/dev/null || service sshd reload 2>/dev/null || true' ]\n");
    match spec.git_overlay {
        Some(QemuGitOverlay::RoFile) => {
            out.push_str("  - [ sh, -c, 'mount --bind /work/.git /work/.git && mount -o remount,bind,ro /work/.git' ]\n");
        }
        Some(QemuGitOverlay::MaskFile) => {
            out.push_str("  - [ sh, -c, 'mount --bind /dev/null /work/.git && mount -o remount,bind,ro /work/.git' ]\n");
        }
        Some(QemuGitOverlay::RoShare | QemuGitOverlay::MaskDir) | None => {}
    }

    if !spec.mounts.is_empty() || spec.git_overlay == Some(QemuGitOverlay::MaskDir) {
        let mkdir_mounts: Vec<&QemuHostMount> = spec
            .mounts
            .iter()
            .filter(|m| m.guest_path != GUEST_WORK_GIT)
            .collect();
        if !mkdir_mounts.is_empty() {
            out.push_str("bootcmd:\n");
            for m in mkdir_mounts {
                let _ = writeln!(out, "  - [ mkdir, -p, {} ]", yaml_quote(&m.guest_path));
            }
        }
        out.push_str("mounts:\n");
        for m in spec.mounts {
            let is_git_overlay = m.guest_path == GUEST_WORK_GIT;
            let (fstype, opts) = match (spec.share_backend, m.read_only, is_git_overlay) {
                (QemuShareBackend::VirtioFs, true, true) => ("virtiofs", "ro"),
                (QemuShareBackend::VirtioFs, true, false) => ("virtiofs", "ro,nofail"),
                (QemuShareBackend::VirtioFs, false, _) => ("virtiofs", "rw,nofail"),
                (QemuShareBackend::Plan9, true, true) => ("9p", "trans=virtio,version=9p2000.L,ro"),
                (QemuShareBackend::Plan9, true, false) => {
                    ("9p", "trans=virtio,version=9p2000.L,ro,nofail")
                }
                (QemuShareBackend::Plan9, false, _) => {
                    ("9p", "trans=virtio,version=9p2000.L,rw,nofail")
                }
            };
            let _ = writeln!(
                out,
                "  - [ {}, {}, {}, {}, '0', '0' ]",
                yaml_quote(&m.tag),
                yaml_quote(&m.guest_path),
                yaml_quote(fstype),
                yaml_quote(opts)
            );
        }
        if spec.git_overlay == Some(QemuGitOverlay::MaskDir) {
            out.push_str(
                "  - [ 'tmpfs', '/work/.git', 'tmpfs', 'ro,noexec,nosuid,size=1m,mode=0555', '0', '0' ]\n",
            );
        }
    }
    out
}

fn render_freebsd_nuageinit_user_data(spec: &CloudInitSpec<'_>) -> String {
    let mut out = String::from(
        "#cloud-config\ndisable_root: false\nssh_pwauth: false\nnetwork:\n  version: 2\n  ethernets:\n    vtnet0:\n      dhcp4: true\nusers:\n",
    );
    out.push_str("  - name: 'root'\n");
    out.push_str("    ssh_authorized_keys:\n");
    let _ = writeln!(out, "      - {}", yaml_quote(spec.keys.root_pubkey.trim()));

    let _ = writeln!(out, "  - name: {}", yaml_quote(spec.ssh_user));
    out.push_str("    shell: '/bin/sh'\n");
    out.push_str("    ssh_authorized_keys:\n");
    let _ = writeln!(
        out,
        "      - {}",
        yaml_quote(spec.keys.client_pubkey.trim())
    );

    out.push_str("ssh_keys:\n");
    out.push_str("  ed25519_private: |\n");
    for line in spec.keys.host_privkey_pem.lines() {
        let _ = writeln!(out, "    {line}");
    }
    let _ = writeln!(
        out,
        "  ed25519_public: {}",
        yaml_quote(spec.keys.host_pubkey.trim())
    );

    if !spec.mounts.is_empty() || spec.git_overlay == Some(QemuGitOverlay::MaskDir) {
        out.push_str("bootcmd:\n");
        out.push_str("  - 'kldload virtio_p9fs || true'\n");
        if spec.git_overlay == Some(QemuGitOverlay::MaskDir) {
            out.push_str("  - 'kldload tmpfs || true'\n");
        }
        for m in spec.mounts {
            if m.guest_path == GUEST_WORK_GIT {
                continue;
            }
            let cmd = format!("mkdir -p {}", posix_shell_quote(&m.guest_path));
            let _ = writeln!(out, "  - {}", yaml_quote(&cmd));
        }
        for m in spec.mounts {
            let mode = if m.read_only { "ro" } else { "rw" };
            let cmd = format!(
                "mount -t p9fs -o {mode} {} {}",
                posix_shell_quote(&m.tag),
                posix_shell_quote(&m.guest_path)
            );
            let _ = writeln!(out, "  - {}", yaml_quote(&cmd));
        }
        if spec.git_overlay == Some(QemuGitOverlay::MaskDir) {
            out.push_str(
                "  - 'mount -t tmpfs -o ro,noexec,nosuid,size=1m,mode=0555 tmpfs ''/work/.git'''\n",
            );
        }
    }

    out.push_str("runcmd:\n");
    let _ = writeln!(
        out,
        "  - {}",
        yaml_quote(
            "grep -q '^PermitRootLogin prohibit-password' /etc/ssh/sshd_config || printf '\\nPermitRootLogin prohibit-password\\n' >> /etc/ssh/sshd_config; service sshd reload || service sshd onestart || true"
        )
    );
    out
}

pub(crate) fn base_image_cache_path(cfg: &SandboxConfig) -> Result<PathBuf> {
    if let Some(img) = cfg.image.as_deref() {
        return Ok(expand_tilde_path(Path::new(img)));
    }
    let url = cfg
        .image_url
        .as_deref()
        .ok_or_else(|| anyhow!("QEMU environment requires 'image' or 'image_url'"))?;
    let key = cfg
        .image_sha256
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| sha256_hex(url.as_bytes()));
    let dir = xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "images"])
        .unwrap_or_else(|| std::env::temp_dir().join("devacp-images"));
    let short_key = key.get(..16).unwrap_or(&key);
    Ok(dir.join(format!("qemu-{short_key}.qcow2")))
}

pub(crate) fn prepared_qcow2_path(
    base_fingerprint: &str,
    shell: &SandboxShell,
    steps: &[PrepareStep],
) -> PathBuf {
    let key = prepared_cache_key(base_fingerprint, shell, steps);
    let dir = xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "qemu"])
        .unwrap_or_else(|| std::env::temp_dir().join("devacp-qemu"));
    dir.join(format!("prepared-{key}.qcow2"))
}

pub(crate) fn qemu_runs_dir() -> PathBuf {
    xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "qemu", "runs"])
        .unwrap_or_else(|| std::env::temp_dir().join("devacp-qemu-runs"))
}

pub(crate) fn ephemeral_disk_path(env_name: &str, run_id: Uuid) -> PathBuf {
    let safe_name: String = env_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe_name.trim_matches('.');
    let prefix = if trimmed.is_empty() { "vm" } else { trimmed };
    qemu_runs_dir().join(format!("{prefix}-{run_id}.qcow2"))
}

pub(crate) enum QemuShareDevices<'a> {
    None,
    VirtioFs(&'a [(&'a str, &'a Path)]),
    Plan9(&'a [QemuHostMount]),
}

fn escape_qemu_opt_value(s: &str) -> String {
    s.replace(',', ",,")
}

pub(crate) struct QemuLaunchSpec<'a> {
    pub arch: QemuArch,
    pub firmware: Option<&'a QemuFirmwareArg>,
    pub disk_path: &'a Path,
    pub seed_iso_path: &'a Path,
    pub console_log_path: &'a Path,
    pub ssh_port: u16,
    pub memory_mb: u32,
    pub cpus: u32,
    pub accel: QemuAccel,
    pub restrict_net: bool,
    pub share_devices: QemuShareDevices<'a>,
}

pub(crate) fn build_qemu_args(spec: &QemuLaunchSpec<'_>) -> Vec<String> {
    let machine = match (spec.arch, spec.accel) {
        (QemuArch::Arm64, QemuAccel::Hvf) => "virt,accel=hvf,highmem=on".to_string(),
        _ => format!("{},accel={}", spec.arch.machine_base(), spec.accel.as_str()),
    };
    let cpu = match spec.accel {
        QemuAccel::Kvm | QemuAccel::Hvf => "host",
        QemuAccel::Tcg => "max",
    };
    let restrict = if spec.restrict_net { "on" } else { "off" };

    let mut args = vec![
        "-machine".to_string(),
        machine,
        "-cpu".to_string(),
        cpu.to_string(),
        "-m".to_string(),
        spec.memory_mb.to_string(),
        "-smp".to_string(),
        spec.cpus.to_string(),
    ];
    match spec.firmware {
        Some(QemuFirmwareArg::Bios(path)) => {
            args.push("-bios".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        Some(QemuFirmwareArg::Kernel(path)) => {
            args.push("-kernel".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        None => {}
    }
    args.extend([
        "-nographic".to_string(),
        "-display".to_string(),
        "none".to_string(),
        "-monitor".to_string(),
        "none".to_string(),
        "-serial".to_string(),
        format!("file:{}", spec.console_log_path.display()),
        "-drive".to_string(),
        format!(
            "file={},format=qcow2,if=virtio",
            escape_qemu_opt_value(&spec.disk_path.to_string_lossy())
        ),
        "-drive".to_string(),
        format!(
            "file={},media=cdrom,readonly=on,if=virtio",
            escape_qemu_opt_value(&spec.seed_iso_path.to_string_lossy())
        ),
        "-netdev".to_string(),
        format!(
            "user,id=net0,restrict={restrict},hostfwd=tcp:127.0.0.1:{}-:22",
            spec.ssh_port
        ),
        "-device".to_string(),
        "virtio-net-pci,netdev=net0".to_string(),
    ]);

    match spec.share_devices {
        QemuShareDevices::None => {}
        QemuShareDevices::VirtioFs(sockets) if !sockets.is_empty() => {
            args.push("-object".to_string());
            args.push(format!(
                "memory-backend-memfd,id=mem,size={}M,share=on",
                spec.memory_mb
            ));
            args.push("-numa".to_string());
            args.push("node,memdev=mem".to_string());
            for (idx, (tag, sock_path)) in sockets.iter().enumerate() {
                let id = format!("vfs{idx}");
                args.push("-chardev".to_string());
                args.push(format!(
                    "socket,id={id},path={}",
                    escape_qemu_opt_value(&sock_path.to_string_lossy())
                ));
                args.push("-device".to_string());
                args.push(format!("vhost-user-fs-pci,chardev={id},tag={tag}"));
            }
        }
        QemuShareDevices::VirtioFs(_) => {}
        QemuShareDevices::Plan9(mounts) => {
            for (idx, m) in mounts.iter().enumerate() {
                let id = format!("fs{idx}");
                let escaped_path = escape_qemu_opt_value(&m.host_path.to_string_lossy());
                let ro_suffix = if m.read_only { ",readonly=on" } else { "" };
                args.push("-fsdev".to_string());
                args.push(format!(
                    "local,id={id},path={escaped_path},security_model=none{ro_suffix}"
                ));
                args.push("-device".to_string());
                args.push(format!("virtio-9p-pci,fsdev={id},mount_tag={}", m.tag));
            }
        }
    }

    args
}

pub(crate) struct QemuSshEndpoint<'a> {
    pub port: u16,
    pub ssh_user: &'a str,
    pub identity_path: &'a Path,
    pub known_hosts_path: &'a Path,
}

pub(crate) fn build_qemu_ssh_args(
    endpoint: &QemuSshEndpoint<'_>,
    env: &HashMap<String, String>,
    workdir: Option<&str>,
    rel_cwd: Option<&Path>,
    argv: &[String],
) -> Vec<String> {
    let script = build_remote_exec_script(env, workdir, rel_cwd, argv);
    vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=yes".to_string(),
        "-o".to_string(),
        format!("UserKnownHostsFile={}", endpoint.known_hosts_path.display()),
        "-o".to_string(),
        "IdentitiesOnly=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=5".to_string(),
        "-p".to_string(),
        endpoint.port.to_string(),
        "-i".to_string(),
        endpoint.identity_path.to_string_lossy().into_owned(),
        "-l".to_string(),
        endpoint.ssh_user.to_string(),
        "--".to_string(),
        "127.0.0.1".to_string(),
        script,
    ]
}

pub(crate) fn base_image_fingerprint(path: &Path, cfg: &SandboxConfig) -> Result<String> {
    if let Some(sha) = cfg.image_sha256.as_deref() {
        return Ok(sha.to_ascii_lowercase());
    }
    let meta = std::fs::metadata(path)
        .with_context(|| format!("Failed to stat QEMU base image '{}'", path.display()))?;
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    Ok(sha256_hex(
        format!("{}:{}:{secs}:{nanos}", canon.display(), meta.len()).as_bytes(),
    ))
}

/// Compression formats supported when unpacking downloaded or local QEMU base images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageCompression {
    None,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
    Lz4,
}

impl ImageCompression {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gzip => "gzip",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
            Self::Bzip2 => "bzip2",
            Self::Lz4 => "lz4",
        }
    }
}

pub(crate) fn detect_compression_from_magic(header: &[u8]) -> ImageCompression {
    if header.starts_with(&[0x1f, 0x8b]) {
        ImageCompression::Gzip
    } else if header.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        ImageCompression::Xz
    } else if header.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        ImageCompression::Zstd
    } else if header.starts_with(b"BZh") {
        ImageCompression::Bzip2
    } else if header.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        ImageCompression::Lz4
    } else {
        ImageCompression::None
    }
}

fn detect_compression_from_file(path: &Path) -> Result<ImageCompression> {
    let mut file = std::fs::File::open(path).with_context(|| {
        format!(
            "Failed to open QEMU image '{}' to inspect compression",
            path.display()
        )
    })?;
    let mut header = [0u8; 8];
    let n = file
        .read(&mut header)
        .with_context(|| format!("Failed to read header of QEMU image '{}'", path.display()))?;
    Ok(detect_compression_from_magic(
        header.get(..n).unwrap_or(&header),
    ))
}

pub(crate) fn build_decompress_command(
    kind: ImageCompression,
    src: &Path,
) -> Option<(&'static str, Vec<String>)> {
    let bin = match kind {
        ImageCompression::None => return None,
        ImageCompression::Gzip => "gzip",
        ImageCompression::Xz => "xz",
        ImageCompression::Zstd => "zstd",
        ImageCompression::Bzip2 => "bzip2",
        ImageCompression::Lz4 => "lz4",
    };
    Some((
        bin,
        vec![
            "-d".to_string(),
            "-c".to_string(),
            "--".to_string(),
            src.to_string_lossy().into_owned(),
        ],
    ))
}

pub(crate) async fn decompress_image_file(
    kind: ImageCompression,
    src: &Path,
    dest: &Path,
    timeout: Duration,
) -> Result<()> {
    let Some((bin, args)) = build_decompress_command(kind, src) else {
        return Err(anyhow!(
            "Cannot decompress uncompressed image '{}'",
            src.display()
        ));
    };
    let out_file = std::fs::File::create(dest)
        .with_context(|| format!("Failed to create unpacked QEMU image '{}'", dest.display()))?;
    let mut cmd = Command::new(bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn '{bin}' to decompress {} QEMU image '{}' (install '{bin}')",
            kind.as_str(),
            src.display()
        )
    })?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("'{bin}' stderr pipe unavailable"))?;
    let stderr_task =
        tokio::spawn(async move { read_bounded_stream_to_log(&mut stderr, 16 * 1024, None).await });

    let exit_code = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(res) => res
            .context("Failed waiting for QEMU image decompression")?
            .code(),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(anyhow!(
                "Timed out after {}s decompressing {} QEMU image '{}' with '{bin}'",
                timeout.as_secs(),
                kind.as_str(),
                src.display()
            ));
        }
    };
    let err_bytes = match tokio::time::timeout(Duration::from_millis(500), stderr_task).await {
        Ok(Ok(Ok((bytes, _)))) => bytes,
        _ => Vec::new(),
    };
    if exit_code != Some(0) {
        let stderr_text = String::from_utf8_lossy(&err_bytes);
        return Err(anyhow!(
            "Failed to decompress {} QEMU image '{}' with '{bin}' (code {exit_code:?}): {}",
            kind.as_str(),
            src.display(),
            stderr_text.trim()
        ));
    }
    Ok(())
}

fn sha256_sidecar_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".sha256");
    dest.with_file_name(name)
}

fn write_sha256_sidecar(dest: &Path, source_sha: &str, unpacked_sha: &str) -> Result<()> {
    let sidecar = sha256_sidecar_path(dest);
    let content = format!(
        "source={}\nunpacked={}\n",
        source_sha.to_ascii_lowercase(),
        unpacked_sha.to_ascii_lowercase()
    );
    std::fs::write(&sidecar, content).with_context(|| {
        format!(
            "Failed to write QEMU image checksum sidecar '{}'",
            sidecar.display()
        )
    })
}

fn read_sha256_sidecar(dest: &Path) -> Option<(String, String)> {
    let content = std::fs::read_to_string(sha256_sidecar_path(dest)).ok()?;
    let mut source = None;
    let mut unpacked = None;
    for line in content.lines() {
        if let Some(val) = line.strip_prefix("source=") {
            source = Some(val.trim().to_ascii_lowercase());
        } else if let Some(val) = line.strip_prefix("unpacked=") {
            unpacked = Some(val.trim().to_ascii_lowercase());
        }
    }
    Some((source?, unpacked?))
}

async fn sha256_file_hex_async(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || sha256_file_hex(&path))
        .await
        .context("SHA-256 hashing task panicked")?
}

async fn verify_cached_image_sha256_async(dest: PathBuf, expected: String) -> Result<()> {
    tokio::task::spawn_blocking(move || verify_cached_image_sha256(&dest, &expected))
        .await
        .context("SHA-256 verification task panicked")?
}

fn verify_cached_image_sha256(dest: &Path, expected: &str) -> Result<()> {
    if let Some((source_sha, unpacked_sha)) = read_sha256_sidecar(dest) {
        if !source_sha.eq_ignore_ascii_case(expected) {
            return Err(anyhow!(
                "SHA-256 mismatch for cached QEMU image source '{}': expected {expected}, got {source_sha}",
                dest.display()
            ));
        }
        let actual_unpacked = sha256_file_hex(dest)?;
        if !actual_unpacked.eq_ignore_ascii_case(&unpacked_sha) {
            return Err(anyhow!(
                "SHA-256 mismatch for unpacked QEMU image '{}': expected {unpacked_sha}, got {actual_unpacked}",
                dest.display()
            ));
        }
        return Ok(());
    }
    let actual = sha256_file_hex(dest)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(anyhow!(
            "SHA-256 mismatch for local QEMU image '{}': expected {expected}, got {actual}",
            dest.display()
        ));
    }
    Ok(())
}

fn images_cache_dir() -> PathBuf {
    xdg_path("XDG_CACHE_HOME", &[".cache"], &["devacp", "images"])
        .unwrap_or_else(|| std::env::temp_dir().join("devacp-images"))
}

fn unpacked_local_image_cache_path(local_path: &Path, cfg: &SandboxConfig) -> Result<PathBuf> {
    let fp = base_image_fingerprint(local_path, cfg)?;
    let short_fp = fp.get(..16).unwrap_or(&fp);
    Ok(images_cache_dir().join(format!("unpacked-{short_fp}.qcow2")))
}

pub(crate) async fn ensure_base_image(cfg: &SandboxConfig) -> Result<PathBuf> {
    let dest = base_image_cache_path(cfg)?;
    let is_local_override = cfg.image.is_some();
    let timeout = cfg.bounded_infra_timeout(300, 3600, 1800);
    if !dest.is_file() {
        let Some(url) = cfg.image_url.as_deref() else {
            return Err(anyhow!(
                "QEMU base image '{}' does not exist",
                dest.display()
            ));
        };
        if !cfg.auto_pull {
            return Err(anyhow!(
                "QEMU base image '{}' is missing locally and auto_pull = false; download '{url}' manually first",
                dest.display()
            ));
        }

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "Failed to create QEMU image cache directory '{}'",
                    parent.display()
                )
            })?;
        }

        let tmp = dest.with_file_name(format!(".download-{}.part", Uuid::new_v4()));
        let mut guard = TempPathGuard::new(tmp.clone());
        let timeout_sec = timeout.as_secs();
        let mut cmd = Command::new("curl");
        cmd.args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--output",
            &tmp.to_string_lossy(),
            "--",
            url,
        ]);
        let out = run_command_bounded(&mut cmd, timeout, 64 * 1024)
            .await
            .context("Failed to spawn curl to download QEMU image")?;
        if out.timed_out {
            return Err(anyhow!(
                "Timed out after {timeout_sec}s downloading QEMU image from '{url}'"
            ));
        }
        if out.exit_code != Some(0) {
            return Err(anyhow!(
                "Failed to download QEMU image from '{url}' (code {:?}): {}",
                out.exit_code,
                out.stderr.trim()
            ));
        }

        if let Some(expected) = cfg.image_sha256.as_deref() {
            let actual = sha256_file_hex_async(tmp.clone()).await?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(anyhow!(
                    "SHA-256 mismatch for downloaded QEMU image '{url}': expected {expected}, got {actual}"
                ));
            }
        }

        let compression = detect_compression_from_file(&tmp)?;
        if compression == ImageCompression::None {
            std::fs::rename(&tmp, &dest).with_context(|| {
                format!(
                    "Failed to move downloaded QEMU image into '{}'",
                    dest.display()
                )
            })?;
            guard.disarm();
            return Ok(dest);
        }

        if is_local_override {
            // Keep the compressed file at the user-configured path and unpack into cache.
            std::fs::rename(&tmp, &dest).with_context(|| {
                format!(
                    "Failed to move downloaded QEMU image into '{}'",
                    dest.display()
                )
            })?;
            guard.disarm();
        } else {
            let tmp_unpacked = dest.with_file_name(format!(".unpack-{}.qcow2", Uuid::new_v4()));
            let mut unpack_guard = TempPathGuard::new(tmp_unpacked.clone());
            decompress_image_file(compression, &tmp, &tmp_unpacked, timeout).await?;
            if let Some(expected) = cfg.image_sha256.as_deref() {
                let unpacked_sha = sha256_file_hex_async(tmp_unpacked.clone()).await?;
                write_sha256_sidecar(&dest, expected, &unpacked_sha)?;
            }
            std::fs::rename(&tmp_unpacked, &dest).with_context(|| {
                format!(
                    "Failed to move unpacked QEMU image into '{}'",
                    dest.display()
                )
            })?;
            unpack_guard.disarm();
            return Ok(dest);
        }
    } else if let Some(expected) = cfg.image_sha256.as_deref() {
        verify_cached_image_sha256_async(dest.clone(), expected.to_string()).await?;
    }

    if is_local_override {
        let compression = detect_compression_from_file(&dest)?;
        if compression != ImageCompression::None {
            let unpacked_dest = unpacked_local_image_cache_path(&dest, cfg)?;
            if !unpacked_dest.is_file() {
                if let Some(parent) = unpacked_dest.parent() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!(
                            "Failed to create QEMU image cache directory '{}'",
                            parent.display()
                        )
                    })?;
                }
                let tmp_unpacked =
                    unpacked_dest.with_file_name(format!(".unpack-{}.qcow2", Uuid::new_v4()));
                let mut unpack_guard = TempPathGuard::new(tmp_unpacked.clone());
                decompress_image_file(compression, &dest, &tmp_unpacked, timeout).await?;
                std::fs::rename(&tmp_unpacked, &unpacked_dest).with_context(|| {
                    format!(
                        "Failed to move unpacked QEMU image into '{}'",
                        unpacked_dest.display()
                    )
                })?;
                unpack_guard.disarm();
            }
            return Ok(unpacked_dest);
        }
    }
    Ok(dest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QemuImgInfo {
    pub virtual_size: u64,
    pub format: String,
}

pub(crate) fn parse_qemu_img_info(json: &str) -> Result<QemuImgInfo> {
    let val: serde_json::Value =
        serde_json::from_str(json).context("Failed to parse JSON output from qemu-img info")?;
    let virtual_size = val
        .get("virtual-size")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| anyhow!("Missing 'virtual-size' in qemu-img info output"))?;
    let format = match val.get("format").and_then(serde_json::Value::as_str) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(anyhow!("Invalid 'format' in qemu-img info output: {raw:?}"));
            }
            trimmed.to_string()
        }
        None => "qcow2".to_string(),
    };
    Ok(QemuImgInfo {
        virtual_size,
        format,
    })
}

pub(crate) fn build_qcow2_overlay_args(
    backing: &Path,
    overlay: &Path,
    backing_virtual_bytes: u64,
    backing_format: &str,
    min_size_gb: u32,
) -> Vec<String> {
    let mut args = vec![
        "create".to_string(),
        "-f".to_string(),
        "qcow2".to_string(),
        "-b".to_string(),
        backing.to_string_lossy().into_owned(),
        "-F".to_string(),
        backing_format.to_string(),
        overlay.to_string_lossy().into_owned(),
    ];
    let target_bytes = u64::from(min_size_gb).saturating_mul(1024 * 1024 * 1024);
    if target_bytes > backing_virtual_bytes {
        args.push(format!("{min_size_gb}G"));
    }
    args
}

async fn query_image_info(image: &Path) -> Result<QemuImgInfo> {
    let mut cmd = Command::new("qemu-img");
    cmd.args(["info", "--output=json", "--", &image.to_string_lossy()]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(15), 64 * 1024)
        .await
        .context("Failed to spawn qemu-img info")?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to inspect QEMU base image '{}' with qemu-img (code {:?}): {}",
            image.display(),
            out.exit_code,
            out.stderr.trim()
        ));
    }
    parse_qemu_img_info(&out.stdout)
}

async fn create_qcow2_overlay(backing: &Path, overlay: &Path, min_size_gb: u32) -> Result<()> {
    let backing_abs = std::fs::canonicalize(backing).unwrap_or_else(|_| backing.to_path_buf());
    let backing_info = query_image_info(&backing_abs).await?;
    let args = build_qcow2_overlay_args(
        &backing_abs,
        overlay,
        backing_info.virtual_size,
        &backing_info.format,
        min_size_gb,
    );
    let mut cmd = Command::new("qemu-img");
    cmd.args(&args);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(30), 16 * 1024)
        .await
        .context("Failed to spawn qemu-img")?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "Failed to create qcow2 overlay '{}' (code {:?}): {}",
            overlay.display(),
            out.exit_code,
            out.stderr.trim()
        ));
    }
    Ok(())
}

async fn generate_ssh_keypair(path: &Path, comment: &str) -> Result<(String, String)> {
    let mut cmd = Command::new("ssh-keygen");
    cmd.args([
        "-q",
        "-t",
        "ed25519",
        "-N",
        "",
        "-C",
        comment,
        "-f",
        &path.to_string_lossy(),
    ]);
    let out = run_command_bounded(&mut cmd, Duration::from_secs(15), 16 * 1024)
        .await
        .context("Failed to spawn ssh-keygen")?;
    if out.timed_out || out.exit_code != Some(0) {
        return Err(anyhow!(
            "ssh-keygen failed (code {:?}): {}",
            out.exit_code,
            out.stderr.trim()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    let priv_key = std::fs::read_to_string(path)?;
    let pub_key = std::fs::read_to_string(format!("{}.pub", path.display()))?;
    Ok((priv_key, pub_key))
}

fn allocate_loopback_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .context("Failed to bind ephemeral loopback port for QEMU SSH")?;
    Ok(listener.local_addr()?.port())
}

async fn verify_virtiofsd_readonly(bin: &Path) -> Result<()> {
    let mut cmd = Command::new(bin);
    cmd.arg("--help");
    let out = run_command_bounded(&mut cmd, Duration::from_secs(5), 64 * 1024)
        .await
        .with_context(|| {
            format!(
                "Failed to invoke virtiofsd '{}' (install virtiofsd or set virtiofsd_bin in the sandbox preset)",
                bin.display()
            )
        })?;
    if out.stdout.contains("--readonly") || out.stderr.contains("--readonly") {
        Ok(())
    } else {
        Err(anyhow!(
            "virtiofsd '{}' does not support '--readonly', required for safe read-only mounts",
            bin.display()
        ))
    }
}

fn check_accel_available(accel: QemuAccel) -> Result<()> {
    match accel {
        QemuAccel::Kvm => {
            let kvm = Path::new("/dev/kvm");
            if !kvm.exists() {
                return Err(anyhow!(
                    "/dev/kvm is missing; configure 'accel = \"tcg\"' to run without hardware virtualization"
                ));
            }
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(kvm)
                .context("Cannot open /dev/kvm for read/write (check kvm group permissions or set accel = \"tcg\")")?;
        }
        QemuAccel::Hvf => {
            if host_os() != "darwin" {
                return Err(anyhow!("accel = \"hvf\" is only supported on macOS"));
            }
        }
        QemuAccel::Tcg => {}
    }
    Ok(())
}

fn read_console_tail(path: &Path, max_bytes: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    let start = len.saturating_sub(max_bytes as u64);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::with_capacity((len - start).min(max_bytes as u64) as usize);
    if file.take(max_bytes as u64).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn prepare_qemu_logs(env_name: &str) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let state_dir = inspect::ensure_sandbox_state_dir(env_name)?;
    let console_log_path = inspect::sandbox_console_log(&state_dir);
    inspect::reset_log_file(&console_log_path)?;
    let stderr_log_path = inspect::sandbox_qemu_stderr_log(&state_dir);
    inspect::reset_log_file(&stderr_log_path)?;
    Ok((state_dir, console_log_path, stderr_log_path))
}

async fn race_qemu_exit<T, F>(
    exit_rx: &mut Option<tokio::sync::watch::Receiver<Option<crate::lifecycle::ProcessExit>>>,
    fut: F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::select! {
        biased;
        _ = async {
            if let Some(rx) = exit_rx.as_mut() {
                let _ = rx.wait_for(Option::is_some).await;
            }
        }, if exit_rx.is_some() => None,
        out = fut => Some(out),
    }
}

/// Live QEMU VM instance with attached `virtiofsd` daemons, ephemeral SSH
/// credentials, temporary `run_dir`, and process-exit watcher.
pub(crate) struct QemuInstance {
    run_dir: PathBuf,
    ephemeral_disk_path: Option<PathBuf>,
    state_dir: PathBuf,
    ssh_port: u16,
    ssh_user: String,
    identity_path: PathBuf,
    root_identity_path: PathBuf,
    known_hosts_path: PathBuf,
    console_log_path: PathBuf,
    process: Option<ProcessWatcher>,
    virtiofsd_children: Vec<tokio::process::Child>,
    runtime_guard: Option<RuntimeInfoGuard>,
    /// Observer subscribed to `process` exit notifications (updates TUI state
    /// and notifies proactive-restart supervisors); aborted on shutdown.
    state_task: Option<tokio::task::JoinHandle<()>>,
}

impl QemuInstance {
    fn register_runtime(
        &mut self,
        env_name: &str,
        phase: &str,
        repo_root: &Path,
        workdir: Option<&str>,
    ) {
        let pid = self
            .process
            .as_ref()
            .and_then(ProcessWatcher::pid)
            .unwrap_or_else(std::process::id);
        let info = SandboxRuntimeInfo {
            name: env_name.to_string(),
            pid,
            phase: phase.to_string(),
            repo_root: repo_root.to_path_buf(),
            state_dir: self.state_dir.clone(),
            endpoint: SandboxEndpoint::Qemu {
                ssh_port: self.ssh_port,
                ssh_user: self.ssh_user.clone(),
                identity_path: self.identity_path.clone(),
                root_identity_path: Some(self.root_identity_path.clone()),
                known_hosts_path: self.known_hosts_path.clone(),
                workdir: workdir.map(str::to_string),
            },
        };
        match RuntimeInfoGuard::register(&info) {
            Ok(guard) => self.runtime_guard = Some(guard),
            Err(err) => {
                tracing::warn!("Failed to publish runtime metadata for '{env_name}': {err:#}");
            }
        }
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.process.as_ref().is_some_and(ProcessWatcher::is_alive)
    }

    /// Subscribe a lightweight observer task to the QEMU [`ProcessWatcher`].
    /// On unexpected exit (`Exited` or `WaitError`, never `KilledByCaller`),
    /// flips `live_state` to `Idle` and notifies `on_unexpected_exit` if set.
    pub(crate) fn attach_exit_observer(
        &mut self,
        live_state: AtomicSandboxState,
        on_unexpected_exit: Option<mpsc::Sender<()>>,
    ) {
        if let Some(prev) = self.state_task.take() {
            prev.abort();
        }
        let Some(process) = self.process.as_ref() else {
            return;
        };
        let mut rx = process.subscribe();
        self.state_task = Some(tokio::spawn(async move {
            let Ok(guard) = rx.wait_for(Option::is_some).await else {
                return;
            };
            if matches!(
                *guard,
                Some(ProcessExit::Exited(_) | ProcessExit::WaitError(_))
            ) {
                live_state.store(SandboxLiveState::Idle);
                if let Some(tx) = on_unexpected_exit {
                    let _ = tx.try_send(());
                }
            }
        }));
    }

    pub(crate) async fn start_session(
        env_name: &str,
        cfg: &SandboxConfig,
        repo: &RepoContext,
        refs: &RefRepoRegistry,
        skills_dir: Option<&Path>,
    ) -> Result<Self> {
        let base_image = ensure_base_image(cfg).await?;
        let backing_disk = if !cfg.sandbox_prepare.is_empty() && cfg.commit_changes {
            ensure_prepared_qcow2(env_name, cfg, &repo.root, &base_image).await?
        } else {
            base_image
        };

        let mount_plan = collect_qemu_mounts(cfg, repo, refs, skills_dir)?;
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

        let restrict_net = cfg.network.as_deref().unwrap_or("none") == "none";
        Self::boot_vm(
            env_name,
            cfg,
            &repo.root,
            &backing_disk,
            &mount_plan,
            restrict_net,
        )
        .await
    }

    fn endpoint_for(&self, run_as: SandboxExecUser) -> QemuSshEndpoint<'_> {
        match run_as {
            SandboxExecUser::User => QemuSshEndpoint {
                port: self.ssh_port,
                ssh_user: &self.ssh_user,
                identity_path: &self.identity_path,
                known_hosts_path: &self.known_hosts_path,
            },
            SandboxExecUser::Root => QemuSshEndpoint {
                port: self.ssh_port,
                ssh_user: "root",
                identity_path: &self.root_identity_path,
                known_hosts_path: &self.known_hosts_path,
            },
        }
    }

    async fn boot_vm(
        env_name: &str,
        cfg: &SandboxConfig,
        repo_root: &Path,
        backing_disk: &Path,
        mount_plan: &QemuMountPlan,
        restrict_net: bool,
    ) -> Result<Self> {
        let mounts = &mount_plan.mounts;
        let arch = QemuArch::from_config(cfg)?;
        let guest_os = QemuGuestOs::from_config(cfg)?;
        let share_backend = guest_os.effective_share_backend(cfg.share_backend)?;
        let accel = arch.effective_accel(cfg.accel)?;
        let firmware = resolve_qemu_firmware(arch, cfg.firmware.as_deref())?;
        check_accel_available(accel)?;

        let run_id = Uuid::new_v4();
        let run_dir = std::env::temp_dir().join(format!("devacp-qemu-{run_id}"));
        inspect::ensure_private_dir(&run_dir)?;
        let mut dir_guard = TempPathGuard::new(run_dir.clone());

        let runs_dir = qemu_runs_dir();
        inspect::ensure_private_dir(&runs_dir)?;
        let disk_path = ephemeral_disk_path(env_name, run_id);
        let mut disk_guard = TempPathGuard::new(disk_path.clone());
        let min_disk_gb = cfg.disk_size_gb.unwrap_or(DEFAULT_QEMU_DISK_SIZE_GB);
        create_qcow2_overlay(backing_disk, &disk_path, min_disk_gb).await?;

        let identity_path = run_dir.join("client_ed25519");
        let (_, client_pub) = generate_ssh_keypair(&identity_path, "devacp-client").await?;
        let root_identity_path = run_dir.join("root_ed25519");
        let (_, root_pub) = generate_ssh_keypair(&root_identity_path, "devacp-root").await?;
        let host_key_path = run_dir.join("host_ed25519");
        let (host_priv, host_pub) = generate_ssh_keypair(&host_key_path, "devacp-host").await?;

        let ssh_port = allocate_loopback_port()?;
        let known_hosts_path = run_dir.join("known_hosts");
        std::fs::write(
            &known_hosts_path,
            format!("[127.0.0.1]:{ssh_port} {}\n", host_pub.trim()),
        )?;

        let ssh_user = cfg.ssh_user.as_deref().unwrap_or("devacp").to_string();
        let meta = render_cloud_init_meta_data(&format!("devacp-{env_name}"), env_name);
        let user = render_cloud_init_user_data(&CloudInitSpec {
            guest_os,
            share_backend,
            ssh_user: &ssh_user,
            keys: &CloudInitSshKeys {
                client_pubkey: &client_pub,
                root_pubkey: &root_pub,
                host_privkey_pem: &host_priv,
                host_pubkey: &host_pub,
            },
            mounts,
            git_overlay: mount_plan.git_overlay,
        });
        let iso_bytes = build_nocloud_iso(
            "cidata",
            &[
                ("meta-data", meta.as_bytes()),
                ("user-data", user.as_bytes()),
            ],
        )?;
        let seed_iso_path = run_dir.join("seed.iso");
        std::fs::write(&seed_iso_path, iso_bytes)?;

        let mut virtiofsd_children = Vec::new();
        let mut virtiofs_sockets: Vec<(String, PathBuf)> = Vec::new();
        if share_backend == QemuShareBackend::VirtioFs && !mounts.is_empty() {
            let vfs_bin = resolve_virtiofsd_bin(cfg.virtiofsd_bin.as_deref());
            if mounts.iter().any(|m| m.read_only) {
                verify_virtiofsd_readonly(&vfs_bin).await?;
            }
            for m in mounts {
                let sock = run_dir.join(format!("vfs-{}.sock", m.tag));
                let log_path = run_dir.join(format!("vfs-{}.log", m.tag));
                let log_file = std::fs::File::create(&log_path)?;
                let log_err = log_file.try_clone()?;
                let args = build_virtiofsd_args(&sock, &m.host_path, m.read_only);
                let mut cmd = Command::new(&vfs_bin);
                cmd.args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(log_file))
                    .stderr(Stdio::from(log_err))
                    .kill_on_drop(true);
                let child = cmd.spawn().with_context(|| {
                    format!(
                        "Failed to spawn virtiofsd '{}' for '{}' (install virtiofsd or set virtiofsd_bin in the sandbox preset)",
                        vfs_bin.display(),
                        m.host_path.display()
                    )
                })?;
                virtiofsd_children.push(child);
                virtiofs_sockets.push((m.tag.clone(), sock));
            }

            // Wait briefly for all virtiofsd sockets to appear.
            for (idx, (_, sock)) in virtiofs_sockets.iter().enumerate() {
                let mut ready = false;
                for _ in 0..50 {
                    if sock.exists() {
                        ready = true;
                        break;
                    }
                    if let Some(child) = virtiofsd_children.get_mut(idx)
                        && matches!(child.try_wait(), Ok(Some(_)))
                    {
                        let tag = mounts.get(idx).map(|m| m.tag.as_str()).unwrap_or("unknown");
                        let log = read_console_tail(&run_dir.join(format!("vfs-{tag}.log")), 1024);
                        return Err(anyhow!("virtiofsd exited early: {log}"));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if !ready {
                    return Err(anyhow!(
                        "Timed out waiting for virtiofsd socket '{}'",
                        sock.display()
                    ));
                }
            }
        }

        let (state_dir, console_log_path, stderr_log_path) = prepare_qemu_logs(env_name)?;
        let stderr_file = std::fs::OpenOptions::new()
            .append(true)
            .open(&stderr_log_path)
            .with_context(|| {
                format!(
                    "Failed to open QEMU stderr log '{}'",
                    stderr_log_path.display()
                )
            })?;
        let qemu_bin = resolve_qemu_bin(arch, cfg.qemu_bin.as_deref());
        let sock_refs: Vec<(&str, &Path)> = virtiofs_sockets
            .iter()
            .map(|(t, p)| (t.as_str(), p.as_path()))
            .collect();
        let share_devices = if mounts.is_empty() {
            QemuShareDevices::None
        } else {
            match share_backend {
                QemuShareBackend::VirtioFs => QemuShareDevices::VirtioFs(&sock_refs),
                QemuShareBackend::Plan9 => QemuShareDevices::Plan9(mounts),
            }
        };
        let qemu_args = build_qemu_args(&QemuLaunchSpec {
            arch,
            firmware: firmware.as_ref(),
            disk_path: &disk_path,
            seed_iso_path: &seed_iso_path,
            console_log_path: &console_log_path,
            ssh_port,
            memory_mb: cfg.memory_mb.unwrap_or(2048),
            cpus: cfg.cpus.unwrap_or(2),
            accel,
            restrict_net,
            share_devices,
        });

        let mut cmd = Command::new(&qemu_bin);
        cmd.args(&qemu_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .kill_on_drop(true);
        let child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn QEMU '{}'", qemu_bin.display()))?;

        let mut instance = Self {
            run_dir,
            ephemeral_disk_path: Some(disk_path),
            state_dir,
            ssh_port,
            ssh_user,
            identity_path,
            root_identity_path,
            known_hosts_path,
            console_log_path,
            process: Some(ProcessWatcher::spawn(child)),
            virtiofsd_children,
            runtime_guard: None,
            state_task: None,
        };
        dir_guard.disarm();
        disk_guard.disarm();
        instance.register_runtime(env_name, "running", repo_root, Some(GUEST_WORKDIR));

        let default_boot = if accel == QemuAccel::Tcg { 600 } else { 300 };
        let boot_timeout = cfg.bounded_infra_timeout(60, 900, default_boot);
        let probe_root = cfg
            .sandbox_prepare
            .iter()
            .any(|s| s.user == SandboxExecUser::Root);
        if let Err(err) = instance
            .wait_for_ssh(boot_timeout, probe_root, guest_os, mount_plan.git_overlay)
            .await
        {
            instance.shutdown().await;
            return Err(err);
        }
        Ok(instance)
    }

    async fn wait_for_ssh(
        &mut self,
        timeout: Duration,
        probe_root: bool,
        guest_os: QemuGuestOs,
        git_overlay: Option<QemuGitOverlay>,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        let probe_argv = vec!["true".to_string()];
        let git_probe_argv = git_overlay.map(|_| git_overlay_probe_argv(guest_os));
        let empty_env = HashMap::new();
        let mut user_ready = false;
        let mut root_ready = !probe_root || self.ssh_user == "root";
        let mut git_protected_ready = git_overlay.is_none();
        let mut exit_rx = self.process.as_ref().map(ProcessWatcher::subscribe);
        let booted_err = |console_log: &Path, state_dir: &Path| {
            let tail = read_console_tail(console_log, 2048);
            anyhow!(
                "QEMU exited during boot (logs: {}): {tail}",
                state_dir.display()
            )
        };
        while tokio::time::Instant::now() < deadline {
            if !self.is_alive() {
                return Err(booted_err(&self.console_log_path, &self.state_dir));
            }
            for (ready_flag, run_as) in [
                (&mut user_ready, SandboxExecUser::User),
                (&mut root_ready, SandboxExecUser::Root),
            ] {
                if *ready_flag {
                    continue;
                }
                let endpoint = self.endpoint_for(run_as);
                let args = build_qemu_ssh_args(&endpoint, &empty_env, None, None, &probe_argv);
                let mut cmd = Command::new("ssh");
                cmd.args(&args);
                let res = race_qemu_exit(
                    &mut exit_rx,
                    run_command_bounded(&mut cmd, Duration::from_secs(6), 4096),
                )
                .await;
                let Some(probe_res) = res else {
                    return Err(booted_err(&self.console_log_path, &self.state_dir));
                };
                if let Ok(out) = probe_res
                    && out.exit_code == Some(0)
                {
                    *ready_flag = true;
                }
            }
            if user_ready
                && !git_protected_ready
                && let Some(argv) = git_probe_argv.as_deref()
            {
                let endpoint = self.endpoint_for(SandboxExecUser::User);
                let args = build_qemu_ssh_args(&endpoint, &empty_env, None, None, argv);
                let mut cmd = Command::new("ssh");
                cmd.args(&args);
                let res = race_qemu_exit(
                    &mut exit_rx,
                    run_command_bounded(&mut cmd, Duration::from_secs(6), 4096),
                )
                .await;
                let Some(probe_res) = res else {
                    return Err(booted_err(&self.console_log_path, &self.state_dir));
                };
                if let Ok(out) = probe_res
                    && out.exit_code == Some(0)
                {
                    git_protected_ready = true;
                }
            }
            if user_ready && root_ready && git_protected_ready {
                return Ok(());
            }
            if race_qemu_exit(&mut exit_rx, tokio::time::sleep(Duration::from_millis(500)))
                .await
                .is_none()
            {
                return Err(booted_err(&self.console_log_path, &self.state_dir));
            }
        }
        let tail = read_console_tail(&self.console_log_path, 2048);
        let pending = match (user_ready, root_ready, git_protected_ready) {
            (false, false, _) => "user and root SSH",
            (false, true, _) => "user SSH",
            (true, false, _) => "root SSH",
            (true, true, false) => "/work/.git read-only mount",
            (true, true, true) => "SSH",
        };
        Err(anyhow!(
            "Timed out after {}s waiting for QEMU {pending} on port {} (logs: {}): {tail}",
            timeout.as_secs(),
            self.ssh_port,
            self.state_dir.display()
        ))
    }

    pub(crate) async fn exec(
        &self,
        cfg: &SandboxConfig,
        rel_cwd: Option<&Path>,
        req: ExecRequest<'_>,
    ) -> Result<ExecOutput> {
        self.exec_with_workdir(cfg, Some(GUEST_WORKDIR), rel_cwd, req)
            .await
    }

    pub(crate) async fn run_prepare_steps(
        &self,
        env_name: &str,
        cfg: &SandboxConfig,
        in_workspace: bool,
    ) -> Result<()> {
        if cfg.sandbox_prepare.is_empty() {
            return Ok(());
        }
        let shell = cfg.effective_shell();
        let step_timeout = cfg.prepare_step_timeout();
        let workdir = if in_workspace {
            Some(GUEST_WORKDIR)
        } else {
            None
        };
        let prepare_log = inspect::sandbox_prepare_log(&self.state_dir);
        let _ = inspect::reset_log_file(&prepare_log);
        let total_steps = cfg.sandbox_prepare.len();
        for (idx, step) in cfg.sandbox_prepare.iter().enumerate() {
            inspect::append_log_header(
                &prepare_log,
                &format!(
                    "=== [step {}/{} {}] {} ===",
                    idx + 1,
                    total_steps,
                    step.user.as_str(),
                    step.command
                ),
            );
            let argv = shell.argv_for_command(&step.command);
            let out = self
                .exec_with_workdir_opt(
                    cfg,
                    step.user,
                    workdir,
                    None,
                    &argv,
                    CommandRunOptions {
                        timeout: step_timeout,
                        max_output_bytes: 64 * 1024,
                        log_file: Some(&prepare_log),
                    },
                )
                .await?;
            if out.timed_out {
                return Err(anyhow!(
                    "sandbox_prepare step {} ({}) in QEMU '{}' timed out after {}s (logs: {})",
                    idx + 1,
                    step.user.as_str(),
                    env_name,
                    step_timeout.map_or(0, |d| d.as_secs()),
                    self.state_dir.display()
                ));
            }
            if out.exit_code != Some(0) {
                let code = format_exit_code(out.exit_code);
                return Err(anyhow!(
                    "{}",
                    format_command_failure(
                        &format!(
                            "sandbox_prepare step {} ({}) in QEMU '{}' failed (exit {code}, logs: {})",
                            idx + 1,
                            step.user.as_str(),
                            env_name,
                            self.state_dir.display()
                        ),
                        &out
                    )
                ));
            }
        }
        Ok(())
    }

    async fn exec_with_workdir(
        &self,
        cfg: &SandboxConfig,
        workdir: Option<&str>,
        rel_cwd: Option<&Path>,
        req: ExecRequest<'_>,
    ) -> Result<ExecOutput> {
        self.exec_with_workdir_opt(
            cfg,
            req.run_as,
            workdir,
            rel_cwd,
            req.argv,
            CommandRunOptions {
                timeout: Some(req.timeout),
                max_output_bytes: req.max_output_bytes,
                log_file: None,
            },
        )
        .await
    }

    async fn exec_with_workdir_opt(
        &self,
        cfg: &SandboxConfig,
        run_as: SandboxExecUser,
        workdir: Option<&str>,
        rel_cwd: Option<&Path>,
        argv: &[String],
        opts: CommandRunOptions<'_>,
    ) -> Result<ExecOutput> {
        let endpoint = self.endpoint_for(run_as);
        let args = build_qemu_ssh_args(&endpoint, &cfg.env, workdir, rel_cwd, argv);
        let mut cmd = Command::new("ssh");
        cmd.args(&args);
        run_command_with_options(&mut cmd, opts).await
    }

    async fn wait_clean_exit(&mut self, timeout: Duration) -> Result<()> {
        let Some(process) = self.process.as_ref() else {
            return Ok(());
        };
        match process.wait_exit(timeout).await {
            Ok(ProcessExit::Exited(status)) if status.success() => {
                self.process = None;
                Ok(())
            }
            Ok(ProcessExit::Exited(status)) => {
                let tail = read_console_tail(&self.console_log_path, 2048);
                if tail.is_empty() {
                    Err(anyhow!(
                        "QEMU exited with status {status} (console log: {})",
                        self.console_log_path.display()
                    ))
                } else {
                    Err(anyhow!(
                        "QEMU exited with status {status} (console log: {}):\n{tail}",
                        self.console_log_path.display()
                    ))
                }
            }
            Ok(ProcessExit::WaitError(e)) => Err(anyhow!("Failed waiting for QEMU exit: {e}")),
            Ok(ProcessExit::KilledByCaller) => {
                self.process = None;
                Ok(())
            }
            Err(_) => {
                let tail = read_console_tail(&self.console_log_path, 2048);
                if tail.is_empty() {
                    Err(anyhow!(
                        "Timed out waiting for QEMU clean shutdown (console log: {})",
                        self.console_log_path.display()
                    ))
                } else {
                    Err(anyhow!(
                        "Timed out waiting for QEMU clean shutdown (console log: {}):\n{tail}",
                        self.console_log_path.display()
                    ))
                }
            }
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(task) = self.state_task.take() {
            task.abort();
            let _ = task.await;
        }
        self.runtime_guard = None;
        if let Some(mut process) = self.process.take() {
            process.kill_and_wait().await;
        }
        for mut vfs in self.virtiofsd_children.drain(..) {
            let _ = vfs.kill().await;
            let _ = vfs.wait().await;
        }
        let _ = std::fs::remove_dir_all(&self.run_dir);
        if let Some(disk_path) = self.ephemeral_disk_path.take() {
            let _ = std::fs::remove_file(disk_path);
        }
    }
}

impl Drop for QemuInstance {
    fn drop(&mut self) {
        if let Some(task) = self.state_task.take() {
            task.abort();
        }
        let _ = self.process.take();
        for mut vfs in self.virtiofsd_children.drain(..) {
            let _ = vfs.start_kill();
        }
        let _ = std::fs::remove_dir_all(&self.run_dir);
        if let Some(disk_path) = self.ephemeral_disk_path.take() {
            let _ = std::fs::remove_file(disk_path);
        }
    }
}

pub(crate) fn build_prepare_cleanup_argv(guest_os: QemuGuestOs) -> Vec<String> {
    let script = match guest_os {
        QemuGuestOs::Linux => {
            "rm -f /root/.ssh/authorized_keys; cloud-init clean --logs || cloud-init clean || true; sync; poweroff"
        }
        QemuGuestOs::FreeBsd => {
            "rm -rf /var/cache/nuageinit; rm -f /root/.ssh/authorized_keys /var/log/nuageinit.log; touch /firstboot; sync; shutdown -p now"
        }
    };
    vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()]
}

async fn ensure_prepared_qcow2(
    env_name: &str,
    cfg: &SandboxConfig,
    repo_root: &Path,
    base_image: &Path,
) -> Result<PathBuf> {
    let shell = cfg.effective_shell();
    let fingerprint = base_image_fingerprint(base_image, cfg)?;
    let prepared_path = prepared_qcow2_path(&fingerprint, &shell, &cfg.sandbox_prepare);
    if prepared_path.is_file() {
        return Ok(prepared_path);
    }

    if let Some(parent) = prepared_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "Failed to create QEMU prepared cache directory '{}'",
                parent.display()
            )
        })?;
    }

    let tmp_disk = prepared_path.with_file_name(format!(".prepare-{}.qcow2", Uuid::new_v4()));
    let mut disk_guard = TempPathGuard::new(tmp_disk.clone());
    let min_disk_gb = cfg.disk_size_gb.unwrap_or(DEFAULT_QEMU_DISK_SIZE_GB);
    create_qcow2_overlay(base_image, &tmp_disk, min_disk_gb).await?;

    // Run a temporary prepare instance directly against `tmp_disk` via a
    // second-level overlay? Writing directly to `tmp_disk` lets `poweroff`
    // flush installed packages straight into `tmp_disk`.
    let run_dir = std::env::temp_dir().join(format!("devacp-qemu-prep-{}", Uuid::new_v4()));
    inspect::ensure_private_dir(&run_dir)?;
    let _run_guard = TempPathGuard::new(run_dir.clone());

    let arch = QemuArch::from_config(cfg)?;
    let guest_os = QemuGuestOs::from_config(cfg)?;
    let share_backend = guest_os.effective_share_backend(cfg.share_backend)?;
    let accel = arch.effective_accel(cfg.accel)?;
    let firmware = resolve_qemu_firmware(arch, cfg.firmware.as_deref())?;
    check_accel_available(accel)?;
    let identity_path = run_dir.join("client_ed25519");
    let (_, client_pub) = generate_ssh_keypair(&identity_path, "devacp-prep-client").await?;
    let root_identity_path = run_dir.join("root_ed25519");
    let (_, root_pub) = generate_ssh_keypair(&root_identity_path, "devacp-prep-root").await?;
    let host_key_path = run_dir.join("host_ed25519");
    let (host_priv, host_pub) = generate_ssh_keypair(&host_key_path, "devacp-prep-host").await?;
    let ssh_port = allocate_loopback_port()?;
    let known_hosts_path = run_dir.join("known_hosts");
    std::fs::write(
        &known_hosts_path,
        format!("[127.0.0.1]:{ssh_port} {}\n", host_pub.trim()),
    )?;
    let ssh_user = cfg.ssh_user.as_deref().unwrap_or("devacp").to_string();
    let meta = render_cloud_init_meta_data(&format!("devacp-prep-{env_name}"), env_name);
    let user = render_cloud_init_user_data(&CloudInitSpec {
        guest_os,
        share_backend,
        ssh_user: &ssh_user,
        keys: &CloudInitSshKeys {
            client_pubkey: &client_pub,
            root_pubkey: &root_pub,
            host_privkey_pem: &host_priv,
            host_pubkey: &host_pub,
        },
        mounts: &[],
        git_overlay: None,
    });
    let iso_bytes = build_nocloud_iso(
        "cidata",
        &[
            ("meta-data", meta.as_bytes()),
            ("user-data", user.as_bytes()),
        ],
    )?;
    let seed_iso_path = run_dir.join("seed.iso");
    std::fs::write(&seed_iso_path, iso_bytes)?;

    let (state_dir, console_log_path, stderr_log_path) = prepare_qemu_logs(env_name)?;
    let stderr_file = std::fs::OpenOptions::new()
        .append(true)
        .open(&stderr_log_path)
        .with_context(|| {
            format!(
                "Failed to open QEMU stderr log '{}'",
                stderr_log_path.display()
            )
        })?;
    let qemu_bin = resolve_qemu_bin(arch, cfg.qemu_bin.as_deref());
    let qemu_args = build_qemu_args(&QemuLaunchSpec {
        arch,
        firmware: firmware.as_ref(),
        disk_path: &tmp_disk,
        seed_iso_path: &seed_iso_path,
        console_log_path: &console_log_path,
        ssh_port,
        memory_mb: cfg.memory_mb.unwrap_or(2048),
        cpus: cfg.cpus.unwrap_or(2),
        accel,
        restrict_net: false,
        share_devices: QemuShareDevices::None,
    });
    let mut cmd = Command::new(&qemu_bin);
    cmd.args(&qemu_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn QEMU for prepare '{}'", qemu_bin.display()))?;

    let mut inst = QemuInstance {
        run_dir,
        ephemeral_disk_path: None,
        state_dir,
        ssh_port,
        ssh_user,
        identity_path,
        root_identity_path,
        known_hosts_path,
        console_log_path,
        process: Some(ProcessWatcher::spawn(child)),
        virtiofsd_children: Vec::new(),
        runtime_guard: None,
        state_task: None,
    };
    inst.register_runtime(env_name, "preparing", repo_root, None);

    let default_boot = if accel == QemuAccel::Tcg { 600 } else { 300 };
    let boot_timeout = cfg.bounded_infra_timeout(60, 900, default_boot);
    if let Err(err) = inst.wait_for_ssh(boot_timeout, true, guest_os, None).await {
        inst.shutdown().await;
        return Err(err);
    }

    if let Err(err) = inst.run_prepare_steps(env_name, cfg, false).await {
        inst.shutdown().await;
        return Err(err);
    }

    // Remove prepare-time root SSH credentials and reset cloud-init/nuageinit
    // inside one direct root SSH shell before powering off.
    let cleanup_argv = build_prepare_cleanup_argv(guest_os);
    if let Ok(out) = inst
        .exec_with_workdir(
            cfg,
            None,
            None,
            ExecRequest {
                argv: &cleanup_argv,
                rel_cwd: None,
                run_as: SandboxExecUser::Root,
                timeout: Duration::from_secs(30),
                max_output_bytes: 4096,
            },
        )
        .await
        && let Some(code) = out.exit_code
        && code != 0
        && code != 255
    {
        let detail = if out.stderr.trim().is_empty() {
            out.stdout.trim()
        } else {
            out.stderr.trim()
        };
        inst.shutdown().await;
        return Err(anyhow!(
            "Failed to clean up and poweroff prepared QEMU VM (exit {code}): {detail}"
        ));
    }

    if let Err(err) = inst.wait_clean_exit(Duration::from_secs(90)).await {
        inst.shutdown().await;
        return Err(err);
    }
    inst.shutdown().await;

    std::fs::rename(&tmp_disk, &prepared_path).with_context(|| {
        format!(
            "Failed to persist prepared qcow2 image '{}'",
            prepared_path.display()
        )
    })?;
    disk_guard.disarm();
    Ok(prepared_path)
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_qemu.rs"]
mod tests;
