// SPDX-License-Identifier: GPL-2.0-or-later
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

fn devacp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_devacp")
}

fn init_git_repo(root: &Path, rel_file: &str, body: &str) {
    std::fs::create_dir_all(root).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "user.email", "test@example.com"]);
    let full = root.join(rel_file);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, body).unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-m", "initial commit"]);
}

#[test]
#[ignore = "requires podman"]
fn mcp_serve_handles_primary_and_ref_repo_with_clean_stdout_jsonrpc() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let ref_repo = tmp.path().join("kref");
    init_git_repo(&primary, "src/main.rs", "fn main() {}\n");
    init_git_repo(&ref_repo, "include/linux/ver.h", "#define LINUX_REL 6\n");

    let ref_arg = format!("kref={}", ref_repo.display());
    let mut child = Command::new(devacp_bin())
        .args(["mcp-serve", "--repo"])
        .arg(&primary)
        .args(["--ref", &ref_arg])
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "repo_inspect", "arguments": {"op": "overview"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "repo_read", "arguments": {"items": [{"repo": "kref", "path": "include/linux/ver.h", "start_line": 1, "end_line": 5}]}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "repo_read", "arguments": {"items": [{"repo": "kref", "path": ".git/config"}]}}}),
    ];

    for req in &requests {
        writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);

    let mut responses: Vec<Value> = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 {
        let trimmed = line.trim();
        assert!(!trimmed.is_empty());
        // Clean stdout invariant: every single line must be a valid JSON-RPC 2.0 frame.
        let parsed: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("non-JSON line on mcp-serve stdout ({trimmed:?}): {e}"));
        assert_eq!(parsed["jsonrpc"], "2.0");
        responses.push(parsed);
        line.clear();
    }

    let status = child.wait().unwrap();
    assert!(status.success(), "mcp-serve exited with {status}");
    assert_eq!(responses.len(), 5);

    let tools: Vec<&str> = responses[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tools.contains(&"repo_inspect"));
    assert!(!tools.contains(&"repo_edit"));
    assert!(!tools.contains(&"sandbox_exec"));

    assert_eq!(responses[2]["result"]["isError"], false);
    assert!(
        responses[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("kref")
    );

    assert_eq!(responses[3]["result"]["isError"], false);
    assert!(
        responses[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("LINUX_REL")
    );

    assert_eq!(responses[4]["result"]["isError"], true);
}

#[test]
fn ws_and_memory_cli_manage_worktrees_and_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo, "README.md", "hello\n");

    let wt_dest = tmp.path().join("repo-wt");
    let ws_new = Command::new(devacp_bin())
        .args(["ws", "new", "feat/cli-wt", "--path"])
        .arg(&wt_dest)
        .arg("--repo")
        .arg(&repo)
        .output()
        .unwrap();
    assert!(
        ws_new.status.success(),
        "ws new failed: {}",
        String::from_utf8_lossy(&ws_new.stderr)
    );
    assert!(wt_dest.exists());

    let ws_list = Command::new(devacp_bin())
        .args(["ws", "list", "--repo"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(ws_list.status.success());
    let list_stdout = String::from_utf8_lossy(&ws_list.stdout);
    assert!(list_stdout.contains("feat/cli-wt"), "got:\n{list_stdout}");

    let ws_list_fmt = Command::new(devacp_bin())
        .args([
            "ws",
            "list",
            "--format",
            "{path}\\t{branch}\\t{current}",
            "--repo",
        ])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(
        ws_list_fmt.status.success(),
        "ws list --format failed: {}",
        String::from_utf8_lossy(&ws_list_fmt.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ws_list_fmt.stdout).contains("feat/cli-wt\tno\n"),
        "got: {:?}",
        String::from_utf8_lossy(&ws_list_fmt.stdout)
    );

    let db_path = tmp.path().join("sessions.db");
    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        format!(
            "set sessions_db_path = \"{}\"\n",
            db_path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    let mem_set = Command::new(devacp_bin())
        .args([
            "memory",
            "set",
            "task-brief",
            "--title",
            "Goal",
            "--content",
            "Verify CLI memory store",
            "--tag",
            "brief",
            "--repo",
        ])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        mem_set.status.success(),
        "memory set failed: {}",
        String::from_utf8_lossy(&mem_set.stderr)
    );

    let mem_get = Command::new(devacp_bin())
        .args(["memory", "get", "task-brief", "--repo"])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(mem_get.status.success());
    assert!(String::from_utf8_lossy(&mem_get.stdout).contains("Verify CLI memory store"));

    let mem_list = Command::new(devacp_bin())
        .args([
            "memory",
            "list",
            "--format",
            "{key}\\t{title}|{src}|{{{tags}}}\\n",
            "--repo",
        ])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        mem_list.status.success(),
        "memory list --format failed: {}",
        String::from_utf8_lossy(&mem_list.stderr)
    );
    assert!(
        String::from_utf8_lossy(&mem_list.stdout).contains("task-brief\tGoal|user|{brief}\n"),
        "got: {:?}",
        String::from_utf8_lossy(&mem_list.stdout)
    );

    let long_title = "L".repeat(300);
    let mem_set_long = Command::new(devacp_bin())
        .args([
            "memory",
            "set",
            "long-title-note",
            "--title",
            &long_title,
            "--content",
            "long title storage",
            "--repo",
        ])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        mem_set_long.status.success(),
        "memory set (long title) failed: {}",
        String::from_utf8_lossy(&mem_set_long.stderr)
    );

    let mem_list_long = Command::new(devacp_bin())
        .args(["memory", "list", "--format", "{title}", "--repo"])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        mem_list_long.status.success(),
        "memory list (long title) failed: {}",
        String::from_utf8_lossy(&mem_list_long.stderr)
    );
    assert!(
        String::from_utf8_lossy(&mem_list_long.stdout).contains(&long_title),
        "long title truncated: {:?}",
        String::from_utf8_lossy(&mem_list_long.stdout)
    );

    let mem_list_bad_fmt = Command::new(devacp_bin())
        .args(["memory", "list", "--format", "{nope}", "--repo"])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(!mem_list_bad_fmt.status.success());
    assert!(
        String::from_utf8_lossy(&mem_list_bad_fmt.stderr).contains("Unknown format placeholder"),
        "got: {}",
        String::from_utf8_lossy(&mem_list_bad_fmt.stderr)
    );

    let mem_list_bad_escape = Command::new(devacp_bin())
        .args(["memory", "list", "--format", "{key}\\q", "--repo"])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(!mem_list_bad_escape.status.success());
    assert!(
        String::from_utf8_lossy(&mem_list_bad_escape.stderr).contains("Unknown escape"),
        "got: {}",
        String::from_utf8_lossy(&mem_list_bad_escape.stderr)
    );

    let mem_rm = Command::new(devacp_bin())
        .args(["memory", "rm", "task-brief", "--repo"])
        .arg(&repo)
        .arg("--config")
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(mem_rm.status.success());
}

