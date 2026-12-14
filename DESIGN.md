# cowsh: Complete Technical Design and Architecture

**Repository:** `github.com/suhaibbinyounis/cowsh`  
**Target Platform:** macOS 15.0+ (Sequoia or newer) on Apple Silicon (M1 / M2 / M3 / M4+)  
**Core Language:** Rust (Host VMM + CLI + Guest `/init` agent)  
**License:** Apache-2.0

## Current implementation status

`cowsh` (`0.2.0-dev`, Milestone 002) implements one ARM64 vCPU, GICv3, dual emulated PL011 UARTs, two VirtIO-MMIO v2 devices (`virtio-vsock` and `virtio-blk`), APFS `clonefile(2)` CoW writable `ext4` disks (with a pure-Rust sparse `ext4` formatter), automatic `DataMount` (`/mnt` + `/workspace`) and `ChrootRootfs` (`/`) guest switching, `COWSHST6` snapshots (format v6, device layout v3), and an optional pre-warmed worker pool (`CWPL` v4). When booted with an older M1 kernel lacking VirtIO-MMIO, `cowsh` transparently falls back to the dual-PL011 console/control path.

**Not yet implemented (Milestone 003+):** multi-vCPU guests, `virtio-net`, freezing an arbitrary warm user-application runtime mid-session (`--from-running`), and `cowsh diff` / commit helpers for `--keep-disk` ext4 clones. Authoritative snapshot fields and compatibility checks live in `crates/cowsh-vmm/src/snapshot.rs`.

---

## 1. The Core Idea

Every Linux workflow on macOS today forces a bad trade-off between speed and isolation:

| Existing Category | Examples | Core Flaw |
| :--- | :--- | :--- |
| **Always-on pet VM** | Docker Desktop, OrbStack, Lima, Colima | Fast to exec into, but burns background RAM, shares one kernel across workloads, and accumulates dirty state over weeks. |
| **Cold-boot microVM** | Apple `container`, `vfkit`, `libkrun` | Clean per-invocation kernel isolation, but pays a 250 to 500 ms cold boot tax on every run and wipes live runtime memory on exit. |

**`cowsh` breaks this trade-off by stopping kernel boot completely on normal runs.**

Instead of wrapping Apple's high-level `Virtualization.framework`, `cowsh` builds an ARM64 Virtual Machine Monitor directly on Apple's **`Hypervisor.framework`**.

Because the `cowsh` process directly owns the guest's physical memory buffer:

1. **Boot once (`cowsh freeze`):** Boot the bundled ARM64 Linux kernel (with optional `base.ext4` block disk) to its ready `/init` point. Freeze guest RAM, supported vCPU and SIMD/FP registers, virtual timer state, GICv3 state, PL011 state, and active VirtIO device state (`vsock`, `blk`), plus SHA-256/byte metadata for any `base.ext4` image.
2. **Thaw by Copy-on-Write (`cowsh`):** Map the frozen RAM file with `mmap(..., MAP_PRIVATE)`, clone `base.ext4` via APFS `fclonefileat(2)` / `clonefile(2)` if present, restore captured CPU, GICv3, and VirtIO state, rebase the virtual timer, inject fresh entropy, wall-clock time, and the command payload, and call `hv_vcpu_run`.
3. **Vanish cleanly:** Untouched RAM pages and unmodified disk blocks remain shared in the macOS page cache and APFS extents across parallel `cowsh` instances. Only modified 16 KB RAM pages allocate private memory, and non-`--keep-disk` disk clones are unlinked immediately upon open so exit or crash leaves zero temporary files behind.

### Why This Is Better Than Existing Tools

- **Dedicated Linux kernel per command** with zero background daemon and zero idle RAM (unless optional pool mode is started).
- **CoW RAM + CoW Storage:** `cowsh` snapshots guest RAM (`base.mem` via `MAP_PRIVATE`) alongside optional writable ext4 storage (`base.ext4` via APFS `clonefile(2)`).
- **Native Unix composition:** Separated guest `stdout` and `stderr`, binary-clean `stdin`/`stdout`/`stderr` pipes over `virtio-vsock`, `SIGWINCH` resize, `SIGINT`/`SIGTERM`/`SIGHUP`/`SIGQUIT` forwarding, and exact guest exit codes.
- **Zero Apple Developer Account needed to build from source:** Uses `com.apple.security.hypervisor` without restricted `com.apple.vm.networking` entitlements, allowing local ad-hoc signing with zero paid certificates.

---

