---
title: Distros & Cowfile
subtitle: Pull real Linux distros or ARM64 OCI images, build SHA-256 cached snapshots from Cowfile or Dockerfile, mount host directories, and persist changes.
keywords: [distro, alpine, ubuntu, debian, fedora, rocky, opensuse, OCI, private registry, Cowfile, Dockerfile, multi-stage, cowshignore, cowsh build, build-arg, cache, persist]
related:
  - matrix-and-mcp | Matrix & MCP
  - storage-and-networking | Disks, Diffs & Networking
  - sdk | Rust SDK
---

## Built-In Distro Presets

`cowsh distro` pulls an ARM64 Linux rootfs directly from an OCI registry, verifies every layer's `sha256:` digest, rejects symlink-escaping OCI whiteouts, packs the filesystem into a sparse `ext4` image in pure Rust, boots it once, and freezes a ready-to-thaw snapshot.

| Preset | Canonical OCI Image | Default RAM | Default Disk |
| --- | --- | ---: | ---: |
| `alpine` | `alpine:3.21` | `256 MiB` | `1024 MiB` |
| `ubuntu` | `ubuntu:24.04` | `512 MiB` | `4096 MiB` |
| `debian` | `debian:12-slim` | `512 MiB` | `4096 MiB` |
| `fedora` | `fedora:41` | `512 MiB` | `4096 MiB` |
| `kali` | `kalilinux/kali-rolling:latest` | `512 MiB` | `4096 MiB` |
| `void` | `ghcr.io/void-linux/void-glibc:latest` | `512 MiB` | `4096 MiB` |
| `rocky` | `rockylinux:9` | `512 MiB` | `4096 MiB` |
| `alma` | `almalinux:9` | `512 MiB` | `4096 MiB` |
| `opensuse` | `opensuse/tumbleweed:latest` | `512 MiB` | `4096 MiB` |
| `centos` | `quay.io/centos/centos:stream9` | `512 MiB` | `4096 MiB` |
| `amazon` | `amazonlinux:2023` | `512 MiB` | `4096 MiB` |
| `oracle` | `oraclelinux:9` | `512 MiB` | `4096 MiB` |

```bash
# List built-in presets
cowsh distro list

# Create a snapshot from a preset
cowsh distro create alpine
cowsh distro create ubuntu

# Run commands inside the frozen snapshot in milliseconds
cowsh -s alpine -c "cat /etc/os-release"

# Or auto-create and run in one command on first use
cowsh -d alpine --auto-create -c "cat /etc/os-release"
```

### Any ARM64 OCI Image & Private Registries

Pull any `linux/arm64` image from Docker Hub, GHCR, ECR, GAR, or private registries with `--image` (or directly via `FROM` in a `Cowfile`):

```bash
cowsh distro create py312 --image python:3.12-alpine
cowsh -s py312 -c "python3 --version"
```

`cowsh` automatically reads registry credentials from `$DOCKER_CONFIG/config.json` (or `~/.docker/config.json`), supporting `credHelpers`, `auths` (Basic auth), and `credsStore` (`docker-credential-<helper>`). Downloaded OCI layer blobs are verified by SHA-256 and cached under `$COWSH_HOME/cache/oci/sha256/` (with up to 4 concurrent layer downloads), so repeated pulls and rebuilds reuse shared base layers without re-downloading. Inspect or clear the cache anytime:

```bash
cowsh cache info
cowsh cache prune
```

## Cowfile & Dockerfile Builds

`cowsh build` compiles a `Cowfile` (or standard `Dockerfile`) into a frozen microVM snapshot. When you pass a directory, `cowsh` checks for `Cowfile`, `cowfile`, and `Dockerfile` in that order.

```cowfile
# Cowfile
FROM alpine
NAME myapp
ARG PY_TOOLS=pytest
MEMORY 512M
CPUS 2
DISK 2G
NET on

RUN apk add --no-cache python3 py3-pip git
RUN pip3 install --break-system-packages ${PY_TOOLS}
WORKDIR /app
COPY . /app
ENV PYTHONUNBUFFERED=1
MATRIX alpine debian ubuntu
```

Build and run it:

```bash
# Build from ./Cowfile (or ./Dockerfile) into a named snapshot
cowsh build -t myapp .

# Pass build-time ARG overrides
cowsh build -t myapp --build-arg PY_TOOLS=ruff .

# Launch an instant shell from the built snapshot
cowsh -s myapp

# Force a clean rebuild ignoring the cached build hash
cowsh build --no-cache -t myapp .
```

