---
title: Architecture & VM Lifecycle
subtitle: Direct Apple Hypervisor.framework VMM design, IPA memory map, ARM64 Image boot, COWSHFRZ quiesce, vTimer rebase, and CSPRNG reseeding
infobox_title: VMM Architecture Specs
applies_to: cowsh v0.2.0
platform: macOS 15.0+ · ARM64 EL1/EL0 guest
crates: crates/cowsh-hv, crates/cowsh-fdt, crates/cowsh-vmm
protocol: Hypervisor.framework + GICv3 + PSCI SMCCC
keywords: [architecture, hypervisor, ipa, memory map, gicv3, vtimer, mmap, MAP_PRIVATE, CSPRNG, RNDADDENTROPY, fdt, psci]
related:
  - snapshots-and-formats | Snapshots & COWSHST6
  - virtio-and-protocols | VirtIO & Protocols
  - worker-pool | Pre-Warmed Worker Pool
---

Rather than wrapping Apple's high-level `Virtualization.framework` (which hides guest memory inside an XPC service and encrypts VM saves), `cowsh` implements a lean ARM64 Virtual Machine Monitor directly on raw **`Hypervisor.framework`** (`crates/cowsh-hv`). Because the host process directly owns the guest's physical RAM mapping, `cowsh` can freeze a live Linux image into a file and subsequently map it `MAP_PRIVATE` across independent, parallel microVMs.

## Strict Hypervisor.framework object ordering

Apple's C API imposes strict creation and destruction ordering constraints enforced in Rust RAII wrappers inside `crates/cowsh-vmm/src/lib.rs` and `crates/cowsh-hv`:

### Creation sequence

1. `hv_vm_config_create()` -> `hv_vm_create(vm_config)`
2. `hv_gic_config_create()` -> configure distributor & redistributor bases -> `hv_gic_create(gic_config)`
3. `hv_vcpu_create(&vcpu, &exit, config)`
4. `hv_vm_map(ram_ptr, 0x4000_0000, ram_size, HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC)`

> [!CAUTION]
> Calling `hv_gic_create` before `hv_vm_create` or after `hv_vcpu_create` returns an error from macOS `Hypervisor.framework`.

### Destruction sequence (`Machine` field drop order)

Per `docs/resource-lifecycle.md`, Rust drops struct fields in declaration order. `Machine` declares fields intentionally as:

1. `vcpu` (`hv_vcpu_destroy` runs **first**)
2. `gic` wrapper
3. `vm` (`hv_vm_destroy` runs **before** unmapping RAM)
4. `GuestMemory` (`munmap` runs **last**, guaranteeing Hypervisor never holds a dangling guest physical mapping)

## Guest Physical Address (IPA) memory map

Apple Silicon hosts manage virtual memory in **16 KiB pages** (`HOST_PAGE_SIZE = 16384`). Every MMIO window and guest RAM allocation in `crates/cowsh-vmm/src/layout.rs` aligns to at least 16 KiB (and 2 MiB where required by the ARM64 Linux kernel boot protocol).

{{diagram:memory-map}}

### Full IPA table

| IPA start | Size | Device / region | Purpose & interrupt routing |
| :--- | :--- | :--- | :--- |
| `0x0800_0000` | `hv_gic_get_distributor_size()` (typ. `64 KiB`) | **GICv3 Distributor (`GICD`)** | Native Hypervisor.framework interrupt controller |
| `0x080A_0000` | `hv_gic_get_redistributor_region_size()` (typ. `128 KiB / vCPU`) | **GICv3 Redistributor (`GICR`)** | Native per-vCPU interrupt controller |
| `0x0900_0000` | `16 KiB` (`0x4000`, active regs in first `4 KiB`) | **PL011 UART 0 (`ttyAMA0`)** | Kernel console & legacy M1 interactive I/O (`SPI 1`, `INTID 33`) |
| `0x0901_0000` | `16 KiB` (`0x4000`) | **PL011 UART 1 (`ttyAMA1`)** | Early boot signaling (`COWSHVS1`, `COWSHMB1`, `COWSHFRZ`) and M1 wake/exit fallback (`SPI 2`, `INTID 34`) |
| `0x0A00_0000` | `16 KiB` (`Slot 0`) | **VirtIO-MMIO `virtio-vsock`** | M2 control & multiplexed binary stdio/signal stream (`SPI 16`, `INTID 48`, guest CID `3`, host CID `2`, port `1024`) |
| `0x0A00_4000` | `16 KiB` (`Slot 1`) | **VirtIO-MMIO `virtio-blk`** | Exposed in FDT only when a disk image is attached; backed by APFS `fclonefileat(2)` (`SPI 17`, `INTID 49`) |
| `0x0A00_8000`..`0x0A01_FFFF` | `6 x 16 KiB` (`Slots 2–7`) | **Reserved VirtIO-MMIO window** | Reserved for future devices such as `virtio-rng` / `virtio-net` (`SPIs 18–23`) |
| `0x4000_0000` | Configurable (default `128 MiB` = `0x0800_0000`, max `16 GiB`) | **Guest RAM** | Mapped RWX via `hv_vm_map`; backed by anonymous `mmap` on cold boot or `MAP_PRIVATE` file mapping of `base.mem` on thaw |

### Inside default `128 MiB` Guest RAM (`0x4000_0000` – `0x4800_0000`)