## 2. How It Works End-to-End

### 2.1 Execution Modes

`cowsh` operates in two primary lifecycle paths:

1. **Freeze Path (`cowsh freeze [name]`):** Cold-boots the ARM64 Linux kernel (with optional `--disk PATH` or `--disk-size MB`), waits for `/init` to mount filesystems (and sync/prepare `/dev/vda` if attached), quiesce at its control read (`COWSHFRZ`), pauses execution, and atomically writes `base.mem`, `base.state`, optional `base.ext4`, and `manifest.json`.
2. **Thaw Path (`cowsh [flags] [-c cmd]`):** Maps frozen RAM copy-on-write, opens a private APFS clone of `base.ext4` if present, restores CPU, GIC, and VirtIO state, rebases the virtual timer, injects fresh entropy, wall-clock time, and the command payload, runs the command inside `/init` (or `chroot("/mnt")` for rootfs disks), flushes/unmounts disk state on exit, and returns the exact exit code.

### 2.2 Guest Physical Address (IPA) Memory Map

Apple Silicon manages host virtual memory in **16 KB pages**. Every guest memory region and MMIO window in `cowsh` is aligned to at least 16 KB (and 64 KB or 2 MB where required by GICv3 or the Linux ARM64 boot protocol).

| IPA Start | Size | Device / Purpose | Notes |
| :--- | :--- | :--- | :--- |
| `0x0800_0000` | Queried via `hv_gic_get_distributor_size` (typ. 64 KB) | **GICv3 Distributor (GICD)** | Managed natively by Apple `Hypervisor.framework` |
| `0x080A_0000` | Queried via `hv_gic_get_redistributor_region_size` (typ. 128 KB / vCPU) | **GICv3 Redistributor (GICR)** | Managed natively by Apple `Hypervisor.framework` |
| `0x0900_0000` | 16 KB (active registers in first 4 KB) | **PL011 UART 0 (`ttyAMA0`)** | Kernel console and M1 fallback I/O. SPI 1 (INTID 33) |
| `0x0901_0000` | 16 KB (active registers in first 4 KB) | **PL011 UART 1 (`ttyAMA1`)** | Guest-to-host control channel (`COWSHFRZ`, M1 wake/exit fallback). SPI 2 (INTID 34) |
| `0x0A00_0000` | 16 KB | **VirtIO-MMIO Slot 0 (`virtio-vsock`)** | Stream socket transport (guest CID `3`, host CID `2`, port `1024`). SPI 16 (INTID 48) |
| `0x0A00_4000` | 16 KB | **VirtIO-MMIO Slot 1 (`virtio-blk`)** | Exposed when a disk is attached; backed by APFS `clonefile(2)`. SPI 17 (INTID 49) |
| `0x0A00_8000`..`0x0A01_FFFF` | 6 x 16 KB slots | **Reserved VirtIO-MMIO Slots 2–7** | Future devices (`virtio-rng`, `virtio-net`, etc.). SPIs 18–23 |
| `0x4000_0000` | Configurable (default 128 MB = `0x0800_0000`) | **Guest RAM** | Mapped via `hv_vm_map` with `HV_MEMORY_READ \| HV_MEMORY_WRITE \| HV_MEMORY_EXEC` |

#### Layout Inside Guest RAM (`0x4000_0000` to `0x4800_0000` for 128 MB default)

| Offset from `RAM_BASE` | Guest Physical Address | Contents |
| :--- | :--- | :--- |
| `+ text_offset` (from `Image` header) | `0x4000_0000` or `0x4020_0000` | Uncompressed ARM64 Linux `Image` (2 MB aligned) |
| `+ 0x0600_0000` | `0x4600_0000` | `initramfs.cpio` (or `.cpio.gz`), passed to Linux via FDT `/chosen` |
| `+ 0x07E0_0000` | `0x47E0_0000` | Flattened Device Tree (FDT / `.dtb`, 8-byte aligned, max 2 MB) |

### 2.3 Control & I/O Transports (PL011 Fallback + VirtIO-vsock)

