// SPDX-License-Identifier: GPL-2.0-or-later

//! Parser and evaluator for mutt-style `devacprc` configuration directives.

use crate::config::AppConfig;
use crate::keybindings::{KeyChord, parse_context_list};
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::blocks::ActiveBlock;
use crate::rc::commands::{DEFAULT_DESCRIPTION, parse_command_seq};
use crate::rc::lexer::{Token, TokenKind, join_continuation_lines, tokenize_line};
use crate::rc::options::{reset_option, set_bool_shorthand, set_option, unset_option};
use crate::refs::{RefRepoConfig, validate_ref_name};
use crate::theme::ThemeColor;
use crate::validate::{resolve_relative_path, validate_no_control_chars};
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};

/// Maximum nested `source` recursion depth.
pub(crate) const MAX_SOURCE_DEPTH: usize = 16;

/// Evaluate a `devacprc` file, tracking active includes for cycle and depth limits.
pub(crate) fn eval_rc_file(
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

/// Evaluate `devacprc` directives and named blocks (`agent`/`sandbox`/`project`) from a string.
pub(crate) fn eval_rc_str(
    cfg: &mut AppConfig,
    raw: &str,
    source_name: &str,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut active_block: Option<ActiveBlock> = None;

    for (line_no, logical_line) in join_continuation_lines(raw) {
        let tokens = tokenize_line(&logical_line, source_name, line_no, true)?;
        if tokens.is_empty() {
            continue;
        }
        let mut statement: Vec<Token> = Vec::new();
        for tok in tokens {
            match tok.kind {
                TokenKind::Semicolon => {
                    if !statement.is_empty() {
                        dispatch_stmt(
                            cfg,
                            &mut active_block,
                            &statement,
                            source_name,
                            line_no,
                            base_dir,
                            include_stack,
                        )?;
                        statement.clear();
                    }
                }
                TokenKind::LBrace => {
                    if active_block.is_some() {
                        return Err(anyhow!(
                            "{source_name}:{line_no}:{}: nested '{{' blocks are not allowed",
                            tok.span.col
                        ));
                    }
                    let [kind_tok, name_tok] = statement.as_slice() else {
                        return Err(anyhow!(
                            "{source_name}:{line_no}:{}: usage: agent|sandbox|project <name> {{ ... }}",
                            tok.span.col
                        ));
                    };
                    let kind = expect_word(kind_tok, source_name, line_no, "block kind")?;
                    let name = expect_word(name_tok, source_name, line_no, "block name")?;
                    let block =
                        ActiveBlock::open(&kind, name, source_name, line_no, kind_tok.span.col)?;
                    active_block = Some(block);
                    statement.clear();
                }
                TokenKind::RBrace => {
                    if !statement.is_empty() {
                        let Some(block) = active_block.as_mut() else {
                            return Err(anyhow!(
                                "{source_name}:{line_no}:{}: unexpected '}}' outside block",
                                tok.span.col
                            ));
                        };
                        block.eval_statement(&statement, source_name, line_no, base_dir)?;
                        statement.clear();
                    }
                    let Some(block) = active_block.take() else {
                        return Err(anyhow!(
                            "{source_name}:{line_no}:{}: unexpected '}}' outside block",
                            tok.span.col
                        ));
                    };
                    block.finish(cfg)?;
                }
                _ => statement.push(tok),
            }
        }
        if !statement.is_empty() {
            dispatch_stmt(
                cfg,
                &mut active_block,
                &statement,
                source_name,
                line_no,
                base_dir,
                include_stack,
            )?;
        }
    }

    if let Some(block) = active_block {
        let (src, line, col) = block.open_loc();
        return Err(anyhow!("{src}:{line}:{col}: unclosed '{{' block"));
    }
    Ok(())
}

fn dispatch_stmt(
    cfg: &mut AppConfig,
    active_block: &mut Option<ActiveBlock>,
    statement: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    if let Some(block) = active_block.as_mut() {
        block.eval_statement(statement, source_name, line_no, base_dir)
    } else {
        eval_statement(
            cfg,
            statement,
            source_name,
            line_no,
            base_dir,
            include_stack,
        )
    }
}

pub(crate) fn expect_word(
    tok: &Token,
    source_name: &str,
    line_no: usize,
    expected: &str,
) -> Result<String> {
    tok.kind.as_str().map(str::to_string).ok_or_else(|| {
        anyhow!(
            "{source_name}:{line_no}:{}: expected {expected}",
            tok.span.col
        )
    })
}

fn eval_statement(
    cfg: &mut AppConfig,
    tokens: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    let Some((head_tok, args)) = tokens.split_first() else {
        return Ok(());
    };
    let head = expect_word(head_tok, source_name, line_no, "directive")?;
    let loc = || format!("{source_name}:{line_no}:{}", head_tok.span.col);

    match head.as_str() {
        "set" => eval_set(cfg, args, source_name, line_no, base_dir),
        "unset" => {
            let [name_tok] = args else {
                return Err(anyhow!("{}: usage: unset <option>", loc()));
            };
            let name = expect_word(name_tok, source_name, line_no, "option name")?;
            unset_option(cfg, &name).map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "reset" => {
            let [name_tok] = args else {
                return Err(anyhow!("{}: usage: reset <option>", loc()));
            };
            let name = expect_word(name_tok, source_name, line_no, "option name")?;
            reset_option(cfg, &name).map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "bind" => eval_bind(cfg, args, source_name, line_no),
        "unbind" => eval_unbind(cfg, args, source_name, line_no),
        "command" => eval_command(cfg, args, source_name, line_no),
        "uncommand" => {
            let [name_tok] = args else {
                return Err(anyhow!("{}: usage: uncommand <name>", loc()));
            };
            let name = expect_word(name_tok, source_name, line_no, "command name")?;
            cfg.commands
                .unregister(&name)
                .map_err(|e| anyhow!("{}: {e}", loc()))?;
            Ok(())
        }
        "color" => {
            let [key_tok, val_tok] = args else {
                return Err(anyhow!("{}: usage: color <key> <color_value>", loc()));
            };
            let key = expect_word(key_tok, source_name, line_no, "color key")?;
            let val = expect_word(val_tok, source_name, line_no, "color value")?;
            let color = ThemeColor::parse(&val).map_err(|e| anyhow!("{}: {e}", loc()))?;
            cfg.theme
                .set_color(&key, color)
                .map_err(|e| anyhow!("{}: {e}", loc()))
        }
        "ref" => eval_ref(cfg, args, source_name, line_no, base_dir),
        "agent" => eval_block_remove(BlockKind::Agent, cfg, args, source_name, line_no),
        "sandbox" => eval_block_remove(BlockKind::Sandbox, cfg, args, source_name, line_no),
        "project" => eval_block_remove(BlockKind::Project, cfg, args, source_name, line_no),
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
            let [path_tok] = args else {
                return Err(anyhow!("{}: usage: source <path>", loc()));
            };
            let raw_path = expect_word(path_tok, source_name, line_no, "file path")?;
            validate_no_control_chars(&raw_path, "source path")
                .map_err(|e| anyhow!("{}: {e}", loc()))?;
            eval_source(cfg, &raw_path, base_dir, include_stack)
        }
        other => Err(anyhow!("{}: unknown directive '{other}'", loc())),
    }
}

#[derive(Clone, Copy)]
enum BlockKind {
    Agent,
    Sandbox,
    Project,
}

impl BlockKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Sandbox => "sandbox",
            Self::Project => "project",
        }
    }
}

