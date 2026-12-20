// SPDX-License-Identifier: GPL-2.0-or-later

//! Block parsers for `agent <name> { ... }`, `sandbox <name> { ... }`, and
//! `project <name> { ... }` declarations in `devacprc`.

use crate::config::{
    AgentPreset, AgentRuntime, AppConfig, AuthDirMount, MessageFormat, ProjectConfig,
};
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::lexer::{Token, TokenKind};
use crate::rc::options::{
    parse_bool, parse_mcp_access, parse_opt_path, parse_opt_string, parse_u64,
};
use crate::rc::parser::{expect_word, parse_ref_add_args};
use crate::sandbox::{
    QemuAccel, SandboxCacheMount, SandboxConfig, SandboxDriverKind, SandboxMountMode, SandboxShell,
    normalize_sandbox_arch, normalize_sandbox_os,
};
use crate::validate::{
    resolve_relative_path, validate_identifier, validate_no_control_chars,
};
use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum ActiveBlock {
    Agent {
        name: String,
        preset: AgentPreset,
        source_name: String,
        open_line: usize,
        open_col: usize,
    },
    Sandbox {
        name: String,
        config: Box<SandboxConfig>,
        has_driver: bool,
        source_name: String,
        open_line: usize,
        open_col: usize,
    },
    Project {
        name: String,
        config: ProjectConfig,
        has_path: bool,
        source_name: String,
        open_line: usize,
        open_col: usize,
    },
}

struct StmtCtx<'a> {
    head: &'a str,
    args: &'a [Token],
    source_name: &'a str,
    line_no: usize,
    base_dir: Option<&'a Path>,
}

impl ActiveBlock {
    pub(crate) fn open_loc(&self) -> (&str, usize, usize) {
        match self {
            Self::Agent {
                source_name,
                open_line,
                open_col,
                ..
            }
            | Self::Sandbox {
                source_name,
                open_line,
                open_col,
                ..
            }
            | Self::Project {
                source_name,
                open_line,
                open_col,
                ..
            } => (source_name.as_str(), *open_line, *open_col),
        }
    }

    pub(crate) fn open(
        kind: &str,
        name: String,
        source_name: &str,
        line_no: usize,
        col: usize,
    ) -> Result<Self> {
        validate_identifier(&name, &format!("{kind} name"))
            .map_err(|e| anyhow!("{source_name}:{line_no}:{col}: {e}"))?;
        match kind {
            "agent" => Ok(Self::Agent {
                name,
                preset: AgentPreset::host(String::new(), Vec::new()),
                source_name: source_name.to_string(),
                open_line: line_no,
                open_col: col,
            }),
            "sandbox" => Ok(Self::Sandbox {
                name,
                config: Box::default(),
                has_driver: false,
                source_name: source_name.to_string(),
                open_line: line_no,
                open_col: col,
            }),
            "project" => Ok(Self::Project {
                name,
                config: ProjectConfig {
                    path: PathBuf::new(),
                    default_agent: None,
                    mcp_access: None,
                    message_format: None,
                    sandbox: None,
                    sandbox_shell: None,
                    commit_changes: None,
                    prepare_timeout_sec: None,
                    sandbox_prepare: Vec::new(),
                    sandbox_allow_commands: Vec::new(),
                    refs: std::collections::BTreeMap::new(),
                },
                has_path: false,
                source_name: source_name.to_string(),
                open_line: line_no,
                open_col: col,
            }),
            other => Err(anyhow!("{source_name}:{line_no}:{col}: unknown block '{other}'")),
        }
    }

    pub(crate) fn eval_statement(
        &mut self,
        tokens: &[Token],
        source_name: &str,
        line_no: usize,
        base_dir: Option<&Path>,
    ) -> Result<()> {
        let head = expect_word(&tokens[0], source_name, line_no, "block directive")?;
        let args = &tokens[1..];
        let loc = || format!("{source_name}:{line_no}:{}", tokens[0].span.col);
        let ctx = StmtCtx {
            head: &head,
            args,
            source_name,
            line_no,
            base_dir,
        };

        match self {
            Self::Agent { preset, .. } => {
                eval_agent_stmt(preset, &ctx).map_err(|e| anyhow!("{}: {e}", loc()))
            }
            Self::Sandbox {
                config, has_driver, ..
            } => eval_sandbox_stmt(config, has_driver, &ctx).map_err(|e| anyhow!("{}: {e}", loc())),
            Self::Project {
                config, has_path, ..
            } => eval_project_stmt(config, has_path, &ctx).map_err(|e| anyhow!("{}: {e}", loc())),
        }
    }

