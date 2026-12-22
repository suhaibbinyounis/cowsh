---
title: Disks, Diffs & Networking
subtitle: APFS Copy-on-Write ext4 disks, pure-Rust filesystem diffs and cache-coherent commits, warm runtime branching, user-space NAT, egress allowlists, and host port forwarding.
keywords: [APFS, fclonefileat, ext4, disk, cowsh diff, commit, branch, virtio-blk, virtio-net, NAT, net-allow, port forwarding, page cache]
related:
  - linux-apps | Linux Apps & Native GUI
  - macos-integration | Mounts, Shims & IDE
  - architecture | Architecture & Stack
---

> [!TIP]
> Looking for live host directory mounts (`--mount`), macOS `PATH` shims (`cowsh shim`), or IDE Remote-SSH bridges (`cowsh ide`)? See [Mounts, Shims & IDE](./macos-integration.md). Looking for one-command Linux GUI apps (`cowsh apt|apk|dnf|flatpak`, `--gui`, `cowsh app`)? See [Linux Apps & Native GUI](./linux-apps.md).

## APFS Copy-on-Write Disks

Every disk-backed `cowsh` session clones the snapshot's `ext4` disk image on APFS using macOS `fclonefileat(2)`. Cloning completes in microseconds and consumes zero additional disk blocks until the guest writes to a block.

All `ext4` operations (creation from a host directory, superblock validation, image resizing, directory extraction, and two-image diffing) are implemented in **pure Rust** inside `cowsh-vmm`. No `mke2fs`, loopback mounts, or root privileges are required.

```bash
# Create a sparse 1 GiB ext4 disk in pure Rust
cowsh disk create data.ext4 --size 1024

# Pack a host directory directly into a new sparse ext4 disk image
cowsh disk import ./my-app app-disk.ext4

# Grow an existing sparse ext4 disk image
cowsh disk resize data.ext4 --size 4096

# Attach a disk to a snapshot freeze
cowsh freeze -s dev --disk data.ext4
```

## Inspecting Changes with Diff & Commit

Run a session with `--keep-disk` to retain the session's APFS clone after exit. You can then inspect every added, modified, or deleted file, symlink, or directory against the base snapshot before deciding whether to commit or discard it.

```bash
# Run a session and retain its cloned disk
cowsh -s alpine --keep-disk -c "echo hello > /etc/motd && apk add jq"

# Inspect exact filesystem changes (added, modified, deleted)
cowsh diff <session-disk>

# Commit the changes into the snapshot atomically
cowsh snapshot commit -s alpine <session-disk>

# Or discard the clone without touching the base snapshot
cowsh disk discard <session-disk>
```

> [!NOTE]
> **Page-cache coherence on commit:** Replacing `base.ext4` underneath an existing frozen Linux RAM image would leave the guest kernel's in-memory page cache pointing at stale blocks. `cowsh snapshot commit` (and `Cowsh::commit_disk` in `cowsh-sdk`) automatically re-freezes the snapshot against the updated disk image and swaps the snapshot directory atomically, guaranteeing consistent reads on every subsequent thaw.

> [!TIP]
> For quick one-liners where you already know you want to keep the changes, pass `--persist` instead of `--keep-disk` + `commit`.

## Warm Runtime Branching

Fork a brand-new snapshot directly from an existing snapshot or a live running session without cold-booting from scratch:

```bash
# Branch from an existing snapshot
cowsh freeze -s dev-v2 --from-snapshot dev

# Branch from a live running session
cowsh freeze -s debug-point --from-running <session-id>
```

In `cowsh-sdk`, `FreezeConfig` supports combining `from_snapshot` with `setup_command` and `setup_stdin`, which is the same mechanism `cowsh build` uses to compile `Cowfile` layers cleanly into new frozen snapshots.

## Networking and Port Forwarding

By default, every microVM boots completely air-gapped with no `virtio-net` device attached.

### Outbound User-Space NAT

Pass `--net` to attach a `virtio-net` device backed by `cowsh`'s built-in user-space TCP/UDP/DNS NAT stack. Outbound connections terminate on normal unprivileged host sockets, so no root privileges, `vmnet` entitlements, or host network bridges are required. Host DNS resolvers are discovered automatically via macOS `scutil --dns` (with `/etc/resolv.conf` and `1.1.1.1` fallback), and `--net` also works over the pre-warmed worker pool (`CWPL v4`). Note that plain `--net` (without `--net-allow`) allows connections to host loopback (`10.0.2.2 -> 127.0.0.1`) and LAN addresses.

```bash
cowsh -s alpine --net -c "curl -sI https://cowsh.suhaib.in | head -n 5"
```

### Egress Allowlists (`--net-allow`)

For untrusted agent code or CI jobs that only need specific registries or APIs, restrict outbound traffic with `--net-allow` (repeatable or comma-separated; implies `--net`):

```bash
# Allow only PyPI and GitHub; block all other hosts, private LANs, and cloud metadata
cowsh -s alpine --net-allow pypi.org,*.pythonhosted.org,*.github.com \
  -c "pip install --no-cache-dir requests"
```

When `--net-allow` is set, the in-VMM NAT stack:
- Rejects empty or whitespace-only rules (never fails open to unrestricted NAT).
- Blocks private RFC 1918 LANs (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), loopback (`127.0.0.0/8`), unspecified (`0.0.0.0/8`), CGNAT (`100.64.0.0/10`), benchmarking/reserved ranges (`198.18.0.0/15`, `192.0.0.0/24`, `240.0.0.0/4`), and link-local/cloud metadata (`169.254.0.0/16`) unless explicitly allowed by a specific IP or CIDR (broad wildcard CIDRs like `0.0.0.0/0` do not bypass private/metadata protection).
- Filters UDP:53 DNS queries against allowed domain rules, blocks TCP:53 unless explicitly permitted, verifies DNS answer owner/CNAME chains matching outstanding `(txid, qname)` queries and source address, and caps dynamic IP allow TTL by `min(record_ttl, 600s)`.
- Immediately returns a TCP `RST` for blocked outbound SYNs (and drops blocked UDP) instead of hanging until timeout.

### Host-to-Guest Port Forwarding

Expose a service listening inside the guest onto macOS `127.0.0.1` with `-p <host_port>:<guest_port>` (repeatable, implies `--net`):

```bash
cowsh -s alpine -p 8080:8000 -c "python3 -m http.server 8000"
```

Traffic sent to `127.0.0.1:8080` on macOS is forwarded directly into guest port `8000` through the user-space NAT stack.
