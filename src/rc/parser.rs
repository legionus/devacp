// SPDX-License-Identifier: GPL-2.0-or-later

//! Parser and evaluator for mutt-style `devacprc` configuration directives.

use crate::config::AppConfig;
use crate::keybindings::{KeyChord, parse_context_list};
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::commands::{DEFAULT_DESCRIPTION, parse_command_seq};
use crate::rc::lexer::{Token, TokenKind, join_continuation_lines, tokenize_line};
use crate::rc::options::{reset_option, set_bool_shorthand, set_option, unset_option};
use crate::refs::{RefRepoConfig, validate_ref_name};
use crate::theme::ThemeColor;
use crate::validate::{resolve_relative_path, validate_no_control_chars};
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};

/// Maximum nested `source` recursion depth.
pub const MAX_SOURCE_DEPTH: usize = 16;

/// Evaluate a `devacprc` file, tracking active includes for cycle and depth limits.
pub fn eval_rc_file(
    cfg: &mut AppConfig,
    path: &Path,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    if include_stack.len() >= MAX_SOURCE_DEPTH {
        return Err(anyhow!(
            "Maximum source depth ({MAX_SOURCE_DEPTH}) exceeded while sourcing '{}'",
            path.display()
        ));
    }
    let canonical = std::fs::canonicalize(path)
        .with_context(|| format!("Failed to read config file: {}", path.display()))?;
    if include_stack.contains(&canonical) {
        return Err(anyhow!(
            "Circular source detected: '{}' is already being loaded",
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(&canonical)
        .with_context(|| format!("Failed to read config file: {}", path.display()))?;
    include_stack.push(canonical.clone());
    let res = eval_rc_str(
        cfg,
        &raw,
        &path.display().to_string(),
        canonical.parent(),
        include_stack,
    );
    include_stack.pop();
    res
}

/// Evaluate `devacprc` directives from a string.
pub fn eval_rc_str(
    cfg: &mut AppConfig,
    raw: &str,
    source_name: &str,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    for (line_no, logical_line) in join_continuation_lines(raw) {
        let tokens = tokenize_line(&logical_line, source_name, line_no, true)?;
        if tokens.is_empty() {
            continue;
        }
        let mut statement: Vec<Token> = Vec::new();
        for tok in tokens {
            if tok.kind == TokenKind::Semicolon {
                if !statement.is_empty() {
                    eval_statement(cfg, &statement, source_name, line_no, base_dir, include_stack)?;
                    statement.clear();
                }
            } else {
                statement.push(tok);
            }
        }
        if !statement.is_empty() {
            eval_statement(cfg, &statement, source_name, line_no, base_dir, include_stack)?;
        }
    }
    Ok(())
}

fn expect_word(tok: &Token, source_name: &str, line_no: usize, expected: &str) -> Result<String> {
    tok.kind
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("{source_name}:{line_no}:{}: expected {expected}", tok.span.col))
}

fn eval_statement(
    cfg: &mut AppConfig,
    tokens: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    let head = expect_word(&tokens[0], source_name, line_no, "directive")?;
    let args = &tokens[1..];
    let loc = || format!("{source_name}:{line_no}:{}", tokens[0].span.col);

    match head.as_str() {
        "set" => eval_set(cfg, args, source_name, line_no, base_dir),
        "unset" => {
            if args.len() != 1 {
                return Err(anyhow!("{}: usage: unset <option>", loc()));
            }
            let name = expect_word(&args[0], source_name, line_no, "option name")?;
            unset_option(cfg, &name).map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "reset" => {
            if args.len() != 1 {
                return Err(anyhow!("{}: usage: reset <option>", loc()));
            }
            let name = expect_word(&args[0], source_name, line_no, "option name")?;
            reset_option(cfg, &name).map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "bind" => eval_bind(cfg, args, source_name, line_no),
        "unbind" => eval_unbind(cfg, args, source_name, line_no),
        "command" => eval_command(cfg, args, source_name, line_no),
        "uncommand" => {
            if args.len() != 1 {
                return Err(anyhow!("{}: usage: uncommand /<name>", loc()));
            }
            let name = expect_word(&args[0], source_name, line_no, "slash command name")?;
            cfg.slash_commands
                .unregister(&name)
                .map_err(|e| anyhow!("{}: {e}", loc()))?;
            Ok(())
        }
        "color" => {
            if args.len() != 2 {
                return Err(anyhow!("{}: usage: color <key> <color_value>", loc()));
            }
            let key = expect_word(&args[0], source_name, line_no, "color key")?;
            let val = expect_word(&args[1], source_name, line_no, "color value")?;
            let color = ThemeColor::parse(&val).map_err(|e| anyhow!("{}: {e}", loc()))?;
            cfg.theme
                .set_color(&key, color)
                .map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "ref" => eval_ref(cfg, args, source_name, line_no, base_dir),
        "sandbox-allow" => {
            if args.is_empty() {
                return Err(anyhow!(
                    "{}: usage: sandbox-allow <program> [arg ...]",
                    loc()
                ));
            }
            let mut prefix = Vec::with_capacity(args.len());
            for tok in args {
                prefix.push(expect_word(tok, source_name, line_no, "command token")?);
            }
            validate_sandbox_allow_commands(std::slice::from_ref(&prefix), "sandbox-allow")
                .map_err(|e| anyhow!("{}: {e}", loc()))?;
            if !cfg.sandbox_allow_commands.contains(&prefix) {
                cfg.sandbox_allow_commands.push(prefix);
            }
            Ok(())
        }
        "sandbox-allow-clear" => {
            if !args.is_empty() {
                return Err(anyhow!("{}: usage: sandbox-allow-clear", loc()));
            }
            cfg.sandbox_allow_commands.clear();
            Ok(())
        }
        "source" => {
            if args.len() != 1 {
                return Err(anyhow!("{}: usage: source <path>", loc()));
            }
            let raw_path = expect_word(&args[0], source_name, line_no, "file path")?;
            validate_no_control_chars(&raw_path, "source path")
                .map_err(|e| anyhow!("{}: {e}", loc()))?;
            let resolved = resolve_relative_path(Path::new(&raw_path), base_dir);
            eval_rc_file(cfg, &resolved, include_stack)
        }
        other => Err(anyhow!("{}: unknown directive '{other}'", loc())),
    }
}

fn eval_set(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
) -> Result<()> {
    match args {
        [opt] => {
            let name = expect_word(opt, source_name, line_no, "option name")?;
            set_bool_shorthand(cfg, &name)
                .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", opt.span.col))
        }
        [opt, eq, val] if eq.kind == TokenKind::Equals => {
            let name = expect_word(opt, source_name, line_no, "option name")?;
            let value = expect_word(val, source_name, line_no, "option value")?;
            set_option(cfg, &name, &value, base_dir)
                .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", opt.span.col))
        }
        _ => Err(anyhow!(
            "{source_name}:{line_no}: usage: set <option> = <value> or set <bool_option>"
        )),
    }
}

fn eval_bind(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
) -> Result<()> {
    if args.len() < 3 || args.len() > 4 {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: bind <contexts> <key_or_chord> <commands> [description]"
        ));
    }
    let ctx_raw = expect_word(&args[0], source_name, line_no, "context list")?;
    let key_raw = expect_word(&args[1], source_name, line_no, "key or chord")?;
    let cmd_raw = expect_word(&args[2], source_name, line_no, "command sequence")?;
    let description = if let Some(desc_tok) = args.get(3) {
        let d = expect_word(desc_tok, source_name, line_no, "description")?;
        validate_no_control_chars(&d, "bind description")?;
        d
    } else {
        DEFAULT_DESCRIPTION.to_string()
    };

    let contexts = parse_context_list(&ctx_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[0].span.col))?;
    let chord = KeyChord::parse(&key_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[1].span.col))?;
    let commands = parse_command_seq(&cmd_raw, source_name, line_no)?;

    for ctx in contexts {
        cfg.keymap
            .bind(ctx, chord.clone(), commands.clone(), description.clone());
    }
    Ok(())
}

fn eval_unbind(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
) -> Result<()> {
    if args.len() != 2 {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: unbind <contexts> <key_or_chord|*>"
        ));
    }
    let ctx_raw = expect_word(&args[0], source_name, line_no, "context list")?;
    let key_raw = expect_word(&args[1], source_name, line_no, "key, chord, or '*'")?;
    let contexts = parse_context_list(&ctx_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[0].span.col))?;
    if key_raw == "*" {
        for ctx in contexts {
            cfg.keymap.unbind_all(ctx);
        }
        return Ok(());
    }
    let chord = KeyChord::parse(&key_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[1].span.col))?;
    for ctx in contexts {
        cfg.keymap.unbind(ctx, &chord);
    }
    Ok(())
}

