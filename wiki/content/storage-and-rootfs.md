---
title: Copy-on-Write Storage, Diffs & Rootfs
subtitle: Pure-Rust sparse ext4 creation, APFS fclonefileat(2) cloning, --keep-disk diff/commit/discard workflows, and automatic chroot rootfs switching
applies_to: cowsh v0.4.1
platform: APFS (with non-APFS copy fallback) · Linux ext4/ext2
crates: crates/cowsh-vmm/src/{ext4.rs, ext4_diff.rs, disk.rs, devices/virtio_blk.rs} · guest/cowsh-init
protocol: virtio-blk (Slot 1 · 0x0A00_4000 · SPI 17)
keywords: [ext4, disk, clonefile, fclonefileat, apfs, virtio-blk, chroot, rootfs, keep-disk, diff, commit, discard, DataMount, ChrootRootfs]
related:
  - cli-reference | CLI & Environment Reference
  - snapshots-and-formats | Snapshots & Binary Formats
  - worker-pool | Pre-Warmed Worker Pool
---

`cowsh` brings Copy-on-Write isolation to writable Linux filesystems using **APFS `fclonefileat(2)`** over **`virtio-blk`**. Every invocation clones `base.ext4` instantaneously at the filesystem metadata level—so gigabytes of shared base packages stay de-duplicated on disk while modifications belong strictly to that single run.

## Common workflows

### Scratch ext4 data disk

Create and freeze an empty sparse ext4 volume directly inside a snapshot:

```bash
cowsh freeze workspace --disk-size 256
cowsh -s workspace -c "echo isolated > /workspace/note.txt && ls -l /workspace"
```

Every subsequent `cowsh -s workspace` run starts cleanly with an empty `/workspace`.

### Preserving, diffing & committing disk writes (`--keep-disk`, `cowsh diff`)

Pass `--keep-disk` when you want to inspect, diff, or commit changes from a single isolated run back into a snapshot—all purely on macOS via `ext4_diff.rs` (reading ext4 extents, indirect blocks, and inline files/symlinks directly without mounting, capping unified UTF-8 text diffs at `256 KiB` / `2048` lines per file):

```bash
cowsh -s workspace --keep-disk -c "echo artifact > /workspace/out.txt"
# Prints preserved clone path on stderr, e.g. ~/.cowsh/tmp/run-12345.ext4

# Inspect added, modified, and removed files against a snapshot or baseline .ext4 file
cowsh diff workspace ~/.cowsh/tmp/run-12345.ext4 --patch
cowsh diff workspace ~/.cowsh/tmp/run-12345.ext4 --stat --json

# Commit the updated ext4 clone atomically back into `workspace` (preserving RAM & vCPUs)
cowsh snapshot commit workspace ~/.cowsh/tmp/run-12345.ext4
# Or freeze as a new snapshot (`cowsh freeze workspace-v2 --disk <clone>`), or validate & delete:
cowsh disk discard ~/.cowsh/tmp/run-12345.ext4
```

> [!TIP]
> `cowsh diff BASE CLONE --commit` commits changes into the existing `BASE` snapshot and removes clones inside `$COWSH_HOME/tmp/` unless `--keep-clone` is passed; `--discard` deletes the validated non-symlink clone after printing the diff.

### Host directory sharing (`-v` / `--volume`)

Share a macOS project directory with a Linux microVM without waiting for a custom kernel or `virtio-fs` daemon:

```bash
cowsh -v ./project:/workspace -c "ls /workspace && echo from-vm > /workspace/out.txt"
cowsh -v ./project:/app:ro -c "cat /app/out.txt"   # Read-only: host directory stays untouched
```

Under the hood, `cowsh` packs the host directory into a sparse `ext4` baseline, creates an APFS `clonefile(2)` working copy, mounts it at `/mnt` (symlinking custom guest paths like `/app` -> `/mnt`), and on exit diffs the baseline against the working image via `apply_ext4_diff_to_host` to write back added, modified, and deleted entries (skipped when `:ro` is set).

### Linux distros & OCI images (`cowsh distro`, `cowsh freeze --image`, `--persist`)

Create ready-to-use `linux/arm64` distro snapshots with one command (curated presets: `alpine`, `ubuntu`, `debian`, `fedora`, `rocky`, `opensuse`, or any Docker Hub / GHCR / Quay OCI reference):

