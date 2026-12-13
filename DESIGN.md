# cowsh: Complete Technical Design and Architecture

**Repository:** `github.com/suhaibbinyounis/cowsh`  
**Target Platform:** macOS 15.0+ (Sequoia or newer) on Apple Silicon (M1 / M2 / M3 / M4+)  
**Core Language:** Rust (Host VMM + CLI + Guest `/init` agent)  
**License:** Apache-2.0

## Current implementation status

This document contains the current execution model and some future design sketches. The current `0.1.2-dev` source supports one ARM64 vCPU, GICv3, two emulated PL011 UARTs, a `COWSHST4` snapshot, and an optional one-shot worker pool. It does not currently implement VirtIO devices, persistent root disks, APFS `clonefile` storage, multiple vCPUs, or networking. The VirtIO address range and disk/transport flows below are reserved or planned; they are not active guest devices. Current snapshot fields and compatibility checks are defined in `crates/cowsh-vmm/src/snapshot.rs`.

`cowsh freeze` currently boots the bundled Linux guest to its waiting `/init` state and snapshots it. It does not yet provide a workflow for freezing arbitrary user-prepared runtimes such as Python, PostgreSQL, or compiler caches.

---

## 1. The Core Idea

Every Linux workflow on macOS today forces a bad trade-off between speed and isolation:

| Existing Category | Examples | Core Flaw |
| :--- | :--- | :--- |
| **Always-on pet VM** | Docker Desktop, OrbStack, Lima, Colima | Fast to exec into, but burns background RAM, shares one kernel across workloads, and accumulates dirty state over weeks. |
| **Cold-boot microVM** | Apple `container`, `vfkit`, `libkrun` | Clean per-invocation kernel isolation, but pays a 250 to 500 ms cold boot tax on every run and wipes live runtime memory (Python, Node, JVM, DB caches) on exit. |

**`cowsh` breaks this trade-off by stopping kernel boot completely on normal runs.**

Instead of wrapping Apple's high-level `Virtualization.framework`, `cowsh` builds an ARM64 Virtual Machine Monitor directly on Apple's **`Hypervisor.framework`**.

Because the `cowsh` process directly owns the guest's physical memory buffer:

1. **Boot once (`cowsh freeze`):** Boot the bundled ARM64 Linux guest to its clean waiting state. Freeze guest RAM, the supported vCPU and SIMD/FP registers, virtual timer state, GICv3 state, and the two PL011 device states.
2. **Thaw by Copy-on-Write (`cowsh`):** Map the frozen RAM file with `mmap(..., MAP_PRIVATE)`, restore the captured CPU and GICv3 state, rebase the virtual timer, inject fresh entropy and the command payload, and call `hv_vcpu_run`.
3. **Vanish cleanly:** Untouched memory pages remain shared in the macOS page cache across parallel `cowsh` instances. Only 16 KB host pages that the guest actually modifies allocate private RAM. When the command exits, the process dies and every dirty page disappears.

### Why This Is Better Than Existing Tools

- **Dedicated Linux kernel per command** with zero background daemon and zero idle RAM.
- **Live memory caching:** `cowsh` snapshots guest RAM. The current `freeze` workflow captures the waiting guest `/init`; freezing arbitrary preloaded application runtimes is future work.
- **Native Unix composition:** Works like a normal shell (`cowsh`, `cowsh -c "..."`, stdin/stdout pipes, real exit codes) rather than a VM manager you SSH into.
- **Zero Apple Developer Account needed to build from source:** By using `com.apple.security.hypervisor` and avoiding Apple's restricted `com.apple.vm.networking` entitlement, any developer can compile and ad-hoc sign `cowsh` locally with zero paid certificates.

---

## 2. How It Works End-to-End

### 2.1 Execution Modes

`cowsh` operates in two distinct lifecycle paths:

1. **Freeze Path (`cowsh freeze [name]`):** Cold-boots the bundled ARM64 Linux kernel, waits for `/init` to prepare its control channel, pauses execution, and writes `base.mem`, `base.state`, and `manifest.json`.
2. **Thaw Path (`cowsh [flags] [-c cmd]`):** Maps frozen RAM copy-on-write, restores the supported CPU and GIC state, rebases the virtual timer, injects fresh entropy, wall time, and the command payload, then runs the already-waiting guest `/init` and returns its exit code.

### 2.2 Guest Physical Address (IPA) Memory Map

