// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::{AgentRuntime, AppConfig, McpAccessMode, MessageFormat};
use crate::rc::parser::eval_rc_str;
use crate::sandbox::{QemuAccel, SandboxDriverKind, SandboxMountMode};

fn eval(raw: &str, base_dir: Option<&std::path::Path>) -> anyhow::Result<AppConfig> {
    let mut cfg = AppConfig::default();
    let mut stack = Vec::new();
    eval_rc_str(&mut cfg, raw, "test.rc", base_dir, &mut stack)?;
    Ok(cfg)
}

#[test]
fn parses_agent_sandbox_and_project_blocks_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = eval(
        r#"
agent opencode_box {
    description = "OpenCode Podman"
    runtime = "podman"
    image = "ghcr.io/anomalyco/opencode:latest"
    command = "opencode"
    args "acp"
    login_args "auth" "login"
    auth-dir ".local/share/opencode"
    auth-dir ".config/opencode" --ro
    env LOG_LEVEL = "warn"
    network = "bridge"
    message_format = "raw"
}

sandbox ubuntu_vm {
    description = "Ubuntu VM"
    driver = "qemu"
    image_url = "https://example.invalid/ubuntu.img"
    memory_mb = 2048
    cpus = 2
    disk_size_gb = 20
    accel = "tcg"
    mount = "ro"
    network = "none"
    commit_changes = false
    auto_pull = false
    allow_sudo = true
    prepare_timeout_sec = 120
    cache-dir "/cache/ccache" "/ccache" --ro
    env ARCH = "x86_64"
    prepare "apt-get update"
    sandbox_shell "/bin/bash" "-ec"
}

project kbd {
    path = "repos/kbd"
    default_agent = "opencode_box"
    mcp_access = "edit"
    message_format = "markdown"
    sandbox = "ubuntu_vm"
    commit_changes = true
    prepare_timeout_sec = 60
    prepare "dnf install -y flex"
    sandbox-allow cargo check
    ref add linux "refs/linux" --mount-in-sandbox --desc "Kernel tree"
}
"#,
        Some(dir.path()),
    )
    .unwrap();

    let agent = &cfg.agents["opencode_box"];
    assert_eq!(agent.runtime, AgentRuntime::Podman);
    assert_eq!(agent.description.as_deref(), Some("OpenCode Podman"));
    assert_eq!(agent.args, vec!["acp"]);
    assert_eq!(agent.login_args, vec!["auth", "login"]);
    assert_eq!(agent.auth_dirs.len(), 2);
    assert!(!agent.auth_dirs[0].read_only);
    assert!(agent.auth_dirs[1].read_only);
    assert_eq!(agent.env.get("LOG_LEVEL").map(String::as_str), Some("warn"));
    assert_eq!(agent.message_format, Some(MessageFormat::Raw));

    let sb = &cfg.sandboxes["ubuntu_vm"];
    assert_eq!(sb.driver, SandboxDriverKind::Qemu);
    assert_eq!(sb.memory_mb, Some(2048));
    assert_eq!(sb.cpus, Some(2));
    assert_eq!(sb.disk_size_gb, Some(20));
    assert_eq!(sb.accel, Some(QemuAccel::Tcg));
    assert_eq!(sb.mount, SandboxMountMode::Ro);
    assert!(!sb.commit_changes);
    assert!(!sb.auto_pull);
    assert!(sb.allow_sudo);
    assert_eq!(sb.prepare_timeout_sec, 120);
    assert_eq!(sb.cache_dirs.len(), 1);
    assert!(sb.cache_dirs[0].read_only);
    assert_eq!(sb.sandbox_prepare, vec!["apt-get update"]);
    assert_eq!(sb.effective_shell().program, "/bin/bash");

    let proj = &cfg.projects["kbd"];
    assert_eq!(proj.path, dir.path().join("repos/kbd"));
    assert_eq!(proj.default_agent.as_deref(), Some("opencode_box"));
    assert_eq!(proj.mcp_access, Some(McpAccessMode::Edit));
    assert_eq!(proj.message_format, Some(MessageFormat::Markdown));
    assert_eq!(proj.sandbox_allow_commands, vec![vec!["cargo", "check"]]);
    assert_eq!(proj.refs["linux"].path, dir.path().join("refs/linux"));
    assert!(proj.refs["linux"].mount_in_sandbox);

    // Single-line block + remove directive work cleanly.
    let cfg2 = eval(
        r#"
agent tmp { command = "echo" }
agent remove tmp
sandbox s1 { driver = "local" }
sandbox remove s1
project p1 { path = "/tmp" }
project remove p1
"#,
        None,
    )
    .unwrap();
    assert!(cfg2.agents.is_empty());
    assert!(cfg2.sandboxes.is_empty());
    assert!(cfg2.projects.is_empty());
}

#[test]
fn rejects_invalid_or_unclosed_blocks() {
    for bad in [
        "agent unclosed {\n  command = \"agy\"\n",
        "sandbox nodriver {\n  description = \"missing driver\"\n}\n",
        "project nopath {\n  sandbox = \"host\"\n}\n",
        "}\n",
        "agent bad { sandbox inner { driver = \"local\" } }\n",
        "agent bad { unknown_key = \"x\" }\n",
        "agent bad { runtime = \"podman\"\n command = \"x\"\n}\n",
        "project bad { path = \"/tmp\"\n sandbox-allow bash -c\n}\n",
        "sandbox bad_local { driver = \"local\"\n arch = \"amd64\"\n}\n",
        "sandbox bad_arch { driver = \"podman\"\n image = \"alpine\"\n arch = \"bad arch\"\n}\n",
        "sandbox bad_os { driver = \"podman\"\n image = \"alpine\"\n os = \"-linux\"\n}\n",
    ] {
        assert!(eval(bad, None).is_err(), "expected error for:\n{bad}");
    }
}

#[test]
fn parses_and_normalizes_sandbox_os_and_arch() {
    let cfg = eval(
        r#"
sandbox s_amd {
    driver = "podman"
    image = "alpine:latest"
    os = "Linux"
    arch = "x86_64"
}
sandbox s_arm {
    driver = "qemu"
    image_url = "https://example.invalid/arm64.img"
    os = "macOS"
    arch = "aarch64"
}
sandbox s_rv {
    driver = "qemu"
    image_url = "https://example.invalid/rv.img"
    arch = "riscv64"
    firmware = "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf"
}
"#,
        None,
    )
    .unwrap();

    assert_eq!(cfg.sandboxes["s_amd"].os.as_deref(), Some("linux"));
    assert_eq!(cfg.sandboxes["s_amd"].arch.as_deref(), Some("amd64"));
    assert_eq!(cfg.sandboxes["s_arm"].os.as_deref(), Some("darwin"));
    assert_eq!(cfg.sandboxes["s_arm"].arch.as_deref(), Some("arm64"));
    assert_eq!(cfg.sandboxes["s_rv"].effective_os(), Some("linux"));
    assert_eq!(cfg.sandboxes["s_rv"].arch.as_deref(), Some("riscv64"));
    assert_eq!(
        cfg.sandboxes["s_rv"].firmware.as_deref(),
        Some(std::path::Path::new(
            "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf"
        ))
    );
}
