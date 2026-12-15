---
title: Architecture & VM Lifecycle
subtitle: Direct Apple Hypervisor.framework VMM design, IPA memory map, boot/freeze/thaw lifecycle, vTimer drift rebase, and CSPRNG reseeding
applies_to: cowsh v0.4.0
platform: macOS 15.0+ · ARM64 EL1/EL0 Guest (1..=8 vCPUs)
crates: crates/cowsh-hv, crates/cowsh-fdt, crates/cowsh-vmm, crates/cowsh-sdk
protocol: Hypervisor.framework · GICv3 · PSCI SMP
keywords: [architecture, hypervisor, ipa, memory map, gicv3, smp, vtimer, mmap, MAP_PRIVATE, CSPRNG, RNDADDENTROPY, fdt, psci, warm-freeze]
related:
  - snapshots-and-formats | Snapshots & Binary Formats
  - virtio-and-protocols | VirtIO Devices & Protocols
  - worker-pool | Pre-Warmed Worker Pool
---

Instead of wrapping Apple's high-level `Virtualization.framework`—which hides guest memory inside an XPC service—`cowsh` builds a direct ARM64 Virtual Machine Monitor on Apple's raw **`Hypervisor.framework`**. Because the host `cowsh` process directly owns the guest's physical RAM mapping, it can save initialized RAM once and map it privately with `mmap(..., MAP_PRIVATE)` across parallel disposable VMs.

## Hypervisor object ordering

Apple's C API requires strict creation and teardown order, enforced in Rust RAII wrappers inside `crates/cowsh-vmm`:

* **Creation order:** `hv_vm_config_create` -> `hv_vm_create` -> `hv_gic_config_create` -> `hv_gic_create` -> `hv_vcpu_create` (per online core, thread-affine) -> `hv_vm_map`. Creating GIC outside `(after hv_vm_create, before hv_vcpu_create)` fails in macOS.
* **Teardown order (`Machine` / SMP handles):** Rust drops secondary vCPU worker threads and vCPU 0 (`hv_vcpu_destroy`) first, then `gic`, then `vm` (`hv_vm_destroy`), and `Arc<GuestMemory>` (`munmap`) **last**—ensuring Hypervisor and background threads (`NetPump`, `StdinPump`) never reference unmapped guest memory.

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
| `0x0A00_8000` (`16 KiB`, Slot 2) | **`virtio-net`** | Always exposed in FDT; offline by default, backed by user-space NAT when `--net` / `-p` is active (`SPI 18` / `INTID 50`) |
| `0x0A00_C000`–`0x0A01_FFFF` | **VirtIO Slots 3–7** | Reserved `5 x 16 KiB` slots for future devices (`SPIs 19–23`) |
| `0x4000_0000` (`128 MiB` default) | **Guest RAM** | Mapped RWX via `hv_vm_map`; contains `Image`, `initramfs` (`+96 MiB`), and top `2 MiB` FDT window |

## Freeze paths (`cowsh freeze`, `--from-running`, `--from-snapshot`)

1. **Load guest payload or attach parent snapshot:** For a fresh freeze (`--cpus 1..=8`), verify ARM64 `Image` magic (`0x644d5241`), place kernel, `initramfs.cpio.gz`, and synthesized FDT into anonymous `Arc<GuestMemory>`, and stage optional `base.ext4`. For `--from-running`, boot Linux, run interactive or scripted (`-c`) setup leaving background runtimes resident in RAM, sync filesystems, and continue to the next freeze trigger; for `--from-snapshot BASE`, start from an existing frozen snapshot instead of cold-booting.
2. **Initialize vCPU 0..N:** Configure primary vCPU `MPIDR_EL1 = 0x8000_0000`, `X0 = fdt_ipa`, `PC = entry_ipa`, `CPSR = 0x3c5` (EL1h). Secondary vCPUs spawn dynamically on thread-affine OS threads when Linux calls PSCI `CPU_ON` (`0xC400_0003` / `0x8400_0003`), report state via `AFFINITY_INFO`, and pause cleanly on `CPU_OFF` (`0x8400_0002`); WFI waits check pending/enabled GIC redistributor interrupts (`GICR_ISPENDR0 & GICR_ISENABLER0`) alongside vTimer deadlines (`<= 250 us`) so cross-core IPIs wake immediately.
3. **Run until `cowsh-init` quiesces:** After setup completes and any zombies/streams finish without hanging on background daemon FDs, `cowsh-init` calls `sync()`, announces `COWSHVS1`, and writes `COWSHFRZ` to `/dev/ttyAMA1` right before blocking on `accept()` (or `/dev/ttyAMA1` read on M1).
4. **Capture and publish:** Host halts all active vCPUs (`VcpuHandle::request_exit_many`), advances the trapping vCPU `PC += 4`, captures sparse `base.mem`, `COWSHST7` state (`base.state`, including per-vCPU `VcpuSnapshotEntry` records), optional `base.ext4`, and `manifest.json`, and publishes atomically (supporting `--force` self-overwrite cleanly).