Apple Silicon manages host virtual memory in **16 KB pages**. Every guest memory region and MMIO window in `cowsh` is aligned to at least 16 KB (and 64 KB or 2 MB where required by GICv3 or the Linux ARM64 boot protocol).

| IPA Start | Size | Device / Purpose | Notes |
| :--- | :--- | :--- | :--- |
| `0x0800_0000` | Queried via `hv_gic_get_distributor_size` (typ. 64 KB) | **GICv3 Distributor (GICD)** | Managed natively by Apple `Hypervisor.framework` |
| `0x080A_0000` | Queried via `hv_gic_get_redistributor_region_size` (typ. 128 KB / vCPU) | **GICv3 Redistributor (GICR)** | Managed natively by Apple `Hypervisor.framework` |
| `0x0900_0000` | 16 KB (active registers in first 4 KB) | **PL011 UART 0 (`ttyAMA0`)** | Interactive shell / command stdout, stderr, stdin. SPI 1 (INTID 33) |
| `0x0901_0000` | 16 KB (active registers in first 4 KB) | **PL011 UART 1 (`ttyAMA1`)** | Dedicated guest-to-host control channel for Milestone 001 (freeze signal, wake packet, entropy seed, exit code). SPI 2 (INTID 34) |
| `0x0A00_0000` | 8 x 16 KB reserved slots (`0x0A00_0000` to `0x0A01_FFFF`) | **Reserved for future VirtIO-MMIO devices** | Not currently exposed in the FDT or emulated |
| `0x4000_0000` | Configurable (default 128 MB = `0x0800_0000`) | **Guest RAM** | Mapped via `hv_vm_map` with `HV_MEMORY_READ \| HV_MEMORY_WRITE \| HV_MEMORY_EXEC` |

#### Layout Inside Guest RAM (`0x4000_0000` to `0x4800_0000` for 128 MB default)

| Offset from `RAM_BASE` | Guest Physical Address | Contents |
| :--- | :--- | :--- |
| `+ text_offset` (from `Image` header) | `0x4000_0000` or `0x4020_0000` | Uncompressed ARM64 Linux `Image` (2 MB aligned) |
| `+ 0x0600_0000` | `0x4600_0000` | `initramfs.cpio` (or `.cpio.gz`), passed to Linux via FDT `/chosen` |
| `+ 0x07E0_0000` | `0x47E0_0000` | Flattened Device Tree (FDT / `.dtb`, 8-byte aligned, max 2 MB) |

### 2.3 Why Two PL011 UARTs for Milestone 001 (Zero Kernel Patches)

A classic pitfall when building a custom VMM is trying to execute an ARM64 `HVC` instruction from Linux userspace (`/init` runs in EL0, which traps as an illegal instruction if it runs `HVC`). Writing a custom out-of-tree Linux kernel driver breaks kernel portability.

`cowsh` solves this cleanly with **zero kernel modifications**:

- **Milestone 001:** Expose two standard ARM PL011 UARTs (`ttyAMA0` for user I/O, `ttyAMA1` as a private binary control channel). Upstream Linux already includes `CONFIG_SERIAL_AMBA_PL011=y`.
  - During `cowsh freeze`, guest `/init` mounts `/proc`, `/sys`, `/dev`, prepares the environment, writes the 8-byte magic token `COWSHFRZ` to `/dev/ttyAMA1`, and immediately blocks in `read()` on `/dev/ttyAMA1`.
  - When the host PL011-1 MMIO emulator sees the final byte of `COWSHFRZ`, it finishes advancing `PC += 4` for that MMIO store instruction, stops the vCPU loop, and snapshots the machine right at that clean quiescent point.
  - On `cowsh` thaw, before calling `hv_vcpu_run`, the host pre-loads a binary `WakePacket` (fresh 64-byte CSPRNG seed, current UTC Unix timestamp, command mode `interactive | exec`, argv/env, and host terminal rows/cols) into PL011-1's RX FIFO and asserts SPI 2.
  - The thawed guest wakes up immediately inside its `read()` on `/dev/ttyAMA1`, seeds `/dev/urandom`, sets the system clock, sets PTY size, executes the command or shell on `/dev/ttyAMA0`, writes an `ExitPacket` (with exact integer exit status) back to `/dev/ttyAMA1`, and invokes `reboot(LINUX_REBOOT_CMD_POWER_OFF)` (which triggers PSCI `SYSTEM_OFF`).
