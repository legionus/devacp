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
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 10);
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
