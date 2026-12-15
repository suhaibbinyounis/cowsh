---
title: Disks, Diffs & Networking
subtitle: APFS Copy-on-Write ext4 disks, filesystem diffs and commits, warm runtime branching, user-space NAT, and host port forwarding.
keywords: [APFS, fclonefileat, ext4, disk, cowsh diff, commit, branch, virtio-blk, virtio-net, NAT, port forwarding]
related:
  - distros-and-cowfile | Distros & Cowfile
  - architecture | Architecture & SDK
---

## APFS Copy-on-Write Disks

Every disk-backed `cowsh` session clones the snapshot's `ext4` disk image on APFS using `fclonefileat(2)`. Cloning takes microseconds and consumes zero extra disk blocks until the guest actually writes to a block.

```bash
# Create a sparse 1 GiB ext4 disk in pure Rust (no mke2fs or root needed)
cowsh disk create data --size 1G

# Import a host directory directly into a new ext4 disk image
cowsh disk import ./my-app --name app-disk

# Resize an existing disk image
cowsh disk resize data --size 4G

# Attach a disk to a snapshot freeze
cowsh freeze -s dev --disk data
```

## Inspecting Changes with Diff & Commit

Run a session with `--keep-disk` to preserve the session's APFS clone after exit, inspect every added, modified, or deleted file against the base snapshot, and either commit or discard it.

```bash
# Run a session and retain its cloned disk
cowsh -s alpine --keep-disk -c "echo hello > /etc/motd && apk add jq"

# Inspect exact filesystem changes (added, modified, deleted)
cowsh diff <session-disk>

# Commit the changes into the snapshot atomically
cowsh snapshot commit -s alpine <session-disk>

# Or throw the clone away
cowsh disk discard <session-disk>
```

> [!TIP]
> For quick one-liners where you already know you want to keep the changes, pass `--persist` instead of `--keep-disk` + `commit`.

## Warm Runtime Branching

Fork a brand-new snapshot directly from a running session or an existing snapshot without cold-booting:

```bash
# Branch from an existing snapshot
cowsh freeze -s dev-v2 --from-snapshot dev

# Branch from a live running session
cowsh freeze -s debug-point --from-running <session-id>
```

## Networking and Port Forwarding

By default, every microVM starts with networking disabled (complete air-gap isolation).

### Outbound User-Space NAT

Pass `--net` to attach a `virtio-net` device backed by `cowsh`'s built-in user-space TCP/UDP/DNS NAT stack. No root privileges, `vmnet` entitlements, or host bridge configuration are required.

```bash
cowsh -s alpine --net -c "curl -sI https://cowsh.suhaib.in | head -n 5"
```

### Host-to-Guest Port Forwarding

Expose a service running inside the guest on macOS `127.0.0.1` with `-p <host_port>:<guest_port>` (repeatable):

```bash
cowsh -s alpine --net -p 8080:8000 -c "python3 -m http.server 8000"
```

Guest traffic on port `8000` is immediately reachable on macOS at `127.0.0.1:8080`.