    pub(crate) fn finish(self, cfg: &mut AppConfig) -> Result<()> {
        match self {
            Self::Agent {
                name,
                preset,
                source_name,
                open_line,
                open_col,
            } => {
                preset
                    .validate(&name)
                    .map_err(|e| anyhow!("{source_name}:{open_line}:{open_col}: {e}"))?;
                cfg.agents.insert(name, preset);
                Ok(())
            }
            Self::Sandbox {
                name,
                config,
                has_driver,
                source_name,
                open_line,
                open_col,
            } => {
                if !has_driver {
                    return Err(anyhow!(
                        "{source_name}:{open_line}:{open_col}: sandbox '{name}' must specify 'driver'"
                    ));
                }
                config
                    .validate(&name)
                    .map_err(|e| anyhow!("{source_name}:{open_line}:{open_col}: {e}"))?;
                cfg.sandboxes.insert(name, *config);
                Ok(())
            }
            Self::Project {
                name,
                config,
                has_path,
                source_name,
                open_line,
                open_col,
            } => {
                if !has_path {
                    return Err(anyhow!(
                        "{source_name}:{open_line}:{open_col}: project '{name}' must specify 'path'"
                    ));
                }
                cfg.projects.insert(name, config);
                Ok(())
            }
        }
    }
}

fn parse_assign_value(
    args: &[Token],
    source_name: &str,
    line_no: usize,
    key: &str,
) -> Result<String> {
    match args {
        [eq, val] if eq.kind == TokenKind::Equals => {
            expect_word(val, source_name, line_no, &format!("value for '{key}'"))
        }
        [val] => expect_word(val, source_name, line_no, &format!("value for '{key}'")),
        _ => Err(anyhow!("usage: {key} = <value>")),
    }
}

fn parse_bool_field(
    args: &[Token],
    source_name: &str,
    line_no: usize,
    key: &str,
) -> Result<bool> {
    if args.is_empty() {
        return Ok(true);
    }
    let raw = parse_assign_value(args, source_name, line_no, key)?;
    parse_bool(key, &raw)
}

fn parse_u32_field(args: &[Token], source_name: &str, line_no: usize, key: &str) -> Result<u32> {
    let raw = parse_assign_value(args, source_name, line_no, key)?;
    raw.trim()
        .parse::<u32>()
        .map_err(|_| anyhow!("Invalid integer value '{raw}' for '{key}'"))
}

fn parse_word_list(args: &[Token], source_name: &str, line_no: usize, key: &str) -> Result<Vec<String>> {
    if args.is_empty() {
        return Err(anyhow!("usage: {key} <arg> [arg ...]"));
    }
    let slice = if args[0].kind == TokenKind::Equals {
        if args.len() != 2 {
            return Err(anyhow!("usage: {key} = <arg>"));
        }
        &args[1..]
    } else {
        args
    };
    let mut out = Vec::with_capacity(slice.len());
    for tok in slice {
        out.push(expect_word(tok, source_name, line_no, key)?);
    }
    Ok(out)
}

fn parse_env_entry(
    env: &mut std::collections::HashMap<String, String>,
    args: &[Token],
    source_name: &str,
    line_no: usize,
) -> Result<()> {
    let (k, v) = match args {
        [key, eq, val] if eq.kind == TokenKind::Equals => (
            expect_word(key, source_name, line_no, "env key")?,
            expect_word(val, source_name, line_no, "env value")?,
        ),
        [key, val] => (
            expect_word(key, source_name, line_no, "env key")?,
            expect_word(val, source_name, line_no, "env value")?,
        ),
        _ => return Err(anyhow!("usage: env <KEY> = <VALUE>")),
    };
    env.insert(k, v);
    Ok(())
}

fn parse_shell_field(args: &[Token], source_name: &str, line_no: usize) -> Result<SandboxShell> {
    match args {
        [eq, val] if eq.kind == TokenKind::Equals => {
            let raw = expect_word(val, source_name, line_no, "sandbox_shell")?;
            SandboxShell::parse_str(&raw)
        }
        [val] => {
            let raw = expect_word(val, source_name, line_no, "sandbox_shell")?;
            SandboxShell::parse_str(&raw)
        }
        [] => Err(anyhow!("usage: sandbox_shell = \"<cmd>\" | sandbox_shell <prog> [arg ...]")),
        many => {
            let mut parts = Vec::with_capacity(many.len());
            for tok in many {
                parts.push(expect_word(tok, source_name, line_no, "sandbox_shell")?);
            }
            SandboxShell::from_parts(parts)
        }
    }
}

