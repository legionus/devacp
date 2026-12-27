# Module Map

Per-module responsibility table for the `src/` tree. The runtime topology and
isolation model live in [Architecture](architecture.md); the mandatory
engineering rules live in [Contributing](contributing.md).

| Path | Responsibility |
|---|---|
| `src/lib.rs` | Library crate root: `#![forbid(unsafe_code)]`, public utility modules (`cli_format`, `io_util`, `rc_lexer`, `sanitize`, `validate`), internal module tree, and `run()` entry point |
| `src/fuzz_hooks.rs` | Feature-gated (`fuzzing`) facade exposing internal security-boundary and rendering parsers to `fuzz/` |
| `src/main.rs` | Thin binary entry point invoking `devacp::run()` |
| `src/cli.rs` | CLI parsing, subcommands (`new`, `mcp-serve`, `check`, `login`, `sessions`, `memory`, `ws`, `sandbox`, `agent`, `system`), signal handling |
| `src/bin/devacp_provider_ollama.rs`, `src/provider_ollama/` | Companion native Ollama ACP v1 provider (enabled by default via the `provider-ollama` cargo feature) bridging stdio ACP and HTTP MCP to Ollama `/api/*` |
| `src/config.rs` | `devacprc` loading, `agent`/`sandbox`/`project` validation, `ref`, `mcp` |
| `src/rc/` | Mutt-style lexer, parser (with glob `source` and named blocks), typed option registry, internal `%`-commands, `SlashCommandTable`, built-in `default.rc` |
| `src/keybindings.rs` | Context-aware `KeyMap` (`chat`, `transcript`, `index`, `memories`, `global`) and `ChordMatcher` |
| `src/repo.rs` | `RepoContext`: repository discovery, safe path resolution, `.git/` isolation, git helpers |
| `src/worktree.rs` | Lightweight `git worktree` helpers backing the `devacp ws` subcommands (parallel patchsets) |
| `src/refs.rs` | Read-only reference repository registry (`ref add`, `--ref`) |
| `src/skills.rs` | Validated `skills_dir` Agent Skills discovery, containment-checked file reading, and `/<skill>` prompt expansion |
| `src/agents/` | Built-in ACP agent recipes, availability probing, and Podman agent-image build/upgrade (`devacp agent`) |
| `src/sandbox/` | Build sandbox drivers (`local`, `podman`, `qemu`, `ssh`), pure-Rust ISO 9660 seed builder, session lifecycle, container watcher, background job registry |
| `src/acp/` | ACP client, agent launcher (host/podman/ssh/ollama), protocol types |
| `src/mcp/` | Embedded MCP server: HTTP transport, stdio serve, protocol types, edit tools, approval gate, symbol extraction |
| `src/mcp/tools/` | MCP tool implementations and dispatcher (`repo_*`, `sandbox_*`, memory/session tools) |
| `src/sessions/` | SQLite session store and schema, FTS5 search, repo memories, replay context, workspace hints, handoff briefs, threaded session trees |
| `src/checkpoint.rs` | Git `write-tree` working-tree checkpoints and conflict-aware rollback |
| `src/loop_guard.rs` | Repeated read-only call detection (warn / cancel) applied to MCP tool results and the TUI |
| `src/tool_display.rs` | Structured tool-call display payloads (diff previews, tables, truncation metadata) rendered uniformly by the TUI instead of reverse-parsing LLM text |
| `src/tui/` | Ratatui cockpit: chat app (`app/`, `ui/`), sessions index, Markdown renderer, runner (agent event loop), diff/editor, modals |
| `src/status_bar.rs` | tmux-style status bar template engine (`chat_format` / `index_format`) |
| `src/system.rs` | Disk usage reporting (`devacp system df`) and safe cleanup planner/executor (`devacp system prune`) |
| `src/theme.rs` | Theme engine and color registry (64 color keys; see [Theme](theme.md)) |
| `src/sanitize.rs`, `src/io_util.rs`, `src/validate.rs`, `src/util.rs` | Terminal sanitization, bounded I/O helpers, input validation, and shared utilities |