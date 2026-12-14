---
title: Snapshots & Binary Formats
subtitle: $COWSH_HOME layout, transactional atomic publication, manifest.json compatibility rules, sparse base.mem, and COWSHST6 binary specification
infobox_title: Snapshot Format
applies_to: cowsh v0.2.0
platform: APFS / POSIX filesystem
crates: crates/cowsh-vmm/src/{snapshot.rs, memory.rs, sha256.rs}
protocol: COWSHST6 · format_version=6 · device_layout_version=3
keywords: [snapshot, COWSHST6, manifest.json, base.mem, base.state, base.ext4, mincore, renamex_np, RENAME_SWAP, flock, O_NOFOLLOW, crc32, sha256]
related:
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - cli-reference | CLI & Environment Reference
---

Every named `cowsh` snapshot is stored as a self-contained, immutable directory under `$COWSH_HOME/snapshots/<name>/`. Both daemonless thaws and pre-warmed pool workers treat these directories as read-only baselines, protected by POSIX file locks, symlink rejection, SHA-256 content verification, and atomic directory publication.

## Runtime directory tree (`$COWSH_HOME`)

```text
~/.cowsh/
├── kernels/
│   └── linux-arm64/
│       ├── Image                 # Uncompressed ARM64 Linux 6.12.11 kernel
│       ├── initramfs.cpio.gz     # BusyBox + static aarch64-unknown-linux-musl cowsh-init
│       └── SHA256SUMS            # Verified during base bundle download
├── snapshots/
│   ├── .freeze-<name>.lock       # Advisory flock(2) lock inode (shared readers / exclusive writers)
│   └── default/                  # Published snapshot directory
│       ├── manifest.json         # Compatibility metadata + SHA-256 hashes
│       ├── base.mem              # Sparse host-page guest RAM image (MAP_PRIVATE on thaw)
│       ├── base.state            # Binary COWSHST6 state + CRC32 trailer
│       └── base.ext4             # Optional base ext4 image (cloned via fclonefileat on thaw)
├── run/                          # Pool coordinator Unix sockets, PID files, and pool locks
└── tmp/                          # Preserved `--keep-disk` clones (`run-*.ext4`; non-kept clones unlink immediately)
```

## Transactional write & atomic replacement

Writing or overwriting a snapshot in `crates/cowsh-vmm/src/snapshot.rs` is strictly transactional:

1. **Exclusive lock:** Writer acquires `LOCK_EX` on `$COWSH_HOME/snapshots/.freeze-<name>.lock`. Concurrent `cowsh freeze` or `snapshot rm` calls serialize behind it, while `cowsh` restores acquire `LOCK_SH`.
2. **Unique staging directory:** Staging files (`base.mem`, sparse zero-page holes, `base.state`, optional `base.ext4`, `manifest.json`) are written and `fsync`ed inside a private hidden `.staging-*` sibling guarded by `StagingDirGuard` (automatic cleanup on any error or unwind).
3. **Self-validation before publish:** Staging payloads are closed and checked before becoming visible at the target path.
4. **Atomic publish or replacement (`--force`):**
   * On first creation, `rename` / `renamex_np(..., RENAME_EXCL)` publishes the staging directory directly.
   * On `--force` replacement, macOS `renamex_np(staging, target, RENAME_SWAP)` atomically swaps the live directory with staging so concurrent processes opening `target` never observe half-written files, then moves the superseded tree to a unique `.trash-*` path and deletes it.
5. **Symlink defense (`O_NOFOLLOW`):** Opening a snapshot resolves the snapshot directory FD and opens each member (`manifest.json`, `base.mem`, `base.state`, optional `base.ext4`) via `openat(dir_fd, ..., O_NOFOLLOW | O_CLOEXEC)` so symlinked or swapped components are rejected before VM execution.

## Sparse `base.mem` writer

Even when a VM is configured with `128 MiB` (or up to `16 GiB`) of guest RAM, Linux only dirties a fraction of pages before `/init` quiesces. `cowsh` inspects host page residency via `mincore(2)` and skips writing contiguous untouched / all-zero 16 KiB host pages, creating a **sparse file** with `ftruncate` to preserve logical size (`128 MiB` virtual / **`~28 MiB`** physical on disk in the `v0.2.0` M4 baseline).

## Compatibility schema (`manifest.json`)

Every `manifest.json` binds the snapshot explicitly to the VMM version, kernel/initrd identity, topology, GIC sizing, and device layout that generated it (`SNAPSHOT_FORMAT_VERSION = 6`, `DEVICE_LAYOUT_VERSION = 3`):

