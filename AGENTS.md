# Development Rules for `devacp`

This document defines the mandatory architectural and engineering rules for the repository. All contributions (from both humans and AI agents) must comply with these rules.

---

## 1. Code and Test Separation (`tests/`)

- **Do not mix production source code and test implementations in `src/` or `crates/*/src/`.** Files inside `src/` and `crates/*/src/` must not contain test module bodies (`#[cfg(test)] mod tests { ... }`).
- **Place all tests in the root `tests/` directory:**
  - **Unit tests** live in `tests/unit/<name>.rs` and are linked from the corresponding file in `src/` using the `#[path]` attribute:
    - for top-level modules `src/<module>.rs`:
      ```rust
      #[cfg(test)]
      #[path = "../tests/unit/<module>.rs"]
      mod tests;
      ```
    - for nested submodules `src/<pkg>/<module>.rs`:
      ```rust
      #[cfg(test)]
      #[path = "../../tests/unit/<pkg>_<module>.rs"]
      mod tests;
      ```
    - *Why `tests/unit/` is used instead of the root `tests/` directory*: Cargo automatically compiles every direct `tests/*.rs` file as a separate black-box integration test crate that cannot access private module items (`use super::*;`). The `tests/unit/` subdirectory is not picked up by Cargo as an integration binary and keeps unit tests completely separated from code in `src/`.
  - **Integration (black-box) tests** live directly in `tests/<feature>.rs`.

---

## 2. `unsafe` Code Policy

- **`#![forbid(unsafe_code)]` is enforced crate-wide by default** — configured in `src/lib.rs`, `src/main.rs`, `crates/devacp-common/src/lib.rs`, `crates/devacp-mcp-worker/src/lib.rs`, `crates/devacp-mcp-worker/src/main.rs`, `crates/devacp-provider-ollama/src/main.rs`, and under `[workspace.lints.rust]` in `Cargo.toml`.
- Introducing `unsafe` is permitted **only after prior discussion and explicit approval** from the project maintainer.
- If `unsafe` is ever approved:
  - it must be strictly isolated in a dedicated minimal module with a clean, safe public API;
  - every `unsafe` block must be preceded by a `// SAFETY:` comment justifying all invariants;
  - the module must have thorough unit test coverage, including boundary and invalid inputs.

---

## 3. Threat Model & Security (Untrusted Client Threat Model)

Security is a primary design goal. **Every agent invoked by `devacp` (over ACP, MCP, or any other protocol) must be treated as an untrusted client.**

Core requirements for protecting the boundary between `devacp` and the agent:

1. **Path, Credential & Symlink Containment:**
   - All paths passed by an agent to MCP and skill tools must be normalized and verified to reside within `repo.root` (or the skill directory) after resolving symlinks.
   - All MCP and skill file reads and edits (`repo_read`, `repo_search`, `grep_file_hits`, `repo_edit`, `skills`) must go through `cap-std` directory handles (`openat2(RESOLVE_BENEATH)` on Linux, native `O_BENEATH` on FreeBSD) with component-by-component no-symlink traversal and Unix `(dev, ino)` verification against concurrent swaps.
   - Direct access to `.git/`, `.ssh/`, and `.gnupg/` (both directory traversal and explicit lookups, including symlinks into them) is unconditionally forbidden across file, search, symbol, edit, and skill tools to protect repository metadata and host credentials (`~/.ssh`, `~/.gnupg`) when `devacp` is opened in or above `$HOME`.
2. **Command & Argument Injection Defense:**
   - External commands must never be spawned through a shell (`sh -c`); arguments must always be passed as an argument list (`Command::args`). The sole permitted exception is the explicit interactive user-typed pipe command (`|` in Transcript mode), where the command string originates strictly from manual keyboard input (never from an agent or config), message content is delivered exclusively via `stdin`, and captured output is bounded, sanitized, and timeout-limited.
   - Any git revisions or parameters supplied by an agent must be validated (disallowing leading `-`, whitespace, NUL, control characters, and `:` pathspec syntax inside `rev` for `diff`/`show`/`log`/`blame`); positional paths must be separated with `--`, and `git diff` / `git show` must pass `--no-ext-diff` and `--no-textconv`.
   - Host `git` invocations (`RepoContext::run_git`, discovery) must disable `core.fsmonitor`, `diff.external`, `core.pager`, and `protocol.file.allow`; read-only git calls must also disable `core.hooksPath` (`/dev/null`), leaving hooks enabled only for explicitly user-approved `git_commit`. Owned Podman and QEMU sandboxes default to `protect_git = ro` (guest-side overmount verified at boot on QEMU) so unprivileged build commands cannot plant host-executed git hooks or config.
3. **Terminal Output Sanitization:**
   - All strings originating from an agent (responses, thoughts, tool call titles/arguments/outputs, session titles, permission requests, `stderr`) must be stripped of ANSI CSI/OSC/control/escape sequences before entering TUI state (terminal injection / UI spoofing defense).
