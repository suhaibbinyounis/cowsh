---
title: Copy-on-Write Storage & Rootfs
subtitle: Pure-Rust sparse ext4 image formatter, VirtIO-MMIO block device, APFS fclonefileat(2) per-run cloning, --keep-disk, and DataMount vs. ChrootRootfs
infobox_title: Storage Subsystem
applies_to: cowsh v0.2.0
platform: APFS (with non-APFS copy fallback) · Linux ext4/ext2
crates: crates/cowsh-vmm/src/{ext4.rs, disk.rs, devices/virtio_blk.rs} · guest/cowsh-init
protocol: virtio-blk (Slot 1 · 0x0A00_4000 · SPI 17)
keywords: [ext4, disk, clonefile, fclonefileat, apfs, virtio-blk, chroot, rootfs, keep-disk, DataMount, ChrootRootfs, workspace]
related:
  - cli-reference | CLI & Environment Reference
  - snapshots-and-formats | Snapshots & COWSHST6
  - worker-pool | Pre-Warmed Worker Pool
---

`cowsh` extends Copy-on-Write isolation from guest RAM (`base.mem` via `MAP_PRIVATE`) to writable Linux filesystems using **APFS `fclonefileat(2)` / `clonefile(2)`** paired with an emulated VirtIO-MMIO block device (`virtio-blk`). Because cloning occurs instantaneously on APFS extent metadata, unmodified gigabytes of packages or toolchains remain shared on disk while writes stay completely isolated to a single invocation.

## Pure-Rust sparse `ext4` creation (`ext4.rs`)

Because macOS does not ship `e2fsprogs` (`mkfs.ext4`) by default, `crates/cowsh-vmm/src/ext4.rs` generates sparse Linux-mountable ext4 images (`ext2 Dynamic Rev`, no journal overhead) natively with zero external tools:

* **Supported sizes:** `1 MiB` (`1024 * 1024` bytes) up to `64 GiB` (`64 * 1024 * 1024 * 1024`), 512-byte aligned (`validate_disk_size()`).
* **Geometry:** `4 KiB` (`4096`) blocks, `256`-byte inodes, `SPARSE_SUPER | LARGE_FILE | FILETYPE`, pre-populated `/` and `/lost+found` directories, fresh random UUID (`getentropy(2)`).
* **Sparseness:** Only block bitmaps, group descriptors, inode tables, and initial directory blocks are written; unallocated regions stay APFS sparse holes on disk.

Create a standalone image directly or bake an empty scratch disk straight into a snapshot:

```bash
# Option A: Create standalone sparse ext4 file for cold mutations or rootfs building
cowsh disk create project.ext4 --size 512

# Option B: Create & bake an inline 256 MiB ext4 data disk directly inside a snapshot
cowsh freeze dev --disk-size 256
```

## Per-run APFS cloning & unlink-on-open invariant (`disk.rs`)

When executing a snapshot that contains `base.ext4`:

1. `crates/cowsh-vmm/src/disk.rs::clone_disk_for_run` verifies the backing file with `O_NOFOLLOW` (rejecting symlinked `base.ext4`) and calls macOS `fclonefileat(src_fd, tmp_dir_fd, dst_name, 0)` inside `$COWSH_HOME/tmp/`. On non-APFS or cross-device filesystems (`EXDEV | ENOTSUP | EINVAL`), it transparently falls back to streaming file copy.
2. It opens the cloned file `O_RDWR | O_NOFOLLOW | O_CLOEXEC`.
3. **Unless `--keep-disk` was requested**, it immediately calls `fs::remove_file(&dst_path)` while holding the open file descriptor. Because the directory entry is already unlinked, **even a `SIGKILL` of the host process leaves zero temporary `.ext4` files on disk**.
4. `VirtioBlk` (`VIRTIO_ID_BLK = 2`) attaches the descriptor in VirtIO Slot 1 (`0x0A00_4000`, `SPI 17 / INTID 49`), advertising `VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH`. Block size is `4096` and requests execute via positioned `FileExt::read_exact_at` / `write_all_at` + `sync_data`/`sync_all` flushes.