1. **M1 Dual-PL011 & Guest Mailbox (Zero Custom Kernel Drivers):** Upstream `CONFIG_SERIAL_AMBA_PL011=y` provides `ttyAMA0` and `ttyAMA1`. `/init` signals freeze readiness (`COWSHFRZ` with optional guest physical mailbox IPA on `ttyAMA1`) and blocks waiting for host wake input. When an M1 kernel without VirtIO-vsock boots, the host injects `WakePacket` via the guest mailbox or `ttyAMA1` RX FIFO and asserts SPI 2.
2. **M2 `virtio-vsock` Transport (`port 1024`):** Upstream `CONFIG_VIRTIO_VSOCKETS=y` provides a fast binary stream channel over VirtIO-MMIO slot 0 (`0x0A00_0000`, SPI 16). Guest `/init` connects to host CID `2` port `1024`, completes a length-prefixed framed protocol carrying `WakePacket`, `stdin` bytes + EOF, host-forwarded signals (`SIGINT`, `SIGTERM`, `SIGHUP`, `SIGQUIT`), `SIGWINCH` window size updates, separate `stdout` and `stderr` binary frames, and `ExitPacket`.

### 2.4 Writable CoW Block Storage (`virtio-blk` + APFS `clonefile(2)`)

- **Zero-dependency sparse `ext4` creation (`cowsh disk create PATH --size MB` or `cowsh freeze --disk-size MB`):** `cowsh-vmm/src/ext4.rs` emits sparse 4 KB-block ext4 images (`SPARSE_SUPER | LARGE_FILE | FILETYPE`, 256-byte inodes, `/` + `/lost+found`) directly on macOS without requiring `e2fsprogs`/`mke2fs`.
- **VirtIO-MMIO Block Device (`virtio_blk.rs`):** Implements `VIRTIO_ID_BLK = 2` (`VERSION_1 | SEG_MAX | BLK_SIZE | FLUSH | RO`), split virtqueue descriptors, `IN`/`OUT`/`FLUSH`/`GET_ID` requests via positioned pread/pwrite (`FileExt`), and `sync_data`/`sync_all` backing flushes.
- **Auto-detected Guest Mount Modes (`guest/cowsh-init`):**
  - **Data Disk (`DataMount`):** Mounted read-write at `/mnt` with `/workspace -> /mnt` symlink when the disk does not contain a rootfs tree.
  - **Rootfs Disk (`ChrootRootfs`):** When `/mnt/{bin/sh|usr/bin/sh}` and `/mnt/{usr|etc}` exist, `/init` bind-mounts `/proc`, `/sys`, `/dev`, `/dev/pts`, `/run`, creates `/mnt/tmp` (`01777`), and chroots user commands cleanly into `/mnt`.
  - **Clean Quiescing & Unmount:** Calls `libc::sync()` before `COWSHFRZ`, and `sync()` + reverse-order `umount()` + `sync()` on exit before acknowledging completion.

### 2.5 Exact Cold Boot & Freeze Sequence (`cowsh freeze`)

1. **Create VM & GIC (Strict Apple Ordering):**
   - `hv_vm_config_create()` -> `hv_vm_create(vm_config)`
   - `hv_gic_config_create()` -> set distributor base (`0x0800_0000`) and redistributor base (`0x080A_0000`) -> `hv_gic_create(gic_config)`
   - **Rule:** `hv_gic_create` MUST be called after `hv_vm_create` and before `hv_vcpu_create`, or macOS returns an error.
2. **Allocate & Map RAM:**
   - Allocate anonymous page-aligned buffer via `mmap(NULL, size, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)`.
   - Call `hv_vm_map(ram_ptr, 0x4000_0000, size, HV_MEMORY_READ|HV_MEMORY_WRITE|HV_MEMORY_EXEC)`.
3. **Prepare Optional Disk Staging & FDT:**
   - If `--disk` or `--disk-size` is specified, create or clone `base.ext4` into the exclusive staging directory and attach it to `DeviceBus::blk`, emitting the `virtio_mmio@a004000` FDT node (SPI 17). Without a disk, slot 1 is omitted from FDT.
4. **Load Linux Kernel (`Image`), Initramfs, and FDT:**
   - Verify ARM64 `Image` magic `0x644d5241` (`"ARM\x64"`), copy `Image`, `initramfs.cpio.gz`, and the generated FDT into RAM.
5. **Initialize vCPU 0 & Run Loop:**
   - Configure `MPIDR_EL1 = 0x8000_0000`, `X0 = fdt_ipa`, `PC = entry`, `CPSR = 0x3c5`.
   - Handle `EC_DABORT_*` MMIO (PL011-0, PL011-1, VirtIO-vsock, VirtIO-blk) + `process_virtio(memory)` + GIC SPI sync, `EC_HVC64` (SMCCC/PSCI), `EC_MSR_MRS`, `EC_WFX`, `VTIMER_ACTIVATED`, and `CANCELED`.
