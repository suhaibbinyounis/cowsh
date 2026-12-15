---
title: Distros & Cowfile
subtitle: Pull real Linux distros or OCI images, build cached snapshots from Cowfile or Dockerfile, mount host folders, and persist changes.
keywords: [distro, alpine, debian, ubuntu, fedora, arch, oci, Cowfile, Dockerfile, cowsh build, persist, volume]
related:
  - matrix-and-mcp | Matrix & MCP
  - storage-and-networking | Disks, Diffs & Networking
---

## Distro Snapshots

`cowsh distro` pulls an ARM64 rootfs, packs it into a sparse `ext4` image, boots it once, and freezes a ready-to-thaw snapshot.

```bash
# List built-in distro presets
cowsh distro list

# Create a snapshot from a built-in preset (alpine, debian, ubuntu, fedora, arch)
cowsh distro create alpine
cowsh distro create debian

# Run commands inside the snapshot in milliseconds
cowsh -s alpine -c "cat /etc/os-release"
```

### Any ARM64 OCI Image

Pass any OCI image reference with `--image` (or directly in a `Cowfile`):

```bash
cowsh distro create py312 --image python:3.12-alpine
cowsh -s py312 -c "python3 --version"
```

## Cowfile & Dockerfile Builds

`cowsh build` compiles a `Cowfile` (or standard `Dockerfile`) into a frozen microVM snapshot. Every step is content-hashed and cached, so unchanged layers skip straight to the cached snapshot.

```cowfile
# Cowfile
FROM alpine
NET on
RAM 512
CPUS 2

RUN apk add --no-cache python3 py3-pip git
WORKDIR /app
COPY . /app
ENV PYTHONUNBUFFERED=1
```

Build and run it:

```bash
# Build from ./Cowfile (or ./Dockerfile) into a named snapshot
cowsh build -t myapp .

# Launch an instant shell from the built snapshot
cowsh -s myapp

# Force a clean rebuild without layer cache
cowsh build --no-cache -t myapp .
```

### Supported Directives

| Directive | Behavior |
| --- | --- |
| `FROM <distro\|image>` | Base snapshot name, distro preset (`alpine`, `debian`, `ubuntu`, `fedora`, `arch`), or OCI image reference |
| `RUN <command>` | Execute a shell command inside the build VM and snapshot the resulting state |
| `COPY <src> <dst>` | Copy files or directories from the build context into the guest filesystem |
| `WORKDIR <path>` | Set the working directory for subsequent `RUN` steps and default shell sessions |
| `ENV <KEY=VAL>` | Set persistent environment variables baked into the snapshot |
| `NET on\|off` | Enable or disable outbound user-space NAT networking during build and runtime |
| `RAM <MiB>` | Guest RAM allocation (`64` to `16384` MiB) |
| `CPUS <count>` | Guest vCPU count (`1` to `8`) |
| `PORT <host:guest>` | Declare default port forwarding mappings |
| `PERSIST <path>` | Mark paths intended for persisted disk workflows |
| `MATRIX <targets...>` | Define default distro targets for `cowsh matrix` |

## Host Directory Mounts

Share host directories directly into the guest over `virtio-fs`:

```bash
# Mount current directory at /workspace
cowsh -s alpine -v "$PWD:/workspace" -w /workspace -c "ls -la"

# Read-only mount
cowsh -s alpine -v "$PWD:/src:ro" -c "ls /src"
```

## Ephemeral vs Persistent Sessions

By default, every `cowsh` run operates on a private APFS Copy-on-Write clone of the snapshot disk and discards changes on exit.

To save your session changes back into the snapshot automatically on clean exit, pass `--persist`:

```bash
cowsh -s alpine --persist -c "apk add ripgrep"
```

To inspect changes before deciding whether to keep or discard them, use `--keep-disk` with `cowsh diff` and `cowsh snapshot commit`. See [Disks, Diffs & Networking](./storage-and-networking.md).