fn eval_command(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
) -> Result<()> {
    if args.len() < 2 || args.len() > 3 {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: command /<name> <commands> [description]"
        ));
    }
    let name = expect_word(&args[0], source_name, line_no, "slash command name")?;
    let cmd_raw = expect_word(&args[1], source_name, line_no, "command sequence")?;
    let description = if let Some(desc_tok) = args.get(2) {
        let d = expect_word(desc_tok, source_name, line_no, "description")?;
        validate_no_control_chars(&d, "command description")?;
        d
    } else {
        DEFAULT_DESCRIPTION.to_string()
    };
    let commands = parse_command_seq(&cmd_raw, source_name, line_no)?;
    cfg.slash_commands
        .register(&name, commands, description)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[0].span.col))
}

fn eval_ref(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
) -> Result<()> {
    let Some(sub_tok) = args.first() else {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: ref add <name> <path> [--mount-in-sandbox] [--desc <text>] | ref remove <name>"
        ));
    };
    let sub = expect_word(sub_tok, source_name, line_no, "ref subcommand")?;
    match sub.as_str() {
        "add" => {
            if args.len() < 3 {
                return Err(anyhow!(
                    "{source_name}:{line_no}: usage: ref add <name> <path> [--mount-in-sandbox] [--desc <text>]"
                ));
            }
            let name = expect_word(&args[1], source_name, line_no, "ref name")?;
            let path_raw = expect_word(&args[2], source_name, line_no, "ref path")?;
            validate_ref_name(&name)
                .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[1].span.col))?;
            validate_no_control_chars(&path_raw, "ref path")
                .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", args[2].span.col))?;
            let mut mount_in_sandbox = false;
            let mut description = None;
            let mut i = 3;
            while i < args.len() {
                let flag = expect_word(&args[i], source_name, line_no, "flag")?;
                match flag.as_str() {
                    "--mount-in-sandbox" => {
                        mount_in_sandbox = true;
                        i += 1;
                    }
                    "--desc" => {
                        let Some(val_tok) = args.get(i + 1) else {
                            return Err(anyhow!(
                                "{source_name}:{line_no}:{}: --desc requires a text argument",
                                args[i].span.col
                            ));
                        };
                        let desc = expect_word(val_tok, source_name, line_no, "description")?;
                        validate_no_control_chars(&desc, &format!("description of ref '{name}'"))
                            .map_err(|e| {
                                anyhow!("{source_name}:{line_no}:{}: {e}", val_tok.span.col)
                            })?;
                        description = Some(desc);
                        i += 2;
                    }
                    other => {
                        return Err(anyhow!(
                            "{source_name}:{line_no}:{}: unknown flag '{other}' for 'ref add'",
                            args[i].span.col
                        ));
                    }
                }
            }
            cfg.refs.insert(
                name,
                RefRepoConfig {
                    path: resolve_relative_path(Path::new(&path_raw), base_dir),
                    description,
                    mount_in_sandbox,
                },
            );
            Ok(())
        }
        "remove" => {
            if args.len() != 2 {
                return Err(anyhow!("{source_name}:{line_no}: usage: ref remove <name>"));
            }
            let name = expect_word(&args[1], source_name, line_no, "ref name")?;
            cfg.refs.remove(&name);
            Ok(())
        }
        other => Err(anyhow!(
            "{source_name}:{line_no}:{}: unknown ref subcommand '{other}' (expected 'add' or 'remove')",
            sub_tok.span.col
        )),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/rc_parser.rs"]
mod tests;
