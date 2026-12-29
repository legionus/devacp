// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use crate::sessions::schema::{SCHEMA_VERSION, SandboxJobOutputRecord, validate_output_id};
use crate::sessions::{CreateSessionParams, ForkSessionParams, SessionStore};
use rusqlite::Connection;

fn make_session(store: &SessionStore, id: &str, repo_root: &str, ts: u64) {
    store
        .create_session(&CreateSessionParams {
            id: id.to_string(),
            parent_session_id: None,
            repo_root: repo_root.to_string(),
            repo_name: "repo".to_string(),
            git_branch: "main".to_string(),
            agent: "opencode".to_string(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".to_string(),
            acp_session_id: format!("acp-{id}"),
            title: format!("session {id}"),
            ts,
        })
        .unwrap();
}

#[test]
fn validates_and_normalizes_output_uuids() {
    let upper = "550E8400-E29B-41D4-A716-446655440000";
    assert_eq!(
        validate_output_id(&format!("  {upper}  ")).unwrap(),
        "550e8400-e29b-41d4-a716-446655440000"
    );
    for bad in ["", "   ", "../etc/passwd", "not-a-uuid", "job-1-abcd"] {
        assert!(
            validate_output_id(bad).is_err(),
            "expected error for {bad:?}"
        );
    }
}

#[test]
fn migrates_v5_schema_to_v6_with_job_output_tables() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("sessions.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id                    TEXT PRIMARY KEY,
                parent_session_id     TEXT REFERENCES sessions(id) ON DELETE SET NULL,
                fork_from_seq         INTEGER,
                repo_root             TEXT NOT NULL,
                repo_name             TEXT NOT NULL,
                git_branch            TEXT NOT NULL DEFAULT '',
                agent                 TEXT NOT NULL,
                model                 TEXT NOT NULL DEFAULT '',
                mode                  TEXT NOT NULL DEFAULT '',
                sandbox               TEXT NOT NULL DEFAULT '',
                title                 TEXT NOT NULL DEFAULT '',
                preview               TEXT NOT NULL DEFAULT '',
                created_ts            INTEGER NOT NULL,
                updated_ts            INTEGER NOT NULL,
                message_count         INTEGER NOT NULL DEFAULT 0,
                last_acp_session_id   TEXT NOT NULL DEFAULT '',
                agent_session_deleted INTEGER NOT NULL DEFAULT 1
            );
            PRAGMA user_version = 5;",
        )
        .unwrap();
    }

    let _store = SessionStore::open(db_path.clone()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('sandbox_job_outputs', 'session_job_outputs')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 2);
}