fn eval_agent_stmt(preset: &mut AgentPreset, ctx: &StmtCtx<'_>) -> Result<()> {
    let (head, args, source_name, line_no) = (ctx.head, ctx.args, ctx.source_name, ctx.line_no);
    match head {
        "description" => {
            let val = parse_assign_value(args, source_name, line_no, "description")?;
            validate_no_control_chars(&val, "agent description")?;
            preset.description = parse_opt_string("description", &val)?;
        }
        "runtime" => {
            let val = parse_assign_value(args, source_name, line_no, "runtime")?;
            preset.runtime = match val.trim().to_ascii_lowercase().as_str() {
                "host" => AgentRuntime::Host,
                "podman" => AgentRuntime::Podman,
                "ssh" => AgentRuntime::Ssh,
                other => {
                    return Err(anyhow!(
                        "Invalid runtime '{other}': expected 'host', 'podman', or 'ssh'"
                    ));
                }
            };
        }
        "image" => {
            let val = parse_assign_value(args, source_name, line_no, "image")?;
            preset.image = parse_opt_string("image", &val)?;
        }
        "host" => {
            let val = parse_assign_value(args, source_name, line_no, "host")?;
            preset.host = parse_opt_string("host", &val)?;
        }
        "command" => {
            preset.command = parse_assign_value(args, source_name, line_no, "command")?;
        }
        "args" => {
            preset.args = parse_word_list(args, source_name, line_no, "args")?;
        }
        "login_args" | "login-args" => {
            preset.login_args = parse_word_list(args, source_name, line_no, "login_args")?;
        }
        "auth-dir" | "auth_dir" => {
            if args.is_empty() || args.len() > 2 {
                return Err(anyhow!("usage: auth-dir <path> [--ro]"));
            }
            let raw_path = expect_word(&args[0], source_name, line_no, "auth-dir path")?;
            let read_only = match args.get(1) {
                None => false,
                Some(tok) => {
                    let flag = expect_word(tok, source_name, line_no, "flag")?;
                    if flag != "--ro" {
                        return Err(anyhow!("unknown flag '{flag}' for auth-dir (expected '--ro')"));
                    }
                    true
                }
            };
            preset.auth_dirs.push(AuthDirMount {
                path: PathBuf::from(raw_path),
                read_only,
            });
        }
        "env" => parse_env_entry(&mut preset.env, args, source_name, line_no)?,
        "network" => {
            let val = parse_assign_value(args, source_name, line_no, "network")?;
            preset.network = parse_opt_string("network", &val)?;
        }
        "message_format" => {
            let val = parse_assign_value(args, source_name, line_no, "message_format")?;
            preset.message_format = Some(MessageFormat::parse(&val)?);
        }
        other => return Err(anyhow!("unknown agent field '{other}'")),
    }
    Ok(())
}