- **Milestone 002:** Swap the control and I/O transport cleanly to `virtio-vsock` (standard upstream `CONFIG_VIRTIO_VSOCKETS=y`) for multi-megabyte/sec binary streaming, clean separation of `stdout` vs `stderr`, out-of-band `SIGWINCH` window resize, and signal forwarding (`SIGINT`, `SIGTERM`), while keeping the exact same `WakePacket` / `ExitPacket` protocol.

### 2.4 Exact Cold Boot & Freeze Sequence (`cowsh freeze`)

1. **Create VM & GIC (Strict Apple Ordering):**
   - `hv_vm_config_create()` -> `hv_vm_create(vm_config)`
   - `hv_gic_config_create()` -> set distributor base (`0x0800_0000`) and redistributor base (`0x080A_0000`) -> `hv_gic_create(gic_config)`
   - **Rule:** `hv_gic_create` MUST be called after `hv_vm_create` and before `hv_vcpu_create`, or macOS returns an error.
2. **Allocate & Map RAM:**
   - Allocate 128 MB anonymous page-aligned buffer via `mmap(NULL, size, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)`.
   - Call `hv_vm_map(ram_ptr, 0x4000_0000, size, HV_MEMORY_READ|HV_MEMORY_WRITE|HV_MEMORY_EXEC)`.
3. **Load Linux Kernel (`Image`), Initramfs, and FDT:**
   - Parse the 64-byte ARM64 `Image` header: verify magic `0x644d5241` (`"ARM\x64"`) at offset `0x38`, read `text_offset` at offset `0x08`.
   - Copy `Image` into `RAM_BASE + text_offset`.
   - Copy `initramfs` into `RAM_BASE + 0x0600_0000`.
   - Generate FDT blob in memory describing:
     - `/cpus/cpu@0` (`compatible = "arm,arm-v8"`, `enable-method = "psci"`, `reg = <0>`)
     - `/memory@40000000` (`reg = <0 0x40000000 0 0x08000000>`)
     - `/intc@8000000` (`compatible = "arm,gic-v3"`, distributor + redistributor ranges)
     - `/timer` (`compatible = "arm,armv8-timer"`, PPI interrupts 13, 14, 11, 10)
     - `/psci` (`compatible = "arm,psci-0.2"`, `method = "hvc"`)
     - `/pl011@9000000` and `/pl011@9010000` (`compatible = "arm,pl011", "arm,primecell"`, clock node, SPIs 1 and 2)
     - `/chosen` (`bootargs = "console=ttyAMA0 earlycon=pl011,0x09000000 quiet loglevel=1 panic=-1 rdinit=/init"`, `linux,initrd-start`, `linux,initrd-end`)
   - Copy FDT blob into `RAM_BASE + 0x07E0_0000`.
4. **Initialize vCPU 0:**
   - `hv_vcpu_create(&vcpu, &exit_info, vcpu_config)`
   - Set `MPIDR_EL1` = `0x8000_0000` (required for GICv3 affinity routing).
   - Set `X0` = `0x47E0_0000` (FDT IPA), `X1` = `0`, `X2` = `0`, `X3` = `0`.
   - Set `PC` = `0x4000_0000 + text_offset`.
   - Set `CPSR` = `0x3c5` (EL1h with D/A/I/F interrupts masked).
5. **Run vCPU Loop:**
   - Call `hv_vcpu_run(vcpu)`.
   - Inspect `exit_info.reason`:
     - `HV_EXIT_REASON_EXCEPTION`: Decode ESR_EL2 Exception Class (`EC = (syndrome >> 26) & 0x3F`):
       - `EC == 0x24` (Data Abort from lower EL / MMIO): Read `physical_address`, decode ISS (write vs read, access size 1/2/4/8 bytes, target register `SRT`), dispatch to PL011-0 or PL011-1, advance `PC += 4`. VirtIO handling is planned and is not implemented.
       - `EC == 0x16` (HVC64): Handle PSCI calls (`PSCI_VERSION = 0x84000000`, `SYSTEM_OFF = 0x84000008`, `SYSTEM_RESET = 0x84000009`, `PSCI_FEATURES = 0x8400000A`). Note: ARM hardware already advances `PC` on `HVC`.
       - `EC == 0x01` (WFI / WFE trapped): Wait on host stdin/event condvar until an interrupt is ready, then resume.
     - `HV_EXIT_REASON_VTIMER_ACTIVATED`: Inject virtual timer PPI into GIC and unmask when serviced.
     - `HV_EXIT_REASON_CANCELED`: Host thread requested exit via `hv_vcpus_exit` (e.g., stdin byte arrived while vCPU was waiting). Inject SPI and continue.