```json
{
  "format_version": 6,
  "vmm_version": "0.2.0",
  "architecture": "arm64",
  "host_os_minimum": "15.0",
  "memory_page_size": 16384,
  "ram_size": 134217728,
  "vcpu_count": 1,
  "gic_version": 3,
  "device_layout_version": 3,
  "gic": {
    "distributor_size": 65536,
    "redistributor_size": 131072,
    "spi_base": 32,
    "spi_count": 64,
    "vtimer_intid": 27
  },
  "created_at_unix": 1797226500,
  "memory_file": "base.mem",
  "memory_sha256": "...",
  "state_file": "base.state",
  "state_sha256": "...",
  "kernel_sha256": "...",
  "initramfs_sha256": "...",
  "kernel_file": "Image",
  "initrd_file": "initramfs.cpio.gz",
  "disk_file": "base.ext4",
  "disk_sha256": "...",
  "disk_size": 67108864
}
```

When restoring, `cowsh` validates architecture, `memory_page_size`, `ram_size` alignment, `vcpu_count == 1`, `gic_version == 3`, `device_layout_version == 3`, live `GicParams` equality (`distributor_size`, `redistributor_size`, `spi_base`, `spi_count`, `vtimer_intid`), SHA-256 digests of `base.mem`, `base.state`, and optional `base.ext4`.

> [!NOTE]
> `disk_file`, `disk_sha256`, and `disk_size` are omitted from `manifest.json` (`skip_serializing_if = "Option::is_none"`) for initramfs-only snapshots without attached block storage.

## Binary `base.state` wire format (`COWSHST6`)

`base.state` uses little-endian encoding capped at `MAX_STATE_BYTES = 16 MiB` and protected by a trailing IEEE CRC-32 checksum over all preceding bytes (plus full-file SHA-256 in `manifest.json`):

| Sequence | Field | Binary type / encoding | Notes & validation bounds |
| :--- | :--- | :--- | :--- |
| 1 | `magic` | `[u8; 8]` = `b"COWSHST6"` | Versions `COWSHST1`–`COWSHST5` trigger clean upgrade error directing `cowsh freeze <name> --force`. |
| 2 | `version` | `u32` LE (`6`) | Must equal `SNAPSHOT_FORMAT_VERSION` (`6`). |
| 3 | `ram_size` | `u64` LE | Must be non-zero and host 16 KiB aligned. |
| 4 | `host_freeze_tick` | `u64` LE | Host `mach_absolute_time()` captured at freeze for vTimer rebase. |
| 5 | `vtimer_offset` | `u64` LE | Hypervisor vCPU virtual timer offset at quiesce. |
| 6 | `vtimer_masked` | `u8` (`0` \| `1`) | Saved Hypervisor virtual timer interrupt mask flag. |
| 7 | `mailbox_ipa` | `u64` LE (`0` or guest IPA) | Non-zero IPA must be 4 KiB-aligned within `[RAM_BASE, RAM_BASE + ram_size)`. |
| 8 | `vcpu_count` | `u32` LE (`1`) | Only single-vCPU (`1`) snapshots supported in `v0.2.0`. |
| 9 | `gp_regs` | `33 × u64` LE | General-purpose ARM64 registers (`X0..X30`, `SP`/`XZR`, `PC`, `CPSR`). |
| 10 | `simd_regs` | `32 × u128` LE + `fpcr` (`u64`), `fpsr` (`u64`) | Full NEON/SIMD state (`Q0..Q31`) + control/status registers. |
| 11 | `sys_regs` | `u32` count (`<= 4096`) + `(id: u32, val: u64)` list | Supported mutable ARM64 system registers including vTimer ctl/cval. |
| 12 | `icc_regs` | `u32` count (`<= 256`) + `(id: u32, val: u64)` list | Writable EL1 GICv3 CPU-interface (`ICC_*`) registers. |
| 13 | `gic_blob` | `u32` byte len + `[u8; len]` | Opaque `Hypervisor.framework` `hv_gic_state` serialized GICD/GICR state. |
| 14 | `uart0`, `uart1` | Fixed `Pl011State` records | PL011 registers and FIFO state for `ttyAMA0` and `ttyAMA1`. |
| 15 | `vsock` | `u8` presence (`0` \| `1`) + `VirtioVsockSnapshot` | Feature negotiation bits, status, interrupt state, and `3` split virtqueues (RX/TX/Event). |
| 16 | `blk` | `u8` presence (`0` \| `1`) + `VirtioBlkSnapshot` | Feature negotiation bits, status, interrupt state, and single block virtqueue state (only present if `base.ext4` attached). |
| 17 | `crc32` | `u32` LE | CRC-32 computed via slice-by-8 over bytes `0..(len - 4)`. |

## Snapshot integrity vs. trust model

CRC-32 detects accidental file truncation or bit-flips in `base.state`, while **SHA-256** digests in `manifest.json` verify exact file contents across `base.mem`, `base.state`, and `base.ext4`. Remember, however, that restoring untrusted external snapshots without verifying provenance allows the snapshot author to control initial guest code execution — inspect and trust any externally obtained `COWSH_BASE_URL` or snapshot directory before running it.
