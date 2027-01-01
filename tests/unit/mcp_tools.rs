// SPDX-License-Identifier: GPL-2.0-or-later

use super::format::MAX_TOOL_OUTPUT_BYTES;
use super::*;
use std::process::Command;

fn setup_sample_git_repo() -> (tempfile::TempDir, RepoContext) {
    let (dir, repo) = crate::test_support::init_git_repo_ctx(&[
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/helper.rs",
            "pub fn compute_answer() -> i32 {\n    42\n}\n",
        ),
        (
            "src/main.rs",
            "mod helper;\n\nfn main() {\n    println!(\"{}\", helper::compute_answer());\n}\n",
        ),
    ]);

    std::fs::write(
        dir.path().join("src/helper.rs"),
        "pub fn compute_answer() -> i32 {\n    43\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "todo item\n").unwrap();

    (dir, repo)
}

#[test]
fn all_five_base_tools_execute_against_git_repo() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);
    assert_eq!(reg.descriptors().len(), 5);
    assert_eq!(reg.call_count(), 0);

    let overview = reg
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .unwrap();
    assert!(overview.contains("git=true"));
    assert!(overview.contains("Cargo.toml"));

    let tree = reg
        .call_tool("repo_inspect", json!({ "op": "tree", "max_depth": 3 }))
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
            "repo_read",
            json!({ "items": [{ "path": "src/helper.rs", "symbol": "compute_answer" }] }),
        )
        .unwrap();
    assert!(ctx.contains("43"));

    let status = reg
        .call_tool("repo_git", json!({ "op": "status" }))
        .unwrap();
    assert!(status.contains("src/helper.rs"));
    assert!(status.contains("notes.txt"));

    let diff = reg.call_tool("repo_git", json!({ "op": "diff" })).unwrap();
    assert!(diff.contains("-    42"));
    assert!(diff.contains("+    43"));

    let show = reg.call_tool("repo_git", json!({ "op": "show" })).unwrap();
    assert!(show.contains("initial"));
    assert!(show.contains("src/helper.rs"));
    assert!(show.contains("+    42"));

    let show_stat_only = reg
        .call_tool(
            "repo_git",
            json!({ "op": "show", "rev": "HEAD", "stat_only": true }),
        )
        .unwrap();
    assert!(show_stat_only.contains("initial"));
    assert!(show_stat_only.contains("src/helper.rs"));
    assert!(!show_stat_only.contains("diff --git"));

    let show_path = reg
        .call_tool("repo_git", json!({ "op": "show", "path": "src/helper.rs" }))
        .unwrap();
    assert!(show_path.contains("src/helper.rs"));
    assert!(!show_path.contains("Cargo.toml"));

    let log = reg
        .call_tool("repo_git", json!({ "op": "log", "limit": 5 }))
        .unwrap();
    assert!(log.contains("initial"));

    let related = reg
        .call_tool(
            "repo_inspect",
            json!({ "op": "related", "path": "src/main.rs" }),
        )
        .unwrap();
    assert!(related.contains("src/helper.rs"));

    assert_eq!(reg.call_count(), 12);
    let err_unknown = reg.call_tool("nonexistent_tool", json!({})).unwrap_err();
    assert!(matches!(err_unknown, ToolError::UnknownTool(_)));
    assert_eq!(reg.call_count(), 12);
}

#[test]
fn rejects_path_traversal_in_tools() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);
    let err = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "../../etc/passwd" }] }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("escapes repository root"));
}

#[test]
fn blocks_git_internals_and_git_flag_injection() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);

    let err = reg
        .call_tool("repo_read", json!({ "items": [{ "path": ".git/config" }] }))
        .unwrap_err();
    assert!(err.to_string().contains(".git internals"));

    let err_syms = reg
        .call_tool("repo_symbols", json!({ "path": ".git/HEAD" }))
        .unwrap_err();
    assert!(err_syms.to_string().contains(".git internals"));

    let err_diff1 = reg
        .call_tool(
            "repo_git",
            json!({ "op": "diff", "rev": "--output=/tmp/pwn" }),
        )
        .unwrap_err();
    assert!(err_diff1.to_string().contains("leading '-'"));

    let err_diff2 = reg
        .call_tool("repo_git", json!({ "op": "diff", "rev": "--no-index" }))
        .unwrap_err();
    assert!(err_diff2.to_string().contains("leading '-'"));

    let err_show_flag = reg
        .call_tool(
            "repo_git",
            json!({ "op": "show", "rev": "--output=/tmp/pwn" }),
        )
        .unwrap_err();
    assert!(err_show_flag.to_string().contains("leading '-'"));

    let err_show_colon = reg
        .call_tool(
            "repo_git",
            json!({ "op": "show", "rev": "HEAD:Cargo.toml" }),
        )
        .unwrap_err();
    assert!(err_show_colon.to_string().contains("object syntax"));

    let err_show_git = reg
        .call_tool("repo_git", json!({ "op": "show", "path": ".git/config" }))
        .unwrap_err();
    assert!(err_show_git.to_string().contains(".git internals"));

    let err_show_traversal = reg
        .call_tool(
            "repo_git",
            json!({ "op": "show", "path": "../../etc/passwd" }),
        )
        .unwrap_err();
    assert!(
        err_show_traversal
            .to_string()
            .contains("escapes repository root")
    );
}

#[test]
fn searches_and_reads_past_sessions_strictly_within_current_repo() {
    use crate::sessions::{CreateSessionParams, SessionRecord, SessionStore};

    let (_dir, repo) = setup_sample_git_repo();
    let other_dir = tempfile::tempdir().unwrap();
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "1000-curr".into(),
            parent_session_id: None,
            repo_root: repo.root.to_string_lossy().into_owned(),
            repo_name: repo.repo_name(),
            git_branch: "master".into(),
            agent: "opencode".into(),
            model: "claude".into(),
            mode: "build".into(),
            sandbox: String::new(),
            acp_session_id: "acp_1".into(),
            title: "Parser refactor".into(),
            ts: 1000,
        })
        .unwrap();
    store
        .append_event(
            "1000-curr",
            &SessionRecord::UserMessage {
                ts: 1001,
                text: "Explain compute_answer edge cases".into(),
            },
        )
        .unwrap();
    store
        .append_event(
            "1000-curr",
            &SessionRecord::AssistantMessage {
                ts: 1002,
                text: "It returns 43 after editing helper.rs".into(),
            },
        )
        .unwrap();
    store
        .set_session_tags("1000-curr", &["parser".into()])
        .unwrap();

    store
        .create_session(&CreateSessionParams {
            id: "2000-foreign".into(),
            parent_session_id: None,
            repo_root: other_dir.path().to_string_lossy().into_owned(),
            repo_name: "foreign".into(),
            git_branch: "main".into(),
            agent: "agy".into(),
            model: "gemini".into(),
            mode: "default".into(),
            sandbox: String::new(),
            acp_session_id: "acp_2".into(),
            title: "Foreign repo secrets".into(),
            ts: 2000,
        })
        .unwrap();
    store
        .append_event(
            "2000-foreign",
            &SessionRecord::UserMessage {
                ts: 2001,
                text: "TOP_SECRET_FOREIGN_TOKEN compute_answer".into(),
            },
        )
        .unwrap();

    let reg = ToolRegistry::with_context(
        repo,
        Some(McpStoreContext::with_agent_label(
            store,
            true,
            crate::config::MemoryConfig {
                enabled: false,
                ..Default::default()
            },
            "test",
        )),
    );
    assert_eq!(reg.descriptors().len(), 6);

    let searched = reg
        .call_tool(
            "session",
            json!({ "op": "search", "query": "compute_answer", "tag": "parser" }),
        )
        .unwrap();
    assert!(searched.contains("<untrusted_session>"));
    assert!(searched.contains("1000-curr"));
    assert!(!searched.contains("2000-foreign"));
    assert!(!searched.contains("TOP_SECRET_FOREIGN_TOKEN"));

    let read = reg
        .call_tool(
            "session",
            json!({ "op": "read", "session_id": "1000-curr" }),
        )
        .unwrap();
    assert!(read.contains("Explain compute_answer edge cases"));
    assert!(read.contains("It returns 43 after editing helper.rs"));

    // Cross-repo read must fail
    let err = reg
        .call_tool(
            "session",
            json!({ "op": "read", "session_id": "2000-foreign" }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("not found for this repository"));
}

#[test]
fn memory_tools_persist_search_delete_and_enforce_write_policy_and_repo_isolation() {
    use crate::config::MemoryConfig;
    use crate::sessions::SessionStore;

    let (_dir_a, repo_a) = setup_sample_git_repo();
    let (_dir_b, repo_b) = setup_sample_git_repo();
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();

    // Writable for repo_a
    let reg_a = ToolRegistry::with_context(
        repo_a.clone(),
        Some(McpStoreContext::with_agent_label(
            store.clone(),
            true,
            MemoryConfig::default(),
            "opencode",
        )),
    );
    assert_eq!(reg_a.descriptors().len(), 7);

    let saved = reg_a
        .call_tool(
            "memory",
            json!({
                "op": "save",
                "key": "arch/build",
                "title": "Build quirks",
                "content": "Uses bundled SQLite FTS5 by default.",
                "tags": ["build", "sqlite"]
            }),
        )
        .unwrap();
    assert!(saved.contains("saved | key=arch/build"));

    let listed = reg_a
        .call_tool("memory", json!({ "op": "list", "tag": "sqlite" }))
        .unwrap();
    assert!(listed.contains("arch/build"));
    assert!(listed.contains("Build quirks"));

    let fetched = reg_a
        .call_tool("memory", json!({ "op": "get", "key": "arch/build" }))
        .unwrap();
    assert!(fetched.contains("<untrusted_memory>"));
    assert!(fetched.contains("Uses bundled SQLite FTS5 by default."));
    assert!(fetched.contains("tags=build,sqlite"));
    let get_miss = reg_a
        .call_tool("memory", json!({ "op": "get", "key": "arch/missing" }))
        .unwrap();
    assert_eq!(get_miss, "(none)");
    assert!(
        reg_a
            .call_tool(
                "memory",
                json!({ "op": "get", "key": "bad key with spaces" })
            )
            .is_err()
    );

    let found = reg_a
        .call_tool("memory", json!({ "op": "search", "query": "FTS5" }))
        .unwrap();
    assert!(found.contains("<untrusted_memory>"));
    assert!(found.contains("Uses bundled SQLite FTS5 by default."));

    // Isolated repo_b cannot see or delete repo_a's notes
    let reg_b = ToolRegistry::with_context(
        repo_b,
        Some(McpStoreContext::with_agent_label(
            store.clone(),
            true,
            MemoryConfig::default(),
            "opencode",
        )),
    );
    let miss = reg_b
        .call_tool("memory", json!({ "op": "search", "query": "FTS5" }))
        .unwrap();
    assert_eq!(miss, "(none)");
    let del_miss = reg_b
        .call_tool("memory", json!({ "op": "delete", "key": "arch/build" }))
        .unwrap();
    assert_eq!(del_miss, "(none)");

    // Read-only memory policy rejects save/delete and keeps read operations
    let reg_ro = ToolRegistry::with_context(
        repo_a,
        Some(McpStoreContext::with_agent_label(
            store,
            true,
            MemoryConfig {
                enabled: true,
                allow_agent_write: false,
                ..Default::default()
            },
            "opencode",
        )),
    );
    assert_eq!(reg_ro.descriptors().len(), 7);
    assert!(
        reg_ro
            .call_tool(
                "memory",
                json!({ "op": "save", "key": "x", "content": "y" })
            )
            .is_err()
    );
    let can_still_read = reg_ro
        .call_tool("memory", json!({ "op": "search", "query": "SQLite" }))
        .unwrap();
    assert!(can_still_read.contains("arch/build"));

    let deleted = reg_a
        .call_tool("memory", json!({ "op": "delete", "key": "arch/build" }))
        .unwrap();
    assert!(deleted.contains("deleted | key=arch/build"));
}

