# Agents

Agent presets are declared with `agent <name> { ... }` blocks in `devacprc` or files loaded via `source "agents/*.rc"`. Re-declaring a name replaces it wholesale; remove one with `agent remove <name>`.

## Runtimes

| Runtime | Isolation | MCP Transport | Default Network | Auth `dirs` | `skill-dirs` Masking | Login (`login-args`) |
| --- | --- | --- | --- | --- | --- | --- |
| `host` | Local OS process | `auto` (HTTP or `stdio`) | Host | Created if missing | Ignored (warns) | Runs on host |
| `podman` | Ephemeral `--rm` container, empty `--tmpfs` over repo root | HTTP only | `host` (set `bridge` to isolate) | Mounted (`--ro` supported); created if missing | Overlaid with RO empty `--tmpfs` (not during login) | `podman run -it --rm` with all `dirs` mounted `:rw` |
| `ssh` | Remote process over SSH | HTTP via `ssh -R` loopback forward | Remote host | Ignored (warns) | Ignored (warns) | Runs via SSH |
| `ollama` | Local `devacp-provider-ollama` companion binary | HTTP | Talks to `url` | Ignored (warns) | Ignored (warns) | Not used |

## Block Options & Directives

Scalar options inside `agent <name> { ... }` use `set <option> = <value>` (clear optional values with `unset <option>`):

| Option | Runtimes | Default | Notes |
| --- | --- | --- | --- |
| `description` | all | unset | Display label in pickers and `devacp agent list` |
| `runtime` | all | `"host"` | `"host"`, `"podman"`, `"ssh"`, or `"ollama"` |
| `image` | `podman` | required | Container image reference |
| `host` | `ssh` | required | SSH host alias or target (rejected on `podman`) |
| `command` | `host`, `podman`, `ssh` | required (optional on `ollama`) | Executable name or path (`devacp-provider-ollama` auto-resolved for `ollama`) |
| `network` | `podman` | `"host"` | Podman `--network` value (`"host"` keeps loopback MCP + OAuth callbacks; use `"bridge"` for isolation) |
| `message_format` | all | global `message_format` | Per-agent override (`"markdown"` or `"raw"`) |
| `acp_version` | all | auto (v2 → v1) | Pin ACP protocol version (`1` or `2`); unset tries v2 and falls back to v1 |
| `url` | `ollama` | `"http://127.0.0.1:11434"` | Ollama HTTP endpoint |
| `model` | `ollama` | first tool-capable model | Explicit model tag from `/api/tags` |
| `num_ctx` | `ollama` | `>= 32768` (or serving ctx) | Context window size (`> 0`) |
| `thinking` | `ollama` | unset | `off\|false\|true\|on\|low\|medium\|high\|xhigh` (validated against `/api/show`) |
| `keep_alive` | `ollama` | unset | Ollama model keep-alive token (e.g. `"10m"`) |
| `temperature` | `ollama` | unset | Sampling temperature (`0.0..=2.0`) |
| `max_steps` | `ollama` | `40` | Max tool-call loop steps (`> 0`) |
| `api_key_env` | `ollama` | unset | Env var name holding a Bearer token (never store raw secrets in `devacprc`) |

Block directives:

| Directive | Purpose |
| --- | --- |
| `args "<arg>" ...` | Arguments passed to `command` (e.g. `args "acp"`) |
| `login-args "<arg>" ...` | Arguments for `devacp login --agent <name>` and interactive terminal login in the auth modal (`:login`) (alias `login_args`) |
| `dir "<path>" [--ro]` | `$HOME`-relative auth/state directory prepared on launch and mounted in Podman |
| `skill-dirs "<dir>" ...` | `$HOME`-relative agent skill dirs masked with RO empty `--tmpfs` on Podman ACP launches (alias `skill_dirs`; clear with `unset skill_dirs`) |
| `env <KEY> = "<VAL>"` | Environment variable passed to the agent process |

### Validation & Security Rules

- `podman` **rejects** `host` with a config error. On `host`, `ssh`, and `ollama`, non-applicable Podman/SSH fields are ignored with a warning so presets can be reused cleanly.
- `dir` and `skill-dirs` must be relative paths inside `$HOME` without `..`, `:`, or `,`. Sensitive directories (`.ssh`, `.gnupg`, `.aws`, `.kube`, `.docker`, `.git`, `.config/containers`) are always rejected.
- Podman agents never receive a bind mount of `repo.root`; they see the repository solely via the embedded MCP server (see [MCP Server & Tools](mcp.md)).
- Login containers mount all `dirs` `:rw` (even entries marked `--ro`), do not mask `skill-dirs`, and do not mount the repository.

## Examples

```text
agent opencode-custom {
    set description = "OpenCode in isolated bridge container"
    set runtime = "podman"
    set image = "ghcr.io/anomalyco/opencode:latest"
    set network = "bridge"
    set command = "opencode"
    args "acp"
    login-args "auth" "login"
    dir ".local/share/opencode"
    dir ".config/opencode" --ro
    skill-dirs ".config/opencode/skills" ".agents/skills"
}

agent opencode-remote {
    set runtime = "ssh"
    set host = "devbox"
    set command = "opencode"
    args "acp"
}

agent ollama-local {
    set runtime = "ollama"
    set url = "http://127.0.0.1:11434"
    set model = "qwen4:35b-a3b"
    set thinking = "high"
}
```

