// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn podman_http_bind_and_advertise_defaults_and_overrides() {
    assert_eq!(
        podman_http_bind_and_advertise(None, "127.0.0.1:0", None),
        ("127.0.0.1:0", None)
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("bridge"), "127.0.0.1:0", None),
        (
            "0.0.0.0:0",
            Some("http://host.containers.internal:{port}/mcp")
        )
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("bridge"), "10.0.2.2:8080", None),
        (
            "10.0.2.2:8080",
            Some("http://host.containers.internal:{port}/mcp")
        )
    );
    assert_eq!(
        podman_http_bind_and_advertise(
            Some("bridge"),
            "127.0.0.1:0",
            Some("http://custom.internal:{port}/mcp")
        ),
        ("127.0.0.1:0", Some("http://custom.internal:{port}/mcp"))
    );
    assert_eq!(
        podman_http_bind_and_advertise(Some("host"), "127.0.0.1:0", None),
        ("127.0.0.1:0", None)
    );
}

#[test]
fn is_loopback_http_url_detects_loopback_authorities() {
    assert!(is_loopback_http_url("http://127.0.0.1:1234/mcp"));
    assert!(is_loopback_http_url("http://localhost:8080/mcp"));
    assert!(is_loopback_http_url("http://[::1]:9000/mcp"));
    assert!(is_loopback_http_url("https://LOCALHOST/mcp"));
    assert!(!is_loopback_http_url(
        "http://host.containers.internal:1234/mcp"
    ));
    assert!(!is_loopback_http_url("http://10.88.0.1:1234/mcp"));
}

#[tokio::test]
async fn http_server_reuse_compatibility_checks_podman_host_and_ssh() {
    use crate::mcp::tools::McpToolContext;
    use crate::repo::RepoContext;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let repo = Arc::new(RepoContext::discover(Some(tmp.path())).unwrap());

    let host_srv = EmbeddedHttpMcp::start_with_context(
        Arc::clone(&repo),
        "127.0.0.1:0",
        None,
        McpToolContext::default(),
    )
    .await
    .unwrap();
    assert!(http_server_compatible_for_host(&host_srv, None));
    assert!(http_server_compatible_for_ssh(&host_srv, None));
    assert!(http_server_compatible_for_podman(&host_srv, None));
    assert!(http_server_compatible_for_podman(&host_srv, Some("host")));
    assert!(!http_server_compatible_for_podman(
        &host_srv,
        Some("bridge")
    ));
    host_srv.shutdown().await;

    let podman_srv = EmbeddedHttpMcp::start_with_context(
        Arc::clone(&repo),
        "0.0.0.0:0",
        Some("http://host.containers.internal:{port}/mcp"),
        McpToolContext::default(),
    )
    .await
    .unwrap();
    assert!(!http_server_compatible_for_podman(&podman_srv, None));
    assert!(http_server_compatible_for_podman(
        &podman_srv,
        Some("bridge")
    ));
    assert!(!http_server_compatible_for_podman(
        &podman_srv,
        Some("host")
    ));
    assert!(!http_server_compatible_for_host(&podman_srv, None));
    assert!(!http_server_compatible_for_ssh(&podman_srv, None));
    assert!(http_server_compatible_for_host(
        &podman_srv,
        Some("http://host.containers.internal:{port}/mcp")
    ));
    podman_srv.shutdown().await;
}