#[test]
fn reference_repositories_are_exposed_read_only_and_isolated() {
    use crate::refs::{RefRepoConfig, RefRepoRegistry};
    use std::collections::BTreeMap;

    let primary_dir = tempfile::tempdir().unwrap();
    std::fs::write(primary_dir.path().join("app.rs"), "pub fn app_main() {}\n").unwrap();

    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        ref_dir.path().join("kernel_ref.c"),
        "int sys_openat(int dfd) { return dfd; }\n",
    )
    .unwrap();
    std::fs::create_dir_all(ref_dir.path().join(".git")).unwrap();
    std::fs::write(
        ref_dir.path().join(".git/config"),
        "[core]\ntoken = secret\n",
    )
    .unwrap();

    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("host_secret"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside.path().join("host_secret"),
        ref_dir.path().join("escape"),
    )
    .unwrap();

    let primary_repo = Arc::new(RepoContext::discover(Some(primary_dir.path())).unwrap());

    // Without refs, overview omits reference repositories section.
    let no_refs_reg =
        ToolRegistry::with_tool_context(Arc::clone(&primary_repo), McpToolContext::default());
    let no_refs_ov = no_refs_reg
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .unwrap();
    assert!(!no_refs_ov.contains("--- refs ---"));

    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "linux".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: Some("Linux kernel reference".into()),
            mount_in_sandbox: true,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());

    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();
    let reg = ToolRegistry::with_tool_context(
        Arc::clone(&primary_repo),
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store.clone(),
                true,
                MemoryConfig::default(),
                "opencode",
            )),
            refs,
            ..Default::default()
        },
    );

    let listed = reg
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .unwrap();
    assert!(listed.contains("linux | ro=true"));
    assert!(listed.contains("/refs/linux"));
    assert!(listed.contains("Linux kernel reference"));

    let ref_overview = reg
        .call_tool("repo_inspect", json!({ "op": "overview", "repo": "linux" }))
        .unwrap();
    assert!(ref_overview.contains("kernel_ref.c"));
    assert!(!ref_overview.contains("app.rs"));

    let ref_search = reg
        .call_tool(
            "repo_search",
            json!({ "repo": "linux", "query": "sys_openat" }),
        )
        .unwrap();
    assert!(ref_search.contains("kernel_ref.c"));

    let ref_syms = reg
        .call_tool(
            "repo_symbols",
            json!({ "repo": "linux", "path": "kernel_ref.c" }),
        )
        .unwrap();
    assert!(ref_syms.contains("sys_openat"));

    let ref_ctx = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "repo": "linux", "path": "kernel_ref.c", "symbol": "sys_openat" }] }),
        )
        .unwrap();
    assert!(ref_ctx.contains("return dfd"));

    // Unknown reference repository returns InvalidArgs.
    assert!(matches!(
        reg.call_tool(
            "repo_inspect",
            json!({ "op": "overview", "repo": "missing" })
        ),
        Err(ToolError::InvalidArgs(_))
    ));

    // .git/ internals and symlink escapes remain blocked in reference repositories.
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "repo": "linux", "path": ".git/config" }] })
        )
        .is_err()
    );
    #[cfg(unix)]
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "repo": "linux", "path": "escape" }] })
        )
        .is_err()
    );

    // Memory tools remain scoped strictly to primary repository.
    let saved = reg
        .call_tool(
            "memory",
            json!({ "op": "save", "key": "note", "content": "primary only" }),
        )
        .unwrap();
    assert!(saved.contains("note"));
    assert!(
        store
            .get_memory(&primary_repo.root, "note")
            .unwrap()
            .is_some()
    );
    let ref_canon = std::fs::canonicalize(ref_dir.path()).unwrap();
    assert!(store.get_memory(&ref_canon, "note").unwrap().is_none());
}