## Built-in ACP Recipes

The table below is generated from [src/agents/recipes.rs](../src/agents/recipes.rs) via `python3 contrib/gen-docs.py`.

<!-- BEGIN GENERATED RECIPES (contrib/gen-docs.py) -->

| ID | Description | Install | Command | Login | Auth dirs |
| --- | --- | --- | --- | --- | --- |
| `opencode` | OpenCode CLI | `scr` | `opencode acp` | `auth login` | `.local/share/opencode`, `.config/opencode` (ro), `.local/state/opencode` |
| `agy` | Antigravity CLI | `scr` | `agy acp` | `acp --login` | `.gemini` |
| `claude` | Claude Code (ACP adapter) | `npm: @agentclientprotocol/claude-agent-acp` | `claude-agent-acp` | — | `.claude` |
| `codex` | OpenAI Codex (ACP adapter) | `npm: @agentclientprotocol/codex-acp` | `codex-acp` | — | `.codex` |
| `gemini` | Gemini CLI | `npm: @google/gemini-cli` | `gemini --acp` | — | `.gemini` |
| `goose` | Goose AI agent | `scr` | `goose acp` | — | `.config/goose`, `.local/share/goose`, `.local/state/goose` |
| `qwen` | Qwen Code CLI | `npm: @qwen-code/qwen-code` | `qwen --acp` | — | `.qwen` |
| `kimi` | Kimi Code CLI | `npm: @moonshot-ai/kimi-code@latest` | `kimi acp` | — | `.kimi-code` |
| `copilot` | GitHub Copilot CLI | `scr` | `copilot --acp` | — | `.copilot` |
| `vibe` | Mistral Vibe CLI | `pip: mistral-vibe` | `vibe-acp` | — | `.vibe` |

<!-- END GENERATED RECIPES -->

## Containerized Image Builds

Selecting a missing `podman` recipe in the Agent Picker (`:agent-popup`, including upgrading an existing recipe) or running `devacp agent build <name>` builds `localhost/devacp-agent-<name>:latest` from a generated `Containerfile` (or an override at `<containerfiles_dir>/Containerfile.<name>`).

- Customize defaults via `set container_*` and `set containerfiles_dir` in [Configuration](configuration.md).
- Reference `Containerfile.*` examples for `antigravity`, `claude`, `codex`, and `opencode` live under `contrib/agents/`.
- Dynamic provisioning writes `agents/<name>-podman.rc` (or appends to `devacprc` if `source "agents/*.rc"` is absent) and **never** overwrites existing user files.
- Selecting a missing `host` recipe displays the manual install command instead of executing remote scripts on the host.

## Native Ollama Provider (`devacp-provider-ollama`)

Built by default via the `provider-ollama` Cargo feature. It bridges stdio ACP v1 and HTTP MCP to Ollama's `/api/*` endpoints. Environment variables mirror CLI flags:

| Env Var | Default | Purpose |
| --- | --- | --- |
| `DEVACP_OLLAMA_URL` | `http://127.0.0.1:11434` | Ollama server base URL |
| `DEVACP_OLLAMA_MODEL` | auto | Model tag (defaults to first tool-capable model in `/api/tags`) |
| `DEVACP_OLLAMA_NUM_CTX` | `>= 32768` | Context window override |
| `DEVACP_OLLAMA_THINKING` | unset | Reasoning mode (`off\|false\|true\|on\|low\|medium\|high\|xhigh`) |
| `DEVACP_OLLAMA_KEEP_ALIVE` | unset | Model keep-alive duration token |
| `DEVACP_OLLAMA_TEMPERATURE` | unset | Sampling temperature (`0.0..=2.0`) |
| `DEVACP_OLLAMA_MAX_STEPS` | `40` | Maximum tool-call steps per turn |
| `DEVACP_OLLAMA_API_KEY_ENV` | unset | Name of env var containing Bearer token |
| `DEVACP_OLLAMA_LOG` | unset | Provider log filter |

## Stock Presets (`config/agents/*.rc`)

| Preset | File | Runtime | Command / Target |
| --- | --- | --- | --- |
| `agy` | `config/agents/antigravity.rc` | `host` | `agy acp` (login: `acp --login`) |
| `claude` | `config/agents/claude.rc` | `host` | `claude-acp` |
| `codex` | `config/agents/codex.rc` | `host` | `codex-acp` |
| `ollama` | `config/agents/ollama.rc` | `ollama` | `http://127.0.0.1:11434` |
| `opencode` | `config/agents/opencode.rc` | `host` | `opencode acp` |
| `opencode-podman` | `config/agents/opencode-podman.rc` | `podman` | `ghcr.io/anomalyco/opencode:latest` |
