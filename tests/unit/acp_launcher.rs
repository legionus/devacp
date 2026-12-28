// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::config::{AgentDirMount, AgentRuntime};
use std::collections::HashMap;
use std::path::Path;

#[test]
fn host_launcher_passes_command_args_env_and_cwd() {
    let mut env = HashMap::new();
    env.insert("FOO".into(), "bar".into());
    let mut preset = AgentPreset::host("agy", vec!["acp".into(), "--verbose".into()]);
    preset.env = env;

    let spec = build_agent_launch_spec("agy", &preset, Path::new("/work/repo"), None).unwrap();
    assert_eq!(spec.program, "agy");
    assert_eq!(spec.args, vec!["acp", "--verbose"]);
    assert_eq!(spec.env.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(spec.cwd, Path::new("/work/repo"));
    assert!(spec.podman_container_name.is_none());
}

#[test]
fn podman_launcher_isolates_repo_mounts_auth_and_sets_entrypoint() {
    let preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Podman,
        image: Some("ghcr.io/example/opencode:latest".into()),
        host: None,
        command: "opencode".into(),
        args: vec!["acp".into()],
        login_args: Vec::new(),
        env: HashMap::from([("OPENAI_API_KEY".into(), "sk-test".into())]),
        dirs: vec![
            AgentDirMount {
                path: PathBuf::from(".local/share/opencode"),
                read_only: false,
            },
            AgentDirMount {
                path: PathBuf::from(".config/opencode"),
                read_only: true,
            },
        ],
        skill_dirs: Vec::new(),
        network: Some("bridge".into()),
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };

    let spec = build_podman_launch_spec(
        "opencode_podman",
        &preset,
        Path::new("/srv/linux"),
        Some(Path::new("/home/alice")),
    )
    .unwrap();

    assert_eq!(spec.program, "podman");
    let container_name = spec.podman_container_name.clone().unwrap();
    assert!(container_name.starts_with("devacp-agent-"));
    let suffix = container_name.strip_prefix("devacp-agent-").unwrap();
    assert!(
        uuid::Uuid::parse_str(suffix).is_ok(),
        "invalid uuid: {suffix}"
    );
    assert!(
        spec.args
            .windows(2)
            .any(|w| w == ["--name", &container_name])
    );
    assert!(spec.args.windows(2).any(|w| {
        w[0] == "--tmpfs" && w[1] == "/srv/linux:rw,noexec,nosuid,notmpcopyup,size=16m,mode=1777"
    }));
    assert!(spec.args.windows(2).any(|w| w == ["--network", "bridge"]));
    assert!(
        spec.args
            .windows(2)
            .any(|w| w == ["-e", "HOME=/home/alice"])
    );
    assert!(spec.args.windows(2).any(|w| {
        w == [
            "-v",
            "/home/alice/.local/share/opencode:/home/alice/.local/share/opencode:rw",
        ]
    }));
    assert!(spec.args.windows(2).any(|w| {
        w == [
            "-v",
            "/home/alice/.config/opencode:/home/alice/.config/opencode:ro",
        ]
    }));
    assert!(
        spec.args
            .windows(2)
            .any(|w| w == ["-e", "OPENAI_API_KEY=sk-test"])
    );
    // Must not bind-mount the actual repo source directory or any UDS socket.
    assert!(
        !spec
            .args
            .iter()
            .any(|a| a.starts_with("/srv/linux:") && !a.contains("noexec"))
    );
    assert!(!spec.args.iter().any(|a| a.contains("mcp.sock")));

    // Non-empty command clears image ENTRYPOINT before `<image> <command> <args...>`.
    let tail = &spec.args[spec.args.len() - 5..];
    assert_eq!(
        tail,
        [
            "--entrypoint",
            "",
            "ghcr.io/example/opencode:latest",
            "opencode",
            "acp",
        ]
    );
}

#[test]
fn podman_launcher_omits_entrypoint_override_when_command_is_empty() {
    let preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Podman,
        image: Some("ghcr.io/anomalyco/opencode:latest".into()),
        host: None,
        command: String::new(),
        args: vec!["acp".into()],
        login_args: Vec::new(),
        env: HashMap::new(),
        dirs: Vec::new(),
        skill_dirs: Vec::new(),
        network: None,
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };

    let spec = build_podman_launch_spec("opencode_podman", &preset, Path::new("/srv/linux"), None)
        .unwrap();
    assert!(!spec.args.iter().any(|a| a == "--entrypoint"));
    assert!(spec.args.windows(2).any(|w| w == ["--network", "host"]));
    let tail = &spec.args[spec.args.len() - 2..];
    assert_eq!(tail, ["ghcr.io/anomalyco/opencode:latest", "acp"]);
}