## Thaw path (`cowsh`)

1. **Validate & map CoW:** Acquire shared `flock`, open snapshot components with `O_NOFOLLOW`, verify SHA-256 digests and `COWSHST7` CRC-32, map `base.mem` privately (`MAP_PRIVATE`), and open an unlinked `fclonefileat` copy of `base.ext4` if present.
2. **Restore CPUs & devices:** Create VM -> GIC -> vCPU 0 (and spawn thread-affine secondary vCPUs for every saved `online` core) -> `hv_vm_map`, restore GIC distributor/redistributor bytes, per-vCPU ICC/system/GP/SIMD registers (`PC` last), PL011 UARTs, and VirtIO queues (`vsock`, `blk`, `net`). If `--net` or `-p` is set, spawn `NetPump` with pure-Rust user-space NAT and host loopback listeners.
3. **Rebase virtual timer (`vTimer`):** Adjust every vCPU's `vtimer_offset` for host wall time spent between snapshot freeze and execution so guest timers stay accurate:
   ```text
   vtimer_offset = saved_vtimer_offset + (current_host_ticks - host_freeze_tick)
   ```
4. **Inject fresh entropy, time & network opt-in:** Draw 64 fresh bytes from host `getentropy(2)` alongside `CLOCK_REALTIME` and the `--net` mode flag into `WakePacket` (`COWSHWK1`) sent over `virtio-vsock` (or M1 mailbox fallback).
5. **Guest wakeup & RNG mixing:** Before launching the user's command, `cowsh-init` mixes all 64 host entropy bytes into `/dev/urandom` via `ioctl(..., RNDADDENTROPY, ...)`, sets the guest clock, and brings `eth0` up at `10.0.2.15/24` only when `WakePacket.net == true` (otherwise keeping `eth0` offline). On exit, it syncs and unmounts storage, returns the exit code, and calls PSCI `SYSTEM_OFF`.

> [!IMPORTANT]
> `RNDADDENTROPY` reseeds Linux's kernel CSPRNG (`getrandom()`, `/dev/urandom`, `/proc/sys/kernel/random/uuid`) on every VM restore. Note that any application PRNG state already initialized in userspace *before* a freeze would remain inherited until re-seeded in userspace.

## VMM execution hot path (`exit.rs`, `lib.rs`, `devices/mod.rs`)

To keep VM exits and I/O overhead minimal during short-lived runs:

* **Event-driven WFI wakeup (`WfiWake`):** Instead of polling on fixed sleeps when a guest vCPU executes `WFI`, `wait_for_wfi_or_timer` waits on a `Mutex<u64>` + `Condvar` epoch (`WfiWake`) bounded by the next vTimer deadline. Host I/O pumps (`StdinPump`, `NetPump`), `RunWatchdog`, and stop/cancel guards bump the epoch and notify the condvar so waiting vCPUs wake immediately.
* **Atomic I/O gating (`io_pending`):** `Machine::run` checks an `Arc<AtomicBool>` before acquiring the device mutex, calling `process_virtio`, or syncing IRQ lines on each exit, avoiding redundant lock/IRQ work when no host I/O is pending.
* **Single-pass MMIO dispatch & write gating:** `DeviceBus::try_read` and `DeviceBus::try_write` resolve MMIO ranges in a single pass, and `dev.process_virtio(memory)` runs only on MMIO writes (`access.is_write`).
* **Release build optimizations:** Release builds enable `lto = "fat"` and `panic = "abort"` in `Cargo.toml` for cross-crate inlining across `cowsh-hv`, `cowsh-vmm`, and `cowsh-sdk`.
