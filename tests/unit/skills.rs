// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;
use std::os::unix::fs::symlink;

#[test]
fn discovers_skills_parses_frontmatter_and_handles_missing_or_file_root() {
    assert!(SkillRegistry::discover(None).unwrap().is_empty());

    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("does-not-exist");
    let missing_reg = SkillRegistry::discover(Some(&missing)).unwrap();
    assert!(missing_reg.is_empty());
    assert!(missing_reg.root().is_none());

    let file_path = tmp.path().join("not-a-dir");
    std::fs::write(&file_path, "hello").unwrap();
    assert!(SkillRegistry::discover(Some(&file_path)).is_err());

    let root = tmp.path().join("skills");
    std::fs::create_dir_all(&root).unwrap();

    // Skipped entries: dotfiles, invalid names, dirs without SKILL.md.
    std::fs::create_dir_all(root.join(".hidden")).unwrap();
    std::fs::write(root.join(".hidden/SKILL.md"), "hidden").unwrap();
    std::fs::create_dir_all(root.join("bad name")).unwrap();
    std::fs::write(root.join("bad name/SKILL.md"), "bad").unwrap();
    std::fs::create_dir_all(root.join("no-md")).unwrap();

    // Valid skills with various description formats.
    let s1 = root.join("alpha");
    std::fs::create_dir_all(&s1).unwrap();
    std::fs::write(
        s1.join("SKILL.md"),
        "---\nname: alpha\ndescription: \"Quoted alpha description\"\n---\nBody\n",
    )
    .unwrap();

    let s2 = root.join("beta");
    std::fs::create_dir_all(&s2).unwrap();
    std::fs::write(
        s2.join("SKILL.md"),
        "---\ndescription: >-\n  First line\n  second line\n---\nBody\n",
    )
    .unwrap();

    let s3 = root.join("gamma");
    std::fs::create_dir_all(&s3).unwrap();
    std::fs::write(
        s3.join("SKILL.md"),
        "---\ndescription: 'Single quoted'\n---\nBody\n",
    )
    .unwrap();

    let s4 = root.join("delta");
    std::fs::create_dir_all(&s4).unwrap();
    std::fs::write(
        s4.join("SKILL.md"),
        "# Heading\n\nFallback body description.\n",
    )
    .unwrap();

    // Symlink escaping skills_dir and SKILL.md symlink escaping skill dir must be skipped.
    let outside = tmp.path().join("outside-skill");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("SKILL.md"), "escaped").unwrap();
    symlink(&outside, root.join("escape-dir")).unwrap();

    let escape_md_dir = root.join("escape-md");
    std::fs::create_dir_all(&escape_md_dir).unwrap();
    symlink(outside.join("SKILL.md"), escape_md_dir.join("SKILL.md")).unwrap();

    let reg = SkillRegistry::discover(Some(&root)).unwrap();
    assert_eq!(reg.len(), 4);
    assert_eq!(
        reg.root(),
        Some(std::fs::canonicalize(&root).unwrap().as_path())
    );
    assert_eq!(
        reg.get("alpha").unwrap().description,
        "Quoted alpha description"
    );
    assert_eq!(
        reg.get("beta").unwrap().description,
        "First line second line"
    );
    assert_eq!(reg.get("gamma").unwrap().description, "Single quoted");
    assert_eq!(
        reg.get("delta").unwrap().description,
        "Fallback body description."
    );
    assert!(reg.get("escape-dir").is_none());
    assert!(reg.get("escape-md").is_none());
}

