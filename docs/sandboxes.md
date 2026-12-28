# Sandboxes

Build and test sandboxes are defined with `sandbox <name> { ... }` blocks in `devacprc` or files loaded via `source "sandboxes/*.rc"`. Sandboxes hold clean toolchains and never receive agent auth tokens.

```text
  Host                                   Sandbox (podman / qemu)
  ────                                   ───────────────────────
  repo.root  ──────────────────────────► /work   (rw or ro)
  build_dir[/<worktree_slug>] ─────────► /build  (isolated per git worktree)
  cache-dir host path ─────────────────► <container path> (rw or --ro)
  ref add ... --mount-in-sandbox ──────► /refs/<name> (ro)
  skills_dir ──────────────────────────► /skills (ro)
```

## Drivers

| Driver | Isolation | `os` / `arch` | `prepare` | `commit_changes` | `allow_root` | Default Network / Share |
| --- | --- | --- | --- | --- | --- | --- |
| `local` | Host directory | Auto-detected (overrides rejected) | Warns & ignored in `sandbox`; error in `project` | N/A | N/A (not allowed) | Host |
| `podman` | Ephemeral container (`--entrypoint ""`) | Inspected or explicit `--platform` | `root` and `user` | `localhost/devacp-prepared:<hash>` | `false` (configurable) | `network = "none"` |
| `qemu` | Ephemeral `qcow2` overlay VM + loopback SSH | Defaults to `linux` / host arch | `root` and `user` (networked prep VM) | `~/.cache/devacp/qemu/prepared-<hash>.qcow2` | `false` (configurable) | `network = "none"`; `virtiofs` or `9p` |
| `ssh` | Remote host over SSH | Unset unless specified | `user` only (`prepare root` rejected) | Runs on startup | N/A (not allowed) | Remote host |

## Block Options & Directives

Scalar options inside `sandbox <name> { ... }` use `set <option> = <value>`, `set <bool_option>`, or `unset <option>`:

| Option | Drivers | Default | Notes |
| --- | --- | --- | --- |
| `description` | all | unset | Display label in pickers and `devacp sandbox list` |
| `driver` | all | required | `"local"`, `"podman"`, `"qemu"`, or `"ssh"` |
| `os` | `podman`, `qemu`, `ssh` | auto / `"linux"` (`qemu`) | Normalized OCI/Go OS (`macos` → `darwin`, `linux`, `freebsd`) |
| `arch` | `podman`, `qemu`, `ssh` | auto / host (`qemu`) | Normalized OCI/Go arch (`x86_64` → `amd64`, `aarch64` → `arm64`, `riscv64`) |
| `image` | `podman`, `qemu` | required (or `container`/`image_url`) | Container image or local `qcow2` path (mutually exclusive with `container` on `podman`) |
| `container` | `podman` | unset | Attach to an existing external container (not owned or stopped by `devacp`) |
| `mount` | all | `"rw"` | Repo mount mode (`"rw"` or `"ro"`) |
| `protect_git` | `podman` | `"ro"` (owned) / `"off"` (other) | `.git` protection inside owned Podman containers (`"ro"` default bind-mounts `/work/.git` read-only when `/work` is `rw`, `"mask"` hides `/work/.git` behind an empty read-only `tmpfs` or `/dev/null` for linked worktrees, `"off"` opts out) |
| `build_dir` | `local`, `podman`, `qemu` | unset | Host build output dir; linked worktrees automatically isolate under `<build_dir>/<worktree_slug>` |
| `network` | `podman`, `qemu` | `"none"` | Podman `--network` value; QEMU accepts `"none"` (`restrict=on`) or `"user"` |
| `host` | `ssh` | required | SSH host target |
| `workdir` | `ssh` | unset | Remote working directory |
| `sandbox_shell` | `podman`, `qemu`, `ssh` | `"/bin/sh -c"` | Shell command used to run `prepare` steps |
| `commit_changes` | `podman`, `qemu`, `ssh` | `true` | Cache prepared Podman image / QEMU backing file when `true` |
| `auto_pull` | `podman`, `qemu` | `true` | Pull missing Podman images or download `image_url`; `false` uses `--pull=never` / refuses download |
| `prepare_timeout_sec` | `podman`, `qemu`, `ssh` | `0` (no timeout) | Per-step prepare timeout; also bounds infra waits (image pull / VM boot) when `> 0` |
| `image_url` | `qemu` | unset | `http://` or `https://` cloud image cached under `~/.cache/devacp/images/` |
| `image_sha256` | `qemu` | unset | 64-hex SHA-256 checksum verified on downloaded (or compressed archive) images |
| `memory_mb` | `qemu` | `2048` | Guest RAM in MiB (`256..=1048576`) |
| `cpus` | `qemu` | `2` | Guest vCPUs (`1..=256`) |
| `disk_size_gb` | `qemu` | `20` | Minimum `qcow2` overlay size in GiB (`1..=2048`, never shrinks larger images) |
| `accel` | `qemu` | auto | `"kvm"` (Linux native), `"hvf"` (macOS native), or `"tcg"` (cross-arch) |
| `share_backend` | `qemu` | auto | `"virtiofs"` (Linux host + Linux guest) or `"9p"` (macOS host or FreeBSD guest) |
| `allow_root` | `podman`, `qemu` | `false` | Gates agent `run_as="root"` calls; never affects user `:shell --root` |
| `virtiofsd_bin` | `qemu` | auto | Override path to `virtiofsd` binary |
| `qemu_bin` | `qemu` | auto | Override path to `qemu-system-*` binary |
| `firmware` | `qemu` | auto | Override UEFI/U-Boot firmware (`-kernel` for RISC-V, `-bios` otherwise) |
| `ssh_user` | `qemu` | `"devacp"` | Unprivileged guest SSH user (cannot be `"root"`) |