#[test]
#[ignore = "requires podman and opencode container image"]
fn podman_opencode_http_e2e_check() {
    let opencode_image = std::env::var("DEVACP_E2E_OPENCODE_IMAGE")
        .unwrap_or_else(|_| "ghcr.io/anomalyco/opencode:latest".to_string());
    let alpine_image = std::env::var("DEVACP_E2E_ALPINE_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/alpine:3.20".to_string());

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ref_repo = tmp.path().join("kref");
    init_git_repo(&repo, "src/lib.rs", "pub fn ok() {}\n");
    init_git_repo(&ref_repo, "include/uapi.h", "#define OK 1\n");

    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        format!(
            "set default_agent = \"opencode\"\nset default_sandbox = \"build\"\nref add kref \"{}\"\nsource \"agents/*.rc\"\nsource \"sandboxes/*.rc\"\n",
            ref_repo.display()
        ),
    )
    .unwrap();

    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("opencode.rc"),
        format!(
            r#"
agent opencode {{
    set runtime = "podman"
    set image = "{opencode_image}"
    set command = "opencode"
    args "--print-logs" "acp"
    env OPENCODE_DISABLE_AUTOUPDATE = "1"
    env OPENCODE_DISABLE_MODELS_FETCH = "1"
    env OPENCODE_DISABLE_LSP_DOWNLOAD = "1"
    env OPENCODE_DISABLE_DEFAULT_PLUGINS = "1"
}}
"#
        ),
    )
    .unwrap();

    let sandboxes_dir = tmp.path().join("sandboxes");
    std::fs::create_dir_all(&sandboxes_dir).unwrap();
    std::fs::write(
        sandboxes_dir.join("build.rc"),
        format!(
            r#"
sandbox build {{
    set driver = "podman"
    set image = "{alpine_image}"
    set network = "none"
}}
"#
        ),
    )
    .unwrap();

    let out = Command::new(devacp_bin())
        .args([
            "check",
            "--agent",
            "opencode",
            "--sandbox",
            "build",
            "--mcp-transport",
            "http",
            "--config",
        ])
        .arg(&cfg_path)
        .arg("--repo")
        .arg(&repo)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "devacp check failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for expected in [
        "ACP initialized : OpenCode",
        "Embedded MCP    : http (http://127.0.0.1:",
        "Reference repo  : kref ->",
        "Sandbox         : build (podman, linux/",
        "Session created :",
    ] {
        assert!(
            stdout.contains(expected),
            "expected {expected:?} in output:\n{stdout}"
        );
    }
}