#[test]
fn writes_private_files_and_slices_ranges_tail_and_queries() {
    let dir = tempfile::tempdir().unwrap();
    let out_id = "550e8400-e29b-41d4-a716-446655440001";
    let stdout = (1..=50)
        .map(|i| {
            if i == 12 || i == 37 {
                format!("line {i}: ERROR boom")
            } else {
                format!("line {i}: ok")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let stderr = "";

    let created_dir = write_job_output_files(dir.path(), out_id, &stdout, stderr).unwrap();
    assert!(created_dir.join("stdout").is_file());
    assert!(created_dir.join("stderr").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&created_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(created_dir.join("stdout"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Range slice
    let range = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: Some(10),
            max_lines: Some(3),
            tail_lines: None,
            query: None,
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap();
    assert_eq!(range.total_lines, 50);
    assert_eq!(range.shown_start_line, 10);
    assert_eq!(range.shown_end_line, 12);
    assert!(range.truncated);
    assert!(range.content.contains("10|line 10: ok"));
    assert!(range.content.contains("12|line 12: ERROR boom"));

    // Tail slice
    let tail = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: None,
            tail_lines: Some(2),
            query: None,
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap();
    assert_eq!(tail.shown_start_line, 49);
    assert_eq!(tail.shown_end_line, 50);
    assert!(tail.truncated);
    assert!(tail.content.contains("50|line 50: ok"));

    // Case-insensitive query with start_line floor
    let matched = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: Some(20),
            max_lines: Some(10),
            tail_lines: None,
            query: Some("error"),
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap();
    assert_eq!(matched.matched_lines, Some(1));
    assert_eq!(matched.shown_start_line, 37);
    assert_eq!(matched.shown_end_line, 37);
    assert!(!matched.truncated);

    // Empty stream
    let empty = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stderr,
            start_line: None,
            max_lines: None,
            tail_lines: None,
            query: Some("anything"),
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap();
    assert_eq!(empty.total_lines, 0);
    assert_eq!(empty.matched_lines, Some(0));
    assert!(empty.content.is_empty());

    // Byte cap truncation
    let huge_id = "550e8400-e29b-41d4-a716-446655440002";
    let huge = (1..=300)
        .map(|i| format!("row-{i:03}-{}", "x".repeat(200)))
        .collect::<Vec<_>>()
        .join("\n");
    write_job_output_files(dir.path(), huge_id, &huge, "").unwrap();
    let capped = read_job_output_slice(
        dir.path(),
        huge_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: Some(1),
            max_lines: Some(300),
            tail_lines: None,
            query: None,
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap();
    assert!(capped.truncated);
    assert!(capped.content.len() <= MAX_JOB_OUTPUT_SLICE_BYTES);

    // Missing file error
    let missing_err = read_job_output_slice(
        dir.path(),
        "550e8400-e29b-41d4-a716-446655440099",
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: None,
            tail_lines: None,
            query: None,
            is_regex: false,
            context_lines: None,
        },
    )
    .unwrap_err();
    assert!(missing_err.to_string().contains("not present on disk"));
}

#[test]
fn scopes_records_by_repo_and_preserves_files_across_forks_until_last_delete() {
    let dir = tempfile::tempdir().unwrap();
    let outputs_dir = dir.path().join("job-outputs");
    let store = SessionStore::open(dir.path().join("sessions.db")).unwrap();

    make_session(&store, "parent-1", "/repo/a", 100);
    let out_id = "550e8400-e29b-41d4-a716-446655440010";
    write_job_output_files(&outputs_dir, out_id, "hello\n", "err\n").unwrap();

    let rec = SandboxJobOutputRecord {
        output_id: out_id.to_string(),
        repo_root: "/repo/a".to_string(),
        job_id: "job-1-aaaa".to_string(),
        argv_json: "[\"cargo\",\"test\"]".to_string(),
        exit_code: Some(0),
        timed_out: false,
        truncated: false,
        stdout_bytes: 6,
        stderr_bytes: 4,
        stdout_lines: 1,
        stderr_lines: 1,
        created_ts: 110,
    };

    // Unknown session returns false without inserting.
    assert!(!store.record_sandbox_job_output("missing", &rec).unwrap());
    assert!(store.record_sandbox_job_output("parent-1", &rec).unwrap());

    // Repo scoping
    assert!(
        store
            .get_sandbox_job_output(out_id, "/repo/a")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_sandbox_job_output(out_id, "/repo/b")
            .unwrap()
            .is_none()
    );

    // Fork inherits output link
    let _forked = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "parent-1".to_string(),
            new_session_id: "child-1".to_string(),
            up_to_seq: None,
            agent: "opencode".to_string(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".to_string(),
            title: "forked".to_string(),
            ts: 120,
        })
        .unwrap();

    // Deleting parent keeps DB record and disk files alive for child.
    assert!(
        store
            .delete_session_with_outputs_dir("parent-1", &outputs_dir)
            .unwrap()
    );
    assert!(
        store
            .get_sandbox_job_output(out_id, "/repo/a")
            .unwrap()
            .is_some()
    );
    assert!(outputs_dir.join(out_id).join("stdout").is_file());

    // Deleting child removes DB record and disk files.
    assert!(
        store
            .delete_session_with_outputs_dir("child-1", &outputs_dir)
            .unwrap()
    );
    assert!(
        store
            .get_sandbox_job_output(out_id, "/repo/a")
            .unwrap()
            .is_none()
    );
    assert!(!outputs_dir.join(out_id).exists());
}

#[test]
fn filters_with_regex_and_merges_context_line_groups() {
    let dir = tempfile::tempdir().unwrap();
    let out_id = "550e8400-e29b-41d4-a716-446655440020";
    let stdout = [
        "1 ok",
        "2 before-a",
        "3 error[E0308]: mismatched types",
        "4 between-a-b",
        "5 FATAL: aborting",
        "6 after-b",
        "7 filler",
        "8 filler",
        "9 filler",
        "10 before-c",
        "11 panicked at foo",
        "12 after-c",
    ]
    .join("\n");
    write_job_output_files(dir.path(), out_id, &stdout, "").unwrap();

    // Regex alternation + overlapping windows (lines 3 and 5 merge) + disjoint group (line 11).
    let res = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: None,
            tail_lines: None,
            query: Some(r"error\[E\d+\]|fatal|panicked"),
            is_regex: true,
            context_lines: Some(1),
        },
    )
    .unwrap();
    assert_eq!(res.matched_lines, Some(3));
    assert!(!res.truncated);
    assert_eq!(res.shown_start_line, 2);
    assert_eq!(res.shown_end_line, 12);
    assert_eq!(
        res.content,
        [
            "2-2 before-a",
            "3:3 error[E0308]: mismatched types",
            "4-4 between-a-b",
            "5:5 FATAL: aborting",
            "6-6 after-b",
            "--",
            "10-10 before-c",
            "11:11 panicked at foo",
            "12-12 after-c",
        ]
        .join("\n")
    );

    // Truncating with max_lines stops cleanly inside context output.
    let limited = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: Some(3),
            tail_lines: None,
            query: Some(r"error\[E\d+\]|fatal|panicked"),
            is_regex: true,
            context_lines: Some(1),
        },
    )
    .unwrap();
    assert!(limited.truncated);
    assert_eq!(limited.shown_start_line, 2);
    assert_eq!(limited.shown_end_line, 4);

    // Invalid regex fails with an explicit error.
    let bad = read_job_output_slice(
        dir.path(),
        out_id,
        &JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: None,
            tail_lines: None,
            query: Some("[unclosed"),
            is_regex: true,
            context_lines: Some(1),
        },
    )
    .unwrap_err();
    assert!(bad.to_string().contains("Invalid regex"), "{bad}");
}