4. **Resource Limits (Anti-DoS):**
   - Reading incoming JSON-RPC lines (MCP `stdin` and ACP `stdout`), `stderr` lines, file read sizes, match counts, tree entries, and diff lines must be strictly bounded to prevent OOM or hangs triggered by an agent.
5. **Minimal ACP Privileges & Mandatory Worker Isolation:**
   - The client must not advertise host `fs` or `terminal` capabilities without explicit isolation and sandboxing.
   - `session/request_permission` requests must never be auto-approved in code — the user always makes the decision.
   - Unattended read-only repo/git/skill MCP tools (`repo_inspect`, `repo_search`, `repo_symbols`, `repo_read`, `repo_git`, `skill`) are always proxied (fail-closed, no host fallback) over bounded NDJSON stdio into a `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman worker container running the standalone static `devacp-mcp-worker` binary (`:ro` at `/usr/local/bin/devacp-mcp-worker`), mounting only `/work:ro`, `/refs/<name>:ro`, `/skills:ro`, (for linked worktrees) the common `.git:ro` directory, and a bounded `/tmp` tmpfs — never `$HOME`, `~/.ssh`, `~/.gnupg`, or network access. In `edit` mode, `repo_edit` is proxied into a separate `--network=none --read-only --read-only-tmpfs=false --cap-drop=ALL --security-opt=no-new-privileges --security-opt=proc-opts=subset=pid --security-opt=mask=/sys --pids-limit=64` Podman edit-worker container (`devacp-mcp-worker --edit-worker`) mounting only the `devacp-mcp-worker` binary (`:ro`) and `/work:rw`, with no `/tmp` tmpfs and `/work/.git` masked behind an empty read-only `tmpfs` (or `/dev/null:ro` for linked worktrees, rejecting symlinked `.git`), while approval prompts and git checkpoints remain on the host. When `mcp_isolate_image` is unset, `devacp` auto-builds and caches `localhost/devacp-mcp-worker:<hash>` from `docker.io/library/alpine:latest` with `git` (or a custom `Containerfile.mcp-worker`).
6. **Clean `stdout` in `mcp-serve` Mode:**
   - In `mcp-serve`, `stdout` belongs exclusively to JSON-RPC 2.0 frames; all logging must go strictly to `stderr` or `--log-file`.

---

## 4. ACP Integration & E2E Testing

- For all automated and manual ACP E2E checks during development, use **`--agent opencode` (`opencode acp`)** so Antigravity (`agy acp`) tokens and subscription quota are not consumed.
- Invoking `agy acp` is allowed only on explicit user request to verify Antigravity-specific behavior.

---

## 5. Licensing (SPDX)

- The project is licensed under **`GPL-2.0-or-later`** (full license text in [`LICENSE`](LICENSE)).
- Every Rust source and test file in `src/` and `tests/` must begin with:
  ```rust
  // SPDX-License-Identifier: GPL-2.0-or-later
  ```

---

## 6. No Code Duplication (DRY & Shared Modules)

- **Do not duplicate non-trivial logic** within a file or across files (utilities, parsers, validators, bounded I/O helpers, CLI option groups, repeated TUI widgets/handlers).
- **Shared code must be extracted into dedicated modules** (`src/util.rs`, `src/io_util.rs`, `src/sanitize.rs`, etc.) or shared package-local helpers rather than copied between modules.
- **Inspect modified files for duplication before committing.**
- **Avoid premature abstraction:** do not artificially unify short, trivial items that have independent domain semantics (such as unrelated `serde` default value functions).

---

## 7. Commit Messages & Developer Certificate of Origin (DCO)

- **Write all commit messages exclusively in English in Linux kernel style:**
  - **Subject line:** single concise imperative line prefixed by subsystem/scope (`<scope>: <concise imperative summary>`), without a trailing period (keep concise, ≤ 72 characters).
  - **Body:** separated from the subject by a blank line, wrapped at ~72 characters, and motivation-first — explain *why* the change is needed, the problem context, and any key trade-offs rather than mechanically listing modified files.
  - **Trailers:** separated from the body by a blank line.
- **Mandatory DCO Sign-off (`Signed-off-by`):**
  - Every commit must include a valid Developer Certificate of Origin (DCO 1.1) sign-off trailer (`Signed-off-by: Full Name <email@example.com>`, added with `git commit -s`), certifying that you wrote or otherwise have the right to submit the patch under the project license (`GPL-2.0-or-later`).
- **Example:**
  ```text
  rules, docs: translate AGENTS.md to English and require DCO sign-off

  Keep repository engineering rules accessible to all contributors in a
  single language and standardize patch attribution on Linux kernel
  commit style with mandatory Signed-off-by trailers per DCO 1.1.

  Signed-off-by: Jane Doe <jane@example.com>
  ```

---

## 8. No `clippy::too_many_arguments` Suppressions

- **`#[allow(clippy::too_many_arguments)]` is forbidden across `src/` and `tests/` by default.**
- Triggering `clippy::too_many_arguments` usually indicates that refactoring is needed — for example, grouping cohesive parameters into an options/context struct or decomposing responsibilities — rather than suppressing the lint.
- Introducing `#[allow(clippy::too_many_arguments)]` is permitted **only after explicit approval** from the user/project maintainer.
- Every approved `#[allow(clippy::too_many_arguments)]` attribute **must** be accompanied by an adjacent comment explaining why the exception was approved and why refactoring is not appropriate.

