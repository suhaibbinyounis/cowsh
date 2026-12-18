---
title: Architecture & Internals
subtitle: Apple Silicon Hypervisor.framework VMM, IPA memory map, COWSHST7 snapshots, VirtIO-MMIO v2 devices, CWPL v4 framing, and the 5-crate Rust workspace.
keywords: [architecture, Hypervisor.framework, ARM64, IPA, GICv3, COWSHST7, CWPL v4, VirtIO-MMIO, vsock, blk, net, fs, Rust workspace]
related:
  - sdk | Rust SDK
  - worker-pool | Worker Pool & Benchmarks
  - storage-and-networking | Disks, Diffs & Networking
---

## Hypervisor.framework VMM

`cowsh` is a native ARM64 virtual machine monitor written in Rust directly on top of Apple's [Hypervisor.framework](https://developer.apple.com/documentation/hypervisor). It boots a standard uncompressed ARM64 Linux `6.12.11` `Image` with a deterministic Flattened Device Tree (FDT) generated at runtime by `cowsh-fdt`.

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
| `state.bin` | Binary `COWSHST7` state blob: all vCPU general, system, and SIMD registers, GICv3 distributor/redistributor state, PL011 UART state, and VirtIO-MMIO v2 device rings |
| `disk.ext4` | Optional sparse `ext4` rootfs or data disk cloned per session via APFS `fclonefileat(2)` |
| `manifest.json` | Snapshot metadata: RAM size, vCPU count, kernel/initramfs digests, VMM version, env vars, workdir, and disk mode |
| `cowfile.sha256` | Optional deterministic build hash written by `cowsh build` for instant no-op cache hits |

## VirtIO-MMIO v2 Devices

All guest I/O runs over VirtIO-MMIO v2 slots (`0x0A00_0000` to `0x0A00_4000`, SPI IRQs `48` to `52`):

- **`virtio-vsock` (Slot 0, IRQ 48):** Framed host-guest command execution, interactive PTY I/O, `SIGWINCH` terminal resize propagation, signal forwarding, GUI frame/input streaming, and exit code delivery.
- **`virtio-blk` (Slot 1, IRQ 49):** Sparse `ext4` disk backend with APFS Copy-on-Write clones per session.
- **`virtio-net` (Slot 2, IRQ 50):** Opt-in (`--net`) user-space TCP/UDP/DNS NAT and `-p` host-to-guest port forwarding.
- **`virtio-fs` (Slot 3, IRQ 51):** Live host directory mounts (`--mount host:guest[:ro]`) backed by an in-VMM FUSE v7.31 server with strict root confinement and thaw-time dynamic attachment.
- **`virtio-snd` (Slot 4, IRQ 52):** Opt-in (`--gui`) VirtIO 1.2 Sound PCM playback device backed by macOS `AudioToolbox` on a dedicated `cowsh-audio` worker thread (idle on non-GUI runs with zero host audio init).

Dual PL011 UARTs (`0x0900_0000` / `0x0901_0000`) handle early kernel boot logs and provide a control fallback path.

## Worker Pool Wire Protocol (`CWPL v4`)

When the optional worker pool is running, a lightweight coordinator listens on a Unix domain socket under `~/.cowsh/pools/<snapshot>.sock`. Standby workers pre-thaw the snapshot into private `MAP_PRIVATE` RAM, pause before running user code, and wait for a single `CWPL v4` request frame carrying the command payload, environment variables, timeout, and caller file descriptors passed via `SCM_RIGHTS`. Each worker executes once and exits so memory and disk state are never shared across invocations.

## Workspace Crates

`cowsh` is structured as a 5-crate Rust workspace, all published on crates.io (`0.10.0`):

| Crate | Purpose |
| --- | --- |
| `cowsh` | CLI binary (`cowsh`), interactive shell, `Cowfile` builder, `matrix`, `shim`, `ide`, `app`, and `mcp` server |
| `cowsh-sdk` | Embeddable Rust SDK (`Cowsh`, `PoolClient`, `Cowfile`, `MatrixConfig`, `shim`, `ide`, `gui`/`GuiHost`, `app`, `oci`, and `ext4` helpers) |
| `cowsh-vmm` | ARM64 microVM engine, snapshot freeze/thaw (`COWSHST7`), VirtIO devices, user-space NAT, pure-Rust `ext4` |
| `cowsh-hv` | Safe Rust bindings to Apple Silicon `Hypervisor.framework` |
| `cowsh-fdt` | Deterministic ARM64 Flattened Device Tree (FDT) builder |

### Embed `cowsh-sdk` in Rust

For full API examples covering `Cowsh::exec`, `2.3 ms` `PoolClient` dispatch, `FreezeConfig` warm branching, `Cowfile` hashing, `MatrixConfig`, and pure-Rust `ext4` diffs, see the [Rust SDK Guide](./sdk.md).

```rust
use cowsh_sdk::{Cowsh, ExecOptions};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;
    let out = sdk.exec("default", "uname -a", &ExecOptions::new())?;
    println!("exit={} stdout={}", out.exit_code, String::from_utf8_lossy(&out.stdout));
    Ok(())
}
```
