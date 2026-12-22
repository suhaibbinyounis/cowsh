---
title: Architecture & Stack
subtitle: Full transparency into what cowsh builds from scratch in Rust vs. what it builds on, including the Apple Silicon Hypervisor.framework VMM, IPA memory map, COWSHST7 snapshots, VirtIO-MMIO v2 devices, and Wayland GUI pipeline.
keywords: [architecture, stack, transparency, Hypervisor.framework, ARM64, IPA, GICv3, COWSHST7, CWPL v4, VirtIO-MMIO, vsock, blk, net, fs, snd, Wayland, Rust workspace]
related:
  - linux-apps | Linux Apps & Native GUI
  - sdk | Rust SDK
  - worker-pool | Worker Pool & Benchmarks
---

## Technology Stack: Built from Scratch vs. Built On

`cowsh` is intentionally minimal and transparent: there is no hidden QEMU, no Docker engine, no VirtualBox, no XQuartz, and no PulseAudio daemon underneath.

### What We Built from Scratch (Pure Rust)

| Component | Crate / Binary | What It Does |
| --- | --- | --- |
| **Apple Silicon Hypervisor Bindings** | `cowsh-hv` | Safe Rust bindings directly over Apple's `Hypervisor.framework` (`hv_vm_*`, `hv_vcpu_*`, `hv_gic_*`). |
| **ARM64 Device Tree Compiler** | `cowsh-fdt` | Deterministic Flattened Device Tree (FDT) generator for guest RAM, SMP CPUs, GICv3, PL011 UARTs, and VirtIO-MMIO slots. |
| **ARM64 VMM & `COWSHST7` Snapshots** | `cowsh-vmm` | Full virtual machine monitor, sparse `MAP_PRIVATE` memory freeze/thaw, GICv3 state save/restore, vTimer rebasing, and guest CSPRNG reseeding. |
| **VirtIO-MMIO v2 Device Suite** | `cowsh-vmm` | Five custom VirtIO devices: `virtio-vsock`, `virtio-blk`, `virtio-net`, `virtio-fs` (FUSE v7.31 with root confinement), and `virtio-snd` (VirtIO 1.2 Sound). |
| **Pure-Rust `ext4` Engine** | `cowsh-vmm` | Create, import, resize, extract, and diff `ext4` filesystem images without `mke2fs`, loopback mounts, or root. |
| **User-Space NAT & Egress Firewall** | `cowsh-vmm` | Unprivileged TCP/UDP/DNS NAT stack with `-p` port forwarding and `--net-allow` DNS-snooping domain/IP/CIDR egress allowlists. |
| **Guest PID 1 & Wayland Compositor** | `guest/cowsh-init` | Static musl ARM64 Linux init binary handling PTY/signal/resize I/O, automatic `Xwayland` fallback, and a built-in Wayland server (`wl_compositor`, `xdg_wm_base`, `wp_viewporter`, `wl_subcompositor`, `zxdg_decoration_manager_v1`) that streams 60 Hz dirty-strip frames over `virtio-vsock`. |
| **macOS GUI Host & App Bundler** | `cowsh-sdk` | Native AppKit/CoreGraphics `NSWindow` renderer (`GuiHost`), Retina 2x HiDPI + fullscreen sync, `AudioToolbox` `AudioQueue` playback, `.desktop` scanner, and `.icns` `/Applications` `.app` generator. |
| **CLI, Worker Pool, OCI, Matrix & MCP** | `cowsh`, `cowsh-sdk` | `CWPL v4` pre-warmed worker pool, OCI registry puller + SHA-256 layer cache, multi-stage `Cowfile`/`Dockerfile` builder, parallel `matrix` runner, `shim`, `ide`, and JSON-RPC 2.0 `mcp` server. |

### What We Build On (Platform & Open-Source Foundations)

| Layer | Technology | Role |
| --- | --- | --- |
| **Hardware Virtualization** | Apple `Hypervisor.framework` (macOS 15+ Apple Silicon) | Executes real ARM64 Linux kernel and userspace instructions natively on M-series CPUs. |
| **Copy-on-Write Storage** | Apple APFS `fclonefileat(2)` & `mmap(MAP_PRIVATE)` | Instant zero-copy disk clones and page-level CoW guest RAM. |
| **Native Windowing & Audio** | macOS AppKit, CoreGraphics & `AudioToolbox` | Presents Linux windows as native `NSWindow` surfaces and plays `virtio-snd` PCM audio through macOS speakers. |
| **Guest OS Kernel & Base** | Upstream ARM64 Linux `6.12.11` (`Image`) + musl/BusyBox initramfs | Real Linux kernel with `CONFIG_SND_VIRTIO=y` and VirtIO-MMIO drivers. |
| **Distros & Packages** | Standard ARM64 OCI images (Alpine, Debian, Ubuntu, Fedora, Rocky, openSUSE) | Unmodified distribution rootfs images and native `apt`, `apk`, `dnf`, and `flatpak` package managers. |
| **Workspace Dependencies** | Rust 2024 + minimal crates (`libc`, `serde`, `serde_json`) | Zero heavy third-party VMM, container, or cross-platform GUI frameworks. |

## Hypervisor.framework VMM

`cowsh` boots an uncompressed ARM64 Linux `6.12.11` `Image` with a deterministic Flattened Device Tree (FDT) generated at runtime by `cowsh-fdt`.