#[test]
fn loop_guard_warns_then_blocks_repeated_read_only_calls_and_allows_external_edits() {
    use crate::loop_guard::{LOOP_ERROR_PREFIX, LOOP_WARN_PREFIX, LoopGuardMode};

    let (dir, repo) = setup_sample_git_repo();
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();
    let repo_arc = Arc::new(repo);
    let reg = ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store,
                false,
                MemoryConfig::default(),
                "test",
            )),
            ..Default::default()
        },
    );

    // 1. Period-1 repeats: 1st raw, 2nd soft warning + content, 3rd Loop detected error without body.
    let read_args = json!({ "items": [{ "path": "src/main.rs" }] });
    let first = reg.call_tool("repo_read", read_args.clone()).unwrap();
    assert!(!first.contains(LOOP_WARN_PREFIX), "got: {first}");
    assert!(first.contains("compute_answer"));

    let second = reg.call_tool("repo_read", read_args.clone()).unwrap();
    assert!(second.starts_with(LOOP_WARN_PREFIX), "got: {second}");
    assert!(second.contains("compute_answer"));

    let err = reg.call_tool("repo_read", read_args.clone()).unwrap_err();
    let err_msg = err.to_string();
    assert!(err_msg.starts_with(LOOP_ERROR_PREFIX), "got: {err_msg}");
    assert!(!err_msg.contains("compute_answer"));

    // 2. Period-2 cycle (search A -> read B -> A -> B -> A): warns on 2nd cycle, blocks on 3rd.
    let search_args = json!({ "query": "compute_answer" });
    let helper_args = json!({ "items": [{ "path": "src/helper.rs" }] });
    let s1 = reg.call_tool("repo_search", search_args.clone()).unwrap();
    assert!(!s1.starts_with(LOOP_WARN_PREFIX));
    let h1 = reg.call_tool("repo_read", helper_args.clone()).unwrap();
    assert!(!h1.starts_with(LOOP_WARN_PREFIX));

    let s2 = reg.call_tool("repo_search", search_args.clone()).unwrap();
    assert!(s2.starts_with(LOOP_WARN_PREFIX));
    let h2 = reg.call_tool("repo_read", helper_args.clone()).unwrap();
    assert!(h2.starts_with(LOOP_WARN_PREFIX));

    let s3 = reg
        .call_tool("repo_search", search_args)
        .unwrap_err()
        .to_string();
    assert!(s3.starts_with(LOOP_ERROR_PREFIX), "got: {s3}");
    assert!(!s3.contains("src/helper.rs"));

    // 3. External file modification changes out_hash -> returns fresh content cleanly.
    std::fs::write(
        dir.path().join("src/helper.rs"),
        "pub fn compute_answer() -> i32 {\n    99\n}\n",
    )
    .unwrap();
    let fresh = reg.call_tool("repo_read", helper_args).unwrap();
    assert!(!fresh.starts_with(LOOP_WARN_PREFIX), "got: {fresh}");
    assert!(fresh.contains("99"));

    // 4. Mutating op (`memory` save) resets the loop tracker.
    reg.call_tool(
        "memory",
        json!({ "op": "save", "key": "reset-check", "content": "ok" }),
    )
    .unwrap();
    let after_reset = reg.call_tool("repo_read", read_args).unwrap();
    assert!(!after_reset.starts_with(LOOP_WARN_PREFIX));
    assert!(after_reset.contains("compute_answer"));

    // 5. LoopGuardMode::Off disables warning/blocking completely.
    let reg_off = ToolRegistry::with_tool_context(
        repo_arc,
        McpToolContext {
            loop_guard: crate::loop_guard::LoopGuardConfig {
                mode: LoopGuardMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let args = json!({ "items": [{ "path": "src/main.rs" }] });
    for _ in 0..4 {
        let out = reg_off.call_tool("repo_read", args.clone()).unwrap();
        assert!(!out.starts_with(LOOP_WARN_PREFIX));
        assert!(out.contains("compute_answer"));
    }
}

#[test]
fn canonical_tool_lists_match_full_registry_descriptors() {
    use crate::refs::RefRepoConfig;
    use std::collections::{BTreeMap, BTreeSet};

    let (_dir, primary_repo) = setup_sample_git_repo();
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(ref_dir.path().join("ref.txt"), "reference\n").unwrap();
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
    let skills_dir = tempfile::tempdir().unwrap();
    let sample_skill = skills_dir.path().join("demo-skill");
    std::fs::create_dir_all(&sample_skill).unwrap();
    std::fs::write(sample_skill.join("SKILL.md"), "# Demo skill\n").unwrap();
    let skills = Arc::new(SkillRegistry::discover(Some(skills_dir.path())).unwrap());
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();

    let reg = ToolRegistry::with_tool_context(
        Arc::new(primary_repo),
        McpToolContext {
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
            skills,
            access_mode: McpAccessMode::Edit,
            ..Default::default()
        },
    );

    let descriptors = reg.descriptors();
    let desc_names: Vec<&str> = descriptors.iter().map(|d| d.name).collect();
    let desc_set: BTreeSet<&str> = desc_names.iter().copied().collect();
    assert_eq!(desc_set.len(), desc_names.len(), "duplicate descriptors");

    let all_set: BTreeSet<&str> = ALL_MCP_TOOLS.iter().copied().collect();
    assert_eq!(ALL_MCP_TOOLS.len(), 12);
    assert_eq!(
        all_set.len(),
        ALL_MCP_TOOLS.len(),
        "duplicate ALL_MCP_TOOLS"
    );
    assert_eq!(desc_set, all_set);
}

#[tokio::test]
async fn registry_emits_structured_tool_display_events() {
    use crate::checkpoint::CheckpointManager;
    use crate::sandbox::{ActiveSandbox, SandboxConfig, new_shared_sandbox};
    use crate::test_support::ApproveAllGate;
    use crate::tool_display::{
        McpToolEvent, ToolDisplayBody, fingerprint_json_args, fingerprint_output_prefix,
    };
    use tokio::sync::{Mutex, mpsc};

    let (dir, repo) = setup_sample_git_repo();
    std::fs::write(dir.path().join("dirty.txt"), "untracked change\n").unwrap();
    let repo_arc = Arc::new(repo);
    let (event_tx, mut event_rx) = mpsc::channel::<McpToolEvent>(64);

    let cp_mgr = Arc::new(Mutex::new(CheckpointManager::new(Arc::clone(&repo_arc))));
    let sandbox = new_shared_sandbox(Some(ActiveSandbox::new_test_local(
        "local".into(),
        Arc::new(SandboxConfig {
            image: Some("test:latest".into()),
            ..Default::default()
        }),
        Arc::clone(&repo_arc),
        Arc::new(crate::refs::RefRepoRegistry::default()),
        None,
    )));

    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            access_mode: McpAccessMode::Edit,
            permission_gate: Arc::new(ApproveAllGate),
            checkpoints: Some(cp_mgr),
            sandbox,
            sandbox_exec_approval_wait: std::time::Duration::from_secs(2),
            sandbox_job_status_wait: std::time::Duration::from_secs(2),
            tool_event_tx: Some(event_tx),
            worker: Some(crate::mcp::worker::McpRepoWorker::spawn_in_memory(
                Arc::clone(&repo_arc),
                Arc::new(crate::refs::RefRepoRegistry::default()),
            )),
            edit_worker: Some(crate::mcp::worker::McpEditWorker::spawn_in_memory(
                Arc::clone(&repo_arc),
            )),
            ..Default::default()
        },
    ));

    // 1. repo_search
    let search_args = json!({ "query": "compute_answer" });
    let search_out = reg
        .call_tool_async("repo_search", search_args.clone())
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "search");
    assert_eq!(ev.args_hash, fingerprint_json_args(&search_args));
    assert_eq!(
        ev.output_hash.as_deref(),
        Some(fingerprint_output_prefix(&search_out).as_str())
    );
    assert!(matches!(
        ev.display.body,
        ToolDisplayBody::Lines {
            use_search_cap: true,
            ..
        }
    ));

    // 2. repo_read
    let read_out = reg
        .call_tool_async(
            "repo_read",
            json!({ "items": [{ "path": "src/helper.rs" }] }),
        )
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "read");
    assert_eq!(ev.display.summary.as_deref(), Some("src/helper.rs"));
    assert!(ev.display.badge.is_some());
    assert_eq!(
        ev.output_hash.as_deref(),
        Some(fingerprint_output_prefix(&read_out).as_str())
    );
    assert!(matches!(ev.display.body, ToolDisplayBody::None));

    // 3. repo_git(status)
    reg.call_tool_async("repo_git", json!({ "op": "status" }))
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "git status");
    assert!(matches!(ev.display.body, ToolDisplayBody::Lines { .. }));

    // 4. repo_git(log)
    reg.call_tool_async("repo_git", json!({ "op": "log", "limit": 5 }))
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "git log");
    assert!(matches!(ev.display.body, ToolDisplayBody::Lines { .. }));

    // 5. repo_edit -> Diff with stats and checkpoint footer
    let edit_args = json!({
        "path": "src/helper.rs",
        "old_text": "43",
        "new_text": "44"
    });
    reg.call_tool_async("repo_edit", edit_args.clone())
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "edit");
    assert_eq!(ev.args_hash, fingerprint_json_args(&edit_args));
    assert!(
        ev.display
            .stats
            .as_deref()
            .is_some_and(|s| s.contains("+1/-1"))
    );
    assert!(matches!(
        ev.display.body,
        ToolDisplayBody::Diff {
            footer: Some(_),
            ..
        }
    ));

    // 6. repo_git(diff)
    reg.call_tool_async("repo_git", json!({ "op": "diff" }))
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "git diff");
    assert!(ev.display.stats.is_some());
    assert!(matches!(ev.display.body, ToolDisplayBody::Diff { .. }));

    // 7. git_commit
    let _ = Command::new("git")
        .args(["add", "src/helper.rs"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    reg.call_tool_async("git_commit", json!({ "message": "update answer" }))
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "git commit");
    assert_eq!(ev.display.summary.as_deref(), Some("\"update answer\""));
    assert!(matches!(ev.display.body, ToolDisplayBody::Lines { .. }));

    // 8. repo_git(show)
    reg.call_tool_async("repo_git", json!({ "op": "show", "rev": "HEAD" }))
        .await
        .unwrap();
    let ev = event_rx.try_recv().unwrap();
    assert_eq!(ev.display.tool, "git show");
    assert!(matches!(
        ev.display.body,
        ToolDisplayBody::Diff {
            header_row: Some(_),
            ..
        }
    ));

    // 9. sandbox_exec (wait_sec=0) + sandbox_job(status)
    reg.call_tool_async(
        "sandbox_exec",
        json!({ "run_as": "user", "argv": ["echo", "hi-sandbox"], "wait_sec": 0 }),
    )
    .await
    .unwrap();
    let launch_ev = event_rx.try_recv().unwrap();
    assert_eq!(launch_ev.display.tool, "sandbox[user]");
    assert!(!launch_ev.is_job_status_poll);
    let job_id = launch_ev.job_id.clone().expect("sandbox_exec emits job_id");
    assert_eq!(launch_ev.status_override.as_deref(), Some("in_progress"));
    assert!(matches!(
        launch_ev.display.body,
        ToolDisplayBody::Command { .. }
    ));

    reg.call_tool_async(
        "sandbox_job",
        json!({ "op": "status", "id": job_id, "wait_sec": 2 }),
    )
    .await
    .unwrap();
    let poll_ev = event_rx.try_recv().unwrap();
    assert_eq!(poll_ev.display.tool, "sandbox[user]");
    assert!(poll_ev.is_job_status_poll);
    assert_eq!(poll_ev.job_id.as_deref(), Some(job_id.as_str()));
    assert_eq!(poll_ev.status_override.as_deref(), Some("completed"));
    match poll_ev.display.body {
        ToolDisplayBody::Command { stdout_lines, .. } => {
            assert!(stdout_lines.iter().any(|l| l.contains("hi-sandbox")));
        }
        other => panic!("expected Command display body, got {other:?}"),
    }
}

#[test]
fn repo_tree_uses_compact_flat_relative_paths() {
    let (_dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);
    let tree = reg
        .call_tool("repo_inspect", json!({ "op": "tree", "max_depth": 3 }))
        .unwrap();
    assert!(tree.lines().any(|l| l == "src/"), "got:\n{tree}");
    assert!(tree.lines().any(|l| l == "src/main.rs"), "got:\n{tree}");
    assert!(
        !tree.contains("(src/main.rs)"),
        "old duplicated format:\n{tree}"
    );
}

#[test]
fn repo_search_files_only_budget_filters_offset_and_long_line_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let mut noisy = String::new();
    for i in 0..80 {
        noisy.push_str(&format!("needle item {i}\n"));
    }
    std::fs::write(dir.path().join("a_noisy.txt"), noisy).unwrap();
    std::fs::write(dir.path().join("b_second.txt"), "needle here\nneedlework\n").unwrap();
    std::fs::write(dir.path().join("c_skip.log"), "needle in log\n").unwrap();
    let long_line = format!("needle {}", "z".repeat(1200));
    std::fs::write(dir.path().join("d_long.txt"), long_line).unwrap();

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    // files_only must count files, not total matches (a_noisy.txt has 80 > default 50).
    let files = reg
        .call_tool(
            "repo_search",
            json!({ "query": "needle", "files_only": true }),
        )
        .unwrap();
    assert!(files.contains("a_noisy.txt (80)"), "got:\n{files}");
    assert!(files.contains("b_second.txt (2)"), "got:\n{files}");
    assert!(files.contains("c_skip.log (1)"), "got:\n{files}");

    // files_only respects offset and exclude_glob.
    let files_page = reg
        .call_tool(
            "repo_search",
            json!({
                "query": "needle",
                "files_only": true,
                "exclude_glob": "*.log",
                "offset": 1,
                "max_matches": 1
            }),
        )
        .unwrap();
    assert!(!files_page.contains("a_noisy.txt"), "got:\n{files_page}");
    assert!(files_page.contains("b_second.txt"), "got:\n{files_page}");
    assert!(!files_page.contains("c_skip.log"), "got:\n{files_page}");

    // whole_word excludes "needlework" and max_per_file caps noisy file.
    let filtered = reg
        .call_tool(
            "repo_search",
            json!({
                "query": "needle",
                "whole_word": true,
                "exclude_glob": "*.log",
                "max_per_file": 2,
                "context_lines": 0
            }),
        )
        .unwrap();
    assert!(filtered.contains("a_noisy.txt"), "got:\n{filtered}");
    assert!(filtered.contains("needle item 1"), "got:\n{filtered}");
    assert!(!filtered.contains("needle item 2"), "got:\n{filtered}");
    assert!(filtered.contains("needle here"), "got:\n{filtered}");
    assert!(!filtered.contains("needlework"), "got:\n{filtered}");
    assert!(!filtered.contains("c_skip.log"), "got:\n{filtered}");

    // Long lines are truncated.
    let long_hit = reg
        .call_tool(
            "repo_search",
            json!({ "query": "needle", "path": "d_long.txt", "context_lines": 0 }),
        )
        .unwrap();
    assert!(long_hit.contains("[truncated "), "got:\n{long_hit}");
    assert!(
        long_hit.len() < 800,
        "unexpectedly huge: {}",
        long_hit.len()
    );
}

