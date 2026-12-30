// SPDX-License-Identifier: GPL-2.0-or-later

//! Shared plumbing for configuration values that accept either a command
//! string or an argv list (`ClipboardCommand`, `SandboxShell`): validation of
//! raw argv parts, the serde shapes, and the str|seq deserialization visitor.

use anyhow::{Result, anyhow};
use serde::de::{self, SeqAccess, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::marker::PhantomData;

use crate::validate::validate_no_control_chars;

/// Policy describing how a `{program, args}` command shape is labelled in
/// errors and what default arguments an argv-less command gets.
pub(crate) trait ShellCommandPolicy: Sized + 'static {
    /// Human-readable name used in validation error messages.
    const LABEL: &'static str;
    /// Argument appended when a parsed command has no args (e.g. `-c` for
    /// shells); `None` keeps the arg list empty.
    const DEFAULT_ARG: Option<&'static str>;
}

/// Clipboard command policy: no default args, errors labelled by display name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ClipboardPolicy;

impl ShellCommandPolicy for ClipboardPolicy {
    const LABEL: &'static str = "Clipboard command";
    const DEFAULT_ARG: Option<&'static str> = None;
}

/// Sandbox shell policy: `-c` default arg, errors labelled `sandbox_shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SandboxPolicy;

impl ShellCommandPolicy for SandboxPolicy {
    const LABEL: &'static str = "sandbox_shell";
    const DEFAULT_ARG: Option<&'static str> = Some("-c");
}

/// Validate raw argv parts and split them into `(program, args)`, rejecting
/// empty input, control characters, and a blank program.
pub(crate) fn split_validated_parts(
    mut parts: Vec<String>,
    label: &str,
) -> Result<(String, Vec<String>)> {
    if parts.is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    for part in &parts {
        validate_no_control_chars(part, label)?;
    }
    let program = parts.remove(0);
    if program.trim().is_empty() {
        return Err(anyhow!("{label} program cannot be empty"));
    }
    Ok((program, parts))
}

/// Shared `{program, args}` command shape used by configuration surfaces that
/// accept either a command string or an argv list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellCommand<P: ShellCommandPolicy> {
    pub program: String,
    pub args: Vec<String>,
    _policy: PhantomData<P>,
}

impl<P: ShellCommandPolicy> ShellCommand<P> {
    /// Construct directly from a program and args (policy defaults applied).
    pub(crate) fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self::with_defaults(program.into(), args)
    }

    /// Parse a command string (`"wl-copy -type text/plain"`) into program+args.
    pub(crate) fn parse_str(raw: &str) -> Result<Self> {
        let (program, args) = crate::config::parse_command_words(raw, P::LABEL)?;
        Ok(Self::with_defaults(program, args))
    }

    /// Build from an argv list, rejecting empty input and control characters.
    pub(crate) fn from_parts(parts: Vec<String>) -> Result<Self> {
        let (program, args) = split_validated_parts(parts, P::LABEL)?;
        Ok(Self::with_defaults(program, args))
    }

    fn with_defaults(program: String, mut args: Vec<String>) -> Self {
        if args.is_empty()
            && let Some(default) = P::DEFAULT_ARG
        {
            args.push(default.to_string());
        }
        Self {
            program,
            args,
            _policy: PhantomData,
        }
    }

    /// `[program, args..., cmd]` argv used to run `cmd` through this command.
    pub(crate) fn argv_for_command(&self, cmd: &str) -> Vec<String> {
        let mut argv = Vec::with_capacity(2 + self.args.len());
        argv.push(self.program.clone());
        argv.extend(self.args.iter().cloned());
        argv.push(cmd.to_string());
        argv
    }

    /// Reject blank programs and control characters in program/args.
    pub(crate) fn validate(&self, label: &str) -> Result<()> {
        if self.program.trim().is_empty() {
            return Err(anyhow!("{label} program cannot be empty"));
        }
        validate_no_control_chars(&self.program, label)?;
        for arg in &self.args {
            validate_no_control_chars(arg, label)?;
        }
        Ok(())
    }
}

impl<P: ShellCommandPolicy> Serialize for ShellCommand<P> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if self.args.is_empty() {
            return serializer.serialize_str(&self.program);
        }
        let mut parts = Vec::with_capacity(1 + self.args.len());
        parts.push(self.program.as_str());
        parts.extend(self.args.iter().map(String::as_str));
        parts.serialize(serializer)
    }
}

impl<'de, P: ShellCommandPolicy> Deserialize<'de> for ShellCommand<P> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ShellCommandVisitor<P: ShellCommandPolicy>(PhantomData<P>);

        impl<'de, P: ShellCommandPolicy> Visitor<'de> for ShellCommandVisitor<P> {
            type Value = ShellCommand<P>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a command string or non-empty list of command arguments")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                ShellCommand::<P>::parse_str(v).map_err(de::Error::custom)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut parts = Vec::new();
                while let Some(elem) = seq.next_element::<String>()? {
                    parts.push(elem);
                }
                ShellCommand::<P>::from_parts(parts).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(ShellCommandVisitor::<P>(PhantomData))
    }
}
