// SPDX-License-Identifier: GPL-2.0-or-later

use crate::config::{AgentRuntime, AppConfig, McpAccessMode, MessageFormat};
use crate::rc::parser::eval_rc_str;
use crate::sandbox::{
    PrepareStep, QemuAccel, SandboxDriverKind, SandboxExecUser, SandboxMountMode,
};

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
    set description = "OpenCode Podman"
    set runtime = "podman"
    set image = "ghcr.io/anomalyco/opencode:latest"
    set command = "opencode"
    args "acp"
    login-args "auth" "login"
    dir ".local/share/opencode"
    dir ".config/opencode" --ro
    env LOG_LEVEL = "warn"
    set network = "bridge"
    set message_format = "raw"
    unset network
    set network = "bridge"
}

sandbox ubuntu_vm {
    set description = "Ubuntu VM"
    set driver = "qemu"
    set image_url = "https://example.invalid/ubuntu.img"
    set memory_mb = 2048
    set cpus = 2
    set disk_size_gb = 20
    set accel = "tcg"
    set mount = "ro"
    set network = "none"
    set commit_changes = false
    set auto_pull = false
    set allow_root
    set prepare_timeout_sec = 120
    cache-dir "/cache/ccache" "/ccache" --ro
    env ARCH = "x86_64"
    prepare root "apt-get update"
    set sandbox_shell = "/bin/bash -ec"
}

project kbd {
    set path = "repos/kbd"
    set default_agent = "opencode_box"
    set mcp_access = "edit"
    set message_format = "markdown"
    set sandbox = "ubuntu_vm"
    set commit_changes
    set prepare_timeout_sec = 60
    prepare user "dnf install -y flex"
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
    assert_eq!(agent.dirs.len(), 2);
    assert!(!agent.dirs[0].read_only);
    assert!(agent.dirs[1].read_only);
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
    assert!(sb.allow_root);
    assert_eq!(sb.prepare_timeout_sec, 120);
    assert_eq!(sb.cache_dirs.len(), 1);
    assert!(sb.cache_dirs[0].read_only);
    assert_eq!(
        sb.sandbox_prepare,
        vec![PrepareStep::new(SandboxExecUser::Root, "apt-get update")]
    );
    assert_eq!(sb.effective_shell().program, "/bin/bash");

    let proj = &cfg.projects["kbd"];
    assert_eq!(proj.path, dir.path().join("repos/kbd"));
    assert_eq!(proj.default_agent.as_deref(), Some("opencode_box"));
    assert_eq!(proj.mcp_access, Some(McpAccessMode::Edit));
    assert_eq!(proj.message_format, Some(MessageFormat::Markdown));
    assert_eq!(proj.commit_changes, Some(true));
    assert_eq!(proj.sandbox_allow_commands, vec![vec!["cargo", "check"]]);
    assert_eq!(proj.refs["linux"].path, dir.path().join("refs/linux"));
    assert!(proj.refs["linux"].mount_in_sandbox);

    // Single-line block, unset, and remove directive work cleanly.
    let cfg2 = eval(
        r#"
agent tmp { set image = "localhost/tmp:latest"; set command = "echo"; set description = "hi"; unset description }
agent ol { set runtime = "ollama"; set url = "http://127.0.0.1:11434"; set model = "qwen4:35b-a3b"; set num_ctx = 65536; unset num_ctx; set thinking = "low"; unset thinking }
sandbox s1 { set driver = "podman"; set image = "alpine:latest"; set description = "d"; unset description }
project p1 { set path = "/tmp"; set sandbox = "s1"; unset sandbox; set commit_changes; unset commit_changes }
"#,
        None,
    )
    .unwrap();
    assert_eq!(cfg2.agents["tmp"].description, None);
    assert_eq!(cfg2.agents["ol"].runtime, AgentRuntime::Ollama);
    assert_eq!(
        cfg2.agents["ol"].ollama.url.as_deref(),
        Some("http://127.0.0.1:11434")
    );
    assert_eq!(cfg2.agents["ol"].ollama.num_ctx, None);
    assert_eq!(cfg2.agents["ol"].ollama.thinking, None);
    assert_eq!(cfg2.sandboxes["s1"].description, None);
    assert_eq!(cfg2.projects["p1"].sandbox, None);
    assert_eq!(cfg2.projects["p1"].commit_changes, None);

    let cfg3 = eval(
        r#"
agent tmp { set image = "localhost/tmp:latest"; set command = "echo" }
agent remove tmp
sandbox s1 { set driver = "podman"; set image = "alpine:latest" }
sandbox remove s1
project p1 { set path = "/tmp" }
project remove p1
"#,
        None,
    )
    .unwrap();
    assert!(cfg3.agents.is_empty());
    assert!(cfg3.sandboxes.is_empty());
    assert!(cfg3.projects.is_empty());
}