```bash
cowsh distro list
cowsh distro create alpine
cowsh distro create ubuntu
cowsh distro use ubuntu                      # Make Ubuntu the default for `cowsh` and `cowsh -c`
cowsh --net --persist -c "apt-get update && apt-get install -y curl"
cowsh                                        # Instant Ubuntu bash shell with curl already installed
cowsh distro use default                     # Reset default back to the built-in BusyBox snapshot
cowsh freeze custom --image alpine:3.21      # Or import any custom OCI image directly
```

The zero-dependency registry puller (`crates/cowsh-sdk/src/oci.rs`) handles Bearer token challenges, selects the `linux/arm64` manifest from multi-arch indexes, applies OCI `.wh.*` and `.wh..wh..opq` whiteout layers, writes distro compatibility defaults (`APT::Sandbox::User "root"` for Debian/Ubuntu, `/etc/hosts`, `/tmp` `01777`, `/root`), packs the flattened rootfs into sparse `ext4`, and freezes it using `ChrootRootfs`. Running with `--persist` automatically commits the APFS clone back into the snapshot on exit `0` (or discards it on non-zero exit).

### Creating, importing & resizing standalone images (`cowsh disk`)

`cowsh` formats, populates, and resizes sparse Linux-mountable `ext4` images (`ext2 Dynamic Rev`, 4 KiB blocks, 256-byte inodes, direct + single/double-indirect blocks, `1 MiB..=64 GiB`) purely in Rust (`ext4.rs`, `ext4_diff.rs`), without needing `mkfs.ext4` or `resize2fs`:

```bash
cowsh disk create data.ext4 --size 512
cowsh disk import ./my-dir populated.ext4 --size 64
cowsh disk resize populated.ext4 --size 256
cowsh --cold --disk data.ext4 -c "echo persisted > /workspace/hello"
```

> [!WARNING]
> Passing `--disk` directly on a run requires `--cold` because mounting an arbitrary modified disk underneath a frozen RAM snapshot would break guest page-cache consistency. To get fast CoW restores with your disk, freeze it once using `cowsh freeze <name> --disk data.ext4`.

## How per-run cloning avoids leaks (`disk.rs`)

1. **Symlink rejection:** Before cloning, `clone_disk_for_run` verifies the snapshot directory and opens `base.ext4` with `O_NOFOLLOW`.
2. **APFS clone & copy fallback:** Calls `fclonefileat(src_fd, tmp_dir_fd, dst_name, 0)` into `$COWSH_HOME/tmp/` (falling back cleanly to streaming copy on non-APFS volumes).
3. **Unlink-on-open (`--keep-disk` off):** As soon as the cloned file is opened `O_RDWR | O_NOFOLLOW | O_CLOEXEC`, `cowsh` unlinks its path immediately while keeping the open file descriptor. Even if the host process receives `SIGKILL`, **zero temporary `.ext4` files are left behind**.
4. **Clean guest flush:** On exit, `cowsh-init` calls `sync()` + unmounts `/mnt` before `VirtioBlk` calls `sync_all()`.

## Guest auto-detection: `DataMount` vs. `ChrootRootfs`

When Linux boots with `/dev/vda`, `guest/cowsh-init` mounts it at `/mnt` (`ext4`, fallback `ext2`) and picks the mode automatically:

| Mode | Trigger inside `/mnt` | Behavior |
| :--- | :--- | :--- |
| **`DataMount`** | No rootfs tree found | Symlinks `/workspace -> /mnt`; commands run in BusyBox initramfs userspace. |
| **`ChrootRootfs`** | (`/mnt/bin/sh` or `/mnt/usr/bin/sh`) **and** (`/mnt/usr` or `/mnt/etc` dir) | Bind-mounts `/proc`, `/sys`, `/dev`, `/dev/pts`, `/dev/shm`, `/run`, brings up `lo`, ensures `/mnt/etc/hosts` + `/mnt/tmp` (`01777`), prefers `/bin/bash` or `/bin/ash` for interactive shells with `TERM=xterm-256color` and `LANG=C.UTF-8`, and `chroot("/mnt")`s into the full distro rootfs. |

On exit, `teardown_block_disk()` calls `sync()`, reverse-unmounts bind mounts and `/mnt`, and calls `sync()` once more before exiting cleanly.