#[test]
fn ssh_launcher_forwards_http_port_and_quotes_remote_command() {
    let preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Ssh,
        image: None,
        host: Some("dev-box.internal".into()),
        command: "opencode".into(),
        args: vec!["acp".into(), "--flag".into(), "it's ok".into()],
        login_args: Vec::new(),
        env: HashMap::from([("TOKEN".into(), "a b'c".into())]),
        dirs: Vec::new(),
        skill_dirs: Vec::new(),
        network: None,
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };

    let spec = build_ssh_launch_spec(&preset, Path::new("/srv/repo"), Some(41234)).unwrap();
    assert_eq!(spec.program, "ssh");
    assert!(spec.args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(
        spec.args
            .windows(2)
            .any(|w| w == ["-o", "ExitOnForwardFailure=yes"])
    );
    assert!(
        spec.args
            .windows(2)
            .any(|w| w == ["-R", "127.0.0.1:41234:127.0.0.1:41234"])
    );
    let remote = spec.args.last().unwrap();
    assert!(remote.contains("export TOKEN='a b'\\''c'"));
    assert!(remote.contains("exec 'opencode' 'acp' '--flag' 'it'\\''s ok'"));

    // Without forward port (e.g. explicit --mcp-advertise-url or --no-mcp), no -R is passed.
    let no_fwd = build_ssh_launch_spec(&preset, Path::new("/srv/repo"), None).unwrap();
    assert!(!no_fwd.args.iter().any(|a| a == "-R"));
}

#[test]
fn build_agent_login_spec_supports_podman_host_ssh_and_rejects_empty() {
    let mut host_preset = AgentPreset::host("agy", vec!["acp".into()]);
    assert!(build_agent_login_spec("agy", &host_preset).is_err());

    host_preset.login_args = vec!["acp".into(), "--login".into()];
    let host_spec = build_agent_login_spec("agy", &host_preset).unwrap();
    assert_eq!(host_spec.program, "agy");
    assert_eq!(host_spec.args, vec!["acp", "--login"]);

    let podman_preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Podman,
        image: Some("localhost/agy:latest".into()),
        host: None,
        command: String::new(),
        args: vec!["acp".into()],
        login_args: vec!["acp".into(), "--login".into()],
        env: HashMap::from([("FOO".into(), "bar".into())]),
        dirs: vec![
            AgentDirMount {
                path: PathBuf::from(".gemini"),
                read_only: true,
            },
            AgentDirMount {
                path: PathBuf::from(".config/agy"),
                read_only: false,
            },
        ],
        skill_dirs: Vec::new(),
        network: None,
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };
    let podman_spec =
        build_podman_login_spec("agy_podman", &podman_preset, Some(Path::new("/home/alice")))
            .unwrap();
    assert_eq!(podman_spec.program, "podman");
    assert!(podman_spec.args.contains(&"-it".to_string()));
    assert!(podman_spec.args.contains(&"--rm".to_string()));
    assert!(podman_spec.args.contains(&"--init".to_string()));
    assert!(
        podman_spec
            .args
            .windows(2)
            .any(|w| w == ["--network", "host"])
    );
    assert!(!podman_spec.args.contains(&"--tmpfs".to_string()));
    assert!(
        podman_spec
            .args
            .windows(2)
            .any(|w| w == ["-e", "HOME=/home/alice"])
    );
    // All dirs (including read_only: true) are mounted :rw during login.
    assert!(
        podman_spec
            .args
            .windows(2)
            .any(|w| w == ["-v", "/home/alice/.gemini:/home/alice/.gemini:rw"])
    );
    assert!(
        podman_spec
            .args
            .windows(2)
            .any(|w| w == ["-v", "/home/alice/.config/agy:/home/alice/.config/agy:rw"])
    );
    assert!(podman_spec.args.windows(2).any(|w| w == ["-e", "FOO=bar"]));
    let tail = &podman_spec.args[podman_spec.args.len() - 3..];
    assert_eq!(tail, ["localhost/agy:latest", "acp", "--login"]);

    let ssh_preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Ssh,
        image: None,
        host: Some("dev-box".into()),
        command: "agy".into(),
        args: vec!["acp".into()],
        login_args: vec!["acp".into(), "--login".into()],
        env: HashMap::new(),
        dirs: Vec::new(),
        skill_dirs: Vec::new(),
        network: None,
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };
    let ssh_spec = build_agent_login_spec("agy_ssh", &ssh_preset).unwrap();
    assert_eq!(ssh_spec.program, "ssh");
    assert!(ssh_spec.args.contains(&"-t".to_string()));
    assert!(!ssh_spec.args.contains(&"-R".to_string()));
    assert!(
        ssh_spec
            .args
            .last()
            .unwrap()
            .contains("exec 'agy' 'acp' '--login'")
    );
}