fn eval_block_remove(
    kind: BlockKind,
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
) -> Result<()> {
    let kind_name = kind.as_str();
    let [sub_tok, name_tok] = args else {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: {kind_name} <name> {{ ... }} or {kind_name} remove <name>"
        ));
    };
    let sub = expect_word(sub_tok, source_name, line_no, "subcommand")?;
    if sub != "remove" {
        return Err(anyhow!(
            "{source_name}:{line_no}:{}: expected '{{' block or 'remove <name>' for '{kind_name}'",
            sub_tok.span.col
        ));
    }
    let name = expect_word(name_tok, source_name, line_no, &format!("{kind_name} name"))?;
    match kind {
        BlockKind::Agent => {
            cfg.agents.remove(&name);
        }
        BlockKind::Sandbox => {
            cfg.sandboxes.remove(&name);
        }
        BlockKind::Project => {
            cfg.projects.remove(&name);
        }
    }
    Ok(())
}

fn eval_source(
    cfg: &mut AppConfig,
    raw_path: &str,
    base_dir: Option<&Path>,
    include_stack: &mut Vec<PathBuf>,
) -> Result<()> {
    let resolved = resolve_relative_path(Path::new(raw_path), base_dir);
    let resolved_str = resolved.to_string_lossy();
    let has_glob = resolved_str.contains(['*', '?', '[']);
    if !has_glob {
        return eval_rc_file(cfg, &resolved, include_stack);
    }

    let Some(file_pat) = resolved.file_name().and_then(|n| n.to_str()) else {
        return Ok(());
    };
    let parent = resolved.parent().unwrap_or_else(|| Path::new("."));
    // Record the glob pattern even if `parent` does not exist yet so dynamic
    // preset persistence knows `source "agents/*.rc"` is already configured.
    cfg.sourced_globs
        .push((parent.to_path_buf(), file_pat.to_string()));
    if !parent.is_dir() {
        return Ok(());
    }
    let mut matches: Vec<PathBuf> = std::fs::read_dir(parent)
        .with_context(|| format!("Failed to read source directory: {}", parent.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| wildcard_match(file_pat, name))
        })
        .collect();
    matches.sort();
    for path in matches {
        eval_rc_file(cfg, &path, include_stack)?;
    }
    Ok(())
}