Block directives:

| Directive | Purpose |
| --- | --- |
| `cache-dir <host> <container> [--ro]` | Bind-mount/share persistent cache directory (alias `cache_dir`; `podman` and `qemu`) |
| `env <KEY> = "<VAL>"` | Environment variable passed into sandbox executions |
| `prepare <root\|user> "<cmd>"` | Provisioning command run during sandbox preparation (supports multiline strings) |

## Prepare & Caching

| Case | Mechanism |
| --- | --- |
| Owned `podman`, `commit_changes = true` | Builds cached image `localhost/devacp-prepared:<hash>` (keyed by base image id, shell, and `prepare` steps including role); uses `USER 0` for `prepare root` and restores default user afterward |
| `qemu`, `commit_changes = true` | Boots temporary networked prepare VM with ephemeral `root` and `ssh_user` SSH keys, runs steps, removes `/root/.ssh/authorized_keys`, resets first-boot state (`cloud-init clean` on Linux, `touch /firstboot` on FreeBSD), saves thin backing file under `~/.cache/devacp/qemu/prepared-<hash>.qcow2` |
| `commit_changes = false`, external `container`, or `ssh` | Runs `prepare` steps sequentially on startup while status bar shows `starting` |

`local` ignores `prepare`/`sandbox_shell` with a warning inside `sandbox { ... }`, and rejects them with an error inside `project { ... }`. `ssh` always rejects `prepare root`.

## QEMU Guest & Host Matrix