#[test]
fn ollama_launcher_builds_typed_cli_flags() {
    let mut preset = AgentPreset::host("", vec!["--extra".into()]);
    preset.runtime = AgentRuntime::Ollama;
    preset.ollama.url = Some("http://127.0.0.1:11434".into());
    preset.ollama.model = Some("qwen4:35b-a3b".into());
    preset.ollama.num_ctx = Some(65_536);
    preset.ollama.thinking = Some("high".into());
    preset.ollama.keep_alive = Some("10m".into());
    preset.ollama.temperature = Some("0.2".into());
    preset.ollama.max_steps = Some(25);
    preset.ollama.api_key_env = Some("OLLAMA_API_KEY".into());

    let spec = build_ollama_launch_spec_with_program(
        "/usr/bin/devacp-provider-ollama".into(),
        &preset,
        Path::new("/work/repo"),
    );
    assert_eq!(spec.program, "/usr/bin/devacp-provider-ollama");
    assert_eq!(
        spec.args,
        vec![
            "--url",
            "http://127.0.0.1:11434",
            "--model",
            "qwen4:35b-a3b",
            "--num-ctx",
            "65536",
            "--thinking",
            "high",
            "--keep-alive",
            "10m",
            "--temperature",
            "0.2",
            "--max-steps",
            "25",
            "--api-key-env",
            "OLLAMA_API_KEY",
            "--extra",
        ]
    );
    assert_eq!(spec.cwd, Path::new("/work/repo"));
    assert!(spec.podman_container_name.is_none());
    assert!(build_agent_login_spec("ollama", &preset).is_err());
}

#[test]
fn ensure_agent_dirs_creates_missing_dirs_for_host_and_podman_only() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();

    let mut host_preset = AgentPreset::host("opencode", vec!["acp".into()]);
    host_preset.dirs = vec![AgentDirMount {
        path: PathBuf::from(".local/share/opencode"),
        read_only: false,
    }];
    ensure_agent_dirs_exist_in(&host_preset, Some(home)).unwrap();
    assert!(home.join(".local/share/opencode").is_dir());

    let mut podman_preset = host_preset.clone();
    podman_preset.runtime = AgentRuntime::Podman;
    podman_preset.image = Some("localhost/devacp-agent-opencode:latest".into());
    podman_preset.dirs = vec![AgentDirMount {
        path: PathBuf::from(".config/opencode"),
        read_only: true,
    }];
    ensure_agent_dirs_exist_in(&podman_preset, Some(home)).unwrap();
    assert!(home.join(".config/opencode").is_dir());

    let mut ssh_preset = host_preset;
    ssh_preset.runtime = AgentRuntime::Ssh;
    ssh_preset.host = Some("devbox".into());
    ssh_preset.dirs = vec![AgentDirMount {
        path: PathBuf::from(".should-not-create"),
        read_only: false,
    }];
    ensure_agent_dirs_exist_in(&ssh_preset, Some(home)).unwrap();
    assert!(!home.join(".should-not-create").exists());
}

#[test]
fn podman_launcher_masks_skill_dirs_with_ro_tmpfs_and_skips_missing_under_ro_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    std::fs::create_dir_all(home.join(".config/opencode/skills")).unwrap();

    let preset = AgentPreset {
        description: None,
        runtime: AgentRuntime::Podman,
        image: Some("localhost/opencode:latest".into()),
        host: None,
        command: "opencode".into(),
        args: vec!["acp".into()],
        login_args: vec!["auth".into(), "login".into()],
        env: HashMap::new(),
        dirs: vec![
            AgentDirMount {
                path: PathBuf::from(".local/share/opencode"),
                read_only: false,
            },
            AgentDirMount {
                path: PathBuf::from(".config/opencode"),
                read_only: true,
            },
        ],
        skill_dirs: vec![
            PathBuf::from(".config/opencode/skills"),
            PathBuf::from(".config/opencode/commands"),
            PathBuf::from(".local/share/opencode/skills"),
            PathBuf::from(".agents/skills"),
        ],
        network: None,
        message_format: None,
        acp_version: None,
        ollama: crate::config::OllamaAgentConfig::default(),
    };

    let spec = build_podman_launch_spec(
        "opencode-podman",
        &preset,
        Path::new("/srv/repo"),
        Some(home),
    )
    .unwrap();
    let has_tmpfs = |rel: &str| {
        let expected = format!(
            "{}:ro,noexec,nosuid,notmpcopyup,size=1m,mode=0555",
            home.join(rel).display()
        );
        spec.args
            .windows(2)
            .any(|w| w[0] == "--tmpfs" && w[1] == expected)
    };
    assert!(has_tmpfs(".config/opencode/skills"));
    assert!(!has_tmpfs(".config/opencode/commands"));
    assert!(has_tmpfs(".local/share/opencode/skills"));
    assert!(has_tmpfs(".agents/skills"));

    // Login spec must not mask skill_dirs.
    let login_spec = build_podman_login_spec("opencode-podman", &preset, Some(home)).unwrap();
    assert!(!login_spec.args.iter().any(|a| a == "--tmpfs"));

    // Host launch ignores skill_dirs.
    let mut host_preset = AgentPreset::host("opencode", vec!["acp".into()]);
    host_preset.skill_dirs = preset.skill_dirs;
    let host_spec =
        build_agent_launch_spec("opencode", &host_preset, Path::new("/srv/repo"), None).unwrap();
    assert_eq!(host_spec.program, "opencode");
    assert_eq!(host_spec.args, vec!["acp"]);
}