#[test]
fn rejects_invalid_or_unclosed_blocks() {
    for bad in [
        "agent unclosed {\n  set command = \"agy\"\n",
        "sandbox nodriver {\n  set description = \"missing driver\"\n}\n",
        "project nopath {\n  set sandbox = \"host\"\n}\n",
        "}\n",
        "agent bad { sandbox inner { set driver = \"local\" } }\n",
        "agent bad { unknown_key = \"x\" }\n",
        "agent bad { command = \"agy\" }\n",
        "sandbox bad { driver = \"local\" }\n",
        "project bad { path = \"/tmp\" }\n",
        "agent bad { set runtime = \"podman\"\n set command = \"x\"\n}\n",
        "agent bad { set command }\n",
        "sandbox bad { set driver = \"local\"\n unset driver\n}\n",
        "project bad { set path = \"/tmp\"\n sandbox-allow bash -c\n}\n",
        "sandbox bad_local { set driver = \"local\"\n set arch = \"amd64\"\n}\n",
        "sandbox bad_arch { set driver = \"podman\"\n set image = \"alpine\"\n set arch = \"bad arch\"\n}\n",
        "sandbox bad_os { set driver = \"podman\"\n set image = \"alpine\"\n set os = \"-linux\"\n}\n",
        "agent bad_alias { set command = \"agy\"\n auth-dir \".gemini\"\n}\n",
    ] {
        assert!(eval(bad, None).is_err(), "expected error for:\n{bad}");
    }
    let err = eval("sandbox s { driver = \"local\" }\n", None).unwrap_err();
    assert!(
        err.to_string().contains("use 'set driver = <value>'"),
        "got: {err}"
    );
}

