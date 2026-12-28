# Documentation

Practical, reference-oriented guides for `devacp`. Start with the TUI and configuration guides, then drill into agents, sandboxes, CLI, and MCP.

```text
  Overview          Customization          Runtimes             Internals
  ────────          ─────────────          ────────             ─────────
  architecture.md   configuration.md       agents.md            module-map.md
  tui.md ─────────► keybindings.md         sandboxes.md         contributing.md
                    status-bar.md          cli.md
                    theme.md               mcp.md
```

| Guide | Covers |
| --- | --- |
| [Architecture](architecture.md) | Isolation model (repo × env × agent), isolated MCP worker, MCP transport overview, message flow |
| [TUI Guide](tui.md) | 4-band layout, chat input (`@path`, `/<skill>`, `!<cmd>`, queueing), minibuffer, filter syntax, modals, handoff |
| [Keybindings & Commands](keybindings.md) | `bind`/`command` syntax, context resolution, generated default keybindings and `%`-commands |
| [Agents](agents.md) | `host`/`podman`/`ssh`/`ollama` runtimes, `agent { ... }` options, built-in ACP recipes, `Containerfile` builds, stock presets |
| [Sandboxes](sandboxes.md) | `local`/`podman`/`qemu`/`ssh` drivers, `sandbox { ... }` options, `prepare` caching, QEMU OS/arch matrix, `sandbox-allow`, stock presets |
| [Configuration](configuration.md) | `devacprc` discovery, directives, top-level `set` options, `project { ... }`, `ref add`, `sandbox-allow` |
| [CLI Reference](cli.md) | TUI flags, subcommands, `--format` placeholders, `system df` / `prune` categories |
| [MCP Server & Tools](mcp.md) | Streamable HTTP / stdio transports, security invariants, unified output format, tool table & limits, loop guard |
| [Status Bar Format](status-bar.md) | `chat_format` / `index_format` variables, conditionals, alignment, escapes |
| [Theme & Colors](theme.md) | `color` directive, formats, scoped palette keys, light-terminal override example |
| [Module Map](module-map.md) | Per-module responsibility table for `src/` |
| [Contributing](contributing.md) | Repo layout, checks & CI gates, E2E testing, doc generation |

Related repo files:

- [config/devacprc](../config/devacprc) — stock configuration loading `agents/*.rc`, `sandboxes/*.rc`, `projects/*.rc`, and `theme.rc`.
- [AGENTS.md](../AGENTS.md) — mandatory engineering, security, lint, and commit rules.
