// SPDX-License-Identifier: GPL-2.0-or-later

//! Block parsers for `agent <name> { ... }`, `sandbox <name> { ... }`, and
//! `project <name> { ... }` declarations in `devacprc`.

use crate::config::{
    AgentDirMount, AgentPreset, AgentRuntime, AppConfig, MessageFormat, ProjectConfig,
};
use crate::mcp::gate::validate_sandbox_allow_commands;
use crate::rc::lexer::{Token, TokenKind};
use crate::rc::options::{
    parse_bool, parse_mcp_access, parse_opt_path, parse_opt_string, parse_u64,
};
use crate::rc::parser::{expect_word, parse_ref_add_args};
use crate::sandbox::{
    PrepareStep, QemuAccel, QemuShareBackend, SandboxCacheMount, SandboxConfig, SandboxDriverKind,
    SandboxExecUser, SandboxGitProtection, SandboxMountMode, SandboxShell, normalize_sandbox_arch,
    normalize_sandbox_os,
};
use crate::validate::{resolve_relative_path, validate_identifier, validate_no_control_chars};
use anyhow::{Result, anyhow};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum ActiveBlock {
    Agent {
        name: String,
        preset: Box<AgentPreset>,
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
        config: Box<ProjectConfig>,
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
                preset: Box::new(AgentPreset::host(String::new(), Vec::new())),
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
                config: Box::new(ProjectConfig {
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
                    skills_dir: None,
                    refs: std::collections::BTreeMap::new(),
                }),
                has_path: false,
                source_name: source_name.to_string(),
                open_line: line_no,
                open_col: col,
            }),
            other => Err(anyhow!(
                "{source_name}:{line_no}:{col}: unknown block '{other}'"
            )),
        }
    }

    pub(crate) fn eval_statement(
        &mut self,
        tokens: &[Token],
        source_name: &str,
        line_no: usize,
        base_dir: Option<&Path>,
    ) -> Result<()> {
        let Some((head_tok, args)) = tokens.split_first() else {
            return Ok(());
        };
        let head = expect_word(head_tok, source_name, line_no, "block directive")?;
        let loc = || format!("{source_name}:{line_no}:{}", head_tok.span.col);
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
                cfg.agents.insert(name, *preset);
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
                cfg.projects.insert(name, *config);
                Ok(())
            }
        }
    }
}

enum SetArgs {
    BoolFlag(String),
    Assign(String, String),
}

fn parse_set_args(args: &[Token], source_name: &str, line_no: usize) -> Result<SetArgs> {
    match args {
        [opt] => Ok(SetArgs::BoolFlag(expect_word(
            opt,
            source_name,
            line_no,
            "option name",
        )?)),
        [opt, eq, val] if eq.kind == TokenKind::Equals => Ok(SetArgs::Assign(
            expect_word(opt, source_name, line_no, "option name")?,
            expect_word(val, source_name, line_no, "option value")?,
        )),
        _ => Err(anyhow!(
            "usage: set <option> = <value> or set <bool_option>"
        )),
    }
}

fn parse_unset_arg(args: &[Token], source_name: &str, line_no: usize) -> Result<String> {
    match args {
        [opt] => expect_word(opt, source_name, line_no, "option name"),
        _ => Err(anyhow!("usage: unset <option>")),
    }
}

fn parse_prepare_step(args: &[Token], source_name: &str, line_no: usize) -> Result<PrepareStep> {
    let [role_tok, cmd_tok] = args else {
        return Err(anyhow!("usage: prepare <root|user> <command>"));
    };
    let role_raw = expect_word(role_tok, source_name, line_no, "prepare user")?;
    let user = SandboxExecUser::parse(&role_raw)
        .map_err(|_| anyhow!("usage: prepare <root|user> <command> (got '{role_raw}')"))?;
    let command = expect_word(cmd_tok, source_name, line_no, "prepare command")?;
    Ok(PrepareStep::new(user, command))
}

fn parse_u32_val(raw: &str, key: &str) -> Result<u32> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| anyhow!("Invalid integer value '{raw}' for '{key}'"))
}

fn unknown_block_stmt(kind: &str, ctx: &StmtCtx<'_>) -> anyhow::Error {
    if ctx
        .args
        .first()
        .is_some_and(|t| t.kind == TokenKind::Equals)
    {
        anyhow!(
            "unexpected assignment '{} = ...' inside {kind} block; use 'set {} = <value>'",
            ctx.head,
            ctx.head
        )
    } else {
        anyhow!("unknown {kind} directive '{}'", ctx.head)
    }
}