- **SMP support:** `1` to `8` vCPUs with GICv3 interrupt controller (`GICD` + per-vCPU `GICR`).
- **Timekeeping:** Guest virtual timers (`CNTV_CTL_EL0` / `CNTV_CVAL_EL0`) are rebased cleanly across snapshot freeze and thaw so monotonic clocks never jump backwards or stall.
- **Entropy:** Guest CSPRNG is reseeded on every thaw so cloned VMs never share random number streams, UUIDs, or TLS nonces.
- **Process boundary:** Apple's `Hypervisor.framework` permits one VM per OS process. Concurrent workloads (`cowsh pool` and `cowsh matrix`) achieve parallelism cleanly across isolated OS processes.

## Guest IPA Memory Map

{{diagram:memory-map}}

## Snapshots and COWSHST7

Snapshots live under `~/.cowsh/snapshots/<name>/` and are published atomically via directory swap so concurrent readers never observe partial state.

| File | Role |
| --- | --- |
| `base.mem` | Sparse guest RAM file mapped with `MAP_PRIVATE` on thaw (zero-copy host page sharing until written) |
| `base.state` | Binary `COWSHST7` state blob: all vCPU general, system, and SIMD registers, GICv3 distributor/redistributor state, PL011 UART state, and VirtIO-MMIO v2 device rings |
| `base.ext4` | Optional sparse `ext4` rootfs or data disk cloned per session via APFS `fclonefileat(2)` |
| `manifest.json` | Snapshot metadata: RAM size, vCPU count, kernel/initramfs digests, VMM version, env vars, workdir, and disk mode |
| `cowfile.sha256` | Optional deterministic build hash written by `cowsh build` for instant no-op cache hits |

## VirtIO-MMIO v2 Devices

All guest I/O runs over five VirtIO-MMIO v2 slots (`0x0A00_0000` to `0x0A01_3FFF`, 5 × 16 KiB, SPI IRQs `48` to `52`):

- **`virtio-vsock` (Slot 0, IRQ 48):** Framed host-guest command execution, interactive PTY I/O, `SIGWINCH` terminal resize propagation, signal forwarding, GUI frame/input streaming, and exit code delivery.
- **`virtio-blk` (Slot 1, IRQ 49):** Sparse `ext4` disk backend with APFS Copy-on-Write clones per session.
- **`virtio-net` (Slot 2, IRQ 50):** Opt-in (`--net`) user-space TCP/UDP/DNS NAT, `--net-allow` egress allowlists, and `-p` host-to-guest port forwarding.
- **`virtio-fs` (Slot 3, IRQ 51):** Live host directory mounts (`--mount host:guest[:ro]`) backed by an in-VMM FUSE v7.31 server with strict root confinement, guest root `uid`/`gid` mapping, and thaw-time dynamic attachment.
- **`virtio-snd` (Slot 4, IRQ 52):** Opt-in (`--gui`) VirtIO 1.2 Sound PCM playback device backed by macOS `AudioToolbox` on a dedicated `cowsh-audio` worker thread (idle on non-GUI runs with zero host audio init).

Dual PL011 UARTs (`0x0900_0000` / `0x0901_0000`) handle early kernel boot logs and provide a control fallback path.

## GUI & Audio Pipeline (`--gui`)

When `--gui` is active, `guest/cowsh-init` runs an embedded Wayland compositor at `/run/cowsh/wayland-0` (plus `Xwayland :0 -rootless` if installed in the guest), composites HiDPI subsurfaces at the host's native `backingScaleFactor`, and streams dirty-strip frames over `virtio-vsock` to `cowsh-sdk`'s AppKit/CoreGraphics `NSWindow` host while `virtio-snd` bridges guest PCM audio to macOS `AudioToolbox`. For the full walkthrough, see [Linux Apps & Native GUI](./linux-apps.md).

## Worker Pool Wire Protocol (`CWPL v4`)

When the optional worker pool is running, a lightweight coordinator listens on a Unix domain socket under `~/.cowsh/run/pool-<snapshot>.sock`. Standby workers pre-thaw the snapshot into private `MAP_PRIVATE` RAM, pause before running user code, and wait for a single `CWPL v4` request frame carrying the command payload, environment variables, timeout, and caller file descriptors passed via `SCM_RIGHTS`. Each worker executes once and exits so memory and disk state are never shared across invocations.

## Workspace Crates

`cowsh` is structured as a 5-crate Rust workspace, all published on crates.io (`0.10.3`):

| Crate | Purpose |
| --- | --- |
| `cowsh` | CLI binary (`cowsh`), interactive shell, `Cowfile` builder, `matrix`, `shim`, `ide`, `apt/apk/dnf/flatpak`, `app`, and `mcp` server |
| `cowsh-sdk` | Embeddable Rust SDK (`Cowsh`, `PoolClient`, `Cowfile`, `MatrixConfig`, `shim`, `ide`, `gui`/`GuiHost`, `app`, `oci`, and `ext4` helpers) |
| `cowsh-vmm` | ARM64 microVM engine, snapshot freeze/thaw (`COWSHST7`), VirtIO devices, user-space NAT, pure-Rust `ext4` |
| `cowsh-hv` | Safe Rust bindings to Apple Silicon `Hypervisor.framework` |
| `cowsh-fdt` | Deterministic ARM64 Flattened Device Tree (FDT) builder |

### Embed `cowsh-sdk` in Rust

For full API examples covering `Cowsh::exec`, `1.5 ms` `PoolClient` dispatch, `FreezeConfig` warm branching, `Cowfile` hashing, `MatrixConfig`, and pure-Rust `ext4` diffs, see the [Rust SDK Guide](./sdk.md).

```rust
use cowsh_sdk::{Cowsh, ExecOptions};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;
    let out = sdk.exec("default", "uname -a", &ExecOptions::new())?;
    println!("exit={} stdout={}", out.exit_code, String::from_utf8_lossy(&out.stdout));
    Ok(())
}
```
