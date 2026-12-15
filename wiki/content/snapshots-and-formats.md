---
title: Snapshots & Binary Formats
subtitle: $COWSH_HOME layout, transactional atomic publishing, manifest.json compatibility rules, sparse base.mem, and COWSHST7 state encoding
applies_to: cowsh v0.4.1
platform: APFS / POSIX Filesystem
crates: crates/cowsh-vmm/src/{snapshot.rs, memory.rs, sha256.rs}
protocol: COWSHST7 · format_version=7 · device_layout_version=4
keywords: [snapshot, COWSHST7, manifest.json, base.mem, base.state, base.ext4, mincore, renamex_np, flock, O_NOFOLLOW, crc32, sha256, smp]
related:
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - cli-reference | CLI & Environment Reference
---

Each saved snapshot lives in a self-contained directory under `$COWSH_HOME/snapshots/<name>/`. Restores open it strictly read-only under a shared advisory `flock`, checking digests and compatibility before mapping guest memory.

## Runtime directory structure

```text
~/.cowsh/
├── default-snapshot           # Optional active default snapshot name (set via `cowsh distro use`)
├── kernels/linux-arm64/       # Downloaded Linux 6.12.11 Image + initramfs.cpio.gz + SHA256SUMS
├── snapshots/
│   ├── .freeze-<name>.lock    # Exclusive/shared flock(2) coordination inode
│   └── default/
│       ├── manifest.json      # Compatibility schema + SHA-256 digests + disk metadata
│       ├── base.mem           # Sparse 16 KiB-page RAM file (~29 MiB used of 128 MiB virtual)
│       ├── base.state         # Binary COWSHST7 per-vCPU, GICv3, PL011, and VirtIO snapshot
│       └── base.ext4          # Optional ext4 disk image cloned per run via APFS fclonefileat(2)
├── run/                       # Worker pool socket, PID, and lock files
└── tmp/                       # Preserved `--keep-disk` clones (regular clones unlink on open)
```

## Atomic writes, locks & symlink defense

Snapshot writes in `crates/cowsh-vmm/src/snapshot.rs` guarantee readers never see half-written artifacts:

* **Exclusive writer lock:** `cowsh freeze` and `cowsh snapshot rm` acquire `LOCK_EX` on `.freeze-<name>.lock`, serializing against concurrent writers while `cowsh` thaw acquires `LOCK_SH`.
* **Staging & swap:** Files are written and `fsync`ed inside a private `.staging-*` sibling guarded by `StagingDirGuard` (automatic cleanup on any failure). On `--force` replacement, macOS `renamex_np(..., RENAME_SWAP)` swaps the live directory atomically before moving the old directory to `.trash-*` and deleting it.
* **No-symlink opening:** Snapshot readers open a directory descriptor and resolve `manifest.json`, `base.mem`, `base.state`, and optional `base.ext4` via `openat(dir_fd, ..., O_NOFOLLOW | O_CLOEXEC)`, rejecting symlinked components before touching Hypervisor.
* **Sparse `base.mem`:** During freeze, `mincore(2)` detects untouched zero pages and leaves them as filesystem holes (`ftruncate`), storing `128 MiB` logical guest RAM in roughly `29 MiB` on disk.

## Compatibility manifest (`manifest.json`)

Every snapshot stores explicit compatibility metadata (`format_version = 7`, `device_layout_version = 4`) alongside SHA-256 digests so VMM upgrades or mismatched GIC/kernel topologies fail cleanly with a clear upgrade prompt. Plain auto-bootstrapped `default` snapshots refresh automatically when outdated, while named or customized legacy `COWSHST1`–`COWSHST6` snapshots are rejected cleanly with instructions to run `cowsh freeze <name> --force`.

<details>
<summary>Expand full manifest.json schema example</summary>

```json
{
  "format_version": 7,
  "vmm_version": "0.3.0",
  "architecture": "arm64",
  "host_os_minimum": "15.0",
  "memory_page_size": 16384,
  "ram_size": 134217728,
  "vcpu_count": 4,
  "gic_version": 3,
  "device_layout_version": 4,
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

</details>

## Binary state wire format (`COWSHST7`)

`base.state` uses little-endian binary framing (`MAX_STATE_BYTES = 16 MiB`) verified both by full-file **SHA-256** in `manifest.json` and a trailing slice-by-8 **CRC-32** checksum over the payload.

| Sequence | Field | Encoding & validation |
| :--- | :--- | :--- |
| Header | `magic`, `version` | `b"COWSHST7"`, `u32` (`7`) |
| Machine & Count | `ram_size`, `host_freeze_tick`, `mailbox_ipa`, `vcpu_count` | Page-aligned RAM; `mailbox_ipa` (`0` or 4 KiB-aligned inside RAM); `1 <= vcpu_count <= 8` |
| Shared GIC & UARTS | `gic_blob`, `uart0`, `uart1` | Serialized GICD/GICR distributor/redistributor state + fixed PL011 UART states |
| Per-vCPU Entries | `vcpus[0..vcpu_count]` (`VcpuSnapshotEntry`) | Per-core `online`, `vtimer_offset`, `vtimer_masked`, `33 x u64` GP/PC/CPSR, `32 x u128` SIMD, `fpcr`/`fpsr`, mutable sysregs (`<= 4096`), EL1 ICC regs (`<= 256`) |
| VirtIO Devices | `vsock`, `blk`, `net` | Optional `VirtioVsockSnapshot` (3 queues), `VirtioBlkSnapshot`, & `VirtioNetSnapshot` (RX/TX queues) |
| Integrity | `crc32` | `u32` LE IEEE CRC-32 across all preceding bytes |

> [!NOTE]
> CRC-32 guards against accidental file truncation, while SHA-256 verifies file integrity across `base.mem`, `base.state`, and `base.ext4`. Treat snapshots as executable machine state: only restore bundles from trusted sources.