/// Match a filename against a simple glob pattern supporting `*`, `?`, and `[...]`.
pub(crate) fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while let Some(&tc) = txt.get(ti) {
        if let Some(&pc) = pat.get(pi)
            && (pc == '?' || pc == tc)
            && pc != '*'
            && pc != '['
        {
            pi += 1;
            ti += 1;
        } else if pat.get(pi) == Some(&'*') {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pat.get(pi) == Some(&'[')
            && let Some(rest_pat) = pat.get(pi + 1..)
            && let Some((matched, next_pi)) = match_char_class(rest_pat, tc)
            && matched
        {
            pi = pi + 1 + next_pi;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pat.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == pat.len()
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, usize)> {
    let (negate, start) = match pat.first()? {
        '!' | '^' => (true, 1),
        _ => (false, 0),
    };
    let mut i = start;
    let mut matched = false;
    while let Some(&cur) = pat.get(i) {
        if cur == ']' && i > start {
            return Some((if negate { !matched } else { matched }, i + 1));
        }
        if let (Some(&'-'), Some(&end)) = (pat.get(i + 1), pat.get(i + 2))
            && end != ']'
        {
            if ch >= cur && ch <= end {
                matched = true;
            }
            i += 3;
        } else {
            if cur == ch {
                matched = true;
            }
            i += 1;
        }
    }
    None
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

fn eval_bind(cfg: &mut AppConfig, args: &[Token], source_name: &str, line_no: usize) -> Result<()> {
    let (ctx_tok, key_tok, cmd_tok, desc_tok) = match args {
        [c, k, cmd] => (c, k, cmd, None),
        [c, k, cmd, d] => (c, k, cmd, Some(d)),
        _ => {
            return Err(anyhow!(
                "{source_name}:{line_no}: usage: bind <contexts> <key_or_chord> <commands> [description]"
            ));
        }
    };
    let ctx_raw = expect_word(ctx_tok, source_name, line_no, "context list")?;
    let key_raw = expect_word(key_tok, source_name, line_no, "key or chord")?;
    let cmd_raw = expect_word(cmd_tok, source_name, line_no, "command sequence")?;
    let description = if let Some(desc_tok) = desc_tok {
        let d = expect_word(desc_tok, source_name, line_no, "description")?;
        validate_no_control_chars(&d, "bind description")?;
        d
    } else {
        DEFAULT_DESCRIPTION.to_string()
    };

    let contexts = parse_context_list(&ctx_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", ctx_tok.span.col))?;
    let chord = KeyChord::parse(&key_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", key_tok.span.col))?;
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
    let [ctx_tok, key_tok] = args else {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: unbind <contexts> <key_or_chord|*>"
        ));
    };
    let ctx_raw = expect_word(ctx_tok, source_name, line_no, "context list")?;
    let key_raw = expect_word(key_tok, source_name, line_no, "key, chord, or '*'")?;
    let contexts = parse_context_list(&ctx_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", ctx_tok.span.col))?;
    if key_raw == "*" {
        for ctx in contexts {
            cfg.keymap.unbind_all(ctx);
        }
        return Ok(());
    }
    let chord = KeyChord::parse(&key_raw)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", key_tok.span.col))?;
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
    let (name_tok, cmd_tok, desc_tok) = match args {
        [n, c] => (n, c, None),
        [n, c, d] => (n, c, Some(d)),
        _ => {
            return Err(anyhow!(
                "{source_name}:{line_no}: usage: command <name> <commands> [description]"
            ));
        }
    };
    let name = expect_word(name_tok, source_name, line_no, "command name")?;
    let cmd_raw = expect_word(cmd_tok, source_name, line_no, "command sequence")?;
    let description = if let Some(desc_tok) = desc_tok {
        let d = expect_word(desc_tok, source_name, line_no, "description")?;
        validate_no_control_chars(&d, "command description")?;
        d
    } else {
        DEFAULT_DESCRIPTION.to_string()
    };
    let commands = parse_command_seq(&cmd_raw, source_name, line_no)?;
    cfg.commands
        .register(&name, commands, description)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", name_tok.span.col))
}

/// Parse `<name> <path> [--mount-in-sandbox] [--desc <text>]` for `ref add`.
pub(crate) fn parse_ref_add_args(
    args: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
) -> Result<(String, RefRepoConfig)> {
    let [name_tok, path_tok, rest @ ..] = args else {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: ref add <name> <path> [--mount-in-sandbox] [--desc <text>]"
        ));
    };
    let name = expect_word(name_tok, source_name, line_no, "ref name")?;
    let path_raw = expect_word(path_tok, source_name, line_no, "ref path")?;
    validate_ref_name(&name)
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", name_tok.span.col))?;
    validate_no_control_chars(&path_raw, "ref path")
        .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", path_tok.span.col))?;
    let mut mount_in_sandbox = false;
    let mut description = None;
    let mut iter = rest.iter();
    while let Some(flag_tok) = iter.next() {
        let flag = expect_word(flag_tok, source_name, line_no, "flag")?;
        match flag.as_str() {
            "--mount-in-sandbox" => {
                mount_in_sandbox = true;
            }
            "--desc" => {
                let Some(val_tok) = iter.next() else {
                    return Err(anyhow!(
                        "{source_name}:{line_no}:{}: --desc requires a text argument",
                        flag_tok.span.col
                    ));
                };
                let desc = expect_word(val_tok, source_name, line_no, "description")?;
                validate_no_control_chars(&desc, &format!("description of ref '{name}'"))
                    .map_err(|e| anyhow!("{source_name}:{line_no}:{}: {e}", val_tok.span.col))?;
                description = Some(desc);
            }
            other => {
                return Err(anyhow!(
                    "{source_name}:{line_no}:{}: unknown flag '{other}' for 'ref add'",
                    flag_tok.span.col
                ));
            }
        }
    }
    Ok((
        name,
        RefRepoConfig {
            path: resolve_relative_path(Path::new(&path_raw), base_dir),
            description,
            mount_in_sandbox,
        },
    ))
}

fn eval_ref(
    cfg: &mut AppConfig,
    args: &[Token],
    source_name: &str,
    line_no: usize,
    base_dir: Option<&Path>,
) -> Result<()> {
    let Some((sub_tok, rest)) = args.split_first() else {
        return Err(anyhow!(
            "{source_name}:{line_no}: usage: ref add <name> <path> [--mount-in-sandbox] [--desc <text>] | ref remove <name>"
        ));
    };
    let sub = expect_word(sub_tok, source_name, line_no, "ref subcommand")?;
    match sub.as_str() {
        "add" => {
            let (name, rcfg) = parse_ref_add_args(rest, source_name, line_no, base_dir)?;
            cfg.refs.insert(name, rcfg);
            Ok(())
        }
        "remove" => {
            let [name_tok] = rest else {
                return Err(anyhow!("{source_name}:{line_no}: usage: ref remove <name>"));
            };
            let name = expect_word(name_tok, source_name, line_no, "ref name")?;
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