fn parse_word_list(
    args: &[Token],
    source_name: &str,
    line_no: usize,
    key: &str,
) -> Result<Vec<String>> {
    let Some((first, rest)) = args.split_first() else {
        return Err(anyhow!("usage: {key} <arg> [arg ...]"));
    };
    let slice = if first.kind == TokenKind::Equals {
        if rest.len() != 1 {
            return Err(anyhow!("usage: {key} = <arg>"));
        }
        rest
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

fn eval_agent_stmt(preset: &mut AgentPreset, ctx: &StmtCtx<'_>) -> Result<()> {
    let (head, args, source_name, line_no) = (ctx.head, ctx.args, ctx.source_name, ctx.line_no);
    match head {
        "set" => match parse_set_args(args, source_name, line_no)? {
            SetArgs::BoolFlag(opt) => {
                return Err(anyhow!(
                    "Option '{opt}' is not a boolean flag; use 'set {opt} = <value>'"
                ));
            }
            SetArgs::Assign(opt, val) => match opt.as_str() {
                "description" => {
                    validate_no_control_chars(&val, "agent description")?;
                    preset.description = parse_opt_string("description", &val)?;
                }
                "runtime" => {
                    preset.runtime = match val.trim().to_ascii_lowercase().as_str() {
                        "host" => AgentRuntime::Host,
                        "podman" => AgentRuntime::Podman,
                        "ssh" => AgentRuntime::Ssh,
                        "ollama" => AgentRuntime::Ollama,
                        other => {
                            return Err(anyhow!(
                                "Invalid runtime '{other}': expected 'host', 'podman', 'ssh', or 'ollama'"
                            ));
                        }
                    };
                }
                "image" => preset.image = parse_opt_string("image", &val)?,
                "host" => preset.host = parse_opt_string("host", &val)?,
                "command" => preset.command = val,
                "network" => preset.network = parse_opt_string("network", &val)?,
                "message_format" => {
                    preset.message_format = Some(MessageFormat::parse(&val)?);
                }
                "acp_version" => {
                    let ver = parse_u32_val(&val, "acp_version")?;
                    if crate::acp::AcpVersion::from_u32(ver).is_none() {
                        return Err(anyhow!("Invalid acp_version '{ver}': expected 1 or 2"));
                    }
                    preset.acp_version = Some(ver);
                }
                "url" => preset.ollama.url = parse_opt_string("url", &val)?,
                "model" => preset.ollama.model = parse_opt_string("model", &val)?,
                "num_ctx" => preset.ollama.num_ctx = Some(parse_u32_val(&val, "num_ctx")?),
                "thinking" => preset.ollama.thinking = parse_opt_string("thinking", &val)?,
                "keep_alive" => preset.ollama.keep_alive = parse_opt_string("keep_alive", &val)?,
                "temperature" => preset.ollama.temperature = parse_opt_string("temperature", &val)?,
                "max_steps" => preset.ollama.max_steps = Some(parse_u32_val(&val, "max_steps")?),
                "api_key_env" => preset.ollama.api_key_env = parse_opt_string("api_key_env", &val)?,
                other => return Err(anyhow!("unknown agent option '{other}'")),
            },
        },
        "unset" => match parse_unset_arg(args, source_name, line_no)?.as_str() {
            "description" => preset.description = None,
            "image" => preset.image = None,
            "host" => preset.host = None,
            "network" => preset.network = None,
            "message_format" => preset.message_format = None,
            "acp_version" => preset.acp_version = None,
            "url" => preset.ollama.url = None,
            "model" => preset.ollama.model = None,
            "num_ctx" => preset.ollama.num_ctx = None,
            "thinking" => preset.ollama.thinking = None,
            "keep_alive" => preset.ollama.keep_alive = None,
            "temperature" => preset.ollama.temperature = None,
            "max_steps" => preset.ollama.max_steps = None,
            "api_key_env" => preset.ollama.api_key_env = None,
            "skill_dirs" | "skill-dirs" => preset.skill_dirs.clear(),
            other => return Err(anyhow!("agent option '{other}' cannot be unset")),
        },
        "args" => {
            preset.args = parse_word_list(args, source_name, line_no, "args")?;
        }
        "login_args" | "login-args" => {
            preset.login_args = parse_word_list(args, source_name, line_no, "login-args")?;
        }
        "dir" => {
            let (path_tok, flag_tok) = match args {
                [p] => (p, None),
                [p, f] => (p, Some(f)),
                _ => return Err(anyhow!("usage: dir <path> [--ro]")),
            };
            let raw_path = expect_word(path_tok, source_name, line_no, "dir path")?;
            let read_only = match flag_tok {
                None => false,
                Some(tok) => {
                    let flag = expect_word(tok, source_name, line_no, "flag")?;
                    if flag != "--ro" {
                        return Err(anyhow!("unknown flag '{flag}' for dir (expected '--ro')"));
                    }
                    true
                }
            };
            preset.dirs.push(AgentDirMount {
                path: PathBuf::from(raw_path),
                read_only,
            });
        }
        "skill-dirs" | "skill_dirs" => {
            for raw_path in parse_word_list(args, source_name, line_no, "skill-dirs")? {
                let path = PathBuf::from(raw_path);
                if !preset.skill_dirs.contains(&path) {
                    preset.skill_dirs.push(path);
                }
            }
        }
        "env" => parse_env_entry(&mut preset.env, args, source_name, line_no)?,
        _ => return Err(unknown_block_stmt("agent", ctx)),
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
        "set" => match parse_set_args(args, source_name, line_no)? {
            SetArgs::BoolFlag(opt) => match opt.as_str() {
                "commit_changes" => sb.commit_changes = true,
                "auto_pull" => sb.auto_pull = true,
                "allow_root" => sb.allow_root = true,
                other => {
                    return Err(anyhow!(
                        "Option '{other}' is not a boolean flag; use 'set {other} = <value>'"
                    ));
                }
            },
            SetArgs::Assign(opt, val) => match opt.as_str() {
                "description" => sb.description = parse_opt_string("description", &val)?,
                "driver" => {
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
                    sb.os = parse_opt_string("os", &val)?
                        .map(|s| normalize_sandbox_os(&s))
                        .transpose()?;
                }
                "arch" => {
                    sb.arch = parse_opt_string("arch", &val)?
                        .map(|s| normalize_sandbox_arch(&s))
                        .transpose()?;
                }
                "image" => sb.image = parse_opt_string("image", &val)?,
                "container" => sb.container = parse_opt_string("container", &val)?,
                "mount" => {
                    sb.mount = match val.trim().to_ascii_lowercase().as_str() {
                        "rw" => SandboxMountMode::Rw,
                        "ro" => SandboxMountMode::Ro,
                        other => {
                            return Err(anyhow!("Invalid mount '{other}': expected 'rw' or 'ro'"));
                        }
                    };
                }
                "protect_git" => sb.protect_git = SandboxGitProtection::parse_str(&val)?,
                "build_dir" => sb.build_dir = parse_opt_path("build_dir", &val, None)?,
                "network" => sb.network = parse_opt_string("network", &val)?,
                "host" => sb.host = parse_opt_string("host", &val)?,
                "workdir" => sb.workdir = parse_opt_string("workdir", &val)?,
                "sandbox_shell" => sb.sandbox_shell = Some(SandboxShell::parse_str(&val)?),
                "commit_changes" => sb.commit_changes = parse_bool("commit_changes", &val)?,
                "auto_pull" => sb.auto_pull = parse_bool("auto_pull", &val)?,
                "prepare_timeout_sec" => {
                    sb.prepare_timeout_sec = parse_u64("prepare_timeout_sec", &val)?;
                }
                "image_url" => sb.image_url = parse_opt_string("image_url", &val)?,
                "image_sha256" => sb.image_sha256 = parse_opt_string("image_sha256", &val)?,
                "memory_mb" => sb.memory_mb = Some(parse_u32_val(&val, "memory_mb")?),
                "cpus" => sb.cpus = Some(parse_u32_val(&val, "cpus")?),
                "disk_size_gb" => sb.disk_size_gb = Some(parse_u32_val(&val, "disk_size_gb")?),
                "accel" => {
                    sb.accel = Some(match val.trim().to_ascii_lowercase().as_str() {
                        "kvm" => QemuAccel::Kvm,
                        "hvf" => QemuAccel::Hvf,
                        "tcg" => QemuAccel::Tcg,
                        other => {
                            return Err(anyhow!(
                                "Invalid accel '{other}': expected 'kvm', 'hvf', or 'tcg'"
                            ));
                        }
                    });
                }
                "share_backend" => {
                    sb.share_backend = Some(match val.trim().to_ascii_lowercase().as_str() {
                        "virtiofs" => QemuShareBackend::VirtioFs,
                        "9p" => QemuShareBackend::Plan9,
                        other => {
                            return Err(anyhow!(
                                "Invalid share_backend '{other}': expected 'virtiofs' or '9p'"
                            ));
                        }
                    });
                }
                "allow_root" => sb.allow_root = parse_bool("allow_root", &val)?,
                "virtiofsd_bin" => sb.virtiofsd_bin = parse_opt_path("virtiofsd_bin", &val, None)?,
                "qemu_bin" => sb.qemu_bin = parse_opt_path("qemu_bin", &val, None)?,
                "firmware" => sb.firmware = parse_opt_path("firmware", &val, None)?,
                "ssh_user" => sb.ssh_user = parse_opt_string("ssh_user", &val)?,
                other => return Err(anyhow!("unknown sandbox option '{other}'")),
            },
        },
        "unset" => match parse_unset_arg(args, source_name, line_no)?.as_str() {
            "description" => sb.description = None,
            "os" => sb.os = None,
            "arch" => sb.arch = None,
            "image" => sb.image = None,
            "container" => sb.container = None,
            "build_dir" => sb.build_dir = None,
            "network" => sb.network = None,
            "host" => sb.host = None,
            "workdir" => sb.workdir = None,
            "sandbox_shell" => sb.sandbox_shell = None,
            "commit_changes" => sb.commit_changes = false,
            "auto_pull" => sb.auto_pull = false,
            "allow_root" => sb.allow_root = false,
            "protect_git" => sb.protect_git = SandboxGitProtection::Off,
            "image_url" => sb.image_url = None,
            "image_sha256" => sb.image_sha256 = None,
            "memory_mb" => sb.memory_mb = None,
            "cpus" => sb.cpus = None,
            "disk_size_gb" => sb.disk_size_gb = None,
            "accel" => sb.accel = None,
            "share_backend" => sb.share_backend = None,
            "virtiofsd_bin" => sb.virtiofsd_bin = None,
            "qemu_bin" => sb.qemu_bin = None,
            "firmware" => sb.firmware = None,
            "ssh_user" => sb.ssh_user = None,
            other => return Err(anyhow!("sandbox option '{other}' cannot be unset")),
        },
        "cache-dir" | "cache_dir" => {
            let (host_tok, container_tok, flag_tok) = match args {
                [h, c] => (h, c, None),
                [h, c, f] => (h, c, Some(f)),
                _ => return Err(anyhow!("usage: cache-dir <host> <container> [--ro]")),
            };
            let host = expect_word(host_tok, source_name, line_no, "host cache path")?;
            let container =
                expect_word(container_tok, source_name, line_no, "container cache path")?;
            let read_only = match flag_tok {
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
        "env" => parse_env_entry(&mut sb.env, args, source_name, line_no)?,
        "prepare" => {
            let step = parse_prepare_step(args, source_name, line_no)?;
            sb.sandbox_prepare.push(step);
        }
        _ => return Err(unknown_block_stmt("sandbox", ctx)),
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
        "set" => match parse_set_args(args, source_name, line_no)? {
            SetArgs::BoolFlag(opt) => match opt.as_str() {
                "commit_changes" => proj.commit_changes = Some(true),
                other => {
                    return Err(anyhow!(
                        "Option '{other}' is not a boolean flag; use 'set {other} = <value>'"
                    ));
                }
            },
            SetArgs::Assign(opt, val) => match opt.as_str() {
                "path" => {
                    validate_no_control_chars(&val, "project path")?;
                    if val.trim().is_empty() {
                        return Err(anyhow!("project path cannot be empty"));
                    }
                    proj.path = resolve_relative_path(Path::new(&val), base_dir);
                    *has_path = true;
                }
                "default_agent" => proj.default_agent = parse_opt_string("default_agent", &val)?,
                "mcp_access" => proj.mcp_access = Some(parse_mcp_access(&val)?),
                "message_format" => proj.message_format = Some(MessageFormat::parse(&val)?),
                "sandbox" => proj.sandbox = parse_opt_string("sandbox", &val)?,
                "skills_dir" => proj.skills_dir = parse_opt_path("skills_dir", &val, base_dir)?,
                "sandbox_shell" => proj.sandbox_shell = Some(SandboxShell::parse_str(&val)?),
                "commit_changes" => {
                    proj.commit_changes = Some(parse_bool("commit_changes", &val)?);
                }
                "prepare_timeout_sec" => {
                    proj.prepare_timeout_sec = Some(parse_u64("prepare_timeout_sec", &val)?);
                }
                other => return Err(anyhow!("unknown project option '{other}'")),
            },
        },
        "unset" => match parse_unset_arg(args, source_name, line_no)?.as_str() {
            "default_agent" => proj.default_agent = None,
            "mcp_access" => proj.mcp_access = None,
            "message_format" => proj.message_format = None,
            "sandbox" => proj.sandbox = None,
            "skills_dir" => proj.skills_dir = None,
            "sandbox_shell" => proj.sandbox_shell = None,
            "commit_changes" => proj.commit_changes = None,
            "prepare_timeout_sec" => proj.prepare_timeout_sec = None,
            other => return Err(anyhow!("project option '{other}' cannot be unset")),
        },
        "prepare" => {
            let step = parse_prepare_step(args, source_name, line_no)?;
            proj.sandbox_prepare.push(step);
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
                return Err(anyhow!(
                    "unknown ref subcommand '{sub}' inside project block"
                ));
            }
            let (rname, rcfg) = parse_ref_add_args(
                args.get(1..).unwrap_or_default(),
                source_name,
                line_no,
                base_dir,
            )?;
            proj.refs.insert(rname, rcfg);
        }
        _ => return Err(unknown_block_stmt("project", ctx)),
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/rc_blocks.rs"]
mod tests;