#[test]
fn build_embedded_mcp_descriptor_and_stderr_context_helpers() {
    use crate::refs::RefRepoRegistry;
    use crate::repo::RepoContext;
    use std::path::Path;

    let (_dir, repo) = crate::test_support::init_git_repo_ctx(&[("a.rs", "fn a() {}\n")]);
    let refs = RefRepoRegistry::default();
    let spec = build_embedded_mcp_descriptor(
        &repo,
        Some(Path::new("/etc/devacprc")),
        Some("opencode"),
        &refs,
        McpAccessMode::Edit,
        crate::config::McpIsolateMode::Off,
        None,
    )
    .unwrap();
    match spec {
        McpServerSpec::Stdio { name, args, .. } => {
            assert_eq!(name, "devacp-repo");
            assert!(args.iter().any(|a| a == "mcp-serve"));
            assert!(args.iter().any(|a| a == "/etc/devacprc"));
            assert!(args.iter().any(|a| a == "opencode"));
            assert!(args.iter().any(|a| a == "edit"));
        }
        other => panic!("expected stdio spec, got {other:?}"),
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(AcpEvent::StderrLine("\x1b[31mboom\x1b[0m".into()))
        .unwrap();
    tx.send(AcpEvent::StderrLine("   ".into())).unwrap();
    for i in 0..45 {
        tx.send(AcpEvent::StderrLine(format!("line-{i}"))).unwrap();
    }
    let lines = drain_recent_stderr(&mut rx);
    assert_eq!(lines.len(), MAX_STDERR_CONTEXT_LINES);
    assert_eq!(lines.last().map(String::as_str), Some("line-44"));

    let wrapped = append_stderr_context(anyhow!("failed"), &lines);
    assert!(wrapped.to_string().contains("Agent stderr:"));
    assert!(wrapped.to_string().contains("line-44"));
    assert_eq!(
        append_stderr_context(anyhow!("raw"), &[]).to_string(),
        "raw"
    );

    let _ = RepoContext::discover(Some(_dir.path())).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn boot_agent_covers_podman_ssh_errors_disabled_stdio_and_http_reuse() {
    use crate::config::AgentPreset;
    use crate::mcp::tools::McpToolContext;
    use crate::refs::RefRepoRegistry;
    use std::sync::Arc;

    let (_dir, repo) = crate::test_support::init_git_repo_arc(&[("lib.rs", "")]);

    // 1. Podman rejects stdio MCP and network=none.
    let mut podman = AgentPreset::host("agent", vec!["acp".into()]);
    podman.runtime = crate::config::AgentRuntime::Podman;
    podman.image = Some("img:latest".into());
    let err = boot_agent_reusing_mcp(
        Arc::clone(&repo),
        "p",
        &podman,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Stdio,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
        None,
    )
    .await
    .err()
    .unwrap();
    assert!(err.to_string().contains("Stdio MCP"));

    podman.network = Some("none".into());
    let err2 = boot_agent_reusing_mcp(
        Arc::clone(&repo),
        "p",
        &podman,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Http,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
        None,
    )
    .await
    .err()
    .unwrap();
    assert!(err2.to_string().contains("network=none"));

    // 2. SSH rejects stdio MCP.
    let mut ssh = AgentPreset::host("agent", vec!["acp".into()]);
    ssh.runtime = crate::config::AgentRuntime::Ssh;
    ssh.host = Some("example.com".into());
    let err3 = boot_agent_reusing_mcp(
        Arc::clone(&repo),
        "s",
        &ssh,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Stdio,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
        None,
    )
    .await
    .err()
    .unwrap();
    assert!(err3.to_string().contains("Stdio MCP"));

    // 3. attach_embedded_mcp covers disabled, stdio, and http.
    let init = InitializeResult {
        protocol_version: 1,
        agent_info: None,
        agent_capabilities: Default::default(),
        auth_methods: vec![],
    };
    let off = attach_embedded_mcp(
        Arc::clone(&repo),
        &init,
        McpAttachOptions {
            enabled: false,
            transport: McpTransportMode::Auto,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(off.label, "off");

    let stdio = attach_embedded_mcp(
        Arc::clone(&repo),
        &init,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Auto,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext {
                refs: Arc::new(RefRepoRegistry::default()),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    assert_eq!(stdio.label, "stdio");

    let http = attach_embedded_mcp(
        Arc::clone(&repo),
        &init,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Http,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(http.label, "http");

    // 4. Host mock agent boot reusing existing HTTP server.
    let spec_script = _dir.path().join("mock-boot-agent.sh");
    std::fs::write(
        &spec_script,
        concat!(
            "IFS= read -r _req\n",
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"mcpCapabilities\":{\"http\":true}}}}'\n",
            "IFS= read -r _hold || true\n",
        ),
    )
    .unwrap();
    let host = AgentPreset::host("/bin/sh", vec![spec_script.to_string_lossy().into_owned()]);
    let booted = boot_agent_reusing_mcp(
        Arc::clone(&repo),
        "mock",
        &host,
        McpAttachOptions {
            enabled: true,
            transport: McpTransportMode::Auto,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
        http.server,
    )
    .await
    .unwrap();
    assert_eq!(booted.attached.label, "http");
    booted.client.shutdown().await;
    shutdown_opt_server(booted.attached.server).await;

    // 5. Missing script / invalid init appends stderr context.
    let fail_script = _dir.path().join("mock-fail-agent.sh");
    std::fs::write(
        &fail_script,
        "printf '%s\\n' 'startup error detail' >&2\nexit 1\n",
    )
    .unwrap();
    let fail_host = AgentPreset::host("/bin/sh", vec![fail_script.to_string_lossy().into_owned()]);
    let boot_err = boot_agent_reusing_mcp(
        repo,
        "fail",
        &fail_host,
        McpAttachOptions {
            enabled: false,
            transport: McpTransportMode::Auto,
            bind: "127.0.0.1:0",
            advertise_url: None,
            isolate: crate::config::McpIsolateMode::Off,
            isolate_image: None,
            container_build: None,
            config_path: None,
            tool_ctx: McpToolContext::default(),
        },
        None,
    )
    .await
    .err()
    .unwrap();
    let msg = boot_err.to_string();
    assert!(!msg.is_empty());
}
