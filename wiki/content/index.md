---
title: cowsh
subtitle: Millisecond Copy-on-Write ARM64 Linux microVMs on Apple Silicon with APFS-cloned disks, Cowfile builds, parallel matrix runs, and native MCP.
keywords: [cowsh, Apple Silicon, Hypervisor.framework, ARM64, Linux, microVM, Copy-on-Write, Cowfile, matrix, MCP]
---

{{stats-hero}}

## What cowsh Does

`cowsh` boots real ARM64 Linux (`6.12.11`) microVMs directly on Apple Silicon via `Hypervisor.framework`, freezes them into sparse memory snapshots, and restores isolated shells in milliseconds.

- **Hardware isolation in milliseconds:** Every shell runs inside its own ARM64 Linux VM with `MAP_PRIVATE` Copy-on-Write memory and an APFS-cloned disk. Exit discards all mutations automatically.
- **Real Linux distros and Cowfiles:** Pull Alpine, Debian, Ubuntu, Fedora, Arch, or any ARM64 OCI image. Build cached snapshots from a `Cowfile` or `Dockerfile` with `cowsh build`.
- **Parallel cross-distro testing:** Run a single test suite across multiple Linux distros concurrently with `cowsh matrix`, with isolated project copies and machine-readable JSON output.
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

# 4. Run your test suite across Alpine, Debian, and Ubuntu in parallel
cowsh matrix -t alpine,debian,ubuntu --copy . -- "pytest -q"
```

## Execution Lifecycle

{{diagram:lifecycle}}

## Documentation Map

{{category-portal}}
