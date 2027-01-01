# Module Map

Per-module responsibility table for `src/`. Runtime topology lives in [Architecture](architecture.md); mandatory engineering rules live in [AGENTS.md](../AGENTS.md).

| Path | Responsibility |
| --- | --- |
| `src/lib.rs` | Library crate root: `#![forbid(unsafe_code)]`, public helpers (`cli_format`, `io_util`, `rc_lexer`, `sanitize`, `validate`), internal modules, and `run()` |
| `src/lifecycle.rs` | Event-driven child process and Podman container exit watchers plus crash-loop `RestartBudget` |
| `src/main.rs` | Thin binary entry point invoking `devacp::run()` |
| `src/bin/devacp_provider_ollama.rs`, `src/provider_ollama/` | Companion native Ollama ACP v1 provider (`provider-ollama` feature) bridging stdio ACP and HTTP MCP to Ollama `/api/*` |
| `src/fuzz_hooks.rs` | Feature-gated (`fuzzing`) facade exposing internal security-boundary and rendering parsers to `fuzz/` |
| `src/cli.rs` | CLI parsing, subcommands (`new`, `mcp-serve`, `check`, `login`, `sessions`, `memory`, `ws`, `sandbox`, `agent`, `system`), signal handling |
| `src/cli_format.rs` | `--format` placeholder template parser and renderer for CLI list/report commands |
| `src/config.rs` | `devacprc` loading, `agent`/`sandbox`/`project` validation, `ref`, `mcp` |
| `src/container_image.rs` | Shared Podman `Containerfile` rendering, temporary build context, and auto-built MCP worker image caching |
| `src/rc/` | Mutt-style lexer, parser (glob `source`, named blocks), typed option registry, `%`-commands, `CommandTable`, built-in `default.rc` |
| `src/keybindings.rs` | Context-aware `KeyMap` (`chat`, `transcript`, `index`, `memories`, `global`) and `ChordMatcher` |
| `src/repo.rs` | `RepoContext`: repository discovery, safe path resolution, `.git/` isolation, git helpers |
| `src/worktree.rs` | `git worktree` helpers backing `devacp ws` |
| `src/refs.rs` | Read-only reference repository registry (`ref add`, `--ref`) |
| `src/skills.rs` | Validated `skills_dir` discovery, containment-checked reads, and `/<skill>` prompt expansion |
| `src/agents/` | Built-in ACP recipes, availability probing, and Podman image build/upgrade (`devacp agent`) |
| `src/sandbox/` | Drivers (`podman`, `qemu`, `ssh`), pure-Rust ISO 9660 seed builder, lifecycle, background job registry |
| `src/shell_command.rs` | Shared `str\|argv` command parsing, validation, and serde plumbing for `ClipboardCommand` and `SandboxShell` |
| `src/acp/` | ACP client, launcher (`podman`/`ssh`/`ollama`), `wire/` (v1/v2 framing & quota parsing), `elicitation.rs`, protocol types |
| `src/mcp/` | Embedded MCP server: HTTP transport, stdio serve, protocol, edit tools, approval gate, symbol extraction, isolated Podman read-only and edit workers (`worker.rs`) |
| `src/mcp/tools/` | Tool implementations and dispatcher (`repo_*`, `repo_edit`, `git_commit`, `sandbox_*`, `memory`, `session`, `skill`) |
| `src/sessions/` | SQLite store & schema, FTS5 search, repo memories, `job_outputs.rs`, replay context, workspace hints, handoff briefs, threaded session trees |
| `src/checkpoint.rs` | Git `write-tree` working-tree checkpoints and conflict-aware rollback |
| `src/loop_guard.rs` | Two-layer read-only loop detection (`warn` / `cancel`) |
| `src/tool_display.rs` | Structured tool-call display payloads rendered uniformly by the TUI |
| `src/tui/` | Ratatui cockpit: chat (`app/`, `ui/`), index, Markdown/syntax/diff rendering, runner event loop, editor, modals |
| `src/status_bar.rs` | tmux-style status bar template engine (`chat_format` / `index_format`) |
| `src/system.rs` | Disk usage (`devacp system df`) and safe cleanup (`devacp system prune`) |
| `src/theme.rs` | Theme engine and color registry (see [Theme & Colors](theme.md)) |
| `src/sanitize.rs`, `src/io_util.rs`, `src/validate.rs`, `src/util.rs` | Terminal sanitization, bounded I/O, input validation, and shared utilities |