## Preserving mutations with `--keep-disk`

Pass `--keep-disk` to inspect or retain changes written by a single isolated run:

```bash
cowsh -s dev --keep-disk -c "echo artifact > /workspace/result.txt"
```

When `--keep-disk` is active:
* Execution bypasses the standby worker pool (`main.rs` runs direct thaw with a fresh kept APFS clone).
* On guest exit, `cowsh-init` calls `sync()`, unmounts `/mnt` (plus bind mounts cleanly), calls `sync()`, and `VirtioBlk::detach_and_flush()` invokes `sync_all()` so all filesystem metadata is durable.
* `cowsh` prints the path to stderr (e.g. `~/.cowsh/tmp/run-....ext4`) so you can inspect it, mount it in another `--cold --disk` session, or re-freeze it into a new snapshot:

```bash
cowsh freeze dev-v2 --disk ~/.cowsh/tmp/run-12345.ext4
```

> [!WARNING]
> `--disk` on an immediate run requires `--cold` (`cowsh --cold --disk path.ext4 ...`) because restoring a frozen RAM snapshot paired with an unrelated disk's block state would break filesystem/page-cache consistency. To get CoW performance with pre-populated storage, freeze the disk into a snapshot once with `cowsh freeze <name> --disk path.ext4`.

## Guest auto-detection: `DataMount` vs. `ChrootRootfs`

When Linux exposes `/dev/vda`, `guest/cowsh-init/src/main.rs::setup_block_disk()` mounts it (`ext4`, fallback `ext2`) at `/mnt` and chooses between two workflows automatically:

### 1. Data disk mode (`DataMount`)

Activated when `/mnt` does **not** contain a Unix rootfs layout. `cowsh-init` creates a convenience symlink `/workspace -> /mnt`. Commands run in the initramfs userspace (BusyBox) and read/write `/mnt` or `/workspace` directly.

### 2. Full Linux distro rootfs (`ChrootRootfs`)

Activated automatically when **both** conditions hold:
* `/mnt/bin/sh` or `/mnt/usr/bin/sh` exists, **and**
* `/mnt/usr` or `/mnt/etc` is a directory.

When detected:
1. `cowsh-init` bind-mounts `/proc`, `/sys`, `/dev`, `/dev/pts`, and `/run` into `/mnt/...`.
2. Ensures `/mnt/tmp` exists with sticky `0o1777` permissions.
3. During `cowsh freeze`, `sync()` flushes all setup before `COWSHFRZ`.
4. On every thawed run, commands run chrooted inside `/mnt`—giving full access to Alpine, Debian, Ubuntu, Python, Node, or compiler toolchains stored on `base.ext4` with instant APFS CoW branching per invocation!
5. On completion (`teardown_block_disk`), `cowsh-init` invokes `libc::sync()`, reverse-unmounts `/mnt/{run,dev/pts,dev,sys,proc}` then `/mnt` (with `MNT_DETACH` fallback), and `sync()`s once more before writing `VS_FRAME_EXIT`.

## Common workflows

### Populating a custom ext4 rootfs image

```bash
# 1. Create a 1 GiB sparse image
cowsh disk create alpine-root.ext4 --size 1024

# 2. Populate or untar an ARM64 Linux rootfs onto a mounted Linux loop/cowsh cold session
# (Requires an ARM64 Linux rootfs tarball accessible to the image builder or --cold setup)
# Once rootfs has /bin/sh + /etc or /usr inside alpine-root.ext4:
cowsh freeze alpine --disk alpine-root.ext4

# 3. Execute instantaneously inside the CoW rootfs!
cowsh -s alpine -c "cat /etc/os-release"
```