---

## 9. No `dead_code` Suppressions

- **`#[allow(dead_code)]` and `#![allow(dead_code)]` are forbidden across `src/` and `tests/` by default.**
- Unused items (functions, methods, structs, enum variants, fields) must be deleted — or gated with `#[cfg(test)]` if used solely by unit tests — rather than silenced with `#[allow(dead_code)]`.
- Introducing `#[allow(dead_code)]` (or `#![allow(dead_code)]`) is permitted **only after explicit approval** from the user/project maintainer.
- Every approved `#[allow(dead_code)]` attribute **must** be accompanied by an adjacent comment explaining why the exception was approved and why deleting or gating the item is not appropriate.

---

## 10. No Hardcoded Colors in UI (`Theme` Only)

- **Hardcoded `ratatui::style::Color::*` literals in TUI and rendering code outside [`src/theme.rs`](src/theme.rs) are forbidden** (only `Color::Reset` sentinel comparisons are permitted).
- Every color displayed in the TUI must come from [`Theme`](src/theme.rs) under the appropriate category prefix (`ui_*`, `status_*`, `chat_*`, `tool_*`, `status_bar_*`, `modal_*`, `markdown_*`, `syntax_*`, `diff_*`), with zone backgrounds using `*_bg` inside their owning category.
- Keep UI chrome/status styles strictly separated from content highlighting (`markdown_*`, `syntax_*`, `diff_*`).
- Whenever a color key is added or renamed in `Theme`, update [`config/theme.rc`](config/theme.rc) and [`docs/theme.md`](docs/theme.md) in the same change.

---

## 11. Separate Commits for New Tests

- **Do not commit new tests in the same commit as production code changes.** New unit or integration tests must be added in their own dedicated commit(s), separate from the production code commit.
- **Exception for updating existing tests:** If a production code change breaks or requires adjusting existing tests so the test suite remains green, those updates to existing tests may be included in the same commit as the production code change.

---

## 12. Fix Warnings — Do Not Silence Checks (`#[allow]` / `#[expect]`)

- **Fix the root cause, never paper over warnings.** When `rustc`, Clippy, tests, or `contrib/check-rules.py` report an issue, refactor the code (e.g., slice patterns, `.get()` / `.get_mut()`, `Layout::areas`, typed enums, proper error handling, `LazyLock`) instead of suppressing the check. Mass-adding `#[allow]` or `#[expect]` attributes to enable a lint is forbidden.
- **Forbidden `#[allow(...)]` in `src/`.** Do not use `#[allow(...)]` or `#![allow(...)]` in `src/` for `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `string_slice`, `unreachable_pub`, `dead_code`, `clippy::too_many_arguments`, or `unsafe_code`. File- or module-level inner lint suppressions (`#![allow(...)]` / `#![expect(...)]`) are forbidden in `src/`.
- **Narrow `#[expect(..., reason = "...")]` only as a last resort:**
  - Permitted in `src/` only for genuinely unavoidable invariants enforced by construction (such as compile-time static literals or fixed-size cryptographic / DP loops), never for `dead_code`, `clippy::too_many_arguments`, or `unsafe_code`.
  - Always use `#[expect(<lint>, reason = "<specific invariant>")]` — never `#[allow(...)]` — so `unfulfilled_lint_expectations` catches stale suppressions.
  - Scope the attribute to the **narrowest statement, expression, or loop**, never an entire non-trivial function.
  - Write a specific, verified `reason` describing the exact invariant for that site (no generic boilerplate).
- **Test exemptions and check integrity:**
  - Unit test exemptions live centrally in [`clippy.toml`](clippy.toml) (`allow-*-in-tests`), not copy-pasted across `tests/unit/*.rs`. Only integration test crates directly in `tests/*.rs` may carry a file-level `#![allow(...)]` for test-idiomatic lints.
  - Never weaken `Cargo.toml` lints, [`contrib/check-rules.py`](contrib/check-rules.py), or CI jobs, and never mark failing tests `#[ignore]` to bypass a failure.
- **Pre-commit verification and honest commit messages:**
  - Run `python3 contrib/check-rules.py`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked` before every commit.
  - Commit messages must accurately reflect the actual diff — never claim to "migrate" or "eliminate" violations if the diff suppresses them.