#[test]
fn parses_and_normalizes_sandbox_os_and_arch() {
    let cfg = eval(
        r#"
sandbox s_amd {
    set driver = "podman"
    set image = "alpine:latest"
    set os = "Linux"
    set arch = "x86_64"
}
sandbox s_arm {
    set driver = "podman"
    set image = "alpine:latest"
    set os = "macOS"
    set arch = "aarch64"
}
sandbox s_rv {
    set driver = "qemu"
    set image_url = "https://example.invalid/rv.img"
    set arch = "riscv64"
    set firmware = "/usr/lib/u-boot/qemu-riscv64_smode/uboot.elf"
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

#[test]
fn parses_and_validates_agent_acp_version() {
    let cfg = eval(
        r#"
agent v2_agent {
    set image = "localhost/my-agent:latest"
    set command = "my-agent"
    set acp_version = 2
}
agent reset_agent {
    set image = "localhost/my-agent:latest"
    set command = "my-agent"
    set acp_version = 1
    unset acp_version
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(cfg.agents["v2_agent"].acp_version, Some(2));
    assert_eq!(cfg.agents["reset_agent"].acp_version, None);

    let err = eval(
        r#"
agent bad_agent {
    set image = "localhost/my-agent:latest"
    set command = "my-agent"
    set acp_version = 9
}
"#,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("Invalid acp_version '9'"), "got: {err}");
}

#[test]
fn rejects_prepare_without_valid_role() {
    for snippet in [
        r#"sandbox s { set driver = "podman"; set image = "alpine"; prepare "apk add git" }"#,
        r#"sandbox s { set driver = "podman"; set image = "alpine"; prepare admin "apk add git" }"#,
        r#"sandbox s { set driver = "podman"; set image = "alpine"; prepare root "echo" "extra" }"#,
        r#"project p { set path = "repo"; prepare "make" }"#,
        r#"project p { set path = "repo"; prepare wheel "make" }"#,
    ] {
        let err = eval(snippet, None).unwrap_err().to_string();
        assert!(
            err.contains("usage: prepare <root|user> <command>"),
            "snippet={snippet}, err={err}"
        );
    }

    let ok = eval(
        r#"
sandbox s {
    set driver = "podman"
    set image = "alpine"
    set allow_root = true
    prepare root "apk add git"
    prepare user "git --version"
}
"#,
        None,
    )
    .unwrap();
    let sb = &ok.sandboxes["s"];
    assert!(sb.allow_root);
    assert_eq!(
        sb.sandbox_prepare,
        vec![
            PrepareStep::new(SandboxExecUser::Root, "apk add git"),
            PrepareStep::new(SandboxExecUser::User, "git --version"),
        ]
    );
}

#[test]
fn parses_hvf_accel_and_share_backend_options() {
    let ok = eval(
        r#"
sandbox p9_vm {
    set driver = "qemu"
    set image_url = "https://example.invalid/vm.img"
    set os = "linux"
    set share_backend = "9p"
}
sandbox linux_vm {
    set driver = "qemu"
    set image_url = "https://example.invalid/vm.img"
    set share_backend = "virtiofs"
    unset share_backend
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        ok.sandboxes["p9_vm"].share_backend,
        Some(crate::sandbox::QemuShareBackend::Plan9)
    );
    assert_eq!(ok.sandboxes["linux_vm"].share_backend, None);

    // `set accel = "hvf"` parses cleanly; on non-macOS hosts validation rejects it.
    let hvf_res = eval(
        r#"
sandbox mac_vm {
    set driver = "qemu"
    set image_url = "https://example.invalid/vm.img"
    set os = "linux"
    set accel = "hvf"
    set share_backend = "9p"
}
"#,
        None,
    );
    if cfg!(target_os = "macos") {
        let cfg = hvf_res.unwrap();
        assert_eq!(cfg.sandboxes["mac_vm"].accel, Some(QemuAccel::Hvf));
    } else {
        let err = hvf_res.unwrap_err().to_string();
        assert!(
            err.contains("only supported on macOS"),
            "expected macOS-only error, got: {err}"
        );
    }

    let bad_accel = eval(
        r#"sandbox bad { set driver = "qemu"; set accel = "whpx" }"#,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(bad_accel.contains("expected 'kvm', 'hvf', or 'tcg'"));

    let bad_share = eval(
        r#"sandbox bad { set driver = "qemu"; set share_backend = "nfs" }"#,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(bad_share.contains("expected 'virtiofs' or '9p'"));
}

#[test]
fn sandbox_unset_all_optional_fields_and_rejects_invalid_block_statements() {
    let ok = eval(
        r#"
sandbox full {
    set driver = "qemu"
    set description = "d"
    set os = "linux"
    set arch = "x86_64"
    set image = "i"
    set container = "c"
    set mount = "ro"
    set build_dir = "/tmp/b"
    set network = "bridge"
    set host = "h"
    set workdir = "/w"
    set commit_changes = true
    set auto_pull = true
    set allow_root = true
    set image_url = "https://example.invalid/vm.img"
    set image_sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
    set memory_mb = 2048
    set cpus = 2
    set disk_size_gb = 10
    set accel = "tcg"
    set virtiofsd_bin = "/usr/bin/virtiofsd"
    set qemu_bin = "/usr/bin/qemu-system-x86_64"
    set firmware = "/usr/share/OVMF.fd"
    set ssh_user = "user"
    unset description
    unset os
    unset arch
    unset image
    unset container
    unset build_dir
    unset network
    unset host
    unset workdir
    unset sandbox_shell
    unset commit_changes
    unset auto_pull
    unset allow_root
    unset image_url
    unset image_sha256
    unset memory_mb
    unset cpus
    unset disk_size_gb
    unset accel
    unset share_backend
    unset virtiofsd_bin
    unset qemu_bin
    unset firmware
    unset ssh_user
    set image = "/tmp/vm.qcow2"
    cache-dir /tmp/h /tmp/c --ro
}
"#,
        None,
    )
    .unwrap();
    let sb = &ok.sandboxes["full"];
    assert_eq!(sb.mount, SandboxMountMode::Ro);
    assert_eq!(sb.cache_dirs.len(), 1);
    assert!(sb.cache_dirs[0].read_only);
    assert!(sb.description.is_none());

    for bad in [
        r#"sandbox b { set mount = "rwro" }"#,
        r#"sandbox b { set bogus = "1" }"#,
        r#"sandbox b { unset driver }"#,
        r#"sandbox b { cache-dir /tmp/h }"#,
        r#"sandbox b { cache-dir /tmp/h /tmp/c --rw }"#,
        r#"sandbox b { unknown_stmt foo }"#,
        r#"agent a { set unknown = "1" }"#,
        r#"agent a { unknown_stmt foo }"#,
        r#"project p { set path = "/tmp"; unknown_stmt foo }"#,
    ] {
        assert!(eval(bad, None).is_err(), "expected error for: {bad}");
    }
}

#[test]
fn parses_validates_dedups_and_unsets_agent_skill_dirs() {
    let cfg = eval(
        r#"
agent a1 {
    set runtime = "podman"
    set image = "localhost/test:latest"
    skill-dirs ".claude/skills" ".claude/commands"
    skill_dirs ".claude/skills" ".agents/skills"
}
agent a2 {
    set runtime = "podman"
    set image = "localhost/test:latest"
    skill-dirs ".codex/skills"
    unset skill_dirs
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        cfg.agents["a1"].skill_dirs,
        vec![
            std::path::PathBuf::from(".claude/skills"),
            std::path::PathBuf::from(".claude/commands"),
            std::path::PathBuf::from(".agents/skills"),
        ]
    );
    assert!(cfg.agents["a2"].skill_dirs.is_empty());

    for bad in [
        r#"agent a { set command = "x"; skill-dirs "../escape" }"#,
        r#"agent a { set command = "x"; skill-dirs "/etc/passwd" }"#,
        r#"agent a { set command = "x"; skill-dirs ".ssh/skills" }"#,
        r#"agent a { set command = "x"; skill-dirs "foo/.git/hooks" }"#,
        r#"agent a { set command = "x"; skill-dirs ".config/containers/skills" }"#,
        r#"agent a { set command = "x"; skill-dirs "a:b" }"#,
        r#"agent a { set command = "x"; skill-dirs "a,b" }"#,
        r#"agent a { set command = "x"; skill-dirs "." }"#,
        r#"agent a { set command = "x"; skill-dirs }"#,
    ] {
        assert!(eval(bad, None).is_err(), "expected error for: {bad}");
    }
}

#[test]
fn parses_and_unsets_project_skills_dir() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = eval(
        r#"
set skills_dir = "global-skills"
project p1 {
    set path = "repo1"
    set skills_dir = "proj-skills"
}
project p2 {
    set path = "repo2"
    set skills_dir = "temp"
    unset skills_dir
}
"#,
        Some(dir.path()),
    )
    .unwrap();
    assert_eq!(cfg.skills_dir, Some(dir.path().join("global-skills")));
    assert_eq!(
        cfg.projects["p1"].skills_dir,
        Some(dir.path().join("proj-skills"))
    );
    assert_eq!(cfg.projects["p2"].skills_dir, None);
}

#[test]
fn parses_and_unsets_sandbox_protect_git() {
    use crate::sandbox::SandboxGitProtection;

    let cfg = eval(
        r#"
sandbox s_ro {
    set driver = "podman"
    set image = "alpine:latest"
    set protect_git = "ro"
}
sandbox s_mask {
    set driver = "podman"
    set image = "alpine:latest"
    set protect_git = "mask"
}
sandbox s_reset {
    set driver = "podman"
    set image = "alpine:latest"
    set protect_git = "mask"
    unset protect_git
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        cfg.sandboxes["s_ro"].protect_git,
        Some(SandboxGitProtection::Ro)
    );
    assert_eq!(
        cfg.sandboxes["s_mask"].protect_git,
        Some(SandboxGitProtection::Mask)
    );
    assert_eq!(cfg.sandboxes["s_reset"].protect_git, None);

    assert!(
        eval(
            r#"
sandbox s_bad {
    set driver = "podman"
    set image = "alpine:latest"
    set protect_git = "bogus"
}
"#,
            None,
        )
        .is_err()
    );
}

#[test]
fn block_word_lists_preserve_unquoted_flag_equals_values() {
    let cfg = eval(
        r#"
agent a {
    set image = "localhost/a:latest"
    set command = "my-agent"
    args --color=never --flag="a b"
}
project p {
    set path = "/tmp/p"
    sandbox-allow cargo test --color=never
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(cfg.agents["a"].args, vec!["--color=never", "--flag=a b"]);
    assert_eq!(
        cfg.projects["p"].sandbox_allow_commands,
        vec![vec!["cargo", "test", "--color=never"]]
    );
}
