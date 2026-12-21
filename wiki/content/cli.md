---
title: CLI & Environment
subtitle: Complete reference for cowsh subcommands, flags, resource bounds, exit codes, and COWSH_* environment variables.
keywords: [CLI, flags, commands, environment variables, COWSH_HOME, COWSH_NO_POOL, exit codes, snapshot, distro, build, matrix, mcp]
related:
  - worker-pool | Worker Pool & Benchmarks
  - install | Install & Setup
---

## Core Commands

| Command | Description |
| --- | --- |
| `cowsh` | Launch an interactive ARM64 Linux shell from the `default` snapshot |
| `cowsh -c "<cmd>"` | Run a single command in an isolated microVM and exit with its status |
| `cowsh -s <name>` | Run against a named snapshot (e.g. `alpine`, `debian`, `myapp`) |
| `cowsh freeze` | Boot and freeze a new or updated snapshot |
| `cowsh build [path]` | Build a cached snapshot from a `Cowfile` or `Dockerfile` |
| `cowsh matrix -- "<cmd>"` | Run a command concurrently across multiple distros or snapshots |
| `cowsh distro <subcmd>` | Manage Linux distro snapshots (`list`, `create`, `remove`) |
| `cowsh snapshot <subcmd>` | Manage snapshots (`list`, `default`, `inspect`, `verify`, `commit`, `rm`) |
| `cowsh cache <subcmd>` | Inspect or prune the content-addressed OCI layer cache (`info`, `prune`) |
| `cowsh shim <subcmd>` | Create transparent macOS `PATH` shims for Linux tools (`add`, `list`, `rm`, `path`) |
| `cowsh ide <subcmd>` | Launch Remote-SSH IDE bridges with live `virtio-fs` mounts (`up`, `list`, `down`, `ssh-config`) |
| `cowsh apt\|apk\|dnf\|flatpak <subcmd>` | One-command Linux app installer (`install`, `remove`, `search`) with auto-provisioned snapshots, real `.icns` icons in `/Applications`, and `--persist` / `--ephemeral` state |
| `cowsh app <subcmd>` | Manage Spotlight-indexable macOS `.app` launchers for Linux GUI & terminal apps (`sync`, `add`, `list`, `launch`, `doctor`, `logs`, `repair`, `reset`, `rm`) |
| `cowsh disk <subcmd>` | Manage sparse `ext4` disks (`create`, `import`, `resize`, `discard`) |
| `cowsh diff <base> <clone>` | Diff a session's CoW disk against its parent snapshot |
| `cowsh pool <subcmd>` | Manage the pre-warmed worker pool (`start`, `stop`, `status`, `exec`) |
| `cowsh mcp` | Start the stdio MCP server for AI coding agents (stateless + stateful sessions) |
| `cowsh skill <subcmd>` | Install, update, list, remove, or print the open Agent Skill (`SKILL.md` + `references/cli-and-mcp.md`) for Claude Code, Codex, Cursor, Gemini CLI, Antigravity, Windsurf, OpenCode, Copilot & OpenClaw (`install`, `update`, `list`, `remove`, `print`, `--dry-run`, `--json`, `--force`, `--all`, `--ref`) |
| `cowsh doctor` | Verify Apple Silicon hypervisor, entitlements, kernel bundle, and pool |
| `cowsh update` | Update `cowsh` to the latest release |
| `cowsh uninstall` | Stop pools/IDE sessions and remove `cowsh` binaries, `~/.cowsh`, `.app` launchers, `~/.ssh/config` hooks, and temp files (`--keep-data` / `--data-only`) |

## Execution Flags

| Flag | Default | Description |
| --- | --- | --- |
| `-s, --snapshot <name>` | `default` | Target snapshot name |
| `-d, --distro <name>` | none | Alias for `-s <name>` (run a frozen Linux distro snapshot) |
| `--auto-create` | `false` | Auto-create a missing built-in distro snapshot on first run (e.g. `cowsh -d alpine --auto-create`) |
| `-c, --command <cmd>` | interactive | Execute a non-interactive shell command |
| `--cold` | `false` | Bypass snapshot thaw and cold-boot the kernel |
| `-m, --memory <MiB>` | `128` | Guest RAM in MiB (`1` to `16384`) |
| `--cpus <N>` | `1` | Guest vCPU count (`1` to `8`) |
| `--net` | `false` | Enable outbound user-space NAT networking (works with warm pool too) |
| `--gui` | `false` | Open Linux Wayland (and Xwayland) GUI apps in native macOS windows with Retina 2x HiDPI, fullscreen, and zero-setup `virtio-snd` audio |
| `--net-allow <rule>` | none | Restrict NAT egress to domains/wildcards/IPs/CIDRs; blocks private LAN & metadata (implies `--net`, repeatable) |
| `-p, --publish <host:guest>` | none | Forward a macOS localhost port to a guest port (implies `--net`, repeatable) |
| `--mount <host:guest[:ro]>` | none | Live-mount a macOS host directory over `virtio-fs` (zero-copy; works on thawed snapshots & `--cold`) |
| `-v, --volume <host:guest[:ro]>` | none | Sync a host directory into the guest via sparse `ext4` (writes sync back on exit unless `:ro`) |
| `-w, --workdir <path>` | snapshot default | Set working directory inside the guest |
| `-e, --env <KEY=VAL>` | none | Set guest environment variable (repeatable) |
| `--persist` | `false` | Commit disk mutations back to the snapshot on clean exit (for `cowsh apt\|apk\|dnf\|flatpak install` and `cowsh app`, defaults to `true` for per-app saved state) |
| `--ephemeral` | `false` | For `cowsh apt\|apk\|dnf\|flatpak install` and `cowsh app`: start each app launch with a fresh clean CoW session without saving user state |
| `--keep-disk` | `false` | Keep the APFS session disk clone after exit for `cowsh diff` |
| `--batch` | `false` | Stream newline-delimited commands over one pooled session |
| `--timeout <secs>` | none | Terminate guest execution after `<secs>` seconds |
| `--trace-startup` | `false` | Print microsecond-level startup phase timings to stderr |

## Environment Variables

| Variable | Description |
| --- | --- |
| `COWSH_HOME` | Override state directory (default: `~/.cowsh`) |
| `COWSH_APPS_DIR` | Override macOS `.app` launcher output folder (default: `/Applications` when writable, otherwise `~/Applications/cowsh Apps`) |
| `COWSH_NO_POOL=1` | Bypass the warm worker pool and perform a direct daemonless CoW thaw |
| `COWSH_POOL_WORKERS` | Number of standby workers maintained by `cowsh pool start` |
| `COWSH_KERNEL` | Path to a custom ARM64 Linux `Image` binary |
| `COWSH_INITRAMFS` | Path to a custom `initramfs` archive |
| `COWSH_VERSION` | Target release tag used by `scripts/install.sh` |

## Exit Codes

- `cowsh -c "<cmd>"` propagates the exact exit status (`0` to `255`) returned by the guest command.
- Signal-terminated guest commands return `128 + signal`.
- Host-side CLI validation or VMM setup failures exit with a non-zero status and diagnostic message on `stderr`.
