// SPDX-License-Identifier: GPL-2.0-or-later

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
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "repo_refs_list", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "repo_read_context", "arguments": {"repo": "kref", "path": "include/linux/ver.h", "start_line": 1, "end_line": 5}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "repo_read_context", "arguments": {"repo": "kref", "path": ".git/config"}}}),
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
    assert!(tools.contains(&"repo_refs_list"));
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
#[ignore = "requires podman, opencode container image, and network access"]
fn podman_opencode_http_e2e_check() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ref_repo = tmp.path().join("kref");
    init_git_repo(&repo, "src/lib.rs", "pub fn ok() {}\n");
    init_git_repo(&ref_repo, "include/uapi.h", "#define OK 1\n");

    let cfg_path = tmp.path().join("devacprc");
    std::fs::write(
        &cfg_path,
        format!(
            "set default_agent = \"opencode\"\nset default_sandbox = \"build\"\nref add kref \"{}\"\n",
            ref_repo.display()
        ),
    )
    .unwrap();

    let agents_dir = tmp.path().join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("opencode.toml"),
        r#"
name = "opencode"
runtime = "podman"
image = "ghcr.io/anomalyco/opencode:latest"
command = "opencode"
args = ["acp"]
"#,
    )
    .unwrap();

    let sandboxes_dir = tmp.path().join("sandboxes");
    std::fs::create_dir_all(&sandboxes_dir).unwrap();
    std::fs::write(
        sandboxes_dir.join("build.toml"),
        r#"
name = "build"
driver = "podman"
image = "docker.io/library/alpine:3.20"
network = "none"
"#,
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
            "--agents-dir",
        ])
        .arg(&agents_dir)
        .arg("--sandboxes-dir")
        .arg(&sandboxes_dir)
        .arg("--config")
        .arg(&cfg_path)
        .arg("--repo")
        .arg(&repo)
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "devacp check failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Embedded MCP    : http"),
        "expected HTTP MCP output:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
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