#[test]
fn sandbox_path_list_files_and_read_file_enforce_containment_and_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    let skill = root.join("lint");
    std::fs::create_dir_all(skill.join("scripts")).unwrap();
    std::fs::create_dir_all(skill.join(".git")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Run linters\n---\nInstructions",
    )
    .unwrap();
    std::fs::write(skill.join("scripts/check.sh"), "#!/bin/sh\necho ok\n").unwrap();
    std::fs::write(skill.join("notes.txt"), "reference note").unwrap();
    std::fs::write(skill.join("binary.bin"), b"abc\0def").unwrap();
    std::fs::write(skill.join(".git/config"), "secret").unwrap();

    let big = "x".repeat(MAX_SKILL_FILE_BYTES + 100);
    std::fs::write(skill.join("big.txt"), big).unwrap();

    let outside = tmp.path().join("secret.txt");
    std::fs::write(&outside, "top-secret").unwrap();
    symlink(&outside, skill.join("escape.txt")).unwrap();

    let reg = SkillRegistry::discover(Some(&root)).unwrap();

    assert_eq!(
        reg.sandbox_path_for("lint", Some(SandboxDriverKind::Podman)),
        Some("/skills/lint".to_string())
    );
    assert_eq!(
        reg.sandbox_path_for("lint", Some(SandboxDriverKind::Qemu)),
        Some("/skills/lint".to_string())
    );
    assert_eq!(
        reg.sandbox_path_for("lint", Some(SandboxDriverKind::Ssh)),
        None
    );
    assert_eq!(reg.sandbox_path_for("lint", None), None);
    assert_eq!(
        reg.sandbox_path_for("unknown", Some(SandboxDriverKind::Podman)),
        None
    );

    let files = reg.list_skill_files("lint").unwrap();
    assert_eq!(
        files,
        vec!["big.txt", "binary.bin", "notes.txt", "scripts/check.sh"]
    );

    let (rel, body, trunc) = reg.read_skill_file("lint", None).unwrap();
    assert_eq!(rel, "SKILL.md");
    assert!(body.contains("Instructions"));
    assert!(!trunc);

    let (script_rel, script_body, _) = reg
        .read_skill_file("lint", Some("scripts/check.sh"))
        .unwrap();
    assert_eq!(script_rel, "scripts/check.sh");
    assert!(script_body.contains("echo ok"));

    let (_, big_body, big_trunc) = reg.read_skill_file("lint", Some("big.txt")).unwrap();
    assert_eq!(big_body.len(), MAX_SKILL_FILE_BYTES);
    assert!(big_trunc);

    for bad_path in [
        "../outside",
        "/etc/passwd",
        ".git/config",
        "escape.txt",
        "binary.bin",
        "",
        "missing.txt",
        "bad\nname",
    ] {
        assert!(
            reg.read_skill_file("lint", Some(bad_path)).is_err(),
            "expected error for path {bad_path:?}"
        );
    }
    assert!(reg.read_skill_file("missing-skill", None).is_err());
    assert!(reg.list_skill_files("missing-skill").is_err());
}

#[test]
fn expand_slash_prompt_wraps_skill_md_and_handles_drivers_and_non_skills() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    let skill = root.join("audit");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Audit code\n---\nCheck scripts/audit.sh",
    )
    .unwrap();
    let reg = SkillRegistry::discover(Some(&root)).unwrap();

    // Bare /skill invocation.
    let podman = reg
        .expand_slash_prompt("/audit", Some(SandboxDriverKind::Podman))
        .unwrap()
        .unwrap();
    assert!(podman.starts_with("<skill name=\"audit\" sandbox_path=\"/skills/audit\">\n"));
    assert!(podman.contains("Check scripts/audit.sh\n</skill>\n\n"));
    assert!(podman.ends_with("Follow the instructions in the <skill> block above."));

    // With trailing multiline args across drivers.
    let qemu = reg
        .expand_slash_prompt(
            "  /audit focus on auth\nline 2",
            Some(SandboxDriverKind::Qemu),
        )
        .unwrap()
        .unwrap();
    assert!(qemu.contains("sandbox_path=\"/skills/audit\""));
    assert!(qemu.ends_with("</skill>\n\nfocus on auth\nline 2"));

    let ssh = reg
        .expand_slash_prompt("/audit run", Some(SandboxDriverKind::Ssh))
        .unwrap()
        .unwrap();
    assert!(ssh.starts_with("<skill name=\"audit\">\n"));

    let none_drv = reg
        .expand_slash_prompt("/audit run", None)
        .unwrap()
        .unwrap();
    assert!(none_drv.starts_with("<skill name=\"audit\">\n"));

    // Non-skill slash commands and plain prompts pass through unchanged.
    assert!(
        reg.expand_slash_prompt("/unknown arg", Some(SandboxDriverKind::Podman))
            .is_none()
    );
    assert!(
        reg.expand_slash_prompt("hello /audit", Some(SandboxDriverKind::Podman))
            .is_none()
    );
    assert!(
        reg.expand_slash_prompt("/", Some(SandboxDriverKind::Podman))
            .is_none()
    );
}