fn eval_sandbox_stmt(
    sb: &mut SandboxConfig,
    has_driver: &mut bool,
    ctx: &StmtCtx<'_>,
) -> Result<()> {
    let (head, args, source_name, line_no) = (ctx.head, ctx.args, ctx.source_name, ctx.line_no);
    match head {
        "description" => {
            let val = parse_assign_value(args, source_name, line_no, "description")?;
            sb.description = parse_opt_string("description", &val)?;
        }
        "driver" => {
            let val = parse_assign_value(args, source_name, line_no, "driver")?;
            sb.driver = match val.trim().to_ascii_lowercase().as_str() {
                "local" => SandboxDriverKind::Local,
                "podman" => SandboxDriverKind::Podman,
                "ssh" => SandboxDriverKind::Ssh,
                "qemu" => SandboxDriverKind::Qemu,
                other => {
                    return Err(anyhow!(
                        "Invalid driver '{other}': expected 'local', 'podman', 'ssh', or 'qemu'"
                    ));
                }
            };
            *has_driver = true;
        }
        "os" => {
            let val = parse_assign_value(args, source_name, line_no, "os")?;
            sb.os = parse_opt_string("os", &val)?
                .map(|s| normalize_sandbox_os(&s))
                .transpose()?;
        }
        "arch" => {
            let val = parse_assign_value(args, source_name, line_no, "arch")?;
            sb.arch = parse_opt_string("arch", &val)?
                .map(|s| normalize_sandbox_arch(&s))
                .transpose()?;
        }
        "image" => {
            let val = parse_assign_value(args, source_name, line_no, "image")?;
            sb.image = parse_opt_string("image", &val)?;
        }
        "container" => {
            let val = parse_assign_value(args, source_name, line_no, "container")?;
            sb.container = parse_opt_string("container", &val)?;
        }
        "mount" => {
            let val = parse_assign_value(args, source_name, line_no, "mount")?;
            sb.mount = match val.trim().to_ascii_lowercase().as_str() {
                "rw" => SandboxMountMode::Rw,
                "ro" => SandboxMountMode::Ro,
                other => {
                    return Err(anyhow!("Invalid mount '{other}': expected 'rw' or 'ro'"));
                }
            };
        }
        "build_dir" => {
            let val = parse_assign_value(args, source_name, line_no, "build_dir")?;
            sb.build_dir = parse_opt_path("build_dir", &val, None)?;
        }
        "cache-dir" | "cache_dir" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(anyhow!("usage: cache-dir <host> <container> [--ro]"));
            }
            let host = expect_word(&args[0], source_name, line_no, "host cache path")?;
            let container = expect_word(&args[1], source_name, line_no, "container cache path")?;
            let read_only = match args.get(2) {
                None => false,
                Some(tok) => {
                    let flag = expect_word(tok, source_name, line_no, "flag")?;
                    if flag != "--ro" {
                        return Err(anyhow!(
                            "unknown flag '{flag}' for cache-dir (expected '--ro')"
                        ));
                    }
                    true
                }
            };
            sb.cache_dirs.push(SandboxCacheMount {
                host: PathBuf::from(host),
                container: PathBuf::from(container),
                read_only,
            });
        }
        "network" => {
            let val = parse_assign_value(args, source_name, line_no, "network")?;
            sb.network = parse_opt_string("network", &val)?;
        }
        "host" => {
            let val = parse_assign_value(args, source_name, line_no, "host")?;
            sb.host = parse_opt_string("host", &val)?;
        }
        "workdir" => {
            let val = parse_assign_value(args, source_name, line_no, "workdir")?;
            sb.workdir = parse_opt_string("workdir", &val)?;
        }
        "env" => parse_env_entry(&mut sb.env, args, source_name, line_no)?,
        "prepare" | "sandbox_prepare" => {
            let val = parse_assign_value(args, source_name, line_no, "prepare")?;
            sb.sandbox_prepare.push(val);
        }
        "sandbox_shell" => {
            sb.sandbox_shell = Some(parse_shell_field(args, source_name, line_no)?);
        }
        "commit_changes" => {
            sb.commit_changes = parse_bool_field(args, source_name, line_no, "commit_changes")?;
        }
        "auto_pull" => {
            sb.auto_pull = parse_bool_field(args, source_name, line_no, "auto_pull")?;
        }
        "prepare_timeout_sec" => {
            let val = parse_assign_value(args, source_name, line_no, "prepare_timeout_sec")?;
            sb.prepare_timeout_sec = parse_u64("prepare_timeout_sec", &val)?;
        }
        "image_url" => {
            let val = parse_assign_value(args, source_name, line_no, "image_url")?;
            sb.image_url = parse_opt_string("image_url", &val)?;
        }
        "image_sha256" => {
            let val = parse_assign_value(args, source_name, line_no, "image_sha256")?;
            sb.image_sha256 = parse_opt_string("image_sha256", &val)?;
        }
        "memory_mb" => {
            sb.memory_mb = Some(parse_u32_field(args, source_name, line_no, "memory_mb")?);
        }
        "cpus" => {
            sb.cpus = Some(parse_u32_field(args, source_name, line_no, "cpus")?);
        }
        "disk_size_gb" => {
            sb.disk_size_gb = Some(parse_u32_field(args, source_name, line_no, "disk_size_gb")?);
        }
        "accel" => {
            let val = parse_assign_value(args, source_name, line_no, "accel")?;
            sb.accel = Some(match val.trim().to_ascii_lowercase().as_str() {
                "kvm" => QemuAccel::Kvm,
                "tcg" => QemuAccel::Tcg,
                other => return Err(anyhow!("Invalid accel '{other}': expected 'kvm' or 'tcg'")),
            });
        }
        "allow_sudo" => {
            sb.allow_sudo = parse_bool_field(args, source_name, line_no, "allow_sudo")?;
        }
        "virtiofsd_bin" => {
            let val = parse_assign_value(args, source_name, line_no, "virtiofsd_bin")?;
            sb.virtiofsd_bin = parse_opt_path("virtiofsd_bin", &val, None)?;
        }
        "qemu_bin" => {
            let val = parse_assign_value(args, source_name, line_no, "qemu_bin")?;
            sb.qemu_bin = parse_opt_path("qemu_bin", &val, None)?;
        }
        "firmware" => {
            let val = parse_assign_value(args, source_name, line_no, "firmware")?;
            sb.firmware = parse_opt_path("firmware", &val, None)?;
        }
        "ssh_user" => {
            let val = parse_assign_value(args, source_name, line_no, "ssh_user")?;
            sb.ssh_user = parse_opt_string("ssh_user", &val)?;
        }
        other => return Err(anyhow!("unknown sandbox field '{other}'")),
    }
    Ok(())
}