6. **Serialize Snapshot on Freeze Trigger:**
   - When PL011-1 receives `COWSHFRZ`:
     - Write raw guest RAM (`128 MB`) to `~/.cowsh/snapshots/<name>/base.mem`.
     - Query `hv_gic_state_create()` -> `hv_gic_state_get_size()` -> `hv_gic_state_get_data()` to capture complete GICv3 distributor/redistributor state, plus GIC ICC CPU system registers (`hv_gic_get_icc_reg`).
     - Capture all general registers (`X0`..`X30`, `PC`, `CPSR`), supported mutable system registers, all 32 SIMD/FP registers (`Q0`..`Q31`, `FPCR`, `FPSR`), virtual timer offset/mask, and current host monotonic counter.
     - Capture GIC state, saved writable EL1 ICC registers, optional mailbox IPA, and PL011 control/mask/baud registers. There are no VirtIO device descriptors in the current format.
     - Write `base.state` (versioned binary blob with magic header + CRC32 checksum) and `manifest.json` atomically via temp file + `rename(2)`.

### 2.5 Exact Copy-on-Write Thaw Sequence (`cowsh`)

1. Open `~/.cowsh/snapshots/<name>/base.mem` read-only (`O_RDONLY`).
2. Call `mmap(NULL, mem_size, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0)`.
3. Persistent root disks and APFS `clonefile` are not currently supported.
4. Initialize `hv_vm_create` -> `hv_gic_create` -> `hv_vcpu_create` -> `hv_vm_map(mmap_ptr, 0x4000_0000, ...)`.
5. Restore GIC state (`hv_gic_set_state`), GIC ICC CPU system registers (`hv_gic_set_icc_reg`), and all vCPU registers, system registers, and SIMD/FP registers from `base.state`.
6. **Fix Virtual Timer Drift:**
   - Compute `delta = current_host_ticks - snapshot_host_ticks`.
   - Call `hv_vcpu_set_vtimer_offset(vcpu, saved_vtimer_offset + delta)`.
7. **Inject Fresh Entropy, Wall-Clock Time, and Command Payload:**
   - Generate 64 cryptographic bytes on macOS via `getentropy(2)`.
   - Read current UTC `CLOCK_REALTIME` from macOS.
   - Pack `WakePacket` into PL011-1 RX FIFO and synchronize its interrupt line with the GIC before guest execution.
8. Put host terminal into raw mode (if interactive TTY, saving original `termios` with an RAII Drop guard + panic hook).
9. Start host stdin reader thread and enter `hv_vcpu_run`.
10. On guest `ExitPacket` + PSCI `SYSTEM_OFF`, restore host `termios` and exit with the exact guest exit code.

---

## 3. Snapshot Format (`~/.cowsh/`)

All runtime artifacts live under `$COWSH_HOME` (default `~/.cowsh/`).

```text
~/.cowsh/
├── config.toml                   # Default RAM size, default snapshot name, kernel channel
├── kernels/
│   └── linux-arm64/
│       ├── Image                 # Uncompressed ARM64 Linux kernel
│       ├── initramfs.cpio.gz     # BusyBox + cowsh-init
│       └── SHA256SUMS            # Verified on download
├── snapshots/
│   └── default/
│       ├── manifest.json         # Version, compatibility, hashes, RAM size, kernel/initrd identity
│       ├── base.mem              # Guest RAM (mapped MAP_PRIVATE on thaw)
│       └── base.state            # COWSHST4 vCPU, vTimer, GIC, mailbox, and PL011 state
└── run/                          # Coordinator socket, PID, and lock files when pool mode is active
```

### Current `base.state` Format

The active format is version 4 (`COWSHST4`), not the historical version-1 sketch formerly shown here. It encodes one vCPU's 33 general registers, 32 SIMD/FP registers, FPCR/FPSR, supported mutable system registers, supported EL1 ICC registers, GIC state bytes, both PL011 states, an optional mailbox IPA, guest RAM size, timer offset/mask, and a CRC32. The manifest records format/device/GIC compatibility and SHA-256 hashes for memory and state files. The authoritative encoder/decoder and manifest definitions live in `crates/cowsh-vmm/src/snapshot.rs`.

The format has no VirtIO device records or root disk. The current implementation rejects older `COWSHST1` through `COWSHST3` state files and requires a new freeze.
