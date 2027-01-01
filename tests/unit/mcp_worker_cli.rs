// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

#[test]
fn parses_worker_mode_with_all_options() {
    let parsed = parse_args(args(&[
        "--worker",
        "--repo",
        "/work",
        "--display-root",
        "/host/repo",
        "--ref",
        "linux=/refs/linux",
        "--ref",
        "docs=/refs/docs",
        "--skills-dir",
        "/skills",
    ]))
    .unwrap();

    assert_eq!(
        parsed,
        ParsedCommand::Run(WorkerCliArgs {
            mode: WorkerMode::ReadOnly,
            repo: Some(PathBuf::from("/work")),
            display_root: Some(PathBuf::from("/host/repo")),
            refs: vec![
                ("linux".to_string(), PathBuf::from("/refs/linux")),
                ("docs".to_string(), PathBuf::from("/refs/docs")),
            ],
            skills_dir: Some(PathBuf::from("/skills")),
        })
    );
}

#[test]
fn parses_edit_worker_mode_and_info_flags() {
    let parsed = parse_args(args(&["--edit-worker", "--repo", "/work"])).unwrap();
    assert_eq!(
        parsed,
        ParsedCommand::Run(WorkerCliArgs {
            mode: WorkerMode::Edit,
            repo: Some(PathBuf::from("/work")),
            display_root: None,
            refs: Vec::new(),
            skills_dir: None,
        })
    );

    assert_eq!(
        parse_args(args(&["--version"])).unwrap(),
        ParsedCommand::Version
    );
    assert_eq!(parse_args(args(&["-V"])).unwrap(), ParsedCommand::Version);
    assert_eq!(parse_args(args(&["--help"])).unwrap(), ParsedCommand::Help);
    assert_eq!(parse_args(args(&["-h"])).unwrap(), ParsedCommand::Help);
}

#[test]
fn rejects_missing_conflicting_unknown_and_invalid_arguments() {
    assert!(parse_args(args(&[])).is_err());
    assert!(parse_args(args(&["--repo", "/work"])).is_err());
    assert!(parse_args(args(&["--worker", "--edit-worker"])).is_err());
    assert!(parse_args(args(&["--worker", "--bogus"])).is_err());
    assert!(parse_args(args(&["--worker", "--repo"])).is_err());
    assert!(parse_args(args(&["--worker", "--display-root"])).is_err());
    assert!(parse_args(args(&["--worker", "--skills-dir"])).is_err());
    assert!(parse_args(args(&["--worker", "--ref"])).is_err());
    assert!(parse_args(args(&["--worker", "--ref", "missing_equals"])).is_err());
    assert!(parse_args(args(&["--worker", "--ref", "primary=/refs/a"])).is_err());
}