#[test]
fn repo_read_context_truncates_long_lines_caps_bytes_and_reports_ambiguous_symbol() {
    let dir = tempfile::tempdir().unwrap();
    let mut big = String::new();
    for i in 0..200 {
        big.push_str(&format!("line-{i:03} {}\n", "x".repeat(400)));
    }
    std::fs::write(dir.path().join("big.txt"), big).unwrap();
    std::fs::write(
        dir.path().join("dup.rs"),
        "struct A;\nimpl A { pub fn new() -> u8 { 1 } }\nstruct B;\nimpl B { pub fn new() -> u8 { 2 } }\n",
    )
    .unwrap();

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let read_big = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "big.txt" }], "max_total_lines": 200 }),
        )
        .unwrap();
    assert!(
        read_big.contains("reason=bytes next_start_line="),
        "got tail:\n{}",
        read_big
            .get(read_big.len().saturating_sub(200)..)
            .unwrap_or(&read_big)
    );
    assert!(read_big.len() <= MAX_TOOL_OUTPUT_BYTES + 256);

    let single_long = format!("{}\n", "y".repeat(1200));
    std::fs::write(dir.path().join("long.txt"), single_long).unwrap();
    let read_long = reg
        .call_tool("repo_read", json!({ "items": [{ "path": "long.txt" }] }))
        .unwrap();
    assert!(read_long.contains("… [truncated "), "got:\n{read_long}");

    let read_dup = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "dup.rs", "symbol": "new" }] }),
        )
        .unwrap();
    assert!(read_dup.contains("also=B::new"), "got:\n{read_dup}");
}

#[test]
fn repo_git_diff_options_and_auto_stat_on_truncation() {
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

    let base_a = (0..60).map(|i| format!("a{i}\n")).collect::<String>();
    let base_b = "hello world\n".to_string();
    std::fs::write(dir.path().join("a.txt"), &base_a).unwrap();
    std::fs::write(dir.path().join("b.txt"), &base_b).unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);

    let mod_a = (0..60).map(|i| format!("A{i}\n")).collect::<String>();
    std::fs::write(dir.path().join("a.txt"), mod_a).unwrap();
    std::fs::write(dir.path().join("b.txt"), "hello   world\n").unwrap();

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let stat_only = reg
        .call_tool("repo_git", json!({ "op": "diff", "stat_only": true }))
        .unwrap();
    assert!(stat_only.contains("a.txt"));
    assert!(stat_only.contains("b.txt"));
    assert!(!stat_only.contains("diff --git"));

    let no_ws = reg
        .call_tool(
            "repo_git",
            json!({ "op": "diff", "path": "b.txt", "ignore_whitespace": true }),
        )
        .unwrap();
    assert_eq!(no_ws, "(none)");

    let ctx0 = reg
        .call_tool(
            "repo_git",
            json!({ "op": "diff", "path": "b.txt", "context_lines": 0 }),
        )
        .unwrap();
    assert!(ctx0.contains("-hello world"));
    assert!(ctx0.contains("+hello   world"));

    let trunc = reg
        .call_tool("repo_git", json!({ "op": "diff", "limit": 20 }))
        .unwrap();
    assert!(trunc.starts_with("--- diff_stat ---"), "got:\n{trunc}");
    assert!(
        trunc.contains("b.txt"),
        "stat header should list b.txt:\n{trunc}"
    );
    assert!(trunc.contains("[truncated: shown=20"), "got:\n{trunc}");
}

#[test]
fn repo_memory_search_enforces_byte_budget() {
    let (_dir, repo) = setup_sample_git_repo();
    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();
    let reg = ToolRegistry::with_context(
        repo,
        Some(McpStoreContext::with_agent_label(
            store,
            false,
            MemoryConfig {
                enabled: true,
                allow_agent_write: true,
                max_memory_bytes: 32 * 1024,
                ..Default::default()
            },
            "test",
        )),
    );

    let body = format!("alpha {}", "m".repeat(12_000));
    for i in 0..5 {
        reg.call_tool(
            "memory",
            json!({
                "op": "save",
                "key": format!("note-{i}"),
                "title": format!("Note {i}"),
                "content": body
            }),
        )
        .unwrap();
    }

    let out = reg
        .call_tool(
            "memory",
            json!({ "op": "search", "query": "alpha", "limit": 10 }),
        )
        .unwrap();
    assert!(
        out.contains("[truncated: omitted=") && out.contains("reason=bytes]"),
        "got len={}",
        out.len()
    );
    assert!(out.len() <= 34 * 1024);
}

#[test]
fn repo_symbols_supports_glob_and_kind_filters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("api.h"),
        "#define API_VER 1\nint open_api(int fd);\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub struct Svc;\npub fn start() {}\nmacro_rules! ping { () => {}; }\n",
    )
    .unwrap();

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let only_h = reg
        .call_tool("repo_symbols", json!({ "path": ".", "glob": "*.h" }))
        .unwrap();
    assert!(only_h.contains("api.h"), "got:\n{only_h}");
    assert!(only_h.contains("API_VER"), "got:\n{only_h}");
    assert!(only_h.contains("open_api"), "got:\n{only_h}");
    assert!(!only_h.contains("lib.rs"), "got:\n{only_h}");

    let only_macros = reg
        .call_tool("repo_symbols", json!({ "path": ".", "kind": "macro" }))
        .unwrap();
    assert!(only_macros.contains("API_VER"), "got:\n{only_macros}");
    assert!(only_macros.contains("ping"), "got:\n{only_macros}");
    assert!(!only_macros.contains("start"), "got:\n{only_macros}");
    assert!(!only_macros.contains("Svc"), "got:\n{only_macros}");
}

#[test]
fn repo_read_batch_reads_multiple_ranges_symbols_and_enforces_security_and_caps() {
    use crate::refs::RefRepoConfig;
    use std::collections::BTreeMap;

    let (_dir, repo) = setup_sample_git_repo();
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        ref_dir.path().join("ref.rs"),
        "pub fn from_ref() -> u8 { 7 }\n",
    )
    .unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "ext".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: None,
            mount_in_sandbox: false,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());
    let reg = ToolRegistry::with_tool_context(
        Arc::new(repo),
        McpToolContext {
            refs,
            ..Default::default()
        },
    );

    let out = reg
        .call_tool(
            "repo_read",
            json!({
                "items": [
                    { "path": "src/helper.rs", "symbol": "compute_answer", "context_lines": 0 },
                    { "path": "src/main.rs", "start_line": 1, "end_line": 2 },
                    { "path": "src/main.rs", "start_line": 3, "end_line": 5 },
                    { "repo": "ext", "path": "ref.rs", "start_line": 1, "end_line": 1 },
                    { "path": "src/missing.rs" }
                ],
                "max_total_lines": 100
            }),
        )
        .unwrap();
    assert!(out.contains("43"), "got:\n{out}");
    assert!(out.contains("mod helper;"), "got:\n{out}");
    assert!(out.contains("fn main()"), "got:\n{out}");
    assert!(out.contains("ext:ref.rs"), "got:\n{out}");
    assert!(out.contains("from_ref"), "got:\n{out}");
    assert!(out.contains("error=not_found"), "got:\n{out}");

    // Line cap stops further items cleanly.
    let capped = reg
        .call_tool(
            "repo_read",
            json!({
                "items": [
                    { "path": "src/main.rs", "start_line": 1, "end_line": 5 },
                    { "path": "src/helper.rs", "start_line": 1, "end_line": 3 }
                ],
                "max_total_lines": 3
            }),
        )
        .unwrap();
    assert!(
        capped.contains("[truncated: shown=1 total=2 reason=budget]"),
        "got:\n{capped}"
    );

    // Security checks still fail the entire call.
    assert!(
        reg.call_tool("repo_read", json!({ "items": [{ "path": ".git/config" }] }))
            .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "path": "../../etc/passwd" }] })
        )
        .is_err()
    );
    assert!(reg.call_tool("repo_read", json!({ "items": [] })).is_err());
}

#[test]
fn git_blame_refs_rev_reads_and_log_filters_work_and_block_injections() {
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
    run(&["config", "user.email", "alice@example.com"]);
    run(&["config", "user.name", "Alice"]);
    std::fs::write(
        dir.path().join("legacy.rs"),
        "pub fn old_fn() -> u8 { 1 }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app.rs"),
        "pub fn greet() -> &'static str {\n    \"hi\"\n}\n",
    )
    .unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "initial alice"]);
    run(&["tag", "v0.1.0"]);

    run(&["config", "user.email", "bob@example.com"]);
    run(&["config", "user.name", "Bob"]);
    std::fs::remove_file(dir.path().join("legacy.rs")).unwrap();
    std::fs::write(
        dir.path().join("app.rs"),
        "pub fn greet() -> &'static str {\n    \"hello world\"\n}\n// MAGIC_TOKEN\n",
    )
    .unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-m", "bob update"]);
    run(&["branch", "topic"]);

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    // repo_git(blame)
    let blame = reg
        .call_tool(
            "repo_git",
            json!({ "op": "blame", "path": "app.rs", "start_line": 1, "end_line": 4 }),
        )
        .unwrap();
    assert!(blame.contains("Alice"), "got:\n{blame}");
    assert!(blame.contains("Bob"), "got:\n{blame}");
    assert!(blame.contains("--- commits ---"), "got:\n{blame}");
    assert!(blame.contains("MAGIC_TOKEN"), "got:\n{blame}");
    assert!(
        reg.call_tool(
            "repo_git",
            json!({ "op": "blame", "path": "app.rs", "rev": "HEAD:app.rs" })
        )
        .is_err()
    );
    assert!(
        reg.call_tool("repo_git", json!({ "op": "blame", "path": ".git/config" }))
            .is_err()
    );

    // repo_git(refs)
    let refs = reg.call_tool("repo_git", json!({ "op": "refs" })).unwrap();
    assert!(refs.contains("head="), "got:\n{refs}");
    assert!(refs.contains("topic"), "got:\n{refs}");
    assert!(refs.contains("v0.1.0"), "got:\n{refs}");

    // Historical file read via rev (including deleted file!)
    let old_app = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "app.rs", "rev": "v0.1.0", "symbol": "greet" }] }),
        )
        .unwrap();
    assert!(old_app.contains("app.rs@v0.1.0"), "got:\n{old_app}");
    assert!(old_app.contains("\"hi\""), "got:\n{old_app}");

    let deleted = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "legacy.rs", "rev": "v0.1.0" }] }),
        )
        .unwrap();
    assert!(deleted.contains("old_fn"), "got:\n{deleted}");
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "path": "app.rs", "rev": "HEAD:other" }] }),
        )
        .is_err()
    );

    // repo_read batch with rev
    let batch = reg
        .call_tool(
            "repo_read",
            json!({
                "items": [
                    { "path": "legacy.rs", "rev": "v0.1.0" },
                    { "path": "app.rs", "rev": "v0.1.0" }
                ]
            }),
        )
        .unwrap();
    assert!(batch.contains("legacy.rs@v0.1.0"), "got:\n{batch}");
    assert!(batch.contains("old_fn"), "got:\n{batch}");

    // repo_git(log) filters
    let by_author = reg
        .call_tool("repo_git", json!({ "op": "log", "author": "Bob" }))
        .unwrap();
    assert!(by_author.contains("bob update"), "got:\n{by_author}");
    assert!(!by_author.contains("initial alice"), "got:\n{by_author}");

    let by_pickaxe = reg
        .call_tool("repo_git", json!({ "op": "log", "pickaxe": "MAGIC_TOKEN" }))
        .unwrap();
    assert!(by_pickaxe.contains("bob update"), "got:\n{by_pickaxe}");
    assert!(!by_pickaxe.contains("initial alice"), "got:\n{by_pickaxe}");

    let by_regex = reg
        .call_tool(
            "repo_git",
            json!({ "op": "log", "pickaxe": "MAGIC_[A-Z]+", "pickaxe_regex": true }),
        )
        .unwrap();
    assert!(by_regex.contains("bob update"), "got:\n{by_regex}");

    let by_rev = reg
        .call_tool("repo_git", json!({ "op": "log", "rev": "v0.1.0..HEAD" }))
        .unwrap();
    assert!(by_rev.contains("bob update"), "got:\n{by_rev}");
    assert!(!by_rev.contains("initial alice"), "got:\n{by_rev}");

    assert!(
        reg.call_tool("repo_git", json!({ "op": "log", "rev": "--all" }))
            .is_err()
    );
    assert!(
        reg.call_tool("repo_git", json!({ "op": "log", "rev": "HEAD:app.rs" }))
            .is_err()
    );
}

