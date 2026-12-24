// SPDX-License-Identifier: GPL-2.0-or-later
//! Fuzz `sandbox_allow_commands` validation, shell/interpreter detection,
//! safe prefix suggestion, and argv formatting invariants.

#![no_main]

use devacp::fuzz_hooks::{
    format_argv_inline, is_shell_or_interpreter_bin, suggest_safe_command_prefix,
    validate_sandbox_allow_commands,
};
use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use std::ffi::OsStr;
use std::path::Path;

fn bounded_vec<T>(
    u: &mut Unstructured<'_>,
    max_len: usize,
    mut f: impl FnMut(&mut Unstructured<'_>) -> Option<T>,
) -> Vec<T> {
    let len = u.int_in_range(0..=max_len).unwrap_or(0);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        let Some(item) = f(u) else {
            break;
        };
        out.push(item);
    }
    out
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 16 * 1024 {
        return;
    }
    let mut u = Unstructured::new(data);

    let argv = bounded_vec(&mut u, 12, |u| u.arbitrary::<String>().ok());
    let prefixes = bounded_vec(&mut u, 8, |u| {
        Some(bounded_vec(u, 8, |u| u.arbitrary::<String>().ok()))
    });

    if validate_sandbox_allow_commands(&prefixes).is_ok() {
        for entry in &prefixes {
            assert!(!entry.is_empty(), "accepted empty allowlist entry");
            assert!(
                !entry[0].trim().is_empty(),
                "accepted empty executable in allowlist entry"
            );
            assert!(
                !entry.iter().any(|tok| tok.chars().any(char::is_control)),
                "accepted control char in allowlist entry"
            );
            assert!(
                !is_shell_or_interpreter_bin(&entry[0]),
                "accepted shell/interpreter executable '{}'",
                entry[0]
            );
        }
    }

    if let Some(prefix) = suggest_safe_command_prefix(&argv) {
        assert!(!prefix.is_empty() && prefix.len() <= 2);
        assert!(prefix.len() <= argv.len());
        assert!(argv.starts_with(&prefix));
        assert!(!is_shell_or_interpreter_bin(&prefix[0]));
        if !prefix.iter().any(|tok| tok.chars().any(char::is_control)) {
            assert!(
                validate_sandbox_allow_commands(&[prefix]).is_ok(),
                "suggested safe prefix was rejected by validate_sandbox_allow_commands"
            );
        }
    }

    let _ = format_argv_inline(&argv);

    // Path-prefixed shell evasion check.
    if let Ok(dir) = u.arbitrary::<String>()
        && !dir.contains('\0')
        && !dir.chars().any(char::is_whitespace)
    {
        let candidate = format!("{dir}/sh");
        if Path::new(&candidate).file_name() == Some(OsStr::new("sh")) {
            assert!(
                is_shell_or_interpreter_bin(&candidate),
                "path-prefixed sh was not classified as shell: '{candidate}'"
            );
        }
    }
});
