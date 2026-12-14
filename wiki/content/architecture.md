---
title: Architecture & VM Lifecycle
subtitle: Direct Apple Hypervisor.framework VMM design, IPA memory map, boot/freeze/thaw lifecycle, vTimer drift rebase, and CSPRNG reseeding
applies_to: cowsh v0.2.0
platform: macOS 15.0+ · ARM64 EL1/EL0 Guest
crates: crates/cowsh-hv, crates/cowsh-fdt, crates/cowsh-vmm
protocol: Hypervisor.framework · GICv3 · PSCI
keywords: [architecture, hypervisor, ipa, memory map, gicv3, vtimer, mmap, MAP_PRIVATE, CSPRNG, RNDADDENTROPY, fdt, psci]
related:
  - snapshots-and-formats | Snapshots & Binary Formats
  - virtio-and-protocols | VirtIO Devices & Protocols
  - worker-pool | Pre-Warmed Worker Pool
---

Instead of wrapping Apple's high-level `Virtualization.framework`—which hides guest memory inside an XPC service—`cowsh` builds a direct ARM64 Virtual Machine Monitor on Apple's raw **`Hypervisor.framework`**. Because the host `cowsh` process directly owns the guest's physical RAM mapping, it can save initialized RAM once and map it privately with `mmap(..., MAP_PRIVATE)` across parallel disposable VMs.

## Hypervisor object ordering

Apple's C API requires strict creation and teardown order, enforced in Rust RAII wrappers inside `crates/cowsh-vmm`:

* **Creation order:** `hv_vm_config_create` -> `hv_vm_create` -> `hv_gic_config_create` -> `hv_gic_create` -> `hv_vcpu_create` -> `hv_vm_map`. Creating GIC outside `(after hv_vm_create, before hv_vcpu_create)` fails in macOS.
* **Teardown order (`Machine` struct fields):** Rust drops fields in declaration order—`vcpu` first (`hv_vcpu_destroy`), then `gic`, then `vm` (`hv_vm_destroy`), and `GuestMemory` (`munmap`) **last**—ensuring Hypervisor never references unmapped guest memory.

## Guest Physical Address (IPA) memory map

Apple Silicon manages host virtual memory in **16 KiB pages** (`HOST_PAGE_SIZE = 16384`). Every MMIO window and memory mapping in `cowsh` aligns cleanly to 16 KiB (and 2 MiB where required by the ARM64 Linux boot protocol).

{{diagram:memory-map}}

| IPA range | Region | Notes & interrupt routing |
| :--- | :--- | :--- |
| `0x0800_0000` (typ. `64 KiB`) | **GICv3 Distributor (`GICD`)** | Native Hypervisor.framework distributor |
| `0x080A_0000` (typ. `128 KiB/vCPU`) | **GICv3 Redistributor (`GICR`)** | Native Hypervisor.framework redistributor |
| `0x0900_0000` (`16 KiB`) | **PL011 UART 0 (`ttyAMA0`)** | Console & M1 fallback shell (`SPI 1`, `INTID 33`) |
| `0x0901_0000` (`16 KiB`) | **PL011 UART 1 (`ttyAMA1`)** | Early boot markers (`COWSHVS1`, `COWSHMB1`, `COWSHFRZ`) & M1 ctrl (`SPI 2`, `INTID 34`) |
| `0x0A00_0000` (`16 KiB`, Slot 0) | **`virtio-vsock`** | M2 stream channel (guest CID `3`, host CID `2`, port `1024`, `SPI 16` / `INTID 48`) |
| `0x0A00_4000` (`16 KiB`, Slot 1) | **`virtio-blk`** | Exposed in FDT when an ext4 disk is attached; backed by APFS clone (`SPI 17` / `INTID 49`) |
| `0x0A00_8000`–`0x0A01_FFFF` | **VirtIO Slots 2–7** | Reserved `6 x 16 KiB` slots for future devices (`SPIs 18–23`) |
| `0x4000_0000` (`128 MiB` default) | **Guest RAM** | Mapped RWX via `hv_vm_map`; contains `Image`, `initramfs` (`+96 MiB`), and top `2 MiB` FDT window |

## Freeze path (`cowsh freeze`)

1. **Load guest payload:** Verify uncompressed ARM64 `Image` magic (`0x644d5241`), place kernel, `initramfs.cpio.gz`, and synthesized FDT into anonymous 16 KiB-aligned RAM, and stage optional `base.ext4` if `--disk` or `--disk-size` was passed.
2. **Initialize vCPU 0:** Set `MPIDR_EL1 = 0x8000_0000`, `X0 = fdt_ipa`, `PC = entry_ipa`, `CPSR = 0x3c5` (EL1h).
3. **Run until `cowsh-init` quiesces:** Guest `/init` mounts `/proc`, `/sys`, `/dev`, installs BusyBox symlinks, prepares `/dev/vda` if attached, calls `sync()`, announces `COWSHVS1`, and writes `COWSHFRZ` to `/dev/ttyAMA1` right before blocking on `accept()` (or `/dev/ttyAMA1` read on M1).
4. **Capture and publish:** Host advances `PC += 4` past the final MMIO write, captures sparse `base.mem`, `COWSHST6` state (`base.state`), optional `base.ext4`, and `manifest.json`, and publishes atomically.

## Thaw path (`cowsh`)

1. **Validate & map CoW:** Acquire shared `flock`, open snapshot components with `O_NOFOLLOW`, verify SHA-256 digests and `COWSHST6` CRC-32, map `base.mem` privately (`MAP_PRIVATE`), and open an unlinked `fclonefileat` copy of `base.ext4` if present.
2. **Restore CPU & devices:** Create VM -> GIC -> vCPU -> `hv_vm_map`, restore GIC distributor/redistributor bytes, writable EL1 ICC registers, system/GP/SIMD registers (`PC` last), PL011 UARTs, and VirtIO queues.
3. **Rebase virtual timer (`vTimer`):** Adjust timer offset for host wall time spent between snapshot freeze and execution so guest timers stay accurate:
   ```text
   vtimer_offset = saved_vtimer_offset + (current_host_ticks - host_freeze_tick)
   ```
4. **Inject fresh entropy & time:** Draw 64 fresh bytes from host `getentropy(2)` alongside `CLOCK_REALTIME` into a `WakePacket` (`COWSHWK1`) sent over `virtio-vsock` (or M1 mailbox fallback).
5. **Guest wakeup & RNG mixing:** Before launching the user's command, `cowsh-init` mixes all 64 host entropy bytes into `/dev/urandom` via `ioctl(..., RNDADDENTROPY, ...)` and sets the guest clock. On exit, it syncs and unmounts storage, returns the exit code, and calls PSCI `SYSTEM_OFF`.

> [!IMPORTANT]
> `RNDADDENTROPY` reseeds Linux's kernel CSPRNG (`getrandom()`, `/dev/urandom`, `/proc/sys/kernel/random/uuid`) on every VM restore. Note that any application PRNG state already initialized in userspace *before* a freeze would remain inherited until re-seeded in userspace.