| Dimension | Supported Values & Defaults |
| --- | --- |
| Guest OS | `linux` (`cloud-init`, expands `/` via `growpart`/`resize_rootfs`), `freebsd` 15+ (`BASIC-CLOUDINIT` with `nuageinit`, DHCP on `vtnet0`, `virtio_p9fs`) |
| Architecture / Machine | `amd64` (`qemu-system-x86_64`, `q35`), `arm64` (`qemu-system-aarch64`, `virt`, `highmem=on` on `hvf`), `riscv64` (`qemu-system-riscv64`, `virt`) |
| Acceleration | Native Linux → `kvm`; native macOS → `hvf`; cross-arch → `tcg` (mismatched explicit `kvm`/`hvf` rejected) |
| Host share backend | Linux → Linux defaults to `virtiofs` (`virtiofsd --sandbox namespace --seccomp kill`, `--readonly` when ro); macOS host or FreeBSD guest defaults to `9p` (`virtio-9p-pci`, `security_model=none`, `readonly=on` when ro); `virtiofs` rejected on non-Linux hosts and FreeBSD guests |
| Firmware | Auto-discovered from QEMU JSON descriptors, distro paths, and `/opt/homebrew/share/qemu/...`; override with `firmware` |
| Cloud seed | Pure-Rust ISO 9660 `NoCloud` seed (lowercase `cidata`) with separate ephemeral `ssh_user` and `root` keys (`127.0.0.1:<port>`) |
| Compressed images | `.gz`, `.xz`, `.zst`, `.bz2`, `.lz4` detected by magic bytes and unpacked without a shell; `image_sha256` verifies downloaded archive with a `.sha256` sidecar |

## Runtime Lifecycle, Permissions & Interactive Shell

- **Eager startup:** In `edit` mode, the active sandbox starts in the background on repo attach or `:sandbox-popup` hot-swap (`starting` → `active` → `idle`/`error` in `#{sandbox}`); in `readonly` mode it stays `idle`.
- **Recovery:** Owned Podman containers are watched via `podman wait` — if killed externally (e.g. OOM), the next execution recreates the container automatically. External containers are checked with `podman inspect` before each exec.
- **Auto-allow (`sandbox-allow`):** Top-level or per-`project` command prefixes auto-approve matching non-root calls **only on non-local sandboxes**. Shells, wrappers, and interpreters (`sh`, `bash`, `python*`, `perl*`, `ruby*`, `php*`, `node`, `env`, `sudo`, `su`, `doas`, `xargs`, `find`, etc.) are rejected. `run_as="root"` is never auto-approved. Manage session rules in `:permissions-popup` / `:permissions`.
- **Interactive shell:** `:shell` / `:shell --root` (TUI) or `devacp sandbox shell [--root]` always works even when `allow_root = false`. Set `interactive_shell` in `devacprc` to override guest `$SHELL` / `/bin/sh`.
- **Quick inline exec:** Type `!<cmd> [args...]` in chat input to run a command as `user` directly in the active sandbox (30s timeout, 32 KiB output in transcript).

## Stock Presets (`config/sandboxes/*.rc`)

| Preset | File | Driver | Target |
| --- | --- | --- | --- |
| `host` | `config/sandboxes/host.rc` | `local` | Host toolchain (`build_dir = /tmp/devacp-build`) |
| `fedora` | `config/sandboxes/fedora.rc` | `podman` | `registry.fedoraproject.org/fedora:latest` (`network = none`) |
| `ubuntu-latest` | `config/sandboxes/ubuntu-latest.rc` | `podman` | `docker.io/library/ubuntu:latest` (`network = host`) |
| `ubuntu-vm` | `config/sandboxes/ubuntu-vm.rc` | `qemu` | Ubuntu 26.04 LTS `linux/amd64` |
| `ubuntu-vm-arm64` | `config/sandboxes/ubuntu-vm-arm64.rc` | `qemu` | Ubuntu 26.04 LTS `linux/arm64` |
| `ubuntu-vm-riscv64` | `config/sandboxes/ubuntu-vm-riscv64.rc` | `qemu` | Ubuntu 26.04 LTS `linux/riscv64` |
| `freebsd-vm` | `config/sandboxes/freebsd-vm.rc` | `qemu` | FreeBSD 15.2-RELEASE `freebsd/amd64` |
| `freebsd-vm-arm64` | `config/sandboxes/freebsd-vm-arm64.rc` | `qemu` | FreeBSD 15.2-RELEASE `freebsd/arm64` |