#[test]
fn sandbox_list_cli_runs_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(devacp_bin())
        .args(["sandbox", "list"])
        .env("XDG_STATE_HOME", tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "devacp sandbox list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("No sandbox state directories"));
}

#[test]
#[ignore = "requires podman"]
fn mcp_serve_edit_mode_exposes_edit_tools_and_blocks_git_internals() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo, "src/main.rs", "fn main() {}\n");

    let mut child = Command::new(devacp_bin())
        .args(["mcp-serve", "--repo"])
        .arg(&repo)
        .args(["--mcp-access", "edit"])
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "repo_read", "arguments": {"items": [{"path": ".git/config"}]}}}),
    ];

    for req in &requests {
        writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);

    let mut responses: Vec<Value> = Vec::new();
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap() > 0 {
        let trimmed = line.trim();
        assert!(!trimmed.is_empty());
        let parsed: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("non-JSON line on mcp-serve stdout ({trimmed:?}): {e}"));
        assert_eq!(parsed["jsonrpc"], "2.0");
        responses.push(parsed);
        line.clear();
    }

    let status = child.wait().unwrap();
    assert!(status.success(), "mcp-serve exited with {status}");
    assert_eq!(responses.len(), 3);

    let tools: Vec<&str> = responses[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tools.contains(&"repo_edit"), "missing repo_edit: {tools:?}");
    assert!(
        tools.contains(&"git_commit"),
        "missing git_commit: {tools:?}"
    );
    assert!(
        tools.contains(&"sandbox_exec"),
        "missing sandbox_exec: {tools:?}"
    );
    assert!(
        tools.contains(&"sandbox_job"),
        "missing sandbox_job: {tools:?}"
    );
    assert!(!tools.contains(&"repo_apply_patch"));
    assert_eq!(responses[2]["result"]["isError"], true);
}

