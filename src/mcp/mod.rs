// SPDX-License-Identifier: GPL-2.0-or-later

pub(crate) mod edit;
pub(crate) mod gate;
pub(crate) mod http;
pub(crate) mod protocol;
pub(crate) mod symbols;
pub(crate) mod tools;
pub(crate) mod worker;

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
