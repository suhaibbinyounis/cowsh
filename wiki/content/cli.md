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
| `cowsh snapshot <subcmd>` | Manage snapshots (`list`, `info`, `commit`, `delete`) |
| `cowsh disk <subcmd>` | Manage sparse `ext4` disks (`create`, `import`, `resize`, `discard`) |
| `cowsh diff <disk>` | Diff a session's CoW disk against its parent snapshot |
| `cowsh pool <subcmd>` | Manage the pre-warmed worker pool (`start`, `stop`, `status`) |
| `cowsh mcp` | Start the stdio MCP server for AI coding agents |
| `cowsh doctor` | Verify Apple Silicon hypervisor, entitlements, kernel bundle, and pool |
| `cowsh update` | Update `cowsh` to the latest release |
| `cowsh uninstall` | Remove `cowsh` (add `--purge` to delete `~/.cowsh`) |

## Execution Flags

| Flag | Default | Description |
| --- | --- | --- |
| `-s, --snapshot <name>` | `default` | Target snapshot name |
| `-c, --command <cmd>` | interactive | Execute a non-interactive shell command |
| `--cold` | `false` | Bypass snapshot thaw and cold-boot the kernel |
| `--ram <MiB>` | `128` | Guest RAM in MiB (`64` to `16384`) |
| `--cpus <N>` | `1` | Guest vCPU count (`1` to `8`) |
| `--net` | `false` | Enable outbound user-space NAT networking |
| `-p, --port <host:guest>` | none | Forward a macOS localhost port to a guest port (repeatable) |
| `-v, --volume <host:guest[:ro]>` | none | Bind-mount a host directory over `virtio-fs` (repeatable) |
| `-w, --workdir <path>` | snapshot default | Set working directory inside the guest |
| `-e, --env <KEY=VAL>` | none | Set guest environment variable (repeatable) |
| `--persist` | `false` | Commit disk mutations back to the snapshot on clean exit |
| `--keep-disk` | `false` | Keep the APFS session disk clone after exit for `cowsh diff` |
| `--batch` | `false` | Stream newline-delimited commands over one pooled session |
| `--timeout <secs>` | none | Terminate guest execution after `<secs>` seconds |
| `--trace-startup` | `false` | Print microsecond-level startup phase timings to stderr |

## Environment Variables

| Variable | Description |
| --- | --- |
| `COWSH_HOME` | Override state directory (default: `~/.cowsh`) |
| `COWSH_NO_POOL=1` | Bypass the warm worker pool and perform a direct daemonless CoW thaw |
| `COWSH_POOL_WORKERS` | Number of standby workers maintained by `cowsh pool start` |
| `COWSH_KERNEL` | Path to a custom ARM64 Linux `Image` binary |
| `COWSH_INITRAMFS` | Path to a custom `initramfs` archive |
| `COWSH_VERSION` | Target release tag used by `scripts/install.sh` |

## Exit Codes

- `cowsh -c "<cmd>"` propagates the exact exit status (`0` to `255`) returned by the guest command.
- Signal-terminated guest commands return `128 + signal`.
- Host-side CLI validation or VMM setup failures exit with a non-zero status and diagnostic message on `stderr`.