### Deterministic Content-Hash Caching & Ignore Files

Before booting a build VM, `cowsh build` computes a SHA-256 hash (`cowfile.sha256` inside the snapshot directory) across every parsed stage and directive, resolved `ARG` value, and the exact contents, file modes, and symlink targets of all `COPY` sources. If a `.cowshignore` (or `.dockerignore`) file is present in the build context, matching paths (including glob patterns and `!` negation rules) are excluded from both `COPY` staging and the build hash. If the hash matches the existing snapshot, the build returns immediately in milliseconds with zero VM boot.

### Multi-Stage Builds

`cowsh build` supports multi-stage `Cowfile` and `Dockerfile` pipelines with `FROM <target> AS <alias>` and `COPY --from=<stage> <src> <dst>` (referencing earlier stages by alias or 0-based index). Intermediate stages run in ephemeral VMs and are cleaned up automatically; only the final stage is frozen into the output snapshot.

```cowfile
FROM rust:1.85-alpine AS builder
WORKDIR /src
COPY . /src
RUN cargo build --release

FROM alpine
COPY --from=builder /src/target/release/myapp /usr/local/bin/myapp
```

### Supported Directives

| Directive | Behavior |
| --- | --- |
| `FROM <target> [AS <alias>]` | Base snapshot name, built-in distro preset (all 12: `alpine`, `ubuntu`, `debian`, `fedora`, `kali`, `void`, `rocky`, `alma`, `opensuse`, `centos`, `amazon`, `oracle`), or ARM64 OCI image reference, with optional stage alias |
| `NAME <snapshot>` | Default output snapshot name when `-t` is omitted |
| `ARG <KEY>[=<default>]` | Build-time variable substituted into subsequent directives (`${KEY}` or `$KEY`), overridable with `--build-arg` |
| `MEMORY <size>` | Guest RAM allocation (`1` to `16384` MiB; supports `M`/`MiB` and `G`/`GiB` suffixes, e.g. `512M`, `4G`) |
| `CPUS <count>` | Guest vCPU count (`1` to `8`) |
| `DISK <size>` | Sparse `ext4` disk size (`1` to `65536` MiB; supports `M`/`G` suffixes, e.g. `4G`) |
| `NET on\|off` | Enable or disable outbound user-space NAT (`true`/`false` also accepted; defaults to `on` whenever `RUN` steps are present) |
| `RUN <cmd>` | Execute a shell command or JSON exec array (`["sh", "-c", "..."]`) inside the build VM |
| `COPY [--from=<stage>] <src> <dst>` | Copy files or directories from the build context (respecting `.cowshignore`/`.dockerignore`) or an earlier build stage into the guest |
| `WORKDIR <path>` | Set the working directory for subsequent `RUN` steps and default shell sessions |
| `ENV <KEY=VAL>` | Set environment variables exported during build and baked into the snapshot |
| `MATRIX <targets...>` | Define default distro or snapshot targets for `cowsh matrix` |
| `CMD` / `ENTRYPOINT` / `LABEL` | Recorded as snapshot metadata for Dockerfile compatibility |

For drop-in `Dockerfile` compatibility, `EXPOSE`, `USER`, `VOLUME`, `STOPSIGNAL`, `SHELL`, and `HEALTHCHECK` are accepted cleanly without failing the build.

## Host Directory Mounts

Mount host directories into the guest with `-v` (packed into an ephemeral sparse `ext4` volume on launch and synced back to the host on clean exit unless `:ro` is specified):

```bash
# Mount current directory at /workspace
cowsh -s alpine -v "$PWD:/workspace" -w /workspace -c "ls -la"

# Read-only mount
cowsh -s alpine -v "$PWD:/src:ro" -c "ls /src"
```

## Ephemeral vs Persistent Sessions

By default, every `cowsh` run operates on a private APFS Copy-on-Write clone of the snapshot disk and discards all mutations on exit.

To commit session changes back into the snapshot automatically on clean exit, pass `--persist`:

```bash
cowsh -s alpine --persist -c "apk add ripgrep"
```

To inspect changes before deciding whether to keep or discard them, use `--keep-disk` with `cowsh diff` and `cowsh snapshot commit`. See [Disks, Diffs & Networking](./storage-and-networking.md).