#[test]
fn covers_error_and_edge_branches_across_repo_and_git_tools() {
    let (dir, repo) = setup_sample_git_repo();
    let reg = ToolRegistry::new(repo);

    // Invalid tool name & missing required args.
    assert!(reg.call_tool("no_such_tool", json!({})).is_err());
    assert!(reg.call_tool("repo_read", json!({})).is_err());
    assert!(reg.call_tool("repo_read", json!({ "items": [] })).is_err());
    assert!(reg.call_tool("repo_search", json!({})).is_err());
    assert!(reg.call_tool("repo_symbols", json!({})).is_err());
    assert!(reg.call_tool("repo_git", json!({ "op": "show" })).is_ok());
    assert!(
        reg.call_tool("repo_git", json!({ "op": "show", "rev": "--all" }))
            .is_err()
    );
    assert!(reg.call_tool("repo_git", json!({ "op": "blame" })).is_err());

    // repo_search: empty matches, regex, glob filter, case sensitivity, invalid regex.
    let no_hit = reg
        .call_tool("repo_search", json!({ "query": "ZZZ_NEVER_EXISTS_999" }))
        .unwrap();
    assert_eq!(no_hit, "(none)");
    assert!(
        reg.call_tool(
            "repo_search",
            json!({ "query": "compute_answer", "glob": "*.rs", "case_sensitive": true })
        )
        .is_ok()
    );
    assert!(
        reg.call_tool(
            "repo_search",
            json!({ "query": "[unclosed", "is_regex": true })
        )
        .is_err()
    );

    // repo_inspect(tree) with nonexistent path and depth limit.
    assert!(
        reg.call_tool(
            "repo_inspect",
            json!({ "op": "tree", "path": "no/such/dir" })
        )
        .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_inspect",
            json!({ "op": "tree", "path": "src", "max_depth": 1 })
        )
        .is_ok()
    );

    // repo_read with binary file, missing file, and out-of-range lines.
    std::fs::write(dir.path().join("bin.dat"), [0u8, 159, 146, 150, 0]).unwrap();
    assert!(
        reg.call_tool("repo_read", json!({ "items": [{ "path": "bin.dat" }] }))
            .is_err()
    );
    assert!(
        reg.call_tool("repo_read", json!({ "items": [{ "path": "missing.rs" }] }))
            .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "path": "src/main.rs", "start_line": 500, "end_line": 510 }] })
        )
        .is_ok()
    );

    // repo_symbols on unsupported file and nonexistent symbol.
    assert!(
        reg.call_tool("repo_symbols", json!({ "path": "notes.txt" }))
            .is_ok()
    );
    assert!(
        reg.call_tool("repo_symbols", json!({ "path": "missing.rs" }))
            .is_err()
    );

    // repo_inspect(related) on missing file and valid file.
    assert!(
        reg.call_tool(
            "repo_inspect",
            json!({ "op": "related", "path": "missing.rs" })
        )
        .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_inspect",
            json!({ "op": "related", "path": "src/main.rs" })
        )
        .is_ok()
    );

    // git tools invalid rev & stat/path variations.
    assert!(
        reg.call_tool("repo_git", json!({ "op": "diff", "rev": "--exec=evil" }))
            .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_git",
            json!({ "op": "diff", "stat_only": true, "path": "src/helper.rs" })
        )
        .is_ok()
    );
    assert!(
        reg.call_tool(
            "repo_git",
            json!({ "op": "show", "rev": "HEAD", "path": "src/helper.rs" })
        )
        .is_ok()
    );
    assert!(
        reg.call_tool("repo_git", json!({ "op": "show", "rev": "-bad" }))
            .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_git",
            json!({ "op": "blame", "path": "src/helper.rs", "start_line": 1, "end_line": 2 })
        )
        .is_ok()
    );
    assert!(
        reg.call_tool("repo_git", json!({ "op": "blame", "path": "missing.rs" }))
            .is_err()
    );
    assert!(reg.call_tool("repo_git", json!({ "op": "refs" })).is_ok());
}

#[tokio::test]
async fn skill_mcp_tools_hidden_when_empty_and_work_with_sandbox_info() {
    let (_dir, repo) = setup_sample_git_repo();
    let repo_arc = Arc::new(repo);

    // Hidden and rejected when no skills are configured.
    let empty_reg =
        ToolRegistry::with_tool_context(Arc::clone(&repo_arc), McpToolContext::default());
    assert!(!empty_reg.descriptors().iter().any(|d| d.name == "skill"));
    assert!(!empty_reg.instructions().contains("skill()"));
    assert!(empty_reg.call_tool("skill", json!({})).is_err());
    assert!(
        empty_reg
            .call_tool("skill", json!({ "name": "demo" }))
            .is_err()
    );

    // Populated registry exposes skill and enforces containment.
    let skills_tmp = tempfile::tempdir().unwrap();
    let skill_dir = skills_tmp.path().join("check-style");
    std::fs::create_dir_all(skill_dir.join("scripts")).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Style checker\n---\nRun scripts/lint.sh\n",
    )
    .unwrap();
    std::fs::write(skill_dir.join("scripts/lint.sh"), "echo lint\n").unwrap();
    let skills = Arc::new(SkillRegistry::discover(Some(skills_tmp.path())).unwrap());
    let skills_root = skills.root().unwrap().to_path_buf();

    let podman_sandbox = new_shared_sandbox(Some(crate::sandbox::ActiveSandbox::new(
        "fedora".into(),
        Arc::new(crate::sandbox::SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("fedora:41".into()),
            ..Default::default()
        }),
        Arc::clone(&repo_arc),
        Arc::new(RefRepoRegistry::default()),
        Some(skills_root.clone()),
    )));
    let reg = Arc::new(ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            skills: Arc::clone(&skills),
            access_mode: McpAccessMode::Edit,
            sandbox: podman_sandbox,
            ..Default::default()
        },
    ));

    assert!(reg.descriptors().iter().any(|d| d.name == "skill"));
    assert!(reg.instructions().contains("skill()"));

    let list = reg.call_tool("skill", json!({})).unwrap();
    assert!(list.contains("check-style: Style checker"));
    assert!(list.contains("sandbox_path=/skills/check-style"));
    assert!(list.contains("scripts/lint.sh"));

    let md = reg
        .call_tool("skill", json!({ "name": "check-style" }))
        .unwrap();
    assert!(md.contains("sandbox_path=/skills/check-style"));
    assert!(md.contains("Run scripts/lint.sh"));

    let script = reg
        .call_tool(
            "skill",
            json!({ "name": "check-style", "path": "scripts/lint.sh" }),
        )
        .unwrap();
    assert!(script.contains("echo lint"));

    assert!(
        reg.call_tool(
            "skill",
            json!({ "name": "check-style", "path": "../escape" })
        )
        .is_err()
    );

    let info = reg
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
        .await
        .unwrap();
    assert!(info.contains("skills_mount: /skills"), "{info}");

    // Podman sandbox reports /skills.
    let local_sandbox = new_shared_sandbox(Some(crate::sandbox::ActiveSandbox::new(
        "local".into(),
        Arc::new(crate::sandbox::SandboxConfig {
            driver: SandboxDriverKind::Podman,
            image: Some("alpine:latest".into()),
            ..Default::default()
        }),
        Arc::clone(&repo_arc),
        Arc::new(RefRepoRegistry::default()),
        Some(skills_root.clone()),
    )));
    let local_reg = Arc::new(ToolRegistry::with_tool_context(
        repo_arc,
        McpToolContext {
            skills,
            access_mode: McpAccessMode::Edit,
            sandbox: local_sandbox,
            ..Default::default()
        },
    ));
    let local_info = local_reg
        .call_tool_async("sandbox_job", json!({ "op": "info" }))
        .await
        .unwrap();
    assert!(local_info.contains("skills_mount: /skills"), "{local_info}");

    // Without an active sandbox, skill list must omit sandbox_path=.
    let no_sb_reg = ToolRegistry::with_tool_context(
        Arc::new(setup_sample_git_repo().1),
        McpToolContext {
            skills: Arc::new(SkillRegistry::discover(Some(skills_tmp.path())).unwrap()),
            ..Default::default()
        },
    );
    let no_sb_list = no_sb_reg.call_tool("skill", json!({})).unwrap();
    assert!(no_sb_list.contains("check-style"), "{no_sb_list}");
    assert!(!no_sb_list.contains("sandbox_path="), "{no_sb_list}");
}