6. **Serialize Snapshot on Freeze Trigger:**
   - On `COWSHFRZ`: write sparse `base.mem` + SHA-256, capture GICv3 state + writable EL1 ICC regs, vCPU GP/SIMD/system registers, timer offset/mask, PL011 state, and active `VirtioVsockSnapshot` / `VirtioBlkSnapshot` into `base.state` (`COWSHST6` + CRC32), flush any staged `base.ext4`, write `manifest.json`, and atomically swap/publish the snapshot directory.

### 2.6 Exact Copy-on-Write Thaw Sequence (`cowsh`)

1. Open validated `manifest.json`, `base.state`, `base.mem`, and optional `base.ext4` under a shared snapshot lock using `dir_fd` + `openat(O_NOFOLLOW)`.
2. Call `mmap(NULL, mem_size, PROT_READ | PROT_WRITE, MAP_PRIVATE, mem_fd, 0)`.
3. If `base.ext4` is present, clone it via APFS `fclonefileat(2)` into `$COWSH_HOME/tmp/run-*.ext4` and immediately unlink the temporary path unless `--keep-disk` is requested.
4. Initialize `hv_vm_create` -> `hv_gic_create` -> `hv_vcpu_create` -> `hv_vm_map(mmap_ptr, 0x4000_0000, ...)`.
5. Restore GIC state, EL1 ICC registers, vCPU system/GP/SIMD registers, and PL011 / VirtIO-vsock / VirtIO-blk states.
6. **Fix Virtual Timer Drift:** Rebase `vtimer_offset = saved_vtimer_offset + (current_host_ticks - snapshot_host_ticks)`.
7. **Inject Fresh Entropy, Wall-Clock Time, and Command Payload:** Generate 64 bytes via `getentropy(2)` and UTC `CLOCK_REALTIME`; deliver `WakePacket` over `virtio-vsock` (or M1 mailbox/UART fallback) and synchronize GIC interrupts.
8. Put host terminal into raw mode (interactive TTY via RAII `RawTerminalGuard` + panic hook) and enter `hv_vcpu_run()`, streaming `stdin`, `stdout`, `stderr`, signals, and `SIGWINCH`.
9. On guest completion (`VS_FRAME_EXIT` / `ExitPacket` / PSCI `SYSTEM_OFF`), flush backing disk/outputs, restore host `termios`, print any `--keep-disk` clone path to `stderr`, and exit with the exact guest exit code.

---

## 3. Snapshot Format (`~/.cowsh/`)

All runtime artifacts live under `$COWSH_HOME` (default `~/.cowsh/`).

```text
~/.cowsh/
├── kernels/
│   └── linux-arm64/
│       ├── Image                 # Uncompressed ARM64 Linux kernel
│       ├── initramfs.cpio.gz     # BusyBox + cowsh-init
│       └── SHA256SUMS            # Verified on download
├── snapshots/
│   └── default/                  # Named snapshots
│       ├── manifest.json         # Format/device/GIC compatibility, SHA-256 hashes, optional disk metadata
│       ├── base.mem              # Sparse guest RAM (mapped MAP_PRIVATE on thaw)
│       ├── base.state            # COWSHST6 vCPU, vTimer, GIC, mailbox, PL011, and VirtIO state
│       └── base.ext4             # Optional base ext4 image (cloned via APFS clonefile on thaw)
├── run/                          # Coordinator socket, PID, and lock files when pool mode is active
└── tmp/                          # Preserved `--keep-disk` clones (`run-*.ext4`; non-kept clones are unlinked on open)
```

### Current `base.state` Format (`COWSHST6`)

The active format is version 6 (`COWSHST6`, device layout version 3). It encodes guest RAM size, freeze timestamp, timer offset/mask, vCPU count (`1`), GP/SIMD/FPCR/FPSR registers, supported mutable system registers, writable EL1 ICC registers, raw GICv3 distributor/redistributor state bytes, optional mailbox IPA, both PL011 UART states, `VirtioVsockSnapshot` (feature negotiation + rx/tx split virtqueue state + active guest port/credits), optional `VirtioBlkSnapshot` (when `base.ext4` is attached), and a trailing CRC32 checksum. The manifest records format/device-layout/VMM/GIC compatibility and SHA-256 digests for `base.mem`, `base.state`, and optional `base.ext4`. Legacy `COWSHST1`–`COWSHST5` snapshots are cleanly rejected with instructions to regenerate via `cowsh freeze <name> --force`.
