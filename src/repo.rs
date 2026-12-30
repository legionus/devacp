// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Context, Result, anyhow};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct GitWorktreeStatus {
    pub modified: usize,
    pub deleted: usize,
}

impl GitWorktreeStatus {
    /// Format non-zero counts compactly (`+M/-D`, `+M`, or `-D`).
    pub(crate) fn format_compact(self) -> Option<String> {
        match (self.modified, self.deleted) {
            (0, 0) => None,
            (m, 0) => Some(format!("+{m}")),
            (0, d) => Some(format!("-{d}")),
            (m, d) => Some(format!("+{m}/-{d}")),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RepoContext {
    pub root: PathBuf,
    pub display_root: Option<PathBuf>,
    pub is_git: bool,
    pub branch: Option<String>,
    pub head_short: Option<String>,
    pub is_worktree: bool,
    pub common_root: Option<PathBuf>,
}

impl RepoContext {
    /// Returns the path displayed in `repo_inspect(op="overview")` (the host
    /// repository path when running inside a containerized MCP worker).
    pub(crate) fn display_root_path(&self) -> &Path {
        self.display_root.as_deref().unwrap_or(&self.root)
    }

    /// Discover the repository root starting at `path` (or current working directory).
    /// If inside a git repository, resolves the git toplevel and reads branch/HEAD metadata.
    /// Otherwise falls back to the canonicalized target directory with `is_git = false`.
    pub(crate) fn discover(path: Option<&Path>) -> Result<Self> {
        let start = match path {
            Some(p) => p.to_path_buf(),
            None => std::env::current_dir().context("Failed to determine current directory")?,
        };
        if !start.exists() {
            return Err(anyhow!(
                "Repository path does not exist: {}",
                start.display()
            ));
        }
        let start_dir = if start.is_file() {
            start
                .parent()
                .ok_or_else(|| anyhow!("Path has no parent directory: {}", start.display()))?
                .to_path_buf()
        } else {
            start
        };
        let canonical_start = std::fs::canonicalize(&start_dir)
            .with_context(|| format!("Failed to canonicalize path: {}", start_dir.display()))?;

        if let Some(git_root) = git_toplevel(&canonical_start) {
            let root = std::fs::canonicalize(&git_root).unwrap_or(git_root);
            let (is_worktree, common_root) = detect_worktree(&root);
            let mut ctx = Self {
                root,
                display_root: None,
                is_git: true,
                branch: None,
                head_short: None,
                is_worktree,
                common_root,
            };
            ctx.refresh_git_meta();
            return Ok(ctx);
        }

        Ok(Self {
            root: canonical_start,
            display_root: None,
            is_git: false,
            branch: None,
            head_short: None,
            is_worktree: false,
            common_root: None,
        })
    }

    pub(crate) fn refresh_git_meta(&mut self) {
        if !self.is_git {
            return;
        }
        self.branch = self
            .run_git(&["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.head_short = self
            .run_git(&["rev-parse", "--short", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    /// Resolve a path relative to `self.root` (or an absolute path inside `self.root`),
    /// rejecting any traversal outside `self.root` (including via symlinks).
    pub(crate) fn resolve_safe_path(&self, raw: &str) -> Result<PathBuf> {
        if raw.contains('\0') {
            return Err(anyhow!("Path contains NUL byte"));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Ok(self.root.clone());
        }

        let candidate = Path::new(trimmed);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(candidate)
        };

        let normalized = lexical_normalize(&joined);
        if !normalized.starts_with(&self.root) {
            return Err(anyhow!(
                "Path '{}' escapes repository root '{}'",
                raw,
                self.root.display()
            ));
        }

        // Walk components from `self.root` using `symlink_metadata` so dangling
        // symlinks, intermediate directory symlinks, chained symlinks, and loops
        // are all resolved and validated against `self.root`.
        const MAX_SYMLINK_HOPS: usize = 40;
        let Ok(rel) = normalized.strip_prefix(&self.root) else {
            return Err(anyhow!(
                "Path '{}' escapes repository root '{}'",
                raw,
                self.root.display()
            ));
        };
        let mut pending: std::collections::VecDeque<std::ffi::OsString> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg.to_os_string()),
                _ => None,
            })
            .collect();
        let mut current = self.root.clone();
        let mut hops = 0usize;

        while let Some(seg) = pending.pop_front() {
            let next = current.join(&seg);
            match std::fs::symlink_metadata(&next) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(anyhow!(
                            "Too many levels of symbolic links resolving '{raw}'"
                        ));
                    }
                    let link_target = std::fs::read_link(&next)
                        .with_context(|| format!("Failed to read symlink '{}'", next.display()))?;
                    let target_joined = if link_target.is_absolute() {
                        link_target
                    } else {
                        current.join(link_target)
                    };
                    let target_norm = lexical_normalize(&target_joined);
                    if !target_norm.starts_with(&self.root) {
                        return Err(anyhow!(
                            "Resolved path '{}' escapes repository root '{}'",
                            raw,
                            self.root.display()
                        ));
                    }
                    let Ok(target_rel) = target_norm.strip_prefix(&self.root) else {
                        return Err(anyhow!(
                            "Resolved path '{}' escapes repository root '{}'",
                            raw,
                            self.root.display()
                        ));
                    };
                    let target_segs: Vec<std::ffi::OsString> = target_rel
                        .components()
                        .filter_map(|c| match c {
                            Component::Normal(s) => Some(s.to_os_string()),
                            _ => None,
                        })
                        .collect();
                    for s in target_segs.into_iter().rev() {
                        pending.push_front(s);
                    }
                    current = self.root.clone();
                }
                Ok(_) => {
                    current = next;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    current = next;
                    while let Some(rest) = pending.pop_front() {
                        current.push(rest);
                    }
                    break;
                }
                Err(e) => {
                    return Err(anyhow!(
                        "Failed to inspect path '{}': {}",
                        next.display(),
                        e
                    ));
                }
            }
        }

        if !current.starts_with(&self.root) {
            return Err(anyhow!(
                "Resolved path '{}' escapes repository root '{}'",
                raw,
                self.root.display()
            ));
        }
        Ok(current)
    }

    /// Returns true if `path` points to `.git` or anything inside `.git/`.
    pub(crate) fn is_git_internal_path(&self, path: &Path) -> bool {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        rel.components()
            .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
    }

    /// Returns true if `path` touches any unconditionally forbidden directory
    /// (`.git`, `.ssh`, `.gnupg`) relative to `self.root`.
    pub(crate) fn is_forbidden_repo_path(&self, path: &Path) -> bool {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        rel.components()
            .any(|c| matches!(c, Component::Normal(s) if is_forbidden_component(s)))
    }

    /// Open `self.root` as a `cap-std` capability directory handle so subsequent
    /// file operations stay bounded beneath `repo.root` at the kernel level
    /// (`openat2(RESOLVE_BENEATH)` on Linux).
    pub(crate) fn open_root_dir(&self) -> Result<cap_std::fs::Dir> {
        cap_std::fs::Dir::open_ambient_dir(&self.root, cap_std::ambient_authority())
            .with_context(|| format!("Failed to open repository root '{}'", self.root.display()))
    }

    /// Validate that `abs_path` lies strictly beneath `self.root`, contains only
    /// normal relative components, and does not touch `.git`, `.ssh`, or `.gnupg`.
    pub(crate) fn relative_public_path(&self, abs_path: &Path) -> Result<PathBuf> {
        let rel = abs_path.strip_prefix(&self.root).map_err(|_| {
            anyhow!(
                "Path '{}' escapes repository root '{}'",
                abs_path.display(),
                self.root.display()
            )
        })?;
        if rel.as_os_str().is_empty() {
            return Err(anyhow!("Path must point inside repository root"));
        }
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) if is_forbidden_component(seg) => {
                    return Err(anyhow!(
                        "Refusing to access forbidden directory in path '{}'",
                        rel.display()
                    ));
                }
                Component::Normal(_) => {}
                _ => {
                    return Err(anyhow!(
                        "Path '{}' contains disallowed component",
                        rel.display()
                    ));
                }
            }
        }
        Ok(rel.to_path_buf())
    }

    /// Walk `rel_parent` component-by-component beneath `root_dir`, rejecting any
    /// symlink or forbidden component (`.git`, `.ssh`, `.gnupg`) and optionally
    /// creating missing directories.
    pub(crate) fn open_dir_no_symlink(
        root_dir: &cap_std::fs::Dir,
        rel_parent: &Path,
        create_missing: bool,
    ) -> Result<cap_std::fs::Dir> {
        let mut cur = root_dir
            .try_clone()
            .context("Failed to clone repository root directory handle")?;
        for comp in rel_parent.components() {
            let Component::Normal(seg) = comp else {
                return Err(anyhow!(
                    "Parent directory '{}' contains disallowed component",
                    rel_parent.display()
                ));
            };
            if is_forbidden_component(seg) {
                return Err(anyhow!(
                    "Refusing to access forbidden directory '{}'",
                    rel_parent.display()
                ));
            }
            match cur.symlink_metadata(seg) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(anyhow!(
                        "Refusing to traverse symbolic link in '{}'",
                        rel_parent.display()
                    ));
                }
                Ok(meta) if meta.is_dir() => {
                    let next = cur.open_dir(seg).with_context(|| {
                        format!(
                            "Failed to open directory component '{}'",
                            Path::new(seg).display()
                        )
                    })?;
                    #[cfg(unix)]
                    {
                        let opened_meta = next.dir_metadata().with_context(|| {
                            format!(
                                "Failed to verify directory component '{}'",
                                Path::new(seg).display()
                            )
                        })?;
                        verify_same_inode(&meta, &opened_meta, &Path::new(seg).to_string_lossy())?;
                    }
                    cur = next;
                }
                Ok(_) => {
                    return Err(anyhow!(
                        "Path component '{}' is not a directory",
                        Path::new(seg).display()
                    ));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && create_missing => {
                    let expected_meta = match cur.create_dir(seg) {
                        Ok(()) => None,
                        Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {
                            let meta = cur.symlink_metadata(seg).with_context(|| {
                                format!(
                                    "Failed to verify directory component '{}'",
                                    Path::new(seg).display()
                                )
                            })?;
                            if meta.file_type().is_symlink() || !meta.is_dir() {
                                return Err(anyhow!(
                                    "Directory component '{}' is a symlink or non-directory",
                                    Path::new(seg).display()
                                ));
                            }
                            Some(meta)
                        }
                        Err(ce) => {
                            return Err(anyhow!(
                                "Failed to create directory component '{}': {ce}",
                                Path::new(seg).display()
                            ));
                        }
                    };
                    let next = cur.open_dir(seg).with_context(|| {
                        format!(
                            "Failed to open created directory component '{}'",
                            Path::new(seg).display()
                        )
                    })?;
                    #[cfg(unix)]
                    if let Some(meta) = expected_meta {
                        let opened_meta = next.dir_metadata().with_context(|| {
                            format!(
                                "Failed to verify created directory component '{}'",
                                Path::new(seg).display()
                            )
                        })?;
                        verify_same_inode(&meta, &opened_meta, &Path::new(seg).to_string_lossy())?;
                    }
                    #[cfg(not(unix))]
                    let _ = expected_meta;
                    cur = next;
                }
                Err(e) => {
                    return Err(anyhow!(
                        "Failed to inspect directory component '{}': {e}",
                        Path::new(seg).display()
                    ));
                }
            }
        }
        Ok(cur)
    }

    /// Open a regular non-symlink file strictly inside `root_dir` via `cap-std`,
    /// rejecting `.git`, `.ssh`, `.gnupg`, symlinks, non-regular files, and
    /// concurrent `(dev, ino)` swaps on Unix.
    pub(crate) fn open_file_no_symlink_in_dir(
        root_dir: &cap_std::fs::Dir,
        rel: &Path,
        max_bytes: Option<u64>,
    ) -> Result<std::fs::File> {
        if rel.as_os_str().is_empty() {
            return Err(anyhow!("File path cannot be empty"));
        }
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) if is_forbidden_component(seg) => {
                    return Err(anyhow!(
                        "Refusing to access forbidden directory in path '{}'",
                        rel.display()
                    ));
                }
                Component::Normal(_) => {}
                Component::CurDir => {}
                _ => {
                    return Err(anyhow!(
                        "Path '{}' contains disallowed component",
                        rel.display()
                    ));
                }
            }
        }
        let rel_parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let file_name = rel
            .file_name()
            .ok_or_else(|| anyhow!("Path '{}' has no file name", rel.display()))?;
        if is_forbidden_component(file_name) {
            return Err(anyhow!(
                "Refusing to access forbidden path '{}'",
                rel.display()
            ));
        }
        let parent_dir = Self::open_dir_no_symlink(root_dir, rel_parent, false)?;
        let lstat = parent_dir
            .symlink_metadata(file_name)
            .with_context(|| format!("Failed to stat file '{}'", rel.display()))?;
        if lstat.file_type().is_symlink() {
            return Err(anyhow!(
                "Refusing to read symbolic link '{}'",
                rel.display()
            ));
        }
        if !lstat.is_file() {
            return Err(anyhow!("Target '{}' is not a regular file", rel.display()));
        }
        if let Some(limit) = max_bytes
            && lstat.len() > limit
        {
            return Err(anyhow!(
                "File '{}' ({} bytes) exceeds maximum read limit of {} bytes",
                rel.display(),
                lstat.len(),
                limit
            ));
        }
        let file = parent_dir
            .open(file_name)
            .with_context(|| format!("Failed to open file '{}'", rel.display()))?;
        #[cfg(unix)]
        {
            let opened_meta = file
                .metadata()
                .with_context(|| format!("Failed to verify opened file '{}'", rel.display()))?;
            verify_same_inode(&lstat, &opened_meta, &rel.to_string_lossy())?;
        }
        Ok(file.into_std())
    }

    /// Open a regular non-symlink file inside `self.root` (and outside forbidden
    /// directories) via `cap-std` directory handles.
    pub(crate) fn open_public_file(
        &self,
        abs_path: &Path,
        max_bytes: Option<u64>,
    ) -> Result<std::fs::File> {
        let rel = self.relative_public_path(abs_path)?;
        let root_dir = self.open_root_dir()?;
        Self::open_file_no_symlink_in_dir(&root_dir, &rel, max_bytes)
    }

    /// Read a regular non-symlink file inside `self.root` (and outside forbidden
    /// directories) via `cap-std` directory handles, strictly bounded to `max_bytes`.
    pub(crate) fn read_public_file_bounded(
        &self,
        abs_path: &Path,
        max_bytes: u64,
    ) -> Result<String> {
        use std::io::Read as _;

        let rel = self.relative_public_path(abs_path)?;
        let file = self.open_public_file(abs_path, Some(max_bytes))?;
        let mut buf = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut buf)
            .with_context(|| format!("Failed to read file '{}'", rel.display()))?;
        if buf.len() as u64 > max_bytes {
            return Err(anyhow!(
                "File '{}' exceeded maximum read limit of {} bytes while reading",
                rel.display(),
                max_bytes
            ));
        }
        String::from_utf8(buf)
            .map_err(|e| anyhow!("File '{}' is not valid UTF-8: {e}", rel.display()))
    }

    /// Validate a git revision/range string supplied by an untrusted client.
    pub(crate) fn validate_git_rev(rev: &str) -> Result<()> {
        if rev.is_empty() {
            return Err(anyhow!("Git revision cannot be empty"));
        }
        if rev.starts_with('-') {
            return Err(anyhow!(
                "Invalid git revision '{rev}': leading '-' is not allowed"
            ));
        }
        if rev.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(anyhow!(
                "Invalid git revision '{rev}': whitespace and control characters are not allowed"
            ));
        }
        Ok(())
    }

    pub(crate) fn relative_display(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .map(|p| {
                let s = p.to_string_lossy();
                if s.is_empty() {
                    ".".to_string()
                } else {
                    s.into_owned()
                }
            })
            .unwrap_or_else(|_| path.to_string_lossy().into_owned())
    }

    pub(crate) fn repo_name(&self) -> String {
        self.root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.to_string_lossy().into_owned())
    }

    /// Return a filesystem-safe, collision-resistant identifier for this worktree.
    pub(crate) fn worktree_slug(&self) -> String {
        const FNV_OFFSET: u32 = 0x811c_9dc5;
        const FNV_PRIME: u32 = 0x0100_0193;
        let mut hash = FNV_OFFSET;
        for &b in self.root.to_string_lossy().as_bytes() {
            hash ^= u32::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        format!(
            "{}-{hash:08x}",
            crate::validate::sanitize_container_label(&self.repo_name())
        )
    }

    /// Execute `git -C <root> <args...>` read-only (disabling fsmonitor,
    /// external diff/textconv, pager, file protocol, and hooks) and return
    /// stdout on success.
    pub(crate) fn run_git(&self, args: &[&str]) -> Result<String> {
        self.run_git_with_env_and_stdin(args, &[], None, false)
    }

    /// Execute `git -C <root> <args...>` non-interactively, optionally piping
    /// `stdin_data` to `stdin`, and return stdout on success. Intended only for
    /// explicitly user-approved mutating commands (`git_commit`) that may run
    /// repository hooks; fsmonitor, external diff, pager, and file protocol
    /// remain disabled.
    pub(crate) fn run_git_with_stdin(
        &self,
        args: &[&str],
        stdin_data: Option<&[u8]>,
    ) -> Result<String> {
        self.run_git_with_env_and_stdin(args, &[], stdin_data, true)
    }

    /// Execute `git -C <root> <args...>` with optional environment overrides
    /// (such as `GIT_INDEX_FILE`), optional stdin payload, and explicit hook
    /// permission control.
    pub(crate) fn run_git_with_env_and_stdin(
        &self,
        args: &[&str],
        env: &[(&str, &std::ffi::OsStr)],
        stdin_data: Option<&[u8]>,
        allow_hooks: bool,
    ) -> Result<String> {
        self.run_git_inner(args, env, stdin_data, allow_hooks, MAX_GIT_STDOUT_BYTES)
    }

    #[cfg(test)]
    pub(crate) fn run_git_with_limit(
        &self,
        args: &[&str],
        max_stdout_bytes: usize,
    ) -> Result<String> {
        self.run_git_inner(args, &[], None, false, max_stdout_bytes)
    }

    fn run_git_inner(
        &self,
        args: &[&str],
        env: &[(&str, &std::ffi::OsStr)],
        stdin_data: Option<&[u8]>,
        allow_hooks: bool,
        max_stdout_bytes: usize,
    ) -> Result<String> {
        if !self.is_git {
            return Err(anyhow!(
                "Directory '{}' is not a git repository",
                self.display_root_path().display()
            ));
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.root).args(SAFE_GIT_BASE_CONFIG);
        if !allow_hooks {
            cmd.args(SAFE_GIT_NO_HOOKS);
        }
        apply_worker_git_config(&mut cmd);
        for &(k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":")
            .stdin(if stdin_data.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn git {args:?}"))?;
        let stdin = child.stdin.take();
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("git stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("git stderr unavailable"))?;

        let mut stdout_buf: Vec<u8> = Vec::new();
        let mut stderr_buf: Vec<u8> = Vec::new();
        let mut stdout_overflowed = false;
        let mut write_err: Option<std::io::Error> = None;

        let status = std::thread::scope(|s| {
            let writer = stdin_data.map(|bytes| {
                s.spawn(move || {
                    if let Some(mut handle) = stdin
                        && let Err(err) = handle.write_all(bytes)
                        && err.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        return Some(err);
                    }
                    None
                })
            });
            let stderr_reader =
                s.spawn(move || read_bounded_and_drain(stderr, MAX_GIT_STDERR_BYTES));

            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if stdout_buf.len().saturating_add(n) > max_stdout_bytes {
                            stdout_overflowed = true;
                            drop(stdout);
                            let _ = child.kill();
                            break;
                        }
                        if let Some(data) = chunk.get(..n) {
                            stdout_buf.extend_from_slice(data);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }

            let wait_res = child.wait();
            if let Some(handle) = writer
                && let Ok(err) = handle.join()
            {
                write_err = err;
            }
            if let Ok(bytes) = stderr_reader.join() {
                stderr_buf = bytes;
            }
            wait_res
        })
        .with_context(|| format!("Failed to wait for git {args:?}"))?;

        if stdout_overflowed {
            return Err(anyhow!(
                "git {} output exceeded maximum capture limit of {} bytes",
                args.join(" "),
                max_stdout_bytes
            ));
        }
        if let Some(err) = write_err {
            return Err(err).with_context(|| format!("Failed to write stdin for git {args:?}"));
        }

        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_buf).trim().to_string();
            let stdout = String::from_utf8_lossy(&stdout_buf).trim().to_string();
            let detail = match (stderr.is_empty(), stdout.is_empty()) {
                (false, _) => stderr,
                (true, false) => stdout,
                (true, true) => "(no output)".to_string(),
            };
            return Err(anyhow!(
                "git {} failed (code {:?}): {}",
                args.join(" "),
                status.code(),
                detail
            ));
        }
        Ok(String::from_utf8_lossy(&stdout_buf).into_owned())
    }

    /// Count modified/untracked and deleted working-tree entries via `git status --porcelain=v1`.
    pub(crate) fn query_worktree_status(&self) -> Option<GitWorktreeStatus> {
        let raw = self.run_git(&["status", "--porcelain=v1"]).ok()?;
        let mut status = GitWorktreeStatus::default();
        for line in raw.lines() {
            let &[x, y, ..] = line.as_bytes() else {
                continue;
            };
            if x == b'!' || y == b'!' {
                continue;
            }
            if x == b'D' || y == b'D' {
                status.deleted += 1;
            } else if x != b' ' || y != b' ' {
                status.modified += 1;
            }
        }
        Some(status)
    }

    /// Return `git diff --stat` against `HEAD` (or unstaged diff if `HEAD` does not exist yet).
    pub(crate) fn git_diff_stat(&self) -> Option<String> {
        if !self.is_git {
            return None;
        }
        let has_head = self.run_git(&["rev-parse", "--verify", "HEAD"]).is_ok();
        let out = if has_head {
            self.run_git(&["diff", "--no-ext-diff", "--no-textconv", "--stat", "HEAD"])
        } else {
            self.run_git(&["diff", "--no-ext-diff", "--no-textconv", "--stat"])
        }
        .ok()?;
        let trimmed = out.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

const FORBIDDEN_REPO_COMPONENTS: &[&str] = &[".git", ".ssh", ".gnupg"];

/// Returns true if a single path component is a sensitive directory whose direct
/// access is unconditionally forbidden across MCP and skill tools (`.git`, `.ssh`, `.gnupg`).
pub(crate) fn is_forbidden_component(name: &std::ffi::OsStr) -> bool {
    FORBIDDEN_REPO_COMPONENTS
        .iter()
        .any(|&forbidden| name == std::ffi::OsStr::new(forbidden))
}

#[cfg(unix)]
fn verify_same_inode(
    lstat: &cap_std::fs::Metadata,
    opened: &cap_std::fs::Metadata,
    label: &str,
) -> Result<()> {
    use cap_std::fs::MetadataExt as _;

    if lstat.dev() != opened.dev() || lstat.ino() != opened.ino() {
        return Err(anyhow!("Target '{label}' changed concurrently during open"));
    }
    Ok(())
}

const SAFE_GIT_BASE_CONFIG: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "diff.external=",
    "-c",
    "core.pager=cat",
    "-c",
    "protocol.file.allow=never",
];
const SAFE_GIT_NO_HOOKS: &[&str] = &["-c", "core.hooksPath=/dev/null"];

