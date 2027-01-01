# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `1.x` | yes |
| `< 1.0` | no |

## Security Model

`devacp` treats every coding agent it invokes (over ACP, MCP, or any other protocol) as an **untrusted client**. The full isolation model, privilege matrix, and invariants are documented in [docs/architecture.md](docs/architecture.md) and [AGENTS.md](AGENTS.md). Key boundaries include:

- Mandatory fail-closed Podman isolation for read-only MCP tools (`repo_*`, `skill`) and a separate Podman edit worker for `repo_edit` with `/work/.git` masked.
- `cap-std` directory-handle containment with no-symlink traversal and unconditional denial of `.git/`, `.ssh/`, and `.gnupg/`.
- No shell spawning for agent-supplied commands (`Command::args` only), strict git revision/path validation, and read-only `protect_git` defaults on owned Podman and QEMU sandboxes.
- ANSI/OSC/control/BiDi sanitization before any agent-originated string enters TUI state, bounded I/O limits, no auto-approved permission prompts, and `#![forbid(unsafe_code)]` across all workspace crates.

## Reporting a Vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately through GitHub Security Advisories:

- <https://github.com/legionus/devacp/security/advisories/new>

When reporting, please include:

- Affected version (output of `devacp --version` or commit hash) and component (`devacp`, `devacp-mcp-worker`, `devacp-provider-ollama`, sandbox driver, etc.).
- Clear reproduction steps or a minimal proof of concept.
- Expected impact (for example, sandbox/path escape, argument injection, credential exposure, terminal injection, or DoS).

Reports are acknowledged as soon as possible on a best-effort basis. Coordinated disclosure is appreciated so a fix and advisory can be released together.
