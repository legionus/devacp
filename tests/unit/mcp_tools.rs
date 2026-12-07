// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use std::process::Command;

fn setup_sample_git_repo() -> (tempfile::TempDir, RepoContext) {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);

    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/helper.rs"),
        "pub fn compute_answer() -> i32 {\n    42\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "mod helper;\n\nfn main() {\n    println!(\"{}\", helper::compute_answer());\n}\n",
    )
    .unwrap();

    run(&["add", "."]);
    run(&["commit", "-m", "initial commit"]);

    std::fs::write(
        dir.path().join("src/helper.rs"),
        "pub fn compute_answer() -> i32 {\n    43\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "todo item\n").unwrap();

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    (dir, repo)
}

#[test]
fn all_nine_tools_execute_against_git_repo() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);
    assert_eq!(reg.descriptors().len(), 9);

    let overview = reg.call_tool("repo_overview", json!({})).unwrap();
    assert!(overview.contains("Git repo: true"));
    assert!(overview.contains("Cargo.toml"));

    let tree = reg
        .call_tool("repo_tree", json!({ "max_depth": 3 }))
        .unwrap();
    assert!(tree.contains("src/main.rs"));

    let search = reg
        .call_tool("repo_search", json!({ "query": "compute_answer" }))
        .unwrap();
    assert!(search.contains("src/main.rs"));
    assert!(search.contains("src/helper.rs"));

    let syms = reg
        .call_tool("repo_symbols", json!({ "path": "src/helper.rs" }))
        .unwrap();
    assert!(syms.contains("compute_answer"));

    let ctx = reg
        .call_tool(
            "repo_read_context",
            json!({ "path": "src/helper.rs", "symbol": "compute_answer" }),
        )
        .unwrap();
    assert!(ctx.contains("43"));

    let status = reg.call_tool("repo_git_status", json!({})).unwrap();
    assert!(status.contains("src/helper.rs"));
    assert!(status.contains("notes.txt"));

    let diff = reg.call_tool("repo_git_diff", json!({})).unwrap();
    assert!(diff.contains("-    42"));
    assert!(diff.contains("+    43"));

    let log = reg.call_tool("repo_git_log", json!({ "limit": 5 })).unwrap();
    assert!(log.contains("initial commit"));

    let related = reg
        .call_tool("repo_related_files", json!({ "path": "src/main.rs" }))
        .unwrap();
    assert!(related.contains("src/helper.rs"));
}

#[test]
fn rejects_path_traversal_in_tools() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);
    let err = reg
        .call_tool("repo_read_context", json!({ "path": "../../etc/passwd" }))
        .unwrap_err();
    assert!(err.to_string().contains("escapes repository root"));
}

#[test]
fn blocks_git_internals_and_git_flag_injection() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);

    let err = reg
        .call_tool("repo_read_context", json!({ "path": ".git/config" }))
        .unwrap_err();
    assert!(err.to_string().contains(".git internals"));

    let err_syms = reg
        .call_tool("repo_symbols", json!({ "path": ".git/HEAD" }))
        .unwrap_err();
    assert!(err_syms.to_string().contains(".git internals"));

    let err_diff1 = reg
        .call_tool("repo_git_diff", json!({ "base": "--output=/tmp/pwn" }))
        .unwrap_err();
    assert!(err_diff1.to_string().contains("leading '-'"));

    let err_diff2 = reg
        .call_tool("repo_git_diff", json!({ "base": "--no-index" }))
        .unwrap_err();
    assert!(err_diff2.to_string().contains("leading '-'"));
}
