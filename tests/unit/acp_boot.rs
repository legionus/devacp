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
