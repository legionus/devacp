// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use tokio::io::BufReader;

#[tokio::test]
async fn mcp_stdio_initialize_list_and_call() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("hello.rs"), "pub fn hello() {}\n").unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"repo_symbols","arguments":{"path":"hello.rs"}}}"#,
        "\n"
    );

    let reader = BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_mcp_io(repo, reader, &mut output).await.unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let lines: Vec<Value> = out_str
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "devacp-repo");
    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 5);
    assert_eq!(lines[2]["id"], 3);
    assert_eq!(lines[2]["result"]["isError"], false);
    let text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("hello"));
}

#[tokio::test]
async fn mcp_stdio_rejects_oversized_line_and_recovers() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let huge = "a".repeat(MAX_RPC_LINE_BYTES + 128);
    let input = format!(
        "{huge}\n{}\n",
        r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#
    );

    let reader = BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_mcp_io(repo, reader, &mut output).await.unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let lines: Vec<Value> = out_str
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["error"]["code"], -32600);
    assert_eq!(lines[1]["id"], 7);
    assert_eq!(lines[1]["result"], serde_json::json!({}));
}

#[tokio::test]
async fn mcp_stdio_returns_is_error_on_third_identical_read_only_call() {
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX};

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("hello.rs"), "pub fn hello() {}\n").unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();

    let call = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"repo_symbols","arguments":{"path":"hello.rs"}}}"#;
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
    let c1 = call.replace("\"id\":10", "\"id\":2");
    let c2 = call.replace("\"id\":10", "\"id\":3");
    let c3 = call.replace("\"id\":10", "\"id\":4");
    let input = format!("{init}\n{c1}\n{c2}\n{c3}\n");

    let reader = BufReader::new(input.as_bytes());
    let mut output: Vec<u8> = Vec::new();
    run_mcp_io(repo, reader, &mut output).await.unwrap();

    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    assert!(
        lines[0]["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Do not repeat identical read-only calls")
    );
    assert_eq!(lines[1]["result"]["isError"], false);
    assert_eq!(lines[2]["result"]["isError"], false);
    assert!(
        lines[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(LOOP_WARN_PREFIX)
    );
    assert_eq!(lines[3]["result"]["isError"], true);
    let err_txt = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(err_txt.starts_with(LOOP_ERROR_PREFIX), "got: {err_txt}");
    assert!(!err_txt.contains("pub fn hello"));
}

#[tokio::test]
async fn mcp_exposes_annotations_and_dynamic_instructions() {
    use crate::config::{McpAccessMode, MemoryConfig};
    use crate::mcp::tools::McpStoreContext;
    use crate::refs::{RefRepoConfig, RefRepoRegistry};
    use crate::sessions::SessionStore;
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let repo_ro = RepoContext::discover(Some(tmp.path())).unwrap();
    let init_and_list = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n"
    );

    let mut out_ro: Vec<u8> = Vec::new();
    run_mcp_io(
        repo_ro,
        BufReader::new(init_and_list.as_bytes()),
        &mut out_ro,
    )
    .await
    .unwrap();
    let lines_ro: Vec<Value> = String::from_utf8(out_ro)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let instr_ro = lines_ro[0]["result"]["instructions"].as_str().unwrap();
    assert!(instr_ro.contains("repo_inspect"));
    assert!(!instr_ro.contains("Refs are listed"));
    assert!(!instr_ro.contains("memory("));
    assert!(!instr_ro.contains("session("));
    assert!(!instr_ro.contains("repo_edit"));
    assert!(!instr_ro.contains("sandbox_exec"));

    for tool in lines_ro[1]["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["idempotentHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
    }

    // Now enable refs, sessions, writable memory, and Edit mode.
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(ref_dir.path().join("r.txt"), "ref\n").unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "ref1".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: None,
            mount_in_sandbox: false,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();
    let ctx = McpToolContext {
        store: Some(McpStoreContext::with_agent_label(
            store,
            true,
            MemoryConfig {
                enabled: true,
                allow_agent_write: true,
                ..Default::default()
            },
            "test",
        )),
        refs,
        access_mode: McpAccessMode::Edit,
        ..Default::default()
    };
    let repo_full = Arc::new(RepoContext::discover(Some(tmp.path())).unwrap());
    let mut out_full: Vec<u8> = Vec::new();
    run_mcp_io_with_context(
        repo_full,
        ctx,
        BufReader::new(init_and_list.as_bytes()),
        &mut out_full,
    )
    .await
    .unwrap();
    let lines_full: Vec<Value> = String::from_utf8(out_full)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let instr_full = lines_full[0]["result"]["instructions"].as_str().unwrap();
    assert!(instr_full.contains("Refs are listed"));
    assert!(instr_full.contains("memory(list/search/get)"));
    assert!(instr_full.contains("memory(save/delete)"));
    assert!(instr_full.contains("session(search/read)"));
    assert!(instr_full.contains("repo_edit"));
    assert!(instr_full.contains("sandbox_exec"));

    let tools_full = lines_full[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_full.len(), 11);
    let find_tool = |n: &str| tools_full.iter().find(|t| t["name"] == n).unwrap();
    assert_eq!(
        find_tool("repo_search")["annotations"]["readOnlyHint"],
        true
    );
    assert_eq!(
        find_tool("sandbox_job")["annotations"]["readOnlyHint"],
        false
    );
    assert_eq!(find_tool("repo_edit")["annotations"]["readOnlyHint"], false);
    assert_eq!(
        find_tool("repo_edit")["annotations"]["destructiveHint"],
        true
    );
    assert_eq!(find_tool("memory")["annotations"]["readOnlyHint"], false);
    assert_eq!(find_tool("memory")["annotations"]["idempotentHint"], true);
    assert_eq!(find_tool("memory")["annotations"]["destructiveHint"], false);
    assert_eq!(
        find_tool("sandbox_exec")["annotations"]["openWorldHint"],
        true
    );
}

#[tokio::test]
async fn process_jsonrpc_message_distinguishes_null_id_from_notification() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = RepoContext::discover(Some(tmp.path())).unwrap();
    let reg = Arc::new(ToolRegistry::new(repo));

    // Omitted `id` is a notification -> no response.
    let notif = process_jsonrpc_message(
        Arc::clone(&reg),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert!(notif.is_none());

    // Explicit `"id": null` is an invalid request -> JSON-RPC -32600 error.
    let null_id = process_jsonrpc_message(
        Arc::clone(&reg),
        r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
    )
    .await
    .expect("explicit null id must return error response");
    assert_eq!(null_id["error"]["code"], -32600);
    assert_eq!(null_id["id"], Value::Null);
}