fn apply_worker_git_config(cmd: &mut Command) {
    if std::env::var_os("DEVACP_MCP_WORKER").is_some() {
        cmd.args(["-c", "safe.directory=*"]);
    }
}

/// Probe why `git rev-parse --show-toplevel` fails for `dir`.
/// Returns `None` when `dir` is a usable git repository.
pub(crate) fn probe_git_error(dir: &Path) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(SAFE_GIT_BASE_CONFIG)
        .args(SAFE_GIT_NO_HOOKS);
    apply_worker_git_config(&mut cmd);
    cmd.args(["rev-parse", "--show-toplevel"])
        .env("GIT_TERMINAL_PROMPT", "0");
    match cmd.output() {
        Ok(out) if out.status.success() => None,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = match (stderr.is_empty(), stdout.is_empty()) {
                (false, _) => stderr,
                (true, false) => stdout,
                (true, true) => format!("git exited with status {:?}", out.status.code()),
            };
            Some(crate::sanitize::sanitize_single_line(&detail))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some("'git' binary not found in PATH".to_string())
        }
        Err(e) => Some(format!("failed to execute 'git': {e}")),
    }
}

fn detect_worktree(root: &Path) -> (bool, Option<PathBuf>) {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .args(SAFE_GIT_BASE_CONFIG)
        .args(SAFE_GIT_NO_HOOKS);
    apply_worker_git_config(&mut cmd);
    let out = match cmd
        .args(["rev-parse", "--git-dir", "--git-common-dir"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return (false, None),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let (Some(git_dir_raw), Some(common_dir_raw)) = (lines.next(), lines.next()) else {
        return (false, None);
    };

    let resolve = |raw: &str| {
        let p = Path::new(raw);
        let joined = if p.is_relative() {
            root.join(p)
        } else {
            p.to_path_buf()
        };
        std::fs::canonicalize(&joined).unwrap_or(joined)
    };

    let canon_git = resolve(git_dir_raw);
    let canon_common = resolve(common_dir_raw);
    if canon_git == canon_common {
        (false, None)
    } else {
        let common_root = canon_common.parent().map(Path::to_path_buf);
        (true, common_root)
    }
}

fn git_toplevel(dir: &Path) -> Option<PathBuf> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(SAFE_GIT_BASE_CONFIG)
        .args(SAFE_GIT_NO_HOOKS);
    apply_worker_git_config(&mut cmd);
    let out = cmd
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path_str.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

const MAX_GIT_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_GIT_STDERR_BYTES: usize = 256 * 1024;

fn read_bounded_and_drain(mut reader: impl Read, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    if let Some(data) = chunk.get(..take) {
                        out.extend_from_slice(data);
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

#[cfg(test)]
#[path = "../tests/unit/repo.rs"]
mod tests;
