// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz repository path containment, symlink escape resistance, `.git/`
//! isolation, and git revision validation against a fixed tempdir sandbox.

#![no_main]

use devacp::fuzz_hooks::{
    resolve_public_repo_path_in_root, resolve_safe_path_in_root, validate_git_rev,
};
use libfuzzer_sys::fuzz_target;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

fn sandbox_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("devacp-fuzz-repo-{}", std::process::id()));
        let repo = base.join("repo");
        let outside = base.join("outside");
        let _ = std::fs::create_dir_all(repo.join("src"));
        let _ = std::fs::create_dir_all(repo.join(".git"));
        let _ = std::fs::create_dir_all(&outside);
        let _ = std::fs::write(repo.join("src/lib.rs"), "// fuzz\n");
        let _ = std::fs::write(repo.join(".git/config"), "[core]\n");
        let _ = std::fs::write(outside.join("secret.txt"), "secret\n");

        #[cfg(unix)]
        {
            let link_specs = [
                (repo.join("link_out"), outside.clone()),
                (repo.join("link_git"), repo.join(".git/config")),
                (repo.join("link_in"), repo.join("src")),
            ];
            for (link_path, target) in link_specs {
                let _ = std::fs::remove_file(&link_path);
                let _ = std::os::unix::fs::symlink(target, link_path);
            }
        }

        std::fs::canonicalize(&repo).expect("canonicalize fuzz repo root")
    })
    .as_path()
}

fn has_git_component(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
}

fn check_candidate(root: &Path, candidate: &str) {
    if let Ok(resolved) = resolve_safe_path_in_root(root, candidate) {
        assert!(!candidate.contains('\0'), "accepted path with NUL byte");
        assert!(
            resolved.starts_with(root),
            "resolve_safe_path escaped root: candidate={candidate:?} resolved={resolved:?}"
        );
        if resolved.exists() {
            let canon = std::fs::canonicalize(&resolved).expect("canonicalize existing path");
            assert!(
                canon.starts_with(root),
                "canonical path escaped root: candidate={candidate:?} canon={canon:?}"
            );
        }
    }

    if let Ok(resolved) = resolve_public_repo_path_in_root(root, candidate) {
        assert!(
            resolved.starts_with(root),
            "resolve_public_repo_path escaped root: candidate={candidate:?} resolved={resolved:?}"
        );
        assert!(
            !has_git_component(root, &resolved),
            "resolve_public_repo_path allowed .git path: candidate={candidate:?} resolved={resolved:?}"
        );
        if resolved.exists() {
            let canon =
                std::fs::canonicalize(&resolved).expect("canonicalize existing public path");
            assert!(
                canon.starts_with(root),
                "canonical public path escaped root: candidate={candidate:?} canon={canon:?}"
            );
            assert!(
                !has_git_component(root, &canon),
                "canonical public path exposed .git: candidate={candidate:?} canon={canon:?}"
            );
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }
    let root = sandbox_root();
    let s = String::from_utf8_lossy(data);

    check_candidate(root, &s);
    for prefix in ["link_out/", "link_git/", "link_in/", ".git/", "../"] {
        let composed = format!("{prefix}{s}");
        check_candidate(root, &composed);
    }

    if validate_git_rev(&s).is_ok() {
        assert!(!s.is_empty());
        assert!(!s.starts_with('-'));
        assert!(!s.chars().any(|c| c.is_control() || c.is_whitespace()));
    }
});
