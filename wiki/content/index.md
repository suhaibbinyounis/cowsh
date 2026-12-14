---
title: cowsh
subtitle: Snapshot-restored Copy-on-Write ARM64 Linux microVM execution engine for Apple Silicon
infobox_title: Project Overview
applies_to: cowsh v0.2.0 (Milestone 002)
platform: macOS 15.0+ · Apple Silicon (M1–M4+)
crates: cowsh-hv, cowsh-fdt, cowsh-vmm, cowsh-cli, cowsh-init
protocol: COWSHST6 · virtio-vsock · virtio-blk · CWPL v4
keywords: [cowsh, microvm, hypervisor, apple silicon, copy-on-write, snapshot, vsock, clonefile, ext4, worker pool]
related:
  - installation | Installation & Setup
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - benchmarks-and-ci | Benchmarks & CI Boundaries
---

`cowsh` is a lightweight ARM64 Linux Virtual Machine Monitor (VMM) and Unix shell CLI built directly on macOS `Hypervisor.framework`. Instead of keeping an always-on background Linux VM running or paying a full kernel boot cost on every invocation, `cowsh` boots ARM64 Linux once during `cowsh freeze`, snapshots guest machine state to disk, and launches subsequent commands by restoring an independent Copy-on-Write (`mmap(..., MAP_PRIVATE)` + APFS `fclonefileat(2)`) microVM in milliseconds.

On **Apple M4** (`cowsh v0.2.0`, Linux `6.12.11`, `n=100` serial baseline), a frozen snapshot restores and executes `true` in **7.6 ms** median daemonless CoW thaw, **4.1 ms** median pooled CLI, or **1.4 ms** median pooled direct socket (`81/100` pool hits), compared against **55.8 ms** cold boot.

> [!NOTE]
> **Product boundary:** `cowsh` is a focused Linux machine-state restoration engine with a Unix shell interface. Treat it as a disposable local execution environment, **not** a hardened security sandbox for hostile multi-tenant workloads.

## Documentation portal

{{category-portal}}

## Core principle: why stop booting Linux?

Every existing workflow for running Linux tools on macOS trades off either background isolation or invocation speed:

1. **Always-on pet VMs** (Docker Desktop, OrbStack, Lima, Colima) execute commands rapidly because one VM stays booted in the background, but consume resident memory continuously and share one long-lived Linux kernel across workloads.
2. **Cold-boot microVMs** (Apple `container`, `vfkit`, `libkrun`) give each run a fresh kernel boundary, but repeat Linux decompression, device discovery, and initramfs startup on every invocation.
3. **`cowsh` (`v0.2.0`)** captures the entire quiescent VM state—sparse `base.mem`, `COWSHST6` registers/GICv3/VirtIO state, `manifest.json`, and optional `base.ext4`—once at `cowsh freeze`, then restores each command in a private disposable VM whose dirty RAM pages and unlinked APFS disk clones disappear on exit.

{{diagram:lifecycle}}

> [!TIP]
> For back-to-back or agent-driven workloads, optional [`cowsh pool`](worker-pool.md) pre-spawns single-use workers with Hypervisor setup and GICv3 state already restored, keeping one fresh VM per command while driving dispatch down to **1.4 ms** over `CWPL` v4.

## Comparison with existing macOS Linux runtimes

### Execution model and capabilities

| Tool | Primary abstraction | Startup mechanism | Guest kernel & state sharing | Storage, I/O streams, networking | Host hypervisor layer | Code signing / entitlements |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Docker Desktop** | Container platform in managed VM | Persistent background Linux VM + containerd/dockerd | Shared kernel and accumulated VM state across containers | OCI images, bind mounts, port forwarding | `Virtualization.framework` | Signed commercial app bundle |
| **OrbStack** | Lightweight managed Linux VM + containers | Persistent custom daemon + Linux VM | Shared kernel across containers/machines | Tight macOS filesystem & network integration | Custom `Virtualization.framework` VM | Signed commercial app bundle |
| **Lima / Colima** | General-purpose Linux VMs + Docker/containerd | Long-lived VM (`ssh` / socket control) | Shared kernel per configured VM instance | Persistent qcow2/raw disks, virtiofs/9p, networking | QEMU / `Virtualization.framework` | Varies by backend |
| **Apple `container` / `vfkit`** | Per-container / embedded microVMs | Cold Linux kernel boot per microVM | Fresh kernel per invocation; clean exit | OCI/disk attachments and host framework I/O | `Virtualization.framework` | Apple entitlements where required |
| **`libkrun`** | Embeddable microVM C/Rust library | Cold Linux boot inside host tool process | Fresh kernel per invocation | VirtIO block, filesystem, networking (`tsi`) | `Hypervisor.framework` | `com.apple.security.hypervisor` |
| **`cowsh` (`v0.2.0`)** | Snapshot-restored Linux microVM shell | CoW RAM (`MAP_PRIVATE`) + APFS `clonefile(2)` restore from freeze | Fresh single-use VM restored per command; dirty pages vanish on exit | `virtio-vsock` separated stdio/signals + `virtio-blk` sparse `ext4` + rootfs chroot; **no `virtio-net` yet** | Raw `Hypervisor.framework` | Ad-hoc `com.apple.security.hypervisor` only (no paid Apple Developer account needed) |