#[test]
fn upsert_job_output_preserves_fork_links_and_truncates_oversized_first_utf8_line() {
    let dir = tempfile::tempdir().unwrap();
    let outputs_dir = dir.path().join("job-outputs");
    let store = SessionStore::open(dir.path().join("sessions.db")).unwrap();

    make_session(&store, "parent-up", "/repo/a", 100);
    let out_id = "550e8400-e29b-41d4-a716-446655440030";
    let rec = SandboxJobOutputRecord {
        output_id: out_id.to_string(),
        repo_root: "/repo/a".to_string(),
        job_id: "job-1-bbbb".to_string(),
        argv_json: "[\"make\"]".to_string(),
        exit_code: Some(0),
        timed_out: false,
        truncated: false,
        stdout_bytes: 10,
        stderr_bytes: 0,
        stdout_lines: 1,
        stderr_lines: 0,
        created_ts: 105,
    };
    assert!(store.record_sandbox_job_output("parent-up", &rec).unwrap());
    let _fork = store
        .fork_session_from_seq(&ForkSessionParams {
            source_session_id: "parent-up".to_string(),
            new_session_id: "child-up".to_string(),
            up_to_seq: None,
            agent: "opencode".to_string(),
            model: String::new(),
            mode: String::new(),
            sandbox: "local".to_string(),
            title: "fork".to_string(),
            ts: 110,
        })
        .unwrap();

    // Upserting the same output_id must NOT cascade-delete child-up's link.
    let updated = SandboxJobOutputRecord {
        exit_code: Some(2),
        truncated: true,
        ..rec
    };
    assert!(
        store
            .record_sandbox_job_output("parent-up", &updated)
            .unwrap()
    );
    assert!(
        store
            .delete_session_with_outputs_dir("parent-up", &outputs_dir)
            .unwrap()
    );
    let still = store
        .get_sandbox_job_output(out_id, "/repo/a")
        .unwrap()
        .expect("fork link must survive parent upsert and deletion");
    assert_eq!(still.exit_code, Some(2));
    assert!(still.truncated);

    // Oversized single line (~40 KiB of 4-byte UTF-8 chars) must truncate cleanly in all modes.
    let big_line_id = "550e8400-e29b-41d4-a716-446655440031";
    let mut big_line = "needle:".to_string();
    big_line.push_str(&"é".repeat(20_500));
    assert!(big_line.len() > MAX_JOB_OUTPUT_SLICE_BYTES);
    write_job_output_files(&outputs_dir, big_line_id, &big_line, "").unwrap();

    for params in [
        JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: Some(1),
            max_lines: Some(10),
            tail_lines: None,
            query: None,
            is_regex: false,
            context_lines: None,
        },
        JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: None,
            tail_lines: Some(5),
            query: None,
            is_regex: false,
            context_lines: None,
        },
        JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: Some(10),
            tail_lines: None,
            query: Some("needle"),
            is_regex: false,
            context_lines: None,
        },
        JobOutputReadParams {
            stream: JobOutputStream::Stdout,
            start_line: None,
            max_lines: Some(10),
            tail_lines: None,
            query: Some("needle"),
            is_regex: false,
            context_lines: Some(2),
        },
    ] {
        let slice = read_job_output_slice(&outputs_dir, big_line_id, &params).unwrap();
        assert!(slice.truncated);
        assert_eq!(slice.shown_start_line, 1);
        assert_eq!(slice.shown_end_line, 1);
        assert!(slice.content.len() <= MAX_JOB_OUTPUT_SLICE_BYTES);
        assert!(slice.content.contains("...[line truncated]"));
        assert!(slice.content.contains("needle:"));
    }
}