fn eval_project_stmt(
    proj: &mut ProjectConfig,
    has_path: &mut bool,
    ctx: &StmtCtx<'_>,
) -> Result<()> {
    let (head, args, source_name, line_no, base_dir) = (
        ctx.head,
        ctx.args,
        ctx.source_name,
        ctx.line_no,
        ctx.base_dir,
    );
    match head {
        "path" => {
            let raw = parse_assign_value(args, source_name, line_no, "path")?;
            validate_no_control_chars(&raw, "project path")?;
            if raw.trim().is_empty() {
                return Err(anyhow!("project path cannot be empty"));
            }
            proj.path = resolve_relative_path(Path::new(&raw), base_dir);
            *has_path = true;
        }
        "default_agent" => {
            let val = parse_assign_value(args, source_name, line_no, "default_agent")?;
            proj.default_agent = parse_opt_string("default_agent", &val)?;
        }
        "mcp_access" => {
            let val = parse_assign_value(args, source_name, line_no, "mcp_access")?;
            proj.mcp_access = Some(parse_mcp_access(&val)?);
        }
        "message_format" => {
            let val = parse_assign_value(args, source_name, line_no, "message_format")?;
            proj.message_format = Some(MessageFormat::parse(&val)?);
        }
        "sandbox" => {
            let val = parse_assign_value(args, source_name, line_no, "sandbox")?;
            proj.sandbox = parse_opt_string("sandbox", &val)?;
        }
        "sandbox_shell" => {
            proj.sandbox_shell = Some(parse_shell_field(args, source_name, line_no)?);
        }
        "commit_changes" => {
            proj.commit_changes =
                Some(parse_bool_field(args, source_name, line_no, "commit_changes")?);
        }
        "prepare_timeout_sec" => {
            let val = parse_assign_value(args, source_name, line_no, "prepare_timeout_sec")?;
            proj.prepare_timeout_sec = Some(parse_u64("prepare_timeout_sec", &val)?);
        }
        "prepare" | "sandbox_prepare" => {
            let val = parse_assign_value(args, source_name, line_no, "prepare")?;
            proj.sandbox_prepare.push(val);
        }
        "sandbox-allow" => {
            let prefix = parse_word_list(args, source_name, line_no, "sandbox-allow")?;
            validate_sandbox_allow_commands(std::slice::from_ref(&prefix), "sandbox-allow")?;
            if !proj.sandbox_allow_commands.contains(&prefix) {
                proj.sandbox_allow_commands.push(prefix);
            }
        }
        "ref" => {
            let Some(sub_tok) = args.first() else {
                return Err(anyhow!(
                    "usage: ref add <name> <path> [--mount-in-sandbox] [--desc <text>]"
                ));
            };
            let sub = expect_word(sub_tok, source_name, line_no, "ref subcommand")?;
            if sub != "add" {
                return Err(anyhow!("unknown ref subcommand '{sub}' inside project block"));
            }
            let (rname, rcfg) = parse_ref_add_args(&args[1..], source_name, line_no, base_dir)?;
            proj.refs.insert(rname, rcfg);
        }
        other => return Err(anyhow!("unknown project field '{other}'")),
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/rc_blocks.rs"]
mod tests;
