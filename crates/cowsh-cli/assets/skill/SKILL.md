---
name: cowsh
description: Run isolated ARM64 Linux commands, multi-distro test matrices, reproducible Cowfile builds, and stateful Copy-on-Write microVM sessions on Apple Silicon macOS using cowsh (CLI or MCP). Use when executing untrusted code, testing across Linux distros (Alpine, Ubuntu, Debian, Fedora, Kali, Void, Rocky, Alma, openSUSE, CentOS, Amazon, Oracle), mounting macOS directories into Linux, installing Linux GUI apps, or running sandboxed commands with domain/IP network allowlists.
---

# cowsh — Copy-on-Write ARM64 Linux MicroVMs on macOS

`cowsh` runs real, hardware-virtualized ARM64 Linux microVMs on Apple Silicon macOS (`Hypervisor.framework`) with millisecond snapshot thaw (`1.5–7 ms`), APFS Copy-on-Write disk clones, zero Docker daemon, and zero root privileges.

## When to Use `cowsh`

- **Untrusted or risky code execution:** Run scripts, builds, or third-party tools in a disposable Linux VM with no network by default (`cowsh -c "<cmd>"`).
- **Multi-distro verification:** Test a repo or script concurrently across Alpine, Debian, Ubuntu, Fedora, etc. (`cowsh matrix -d ...`).
- **Stateful multi-step Linux work:** Start a Copy-on-Write session (`cowsh_session_start` over MCP, or `cowsh -d ubuntu --persist`), inspect exact filesystem diffs, and discard or commit cleanly.
- **Controlled network access:** Enable outbound NAT only when needed (`--net`) or restrict egress to specific domains/CIDRs (`--net-allow pypi.org,github.com`).
- **Zero-copy host folder access:** Live-mount a macOS project directory inside Linux (`--mount "$PWD:/work"` or `--mount "$PWD:/work:ro"`).
- **Linux GUI apps on macOS:** Install and troubleshoot native-window Linux apps (`cowsh apt|apk|dnf|flatpak install`, `cowsh app doctor|repair|logs`).

## Choosing MCP vs. CLI

If the **`cowsh` MCP server** is connected, prefer its structured tools:
1. **`cowsh_exec`** — One-shot ephemeral command in any snapshot (`command`, optional `snapshot`, `mount`, `workdir`, `env`, `stdin`, `net`, `net_allow`, `timeout_secs`).
2. **`cowsh_session_start` → `cowsh_session_exec` → `cowsh_session_diff` → `cowsh_session_close`** — Multi-step stateful work on a disk-backed snapshot (e.g. `ubuntu`, `alpine`, `debian`). `cowsh_session_start` accepts optional `mount`, `net`, and `net_allow` defaults inherited by `cowsh_session_exec`; call `cowsh_session_diff` with `patch: true` for unified diffs; pass `commit: false` on close to discard or `commit: true` to atomically mutate and save changes back into the base snapshot (unless disabled via `COWSH_MCP_ALLOW_COMMIT=0`).
3. **`cowsh_matrix`** — Run one command in parallel across multiple distros/snapshots (`targets`, `command`, optional `copy` as `HOST:GUEST`, `excludes`, `jobs`, `fail_fast`, `net`, `timeout_secs`, `workdir`, `env`).
4. **`cowsh_list_snapshots` / `cowsh_pool_status`** — Discover available snapshots and warm worker pool status.

If using the **CLI directly** (or when MCP is not attached), use the commands below.

## Core CLI Patterns

```bash
# Ephemeral one-shot command (no network, clean VM every time)
cowsh -c "uname -a"

# Run against a Linux distro snapshot (--auto-create pulls & freezes missing built-in presets on first run)
cowsh -d ubuntu --auto-create -c "python3 --version"

# Live-mount current macOS folder into Linux (read-write or read-only :ro)
cowsh -d ubuntu --mount "$PWD:/work:ro" -c "cd /work && ls -la"

# Controlled network egress (only allow specific domains or IPs)
cowsh -d alpine --net-allow pypi.org,files.pythonhosted.org -c "pip install --dry-run httpx"

# Run tests across multiple distros in parallel (JSON output for scripts/agents)
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work --json -- "sh ./test.sh"

# Build a reproducible snapshot from a Cowfile or Dockerfile
cowsh build . --tag my-dev-env

# Inspect environment, snapshots, & skill status
cowsh doctor
cowsh snapshot ls
cowsh pool status --json
cowsh skill list --all --json
```

## Linux GUI App Troubleshooting

```bash
cowsh app doctor <slug>            # Check binary, ldd libs, Xwayland, D-Bus, Mesa GL, log hints
cowsh app repair <slug>            # Install missing GUI runtime deps (or --all)
cowsh app logs <slug> -n 80        # Read ~/.cowsh/apps/<slug>/launch.log
cowsh app launch <slug> --x11 -v   # Force Xwayland fallback with verbose diagnostics
```

## Safety & Quoting Rules

- Always pass non-interactive commands via `-c "<cmd>"` (without `-c`, `cowsh` opens an interactive shell).
- Keep `--net` off unless network access is required; prefer `--net-allow <domains>` over unrestricted `--net` on single commands and sessions (`cowsh matrix` supports `--net` only).
- Prefer `:ro` on `--mount` when inspecting or testing host repositories without modifying host files (`mount` format is `HOST_DIR:GUEST_PATH[:ro|rw]`; paths must not contain `:`). Note that macOS GUI app launchers mount `$HOME` read-write by default unless `--no-home` is passed (customize the guest path with `--guest-home PATH`).
- On `cowsh matrix`, pass targets via `-d`/`--distro` or `-s`/`--snapshot` and use `--copy HOST_PATH:GUEST_PATH` (not bare `--copy .`; paths must not contain `:`). Pass `--auto-create` on `cowsh` or `cowsh matrix` to pull and freeze missing built-in distro presets on first run.
- When using `cowsh_session_*` over MCP, `net_allow: null` only clears the allowlist when the session started without a non-empty `net_allow`; session `net_allow` rules and `:ro` host mounts cannot be widened or cleared by `cowsh_session_exec`.
- Passing `commit: true` to `cowsh_session_close` mutates the base snapshot atomically in place (unless disabled with `COWSH_MCP_ALLOW_COMMIT=0`); MCP mounts and `copy` can be restricted via `COWSH_MCP_ALLOW_MOUNTS=0` and `COWSH_MCP_ALLOWED_ROOTS`.
- The built-in `default` snapshot is minimal BusyBox (`sh`, `wget` without HTTPS TLS cert validation; no `bash`/`curl`/`python3`, and no `base.ext4` disk). For HTTPS, Python/Bash, package managers, or stateful `cowsh_session_*` sessions (`disk_mib != null` in `cowsh_list_snapshots`), use a distro snapshot (`cowsh -d alpine --auto-create` or `cowsh distro create alpine` / `ubuntu` / `debian`).
- Never pass secrets directly in `--persist` snapshots unless intended to be saved to disk.

For the full command and MCP schema reference, see `references/cli-and-mcp.md` (or run `cowsh skill print --ref`).