#[cfg(unix)]
#[test]
fn list_skill_files_blocks_git_symlinks_and_survives_symlink_cycles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("skills");
    let skill = root.join("cycled");
    std::fs::create_dir_all(skill.join(".git")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Cycle test\n---\nBody",
    )
    .unwrap();
    std::fs::write(skill.join(".git/config"), "secret").unwrap();
    std::fs::write(skill.join("keep.txt"), "ok").unwrap();
    symlink(".git", skill.join("git_dir_link")).unwrap();
    symlink(".git/config", skill.join("git_cfg_link")).unwrap();
    symlink(".", skill.join("loop_a")).unwrap();
    symlink(".", skill.join("loop_b")).unwrap();

    let reg = SkillRegistry::discover(Some(&root)).unwrap();
    let files = reg.list_skill_files("cycled").unwrap();
    assert_eq!(files, vec!["keep.txt".to_string()]);
}

#[cfg(unix)]
#[test]
fn skill_reads_block_ssh_gnupg_and_symlinks_via_cap_std() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "secret-outside").unwrap();

    let root = tmp.path().join("skills");
    let skill = root.join("sec");
    std::fs::create_dir_all(skill.join(".ssh")).unwrap();
    std::fs::create_dir_all(skill.join(".gnupg")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Security test\n---\nBody",
    )
    .unwrap();
    std::fs::write(skill.join(".ssh/id_rsa"), "ssh-secret").unwrap();
    std::fs::write(skill.join(".gnupg/secring.gpg"), "gpg-secret").unwrap();
    symlink(&outside, skill.join("link.txt")).unwrap();
    symlink(skill.join(".ssh/id_rsa"), skill.join("ssh_link.txt")).unwrap();

    let reg = SkillRegistry::discover(Some(&root)).unwrap();
    assert_eq!(reg.list_skill_files("sec").unwrap(), Vec::<String>::new());
    assert!(reg.read_skill_file("sec", Some(".ssh/id_rsa")).is_err());
    assert!(
        reg.read_skill_file("sec", Some(".gnupg/secring.gpg"))
            .is_err()
    );
    assert!(reg.read_skill_file("sec", Some("link.txt")).is_err());
    assert!(reg.read_skill_file("sec", Some("ssh_link.txt")).is_err());
    let (rel, body, _) = reg.read_skill_file("sec", None).unwrap();
    assert_eq!(rel, "SKILL.md");
    assert!(body.contains("Body"));
}

#[test]
fn read_bounded_utf8_file_truncates_on_scalar_boundary_without_replacement_char() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("utf8.txt");
    // "ab" (2 bytes) + '😀' (4 bytes) = 6 bytes; cap at 4 bytes cuts inside emoji.
    std::fs::write(&p, "ab😀").unwrap();
    let file = std::fs::File::open(&p).unwrap();
    let (content, truncated) = read_bounded_utf8_file(file, "utf8.txt", 4).unwrap();
    assert!(truncated);
    assert_eq!(content, "ab");
    assert!(!content.contains('\u{FFFD}'));
}