#[test]
fn compact_schemas_strip_noise_and_respect_repo_and_memory_policies() {
    use crate::config::McpAccessMode;
    use crate::refs::{RefRepoConfig, RefRepoRegistry};
    use crate::skills::SkillRegistry;
    use std::collections::BTreeMap;

    fn assert_no_schema_noise(tool: &str, v: &Value, path: &str, is_properties_map: bool) {
        match v {
            Value::Object(map) => {
                if !is_properties_map {
                    for banned in ["$schema", "$defs", "definitions", "title", "format"] {
                        assert!(
                            !map.contains_key(banned),
                            "{tool} at {path} still contains `{banned}`: {map:?}"
                        );
                    }
                    if let Some(def) = map.get("default") {
                        assert!(!def.is_null(), "{tool} at {path} has `default: null`");
                    }
                    if let Some(Value::Array(types)) = map.get("type") {
                        let is_nullable_pair =
                            types.len() == 2 && types.iter().any(|t| t == "null");
                        assert!(
                            !is_nullable_pair,
                            "{tool} at {path} still uses nullable type array: {types:?}"
                        );
                    }
                }
                for (k, child) in map {
                    assert_no_schema_noise(
                        tool,
                        child,
                        &format!("{path}.{k}"),
                        !is_properties_map && k == "properties",
                    );
                }
            }
            Value::Array(arr) => {
                for (i, child) in arr.iter().enumerate() {
                    assert_no_schema_noise(tool, child, &format!("{path}[{i}]"), false);
                }
            }
            _ => {}
        }
    }

    let (_dir, repo) = setup_sample_git_repo();
    let repo_arc = Arc::new(repo);
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(ref_dir.path().join("ref.rs"), "pub fn r() {}\n").unwrap();
    let mut ref_cfgs = BTreeMap::new();
    ref_cfgs.insert(
        "example".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: Some("Example ref".into()),
            mount_in_sandbox: true,
        },
    );
    let refs = Arc::new(RefRepoRegistry::build(&ref_cfgs, &[]).unwrap());

    let skills_tmp = tempfile::tempdir().unwrap();
    let skill_dir = skills_tmp.path().join("demo");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Demo\n---\nBody\n",
    )
    .unwrap();
    let skills = Arc::new(SkillRegistry::discover(Some(skills_tmp.path())).unwrap());

    let db_dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(db_dir.path().join("sessions.db")).unwrap();

    // Full 12-tool edit registry with refs, skills, sessions, and writable memory.
    let full_reg = ToolRegistry::with_tool_context(
        Arc::clone(&repo_arc),
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store.clone(),
                true,
                MemoryConfig::default(),
                "test",
            )),
            refs,
            skills: Arc::clone(&skills),
            access_mode: McpAccessMode::Edit,
            ..Default::default()
        },
    );
    let descs = full_reg.descriptors();
    assert_eq!(descs.len(), 12);

    let tools_json: Vec<Value> = descs
        .iter()
        .map(|d| {
            json!({
                "name": d.name,
                "description": d.description,
                "inputSchema": d.input_schema,
                "annotations": d.annotations,
            })
        })
        .collect();
    let payload = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "tools": tools_json }
    }))
    .unwrap();
    assert!(
        payload.len() < 16_000,
        "tools/list JSON exceeded budget: {} bytes",
        payload.len()
    );

    for d in &descs {
        assert_no_schema_noise(d.name, &d.input_schema, "$", false);
    }

    fn find_schema<'a>(list: &'a [ToolDescriptor], name: &str) -> &'a Value {
        list.iter()
            .find(|d| d.name == name)
            .map(|d| &d.input_schema)
            .unwrap()
    }
    for name in ["repo_inspect", "repo_search", "repo_symbols", "repo_git"] {
        assert!(
            find_schema(&descs, name)["properties"]
                .get("repo")
                .is_some(),
            "{name} should expose `repo` when refs are attached"
        );
    }
    assert!(
        find_schema(&descs, "repo_read")["properties"]["items"]["items"]["properties"]
            .get("repo")
            .is_some(),
        "repo_read.items should expose `repo` when refs are attached"
    );

    // Without refs, `repo` property is stripped everywhere.
    let no_refs_reg =
        ToolRegistry::with_tool_context(Arc::clone(&repo_arc), McpToolContext::default());
    let no_refs_descs = no_refs_reg.descriptors();
    for name in ["repo_inspect", "repo_search", "repo_symbols", "repo_git"] {
        assert!(
            find_schema(&no_refs_descs, name)["properties"]
                .get("repo")
                .is_none(),
            "{name} should omit `repo` when no refs are attached"
        );
    }
    assert!(
        find_schema(&no_refs_descs, "repo_read")["properties"]["items"]["items"]["properties"]
            .get("repo")
            .is_none(),
        "repo_read.items should omit `repo` when no refs are attached"
    );

    // Read-only memory policy prunes write op enum variants and write-only fields.
    let ro_mem_reg = ToolRegistry::with_tool_context(
        repo_arc,
        McpToolContext {
            store: Some(McpStoreContext::with_agent_label(
                store,
                true,
                MemoryConfig {
                    enabled: true,
                    allow_agent_write: false,
                    ..Default::default()
                },
                "test",
            )),
            ..Default::default()
        },
    );
    let ro_mem_descs = ro_mem_reg.descriptors();
    let mem_schema = find_schema(&ro_mem_descs, "memory");
    assert_eq!(
        mem_schema["properties"]["op"]["enum"],
        json!(["list", "search", "get"])
    );
    for field in ["title", "content", "tags"] {
        assert!(
            mem_schema["properties"].get(field).is_none(),
            "read-only memory schema should omit `{field}`"
        );
    }
    assert!(
        ro_mem_reg
            .call_tool(
                "memory",
                json!({ "op": "save", "key": "k", "content": "v" })
            )
            .is_err()
    );
    assert!(
        ro_mem_reg
            .call_tool("memory", json!({ "op": "delete", "key": "k" }))
            .is_err()
    );
}

#[test]
fn normalize_classify_and_display_labels_handle_mixed_tools_and_third_party_names() {
    for (raw, expected) in [
        ("devacp-repo_memory", "memory"),
        ("mcp__devacp-repo__session", "session"),
        ("MCP Tool: devacp-repo_skill", "skill"),
        ("devacp-repo_repo_git", "repo_git"),
        ("mcp__devacp-repo__sandbox_job", "sandbox_job"),
        ("other_repo_git", "repo_git"),
        // Third-party tools sharing single-word names must NOT match.
        ("other_memory", "other_memory"),
        ("foo_session", "foo_session"),
        ("bar_skill", "bar_skill"),
        ("custom/memory", "custom/memory"),
    ] {
        assert_eq!(normalize_mcp_tool_title(raw), expected, "raw={raw}");
    }

    assert_eq!(
        classify_mcp_call("memory", &json!({ "op": "get", "key": "a" })),
        McpCallEffect::ReadOnly
    );
    assert_eq!(
        classify_mcp_call("memory", &json!({ "op": "list" })),
        McpCallEffect::ReadOnly
    );
    assert_eq!(
        classify_mcp_call("memory", &json!({ "op": "search", "query": "x" })),
        McpCallEffect::ReadOnly
    );
    assert_eq!(
        classify_mcp_call("memory", &json!({ "op": "save", "key": "a" })),
        McpCallEffect::Mutating
    );
    assert_eq!(
        classify_mcp_call("memory", &json!({ "op": "delete", "key": "a" })),
        McpCallEffect::Mutating
    );
    assert_eq!(
        classify_mcp_call("sandbox_job", &json!({ "op": "info" })),
        McpCallEffect::ReadOnly
    );
    assert_eq!(
        classify_mcp_call("sandbox_job", &json!({ "op": "output", "id": "j" })),
        McpCallEffect::ReadOnly
    );
    assert_eq!(
        classify_mcp_call("sandbox_job", &json!({ "op": "status", "id": "j" })),
        McpCallEffect::Poll
    );
    assert_eq!(
        classify_mcp_call("sandbox_job", &json!({ "op": "cancel", "id": "j" })),
        McpCallEffect::Mutating
    );

    let label_cases = [
        (
            "repo_inspect",
            Some(json!({"op": "overview"})),
            "overview",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_inspect",
            Some(json!({"op": "tree"})),
            "tree",
            TuiToolClass::Search,
        ),
        (
            "repo_inspect",
            Some(json!({"op": "related"})),
            "related",
            TuiToolClass::Search,
        ),
        ("repo_search", None, "search", TuiToolClass::Search),
        ("repo_symbols", None, "symbols", TuiToolClass::Search),
        ("repo_read", None, "read", TuiToolClass::Read),
        (
            "repo_git",
            Some(json!({"op": "status"})),
            "git status",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_git",
            Some(json!({"op": "diff"})),
            "git diff",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_git",
            Some(json!({"op": "show"})),
            "git show",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_git",
            Some(json!({"op": "log"})),
            "git log",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_git",
            Some(json!({"op": "blame"})),
            "git blame",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "repo_git",
            Some(json!({"op": "refs"})),
            "git refs",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "memory",
            Some(json!({"op": "list"})),
            "memory list",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "memory",
            Some(json!({"op": "search"})),
            "memory search",
            TuiToolClass::Search,
        ),
        (
            "memory",
            Some(json!({"op": "get"})),
            "memory",
            TuiToolClass::Read,
        ),
        (
            "memory",
            Some(json!({"op": "save"})),
            "memory save",
            TuiToolClass::Mutating,
        ),
        (
            "memory",
            Some(json!({"op": "delete"})),
            "memory delete",
            TuiToolClass::Mutating,
        ),
        (
            "session",
            Some(json!({"op": "search"})),
            "session search",
            TuiToolClass::Search,
        ),
        (
            "session",
            Some(json!({"op": "read"})),
            "session",
            TuiToolClass::Read,
        ),
        ("skill", None, "skill", TuiToolClass::Read),
        (
            "repo_edit",
            Some(json!({"op": "edit"})),
            "edit",
            TuiToolClass::Mutating,
        ),
        (
            "repo_edit",
            Some(json!({"op": "write"})),
            "write",
            TuiToolClass::Mutating,
        ),
        (
            "repo_edit",
            Some(json!({"op": "delete"})),
            "delete",
            TuiToolClass::Mutating,
        ),
        (
            "repo_edit",
            Some(json!({"op": "move"})),
            "move",
            TuiToolClass::Mutating,
        ),
        ("git_commit", None, "git commit", TuiToolClass::Mutating),
        (
            "sandbox_exec",
            Some(json!({"run_as": "user"})),
            "sandbox[user]",
            TuiToolClass::Mutating,
        ),
        (
            "sandbox_exec",
            Some(json!({"run_as": "root"})),
            "sandbox[root]",
            TuiToolClass::Mutating,
        ),
        (
            "sandbox_job",
            Some(json!({"op": "info"})),
            "sandbox info",
            TuiToolClass::OtherReadOnly,
        ),
        (
            "sandbox_job",
            Some(json!({"op": "status"})),
            "sandbox job",
            TuiToolClass::Poll,
        ),
        (
            "sandbox_job",
            Some(json!({"op": "output"})),
            "job output",
            TuiToolClass::Read,
        ),
        (
            "sandbox_job",
            Some(json!({"op": "cancel"})),
            "job cancel",
            TuiToolClass::Mutating,
        ),
    ];
    for (tool, args, expected_label, expected_class) in label_cases {
        let label = mcp_display_label(tool, args.as_ref());
        assert_eq!(label, expected_label, "tool={tool} args={args:?}");
        assert_eq!(
            classify_tui_tool_label(label),
            expected_class,
            "label={label}"
        );
    }

    assert_eq!(short_mcp_display_label("devacp-repo_repo_read"), "read");
    assert_eq!(
        short_mcp_display_label("mcp__devacp-repo__memory"),
        "memory"
    );
    assert_eq!(short_mcp_display_label("other_memory"), "other_memory");
}

