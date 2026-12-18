---
title: cowsh
subtitle: Millisecond Copy-on-Write ARM64 Linux microVMs on Apple Silicon with APFS-cloned disks, Cowfile builds, parallel matrix runs, Rust SDK, and native MCP.
keywords: [cowsh, Apple Silicon, Hypervisor.framework, ARM64, Linux, microVM, Copy-on-Write, Cowfile, matrix, MCP, cowsh-sdk, Rust]
---

{{stats-hero}}

## What cowsh Does

`cowsh` boots real ARM64 Linux (`6.12.11`) microVMs directly on Apple Silicon via `Hypervisor.framework`, freezes them into sparse memory snapshots, and restores isolated shells in milliseconds.

- **Hardware isolation in milliseconds:** Every shell runs inside its own ARM64 Linux VM with `MAP_PRIVATE` Copy-on-Write memory and an APFS-cloned disk. Exit discards all mutations automatically.
- **Real Linux distros and Cowfiles:** Pull Alpine, Ubuntu, Debian, Fedora, Rocky, openSUSE, or any ARM64 OCI image. Build SHA-256 cached snapshots from a `Cowfile` or `Dockerfile` with `cowsh build`.
- **Live macOS integration (`--mount`, `shim`, `ide`, `--gui`, `app`):** Live-mount host folders over `virtio-fs`, expose Linux tools on your macOS `PATH` via `cowsh shim`, open VS Code/Cursor/Zed via `cowsh ide`, render Linux GUI apps in native macOS windows with Retina 2x HiDPI, fullscreen, and zero-setup `virtio-snd` audio via `--gui` (no XQuartz), and generate Spotlight `.app` launchers via `cowsh app`.
- **Parallel cross-distro testing:** Run a single test suite across multiple Linux distros concurrently with `cowsh matrix`, with isolated project copies and machine-readable JSON output.
- **Embeddable Rust SDK & MCP:** Embed `cowsh-sdk` directly in Rust (`2.3 ms` pooled execution) or run `cowsh mcp` to give AI coding agents hardware-isolated Linux sandboxes.
- **Zero-daemon default, optional warm pool:** Works standalone with zero background services (`12.8 ms` thaw), or attach the built-in `CWPL v4` worker pool for `6.7 ms` CLI execution (`2.3 ms` direct).

## Core Capabilities

{{feature-grid}}

## Quick Taste

```bash
# 1. Install
cargo install cowsh

# 2. Launch an interactive ARM64 Linux shell (downloads base kernel on first run)
cowsh

# 3. Pull a distro and run a command inside an isolated snapshot
cowsh distro create alpine
cowsh -s alpine -c "apk --version && uname -a"

# 4. Live-mount your project folder or expose a Linux tool on your macOS PATH
cowsh --mount .:/work -c "ls -la /work"
cowsh shim add gcc -d debian && eval "$(cowsh shim path)"

# 5. Install Linux GUI apps directly into macOS /Applications (persistent or --ephemeral)
cowsh apt install firefox
cowsh apk install firefox --ephemeral
cowsh flatpak install org.gimp.GIMP

# 6. Run your test suite across Alpine, Debian, and Ubuntu in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "pytest -q"
```

## Execution Lifecycle

{{diagram:lifecycle}}

## Documentation Map

{{category-portal}}

## Frequently Asked Questions

### How is cowsh different from Docker Desktop on macOS?

Docker Desktop runs a single long-lived Linux VM and shares its kernel across containers using namespaces. `cowsh` runs a dedicated, hardware-isolated ARM64 Linux microVM per invocation directly on Apple's `Hypervisor.framework` with zero background daemon required, restoring from sparse Copy-on-Write memory snapshots in `12.8 ms` (`6.7 ms` pooled, `2.3 ms` via `cowsh-sdk`).

### Does cowsh require root privileges or a background daemon?

No. `cowsh` runs completely unprivileged on macOS 15+ Apple Silicon using the standard `com.apple.security.hypervisor` ad-hoc entitlement, APFS `fclonefileat(2)` clones, pure-Rust `ext4` images, and a user-space NAT stack. The `CWPL v4` worker pool is strictly opt-in.

### Can cowsh build existing Dockerfiles?

Yes. `cowsh build` supports both `Cowfile` and standard `Dockerfile` syntax (`FROM`, `ARG`, `RUN`, `COPY`, `WORKDIR`, `ENV`, `CMD`, `ENTRYPOINT`, `LABEL`, plus accepted Dockerfile no-ops like `EXPOSE` and `USER`) and compiles them into SHA-256 cached microVM snapshots.

### Can I embed cowsh inside a Rust application or AI agent?

Yes. Add `cowsh-sdk = "0.10"` in Rust for programmatic snapshot execution, `2.3 ms` `PoolClient` dispatch, warm branching, `Cowfile` hashing, parallel `MatrixConfig` runs, and pure-Rust `ext4` diffs (see [Rust SDK](./sdk.md)). For AI agents like Claude Desktop or Cursor, run `cowsh mcp` for a ready-to-use JSON-RPC 2.0 MCP server (see [Matrix & MCP](./matrix-and-mcp.md)).