### Daemonless vs. optional pool mode

| Mode | Trigger | Background processes | Per-command isolation guarantee | Dispatch profile (`M4`, `v0.2.0`) |
| :--- | :--- | :--- | :--- | :--- |
| **Daemonless default** | `cowsh -c "..."` (without active pool) or `COWSH_NO_POOL=1` | None — process exits when guest powers off | Fresh `Hypervisor.framework` VM, `MAP_PRIVATE` RAM, unlinked APFS clone | **7.6 ms** median CLI wall clock |
| **Pre-warmed pool** | Active `cowsh pool start` or `cowsh pool exec` | Coordinator + target count (`4` default) of single-use standby workers (~2.94 MiB phys at pool size 1 / ~11.74 MiB for 4 workers on M4 baseline) | Still strictly **one shot per VM** — worker handles one command, sends `RESP_EXIT`, and exits | **4.1 ms** CLI median / **1.4 ms** direct `CWPL` v4 socket |
| **Cold boot** | `cowsh --cold -c "..."` | None | Boots kernel, initramfs, and `/init` from scratch; allows direct `--disk PATH` persistence | **55.8 ms** median CLI wall clock |

## Shipped capabilities vs. planned milestones

* **Milestone 001 (Shipped):** Raw `Hypervisor.framework` ARM64 vCPU/GICv3 VMM, ad-hoc signing, FDT builder, dual PL011 UART console/control channel, transactional snapshots, and CoW `MAP_PRIVATE` thaw.
* **Milestone 002 (Current — `v0.2.0`):** `RNDADDENTROPY` CSPRNG reseeding + `CLOCK_REALTIME` injection on every thaw; `virtio-vsock` binary-clean `stdin`, separated `stdout`/`stderr`, signal forwarding (`SIGINT`/`SIGTERM`/`SIGHUP`/`SIGQUIT`), and `SIGWINCH`; pure-Rust sparse `ext4` creator (`cowsh disk create`, `--disk-size`), APFS `fclonefileat(2)` CoW disks on `virtio-blk`, `--keep-disk` clone preservation, and automatic `/mnt` vs `chroot` rootfs detection; `COWSHST6` snapshot format + `CWPL` v4 pools + published `base-0.2.0` Linux `6.12.11` guest bundle.
* **Milestone 003 (Planned — not yet shipped):** Freezing an arbitrary mid-session runtime (`cowsh freeze --from-running`), `cowsh diff` and filesystem commit helpers for `--keep-disk` clones, multi-vCPU guests, and `virtio-net` networking.

## Quick try-it sequence

```bash
# 1. Install latest v0.2.0 binary cleanly into /usr/local/bin and verify host HV support
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh

# 2. First command automatically downloads base-0.2.0 kernel+initrd, verifies SHA-256, and freezes `default`
cowsh -c "uname -a"

# 3. Run an interactive Linux shell, attach a scratch ext4 disk, or start a worker pool
cowsh freeze workspace --disk-size 128
cowsh -s workspace -c "echo isolated > /workspace/out && ls -lh /workspace"
cowsh pool start && cowsh -c "id" && cowsh pool stop
```

## See also

* [Installation & Setup](installation.md) — verifier details, M1 fallback bundles, and building Linux `6.12.11` + `cowsh-init` from source.
* [Architecture & VM Lifecycle](architecture.md) — guest physical memory map, GICv3 lifecycle, and virtual timer drift adjustment.
* [VirtIO Devices & Host-Guest Protocols](virtio-and-protocols.md) — `virtio-vsock` frame format, PL011 fallback, and `CWPL` v4 socket specification.
