// SPDX-License-Identifier: GPL-2.0-or-later

pub mod edit;
pub mod gate;
pub mod http;
pub mod protocol;
pub mod symbols;
pub mod tools;

use regex::Regex;

/// Compile a regular expression from a compile-time-constant pattern.
///
/// Callers must pass literal patterns only: `Regex::new` cannot fail for a
/// valid constant pattern, and a failure would be a programming error rather
/// than runtime data.
pub(crate) fn constant_re(pattern: &'static str) -> Regex {
    #[expect(
        clippy::expect_used,
        reason = "callers pass compile-time constant regex literals"
    )]
    Regex::new(pattern).expect("compile-time constant regex must be valid")
}
