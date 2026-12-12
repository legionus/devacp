// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn validates_ref_names_and_rejects_reserved() {
    assert!(validate_ref_name("linux").is_ok());
    assert!(validate_ref_name("xkbcommon-1.8").is_ok());
    assert!(validate_ref_name("primary").is_err());
    assert!(validate_ref_name("MAIN").is_err());
    assert!(validate_ref_name("default").is_err());
    assert!(validate_ref_name(".").is_err());
    assert!(validate_ref_name("..").is_err());
    assert!(validate_ref_name("-bad").is_err());
    assert!(validate_ref_name("a/b").is_err());
    assert!(validate_ref_name(&"x".repeat(65)).is_err());
}

#[test]
fn parses_cli_ref_args() {
    let (name, path) = parse_ref_cli_arg("linux=/srv/linux").unwrap();
    assert_eq!(name, "linux");
    assert_eq!(path, PathBuf::from("/srv/linux"));

    // Paths containing '=' preserve everything after the first '='.
    let (name_eq, path_eq) = parse_ref_cli_arg("ref1=/tmp/dir=v1").unwrap();
    assert_eq!(name_eq, "ref1");
    assert_eq!(path_eq, PathBuf::from("/tmp/dir=v1"));

    assert!(parse_ref_cli_arg("missing_equals").is_err());
    assert!(parse_ref_cli_arg("linux=").is_err());
    assert!(parse_ref_cli_arg("primary=/srv/linux").is_err());
    assert!(parse_ref_cli_arg("linux=/tmp/a\nb").is_err());
}

#[test]
fn registry_validates_paths_containment_and_limits() {
    let ref_dir = tempfile::tempdir().unwrap();
    std::fs::write(ref_dir.path().join("README"), "kernel").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "nope").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("secret"), ref_dir.path().join("escape"))
        .unwrap();

    let override_dir = tempfile::tempdir().unwrap();

    let mut configs = BTreeMap::new();
    configs.insert(
        "linux".into(),
        RefRepoConfig {
            path: ref_dir.path().to_path_buf(),
            description: Some("Kernel source".into()),
            mount_in_sandbox: true,
        },
    );

    let reg = RefRepoRegistry::build(&configs, &[]).unwrap();
    assert_eq!(reg.len(), 1);
    assert!(!reg.is_empty());
    let entry = reg.get("linux").unwrap();
    assert!(entry.is_read_only());
    assert!(entry.mount_in_sandbox);
    assert_eq!(entry.description.as_deref(), Some("Kernel source"));
    assert_eq!(
        entry.context().root,
        std::fs::canonicalize(ref_dir.path()).unwrap()
    );
    assert!(
        entry
            .context()
            .is_git_internal_path(&entry.context().root.join(".git/config"))
    );
    #[cfg(unix)]
    assert!(entry.context().resolve_safe_path("escape").is_err());

    // CLI override replaces path while preserving metadata from config.
    let reg_override = RefRepoRegistry::build(
        &configs,
        &[("linux".into(), override_dir.path().to_path_buf())],
    )
    .unwrap();
    let overridden = reg_override.get("linux").unwrap();
    assert_eq!(
        overridden.context().root,
        std::fs::canonicalize(override_dir.path()).unwrap()
    );
    assert_eq!(overridden.description.as_deref(), Some("Kernel source"));

    // Exceeding MAX_REF_REPOS is rejected.
    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_REF_REPOS {
        too_many.insert(
            format!("ref_{i}"),
            RefRepoConfig {
                path: ref_dir.path().to_path_buf(),
                description: None,
                mount_in_sandbox: false,
            },
        );
    }
    assert!(RefRepoRegistry::build(&too_many, &[]).is_err());
}
