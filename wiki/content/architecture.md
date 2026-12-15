---
title: Architecture & SDK
subtitle: Apple Silicon Hypervisor.framework VMM, IPA memory map, COWSHST7 snapshots, VirtIO-MMIO v2 devices, and the embeddable cowsh-sdk Rust crate.
keywords: [architecture, Hypervisor.framework, ARM64, IPA, GICv3, COWSHST7, VirtIO, vsock, blk, net, fs, cowsh-sdk, Rust]
related:
  - worker-pool | Worker Pool & Benchmarks
  - storage-and-networking | Disks, Diffs & Networking
---

## Hypervisor.framework VMM

`cowsh` is a native ARM64 virtual machine monitor written in Rust directly on top of Apple's [Hypervisor.framework](https://developer.apple.com/documentation/hypervisor). It boots a standard uncompressed ARM64 Linux `6.12.11` `Image` with a flat Flattened Device Tree (FDT) generated at runtime by `cowsh-fdt`.

- **SMP support:** `1` to `8` vCPUs with GICv3 interrupt controller (`GICD` + per-vCPU `GICR`).
- **Timekeeping:** Guest virtual timers (`CNTV_CTL_EL0` / `CNTV_CVAL_EL0`) are rebased cleanly across snapshot freeze and thaw so monotonic clocks never jump backwards or stall.
- **Entropy:** Guest CSPRNG is reseeded on every thaw so cloned VMs never share random number streams or TLS nonces.

## Guest IPA Memory Map

{{diagram:memory-map}}

## Snapshots and COWSHST7

Snapshots live under `~/.cowsh/snapshots/<name>/` and are published atomically via directory swap so concurrent readers never observe partial state.

| File | Role |
| --- | --- |
| `base.mem` | Sparse guest RAM file mapped with `MAP_PRIVATE` on thaw (zero-copy until written) |
| `state.bin` | Binary `COWSHST7` state blob: all vCPU general/system/SIMD registers, GICv3 distributor/redistributor state, PL011 state, and VirtIO-MMIO v2 device rings |
| `disk.ext4` | Optional sparse `ext4` rootfs or data disk cloned per session via APFS `fclonefileat(2)` |
| `manifest.json` | Snapshot metadata: RAM size, vCPU count, kernel/initramfs digests, env vars, workdir, and disk mode |

## VirtIO-MMIO v2 Devices

All guest I/O runs over VirtIO-MMIO v2 slots (`0x0A00_0000` to `0x0A00_3000`, SPI IRQs `48` to `51`):

- **`virtio-vsock` (Slot 0, IRQ 48):** Framed host-guest command execution, interactive PTY I/O, `SIGWINCH` terminal resize propagation, signal forwarding, and exit code delivery.
- **`virtio-blk` (Slot 1, IRQ 49):** Sparse `ext4` disk backend with APFS Copy-on-Write clones per session.
- **`virtio-net` (Slot 2, IRQ 50):** Opt-in (`--net`) user-space TCP/UDP/DNS NAT and `-p` host-to-guest port forwarding.
- **`virtio-fs` (Slot 3, IRQ 51):** Host directory bind mounts (`-v host:guest[:ro]`).

Dual PL011 UARTs (`0x0900_0000` / `0x0901_0000`) handle early kernel boot logs and provide a control fallback path.

## Rust SDK and Workspace

`cowsh` is structured as a 5-crate Rust workspace, all published on crates.io:

| Crate | Purpose |
| --- | --- |
| `cowsh` | CLI binary (`cowsh`), interactive shell, `Cowfile` builder, `matrix` runner, and `mcp` server |
| `cowsh-sdk` | High-level embeddable Rust SDK (`Sandbox`, `PoolClient`, `Cowfile`, `MatrixRunner`) |
| `cowsh-vmm` | ARM64 microVM engine, snapshot freeze/thaw (`COWSHST7`), VirtIO devices, user-space NAT, pure-Rust `ext4` |
| `cowsh-hv` | Safe Rust bindings to Apple Silicon `Hypervisor.framework` |
| `cowsh-fdt` | Deterministic ARM64 Flattened Device Tree (FDT) builder |

### Embed `cowsh-sdk` in Rust

```toml
[dependencies]
cowsh-sdk = "0.5"
```

```rust
use cowsh_sdk::{ExecRequest, PoolClient};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = PoolClient::connect_default()?;
    let out = client.exec(&ExecRequest::new("uname -a"))?;
    println!("exit={} stdout={}", out.exit_code, out.stdout);
    Ok(())
}
```