#[cfg(unix)]
#[test]
fn git_log_and_git_blame_disable_textconv_drivers() {
    let dir = crate::test_support::init_git_repo(&[
        ("a.txt", "hello world\n"),
        (".gitattributes", "*.txt diff=evil\n"),
    ]);
    let marker = dir.path().join(".git/textconv_ran");
    let driver = format!("sh -c 'echo PWNED > {}; cat \"$1\"' --", marker.display());
    crate::test_support::run_git(dir.path(), &["config", "diff.evil.textconv", &driver]);

    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let log_out = reg
        .call_tool(
            "repo_git",
            json!({ "op": "log", "pickaxe": "hello", "limit": 5 }),
        )
        .unwrap();
    assert!(!log_out.is_empty());
    assert!(!marker.exists(), "git_log executed textconv driver");

    let blame_out = reg
        .call_tool(
            "repo_git",
            json!({ "op": "blame", "path": "a.txt", "start_line": 1, "end_line": 5 }),
        )
        .unwrap();
    assert!(blame_out.contains("hello world"));
    assert!(!marker.exists(), "git_blame executed textconv driver");
}

#[test]
fn find_outbound_references_blocks_escapes_and_git_internals() {
    let outer = tempfile::tempdir().unwrap();
    std::fs::write(outer.path().join("outside_mod.py"), "secret = 1\n").unwrap();
    let repo_dir = outer.path().join("repo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    crate::test_support::run_git(&repo_dir, &["init", "-q"]);
    crate::test_support::run_git(&repo_dir, &["config", "user.email", "test@example.com"]);
    crate::test_support::run_git(&repo_dir, &["config", "user.name", "Test"]);
    std::fs::write(repo_dir.join("src/ok.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(
        repo_dir.join("src/main.py"),
        "from ..outside_mod import secret\n# \".git/config\"\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("src/lib.rs"),
        "mod ok;\nmod escape;\nmod gitcfg;\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outer.path().join("outside_mod.py"),
            repo_dir.join("src/escape.rs"),
        )
        .unwrap();
        std::os::unix::fs::symlink(repo_dir.join(".git/config"), repo_dir.join("src/gitcfg.rs"))
            .unwrap();
    }

    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let reg = ToolRegistry::new(repo);

    let py_rel = reg
        .call_tool(
            "repo_inspect",
            json!({ "op": "related", "path": "src/main.py" }),
        )
        .unwrap();
    assert!(!py_rel.contains("outside_mod"), "got: {py_rel}");
    assert!(!py_rel.contains(".git/config"), "got: {py_rel}");

    let rs_rel = reg
        .call_tool(
            "repo_inspect",
            json!({ "op": "related", "path": "src/lib.rs" }),
        )
        .unwrap();
    assert!(rs_rel.contains("src/ok.rs"), "got: {rs_rel}");
    assert!(!rs_rel.contains("escape.rs"), "got: {rs_rel}");
    assert!(!rs_rel.contains("gitcfg.rs"), "got: {rs_rel}");
    assert!(!rs_rel.contains(".git/config"), "got: {rs_rel}");
    assert!(!rs_rel.contains("outside_mod"), "got: {rs_rel}");
}

#[test]
fn mcp_tools_block_ssh_gnupg_and_search_skips_symlinks() {
    let outer = tempfile::tempdir().unwrap();
    let outside_secret = outer.path().join("outside_secret.txt");
    std::fs::write(&outside_secret, "NEEDLE_OUTSIDE_SECRET\n").unwrap();

    let repo_dir = outer.path().join("repo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::create_dir_all(repo_dir.join(".ssh")).unwrap();
    std::fs::create_dir_all(repo_dir.join(".gnupg")).unwrap();
    crate::test_support::run_git(&repo_dir, &["init", "-q"]);
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn needle_ok() {}\n").unwrap();
    std::fs::write(repo_dir.join(".ssh/id_rsa"), "NEEDLE_SSH_KEY\n").unwrap();
    std::fs::write(repo_dir.join(".gnupg/secring.gpg"), "NEEDLE_GPG_KEY\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_secret, repo_dir.join("src/escape_link.txt")).unwrap();

    let repo = RepoContext::discover(Some(&repo_dir)).unwrap();
    let reg = ToolRegistry::new(repo);

    // Direct reads and symbol lookups must reject .ssh and .gnupg.
    assert!(
        reg.call_tool("repo_read", json!({ "items": [{ "path": ".ssh/id_rsa" }] }))
            .is_err()
    );
    assert!(
        reg.call_tool(
            "repo_read",
            json!({ "items": [{ "path": ".gnupg/secring.gpg" }] })
        )
        .is_err()
    );
    assert!(
        reg.call_tool("repo_symbols", json!({ "path": ".ssh/id_rsa" }))
            .is_err()
    );
    assert!(
        reg.call_tool("repo_symbols", json!({ "path": ".gnupg/secring.gpg" }))
            .is_err()
    );

    // Tree and symbols directory walks must omit .ssh and .gnupg.
    let tree = reg
        .call_tool("repo_inspect", json!({ "op": "tree", "max_depth": 3 }))
        .unwrap();
    assert!(!tree.contains(".ssh"), "tree leaked .ssh: {tree}");
    assert!(!tree.contains(".gnupg"), "tree leaked .gnupg: {tree}");
    assert!(!tree.contains("id_rsa"), "tree leaked id_rsa: {tree}");

    // Search must not return matches from .ssh, .gnupg, or outside symlink targets.
    let search = reg
        .call_tool("repo_search", json!({ "query": "NEEDLE_" }))
        .unwrap();
    assert!(!search.contains("NEEDLE_SSH_KEY"), "leaked ssh: {search}");
    assert!(!search.contains("NEEDLE_GPG_KEY"), "leaked gpg: {search}");
    assert!(
        !search.contains("NEEDLE_OUTSIDE_SECRET"),
        "leaked outside symlink target: {search}"
    );
}

#[test]
fn git_diff_rejects_colon_pathspec_in_rev() {
    let dir = crate::test_support::init_git_repo(&[("a.txt", "hello\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let err = reg
        .call_tool("repo_git", json!({ "op": "diff", "rev": "HEAD:a.txt" }))
        .unwrap_err();
    assert!(err.to_string().contains("':'"), "unexpected error: {err}");
}

#[test]
fn git_blame_and_repo_search_handle_extreme_numeric_bounds_without_overflow() {
    let dir = crate::test_support::init_git_repo(&[("a.txt", "needle line\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    // Must not panic with integer overflow in start + 49 or start + MAX_BLAME_SPAN - 1.
    let blame_res = reg.call_tool(
        "repo_git",
        json!({ "op": "blame", "path": "a.txt", "start_line": usize::MAX }),
    );
    assert!(blame_res.is_ok() || blame_res.is_err());

    // Must not overflow when offset is usize::MAX.
    let search_res = reg
        .call_tool(
            "repo_search",
            json!({ "query": "needle", "offset": usize::MAX }),
        )
        .unwrap();
    assert_eq!(search_res, "(none)");
}

#[test]
fn repo_search_single_file_truncation_and_exact_cap() {
    let dir =
        crate::test_support::init_git_repo(&[("one.txt", "hit 1\nhit 2\nhit 3\nhit 4\nhit 5\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    // 5 hits, max_matches=2 -> must report truncation with next_offset=2.
    let page1 = reg
        .call_tool("repo_search", json!({ "query": "hit", "max_matches": 2 }))
        .unwrap();
    assert!(page1.contains("matches=2 | files=1"), "page1: {page1}");
    assert!(page1.contains("next_offset=2"), "page1: {page1}");

    let page2 = reg
        .call_tool(
            "repo_search",
            json!({ "query": "hit", "max_matches": 2, "offset": 2 }),
        )
        .unwrap();
    assert!(page2.contains("3:hit 3"), "page2: {page2}");
    assert!(page2.contains("4:hit 4"), "page2: {page2}");
    assert!(page2.contains("next_offset=4"), "page2: {page2}");

    // Exact match count equal to max_matches -> must NOT report truncation.
    let exact = reg
        .call_tool("repo_search", json!({ "query": "hit", "max_matches": 5 }))
        .unwrap();
    assert!(exact.contains("matches=5 | files=1"), "exact: {exact}");
    assert!(!exact.contains("next_offset="), "exact: {exact}");
}

#[test]
fn repo_search_offset_suppresses_after_context_of_skipped_matches() {
    let content = [
        "before_zero",
        "NEEDLE_ZERO",
        "AFTER_ZERO_SHOULD_HIDE",
        "filler_1",
        "filler_2",
        "before_one",
        "NEEDLE_ONE",
        "AFTER_ONE_SHOULD_SHOW",
    ]
    .join("\n");
    let dir = crate::test_support::init_git_repo(&[("ctx.txt", &content)]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let out = reg
        .call_tool(
            "repo_search",
            json!({ "query": "NEEDLE_", "offset": 1, "context_lines": 1 }),
        )
        .unwrap();
    assert!(!out.contains("NEEDLE_ZERO"), "out: {out}");
    assert!(!out.contains("AFTER_ZERO_SHOULD_HIDE"), "out: {out}");
    assert!(out.contains("before_one"), "out: {out}");
    assert!(out.contains("NEEDLE_ONE"), "out: {out}");
    assert!(out.contains("AFTER_ONE_SHOULD_SHOW"), "out: {out}");
}

#[test]
fn repo_search_max_per_file_paginates_disjointly_with_offset() {
    let dir = crate::test_support::init_git_repo(&[
        ("a.txt", "tok a1\ntok a2\ntok a3\ntok a4\n"),
        ("b.txt", "tok b1\ntok b2\ntok b3\n"),
    ]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let p1 = reg
        .call_tool(
            "repo_search",
            json!({ "query": "tok", "max_per_file": 2, "max_matches": 3, "offset": 0 }),
        )
        .unwrap();
    assert!(p1.contains("tok a1"), "p1: {p1}");
    assert!(p1.contains("tok a2"), "p1: {p1}");
    assert!(!p1.contains("tok a3"), "p1: {p1}");
    assert!(p1.contains("tok b1"), "p1: {p1}");
    assert!(!p1.contains("tok b2"), "p1: {p1}");
    assert!(p1.contains("next_offset=3"), "p1: {p1}");

    let p2 = reg
        .call_tool(
            "repo_search",
            json!({ "query": "tok", "max_per_file": 2, "max_matches": 3, "offset": 3 }),
        )
        .unwrap();
    assert!(!p2.contains("tok a1"), "p2: {p2}");
    assert!(!p2.contains("tok a2"), "p2: {p2}");
    assert!(!p2.contains("tok b1"), "p2: {p2}");
    assert!(p2.contains("tok b2"), "p2: {p2}");
    assert!(!p2.contains("tok b3"), "p2: {p2}");
}

#[test]
fn repo_search_enforces_output_byte_cap_on_single_large_file() {
    let pad = "x".repeat(350);
    let mut big = String::new();
    for i in 0..300 {
        use std::fmt::Write as _;
        let _ = writeln!(big, "BIGMATCH_{i:03} {pad}");
    }
    let dir = crate::test_support::init_git_repo(&[("big.txt", &big)]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    let out = reg
        .call_tool(
            "repo_search",
            json!({ "query": "BIGMATCH_", "max_matches": 300 }),
        )
        .unwrap();
    let tail: String = out
        .chars()
        .rev()
        .take(200)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(out.contains("reason=bytes"), "out tail: {tail}");
    assert!(
        out.len() <= MAX_TOOL_OUTPUT_BYTES + 256,
        "output len {} exceeded cap",
        out.len()
    );
}

#[test]
fn format_sandbox_job_snapshot_preserves_persisted_counts_and_bounds_fallback() {
    use crate::sandbox::ExecOutput;
    use crate::sandbox::SandboxExecUser;
    use crate::sandbox::jobs::{
        INLINE_HEAD_LINES, INLINE_MAX_LINE_BYTES, INLINE_TAIL_LINES, JobSnapshot,
        MAX_INLINE_OUTPUT_BYTES, SandboxJobOutcome, SandboxJobState, SavedJobOutputMeta,
        compact_stream_for_memory,
    };

    // 1. Pre-compacted persisted output preserves exact omitted line count and does
    // not double-truncate long lines.
    let mut raw_stdout = String::new();
    for i in 0..250 {
        use std::fmt::Write as _;
        if i == 1 {
            let _ = writeln!(raw_stdout, "{}", "Z".repeat(INLINE_MAX_LINE_BYTES + 50));
        } else {
            let _ = writeln!(raw_stdout, "row-{i}");
        }
    }
    let (compacted_out, had_long) = compact_stream_for_memory(&raw_stdout);
    assert!(had_long);
    let snap_saved = JobSnapshot {
        state: SandboxJobState::Finished,
        elapsed: Duration::from_secs(1),
        run_as: SandboxExecUser::User,
        argv: vec!["build".into()],
        outcome: Some(SandboxJobOutcome::Output {
            output: ExecOutput {
                stdout: compacted_out,
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncated: false,
            },
            saved: Some(SavedJobOutputMeta {
                output_id: "out-123".into(),
                stdout_bytes: raw_stdout.len(),
                stderr_bytes: 0,
                stdout_lines: 250,
                stderr_lines: 0,
                stdout_had_long_lines: had_long,
                stderr_had_long_lines: false,
            }),
        }),
    };
    let formatted_saved = sandbox::format_sandbox_job_snapshot("job-1", snap_saved, true);
    let expected_omitted = 250 - (INLINE_HEAD_LINES + INLINE_TAIL_LINES);
    assert!(
        formatted_saved
            .text
            .contains(&format!("omitted={expected_omitted}")),
        "text: {}",
        formatted_saved.text
    );
    assert!(formatted_saved.text.contains("output_id=out-123"));
    assert_eq!(
        formatted_saved.text.matches("[line truncated:").count(),
        1,
        "long line must not be truncated twice: {}",
        formatted_saved.text
    );

    // 2. Non-persisted fallback (saved == None) bounds large output instead of
    // dumping raw multi-KiB text inline.
    let mut big_fallback = String::new();
    let pad = "M".repeat(300);
    for i in 0..200 {
        use std::fmt::Write as _;
        let _ = writeln!(big_fallback, "fb-{i:03} {pad}");
    }
    let snap_fallback = JobSnapshot {
        state: SandboxJobState::Finished,
        elapsed: Duration::from_secs(2),
        run_as: SandboxExecUser::User,
        argv: vec!["dump".into()],
        outcome: Some(SandboxJobOutcome::Output {
            output: ExecOutput {
                stdout: big_fallback.clone(),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncated: false,
            },
            saved: None,
        }),
    };
    let formatted_fb = sandbox::format_sandbox_job_snapshot("job-2", snap_fallback, true);
    assert!(
        formatted_fb.text.len() <= MAX_INLINE_OUTPUT_BYTES + 512,
        "fallback len {} exceeded cap",
        formatted_fb.text.len()
    );
    assert!(formatted_fb.text.contains("[truncated:"));
    assert!(!formatted_fb.text.contains("fb-100 "));
}

#[test]
fn repo_read_rev_rejects_tree_and_git_status_log_symbols_are_bounded() {
    let dir = crate::test_support::init_git_repo(&[("sub/file.txt", "hello\n")]);
    let repo = RepoContext::discover(Some(dir.path())).unwrap();
    let reg = ToolRegistry::new(repo);

    // Reading a tree object (directory) at HEAD fails via cat-file -t check.
    let err = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "sub", "rev": "HEAD" }] }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("not a file (blob)"), "got: {err}");

    // Normal blob read at HEAD still works.
    let ok = reg
        .call_tool(
            "repo_read",
            json!({ "items": [{ "path": "sub/file.txt", "rev": "HEAD" }] }),
        )
        .unwrap();
    assert!(ok.contains("hello"));

    // repo_symbols caps lines and bytes.
    let mut big_rs = String::new();
    for i in 0..900 {
        use std::fmt::Write as _;
        let _ = writeln!(big_rs, "pub fn sym_{i}() {{}}");
    }
    std::fs::write(dir.path().join("big_syms.rs"), &big_rs).unwrap();
    let formatted = reg
        .call_tool("repo_symbols", json!({ "path": "big_syms.rs" }))
        .unwrap();
    assert!(formatted.contains("[truncated:"));
    assert!(formatted.len() <= MAX_TOOL_OUTPUT_BYTES + 256);

    // git_status caps huge staged/unstaged lists.
    for i in 0..250 {
        let name = format!("staged_{i:03}.txt");
        std::fs::write(dir.path().join(&name), "x\n").unwrap();
    }
    let _ = Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status()
        .unwrap();
    for i in 0..250 {
        let name = format!("staged_{i:03}.txt");
        std::fs::write(dir.path().join(&name), "y\n").unwrap();
    }
    let status_out = reg
        .call_tool("repo_git", json!({ "op": "status" }))
        .unwrap();
    assert!(status_out.contains("[truncated:"));
    assert!(status_out.lines().count() <= 405);

    // git_log caps large commit output.
    let _ = Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status()
        .unwrap();
    let _ = Command::new("git")
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "commit",
            "-m",
            "many",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    for i in 0..10 {
        std::fs::write(dir.path().join(format!("c_{i}.txt")), "z\n").unwrap();
        let _ = Command::new("git")
            .args(["add", "."])
            .current_dir(dir.path())
            .status()
            .unwrap();
        let _ = Command::new("git")
            .args([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-m",
                &format!("c {i}"),
            ])
            .current_dir(dir.path())
            .status()
            .unwrap();
    }
    let log_out = reg
        .call_tool(
            "repo_git",
            json!({ "op": "log", "limit": 20, "stat": true }),
        )
        .unwrap();
    assert!(log_out.len() <= MAX_TOOL_OUTPUT_BYTES + 256);
}

#[test]
fn bounded_stream_tail_trims_blanks_and_scales_linearly() {
    assert!(sandbox::bounded_stream_tail("").is_empty());
    assert!(sandbox::bounded_stream_tail("\n  \n\t\n").is_empty());

    assert_eq!(
        sandbox::bounded_stream_tail("\n\nfirst\n\nlast\n\n"),
        vec!["first", "", "last"]
    );

    // 10k leading blank lines followed by 2 lines should return only those 2 lines.
    let mut blanks = "\n".repeat(10_000);
    blanks.push_str("ok-1\nok-2\n\n");
    assert_eq!(sandbox::bounded_stream_tail(&blanks), vec!["ok-1", "ok-2"]);

    // When preceded by earlier non-blank content, leading blanks inside the
    // final MAX_DISPLAY_STREAM_LINES window are preserved.
    let mut mixed = String::from("early\n");
    mixed.push_str(&"\n".repeat(crate::tool_display::MAX_DISPLAY_STREAM_LINES + 5));
    mixed.push_str("end\n");
    let tail = sandbox::bounded_stream_tail(&mixed);
    assert_eq!(tail.len(), crate::tool_display::MAX_DISPLAY_STREAM_LINES);
    assert_eq!(tail.first().map(String::as_str), Some(""));
    assert_eq!(tail.last().map(String::as_str), Some("end"));
}

#[test]
fn batch_repo_read_symbol_prefilter_and_single_walk_overview() {
    let (_dir, repo) = crate::test_support::init_git_repo_ctx(&[
        (
            "Cargo.toml",
            "[package]\nname = \"batch\"\nversion = \"0.1.0\"\n",
        ),
        (
            "src/lib.rs",
            "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n",
        ),
        ("src/other.rs", "pub fn unrelated() {}\n"),
    ]);
    let reg = ToolRegistry::new(repo);

    // Batch repo_read requesting two symbols and a range from the same file.
    let read_out = reg
        .call_tool(
            "repo_read",
            json!({
                "items": [
                    { "path": "src/lib.rs", "symbol": "alpha" },
                    { "path": "src/lib.rs", "symbol": "beta" },
                    { "path": "src/lib.rs", "start_line": 1, "end_line": 3 }
                ]
            }),
        )
        .unwrap();
    assert!(read_out.contains("symbol=alpha"));
    assert!(read_out.contains("symbol=beta"));
    assert!(read_out.contains("lines=1-3/7"));

    // Symbol search pre-filter matches target symbol case-insensitively and skips unrelated file.
    let sym_out = reg
        .call_tool("repo_symbols", json!({ "path": ".", "query": "ALPHA" }))
        .unwrap();
    assert!(sym_out.contains("alpha"));
    assert!(!sym_out.contains("unrelated"));

    // Single-walk overview includes counts, manifests, and depth<=2 tree.
    let overview = reg
        .call_tool("repo_inspect", json!({ "op": "overview" }))
        .unwrap();
    assert!(overview.contains("files=3"));
    assert!(overview.contains("manifests: Cargo.toml"));
    assert!(overview.contains("src/"));
    assert!(overview.contains("src/lib.rs"));
}