| Offset from `RAM_BASE` | IPA (`128 MiB` config) | Contents |
| :--- | :--- | :--- |
| `+ text_offset` (`Image` header) | `0x4000_0000` or `0x4020_0000` | Uncompressed ARM64 Linux `Image` (`0x644d5241` magic `"ARM\x64"`, 2 MiB aligned) |
| `+ 0x0600_0000` (`+ 96 MiB`) | `0x4600_0000` | `initramfs.cpio.gz` (positioned just below the 2 MiB FDT window when custom RAM sizes are smaller) |
| `ram_size - 0x0020_0000` | `0x47E0_0000` | Flattened Device Tree (`.dtb`, max `2 MiB`, passed in `X0` on boot) |

## Cold boot and freeze (`cowsh freeze`)

1. **Allocate & populate RAM:** Anonymous 16 KiB-aligned buffer loaded with kernel `Image`, `initramfs.cpio.gz`, and dynamically synthesized FDT (`crates/cowsh-fdt`).
2. **Optional block staging:** If `--disk` or `--disk-size` is specified, stage `base.ext4`, attach it to `VirtioBlk`, and include the `virtio_mmio@a004000` node in the FDT.
3. **Initialize vCPU 0:** Set `MPIDR_EL1 = 0x8000_0000`, `X0 = fdt_ipa`, `PC = entry_ipa`, `CPSR = 0x3c5` (EL1h with DAIF masked).
4. **vCPU exit loop:** Dispatch:
   * `EC_DABORT_*` MMIO accesses against GIC / PL011 / VirtIO slots + `process_virtio(memory)` + SPI synchronization
   * `EC_HVC64` SMCCC / PSCI (`PSCI_VERSION`, `SYSTEM_OFF`, `SYSTEM_RESET`)
   * `EC_MSR_MRS` trapped system register accesses
   * `EC_WFX` idle waits + `VTIMER_ACTIVATED` + cancellation pipe events
5. **Quiesce inside `cowsh-init`:** Once `/proc`, `/sys`, `/dev`, BusyBox applets, optional `/dev/vda` block setup, `sync()`, and `virtio-vsock` listener setup finish, guest `/init` writes metadata markers (`COWSHVS1`, optional `COWSHMB1` + physical IPA) and `COWSHFRZ` to `/dev/ttyAMA1`, then blocks waiting for host wake input (`accept()` on vsock port `1024`, or `read()` on `/dev/ttyAMA1` in M1 mode).
6. **Commit snapshot:** On seeing the final byte of `COWSHFRZ`, the host completes instruction advance (`PC += 4`), stops the loop, and atomically writes sparse `base.mem`, `COWSHST6` `base.state`, optional `base.ext4`, and `manifest.json`.

## Copy-on-Write thaw sequence (`cowsh`)

1. **Validated open:** Acquire shared `flock`, open files safely via `dir_fd` + `openat(O_NOFOLLOW)` (rejecting symlinks), verify manifest compatibility and SHA-256 digests + `COWSHST6` CRC32.
2. **CoW memory & disk bind:** Map `base.mem` via `mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_PRIVATE, mem_fd, 0)` and, if present, clone `base.ext4` via `fclonefileat(2)` into an immediately unlinked temporary FD (unless `--keep-disk`).
3. **Restore CPU & devices:** Recreate VM -> GIC -> vCPU -> `hv_vm_map`, restore GICv3 distributor/redistributor state, writable EL1 ICC registers, system/GP/SIMD registers (writing `PC` last), PL011 UARTs, and VirtIO device states (`VirtioVsockSnapshot`, `VirtioBlkSnapshot`).
4. **Rebase virtual timer (`vTimer`):** Adjust timer drift cleanly so elapsed wall-clock time between freeze (or standby pool warming) and execution does not freeze or jump guest timers:
   ```text
   vtimer_offset = saved_vtimer_offset + (current_host_ticks - host_freeze_tick)
   ```
5. **Reseed entropy & wall clock:** Call host `getentropy(2)` (64 bytes) and `CLOCK_REALTIME`, encode a `WakePacket` (`COWSHWK1`), inject it over the active transport (`VS_FRAME_WAKE` over `virtio-vsock` port `1024` for M2 kernels, or guest physical mailbox / `ttyAMA1` RX FIFO for M1 kernels), and synchronize pending GIC SPIs.
6. **Guest wake & kernel CSPRNG mixing:** `cowsh-init` wakes inside `accept()`/`read()`, calls `ioctl(/dev/urandom, RNDADDENTROPY, ...)` mixing all 512 bits (64 bytes) of host entropy into Linux's cryptographic RNG before spawning user processes, sets guest wall clock via `clock_settime`/`settimeofday`, spawns `/bin/sh` (or `chroot("/mnt")` rootfs), streams `stdout`/`stderr`, cleans up mounts + `sync()`, sends `ExitPacket`, and triggers PSCI `SYSTEM_OFF`.

> [!IMPORTANT]
> Mixing fresh entropy via `RNDADDENTROPY` protects Linux kernel RNG calls (`getrandom()`, `/dev/urandom`, `/proc/sys/kernel/random/uuid`) across parallel clones. Keep in mind that any **userspace PRNG** already initialized and cached inside application memory *before* a snapshot freeze would share pre-freeze state until re-seeded in userspace.