#[cfg(unix)]
#[test]
#[ignore = "requires podman and alpine container image"]
fn devacp_check_runs_full_http_mcp_handshake_with_mock_acp_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ref_repo = tmp.path().join("kref");
    init_git_repo(&repo, "src/lib.rs", "pub fn ok() {}\n");
    init_git_repo(&ref_repo, "include/ver.h", "#define VER 1\n");

    let home = tmp.path().join("home");
    let capture_dir = home.join(".mock-capture");
    std::fs::create_dir_all(&capture_dir).unwrap();
    let capture_path = capture_dir.join("session-new.json");

    let mock_script = concat!(
        "IFS= read -r _init || exit 1; ",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentInfo\":{\"name\":\"mock-acp\",\"version\":\"1.0\"},\"agentCapabilities\":{\"mcpCapabilities\":{\"http\":true}}}}'; ",
        "IFS= read -r sess_req || exit 1; ",
        "printf '%s\\n' \"$sess_req\" > \"$MOCK_ACP_CAPTURE\"; ",
        "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessionId\":\"mock-sess-1\"}}'; ",
        "while IFS= read -r _rest; do :; done",
    );

    let alpine_image = std::env::var("DEVACP_E2E_ALPINE_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/alpine:3.20".to_string());

    let cfg_path = tmp.path().join("devacprc");
    let base_cfg = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/devacprc");
    std::fs::write(
        &cfg_path,
        format!(
            "source \"{}\"\n\
agent mock-acp {{\n\
    set runtime = \"podman\"\n\
    set image = \"{alpine_image}\"\n\
    set command = \"/bin/sh\"\n\
    args \"-c\" \"{}\"\n\
    dir \".mock-capture\"\n\
    env MOCK_ACP_CAPTURE = \"{}\"\n\
}}\n\
sandbox mock-sb {{\n\
    set driver = \"podman\"\n\
    set image = \"{alpine_image}\"\n\
}}\n",
            base_cfg.display(),
            mock_script.replace('\\', "\\\\").replace('"', "\\\""),
            capture_path.display(),
        ),
    )
    .unwrap();
    let ref_arg = format!("kref={}", ref_repo.display());

    // Preserve the host's rootless Podman image store while isolating HOME for
    // the agent's `.mock-capture` bind mount; otherwise `podman image inspect`
    // misses pre-pulled images and `podman run` re-pulls them into a temp dir.
    let host_xdg_data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".local/share"))
        });

    let mut cmd = Command::new(devacp_bin());
    cmd.args(["check", "--config"])
        .arg(&cfg_path)
        .args(["--repo"])
        .arg(&repo)
        .args([
            "--ref",
            &ref_arg,
            "--sandbox",
            "mock-sb",
            "--mcp-transport",
            "http",
            "--mcp-bind",
            "127.0.0.1:0",
            "--agent",
            "mock-acp",
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"));
    if let Some(ref data_home) = host_xdg_data_home {
        cmd.env("XDG_DATA_HOME", data_home);
    }
    let out = cmd.output().unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "devacp check failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("ACP initialized : mock-acp 1.0 (protocol v1)"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Embedded MCP    : http (http://127.0.0.1:"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Reference repo  : kref ->"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Sandbox         : mock-sb (podman,"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Session created : mock-sess-1"),
        "stdout:\n{stdout}"
    );

    let captured_raw = std::fs::read_to_string(&capture_path).unwrap();
    let captured: Value = serde_json::from_str(captured_raw.trim()).unwrap();
    let servers = captured["params"]["mcpServers"].as_array().unwrap();
    let mcp = servers
        .iter()
        .find(|s| s["name"] == "devacp-repo")
        .expect("missing devacp-repo server in session/new");
    assert_eq!(mcp["type"], "http");
    assert!(
        mcp["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    let has_bearer = mcp["headers"].as_array().unwrap().iter().any(|h| {
        h["name"] == "Authorization"
            && h["value"]
                .as_str()
                .is_some_and(|v| v.starts_with("Bearer "))
    });
    assert!(has_bearer, "missing Bearer Authorization header: {mcp}");
}

#[test]
fn sessions_cli_lists_empty_store_with_isolated_db() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("sessions.db");
    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        format!(
            "set sessions_db_path = \"{}\"\n",
            db_path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    let out = Command::new(devacp_bin())
        .args(["sessions", "--all", "--config"])
        .arg(&cfg_path)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "devacp sessions failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let fmt_out = Command::new(devacp_bin())
        .args(["sessions", "list", "--format", "{id}", "--all", "--config"])
        .arg(&cfg_path)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .output()
        .unwrap();
    assert!(
        fmt_out.status.success(),
        "devacp sessions list --format failed:\n{}",
        String::from_utf8_lossy(&fmt_out.stderr)
    );

    let bad_fmt = Command::new(devacp_bin())
        .args([
            "sessions", "list", "--format", "{nope}", "--all", "--config",
        ])
        .arg(&cfg_path)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .output()
        .unwrap();
    assert!(!bad_fmt.status.success());
    assert!(
        String::from_utf8_lossy(&bad_fmt.stderr).contains("Unknown format placeholder"),
        "got: {}",
        String::from_utf8_lossy(&bad_fmt.stderr)
    );
}
