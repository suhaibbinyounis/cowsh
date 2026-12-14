---
title: Installation & Setup
subtitle: Installing cowsh v0.2.0 binaries, verifying Hypervisor.framework entitlements, fetching base Linux bundles, and building from source
infobox_title: System Requirements
applies_to: cowsh v0.2.0
platform: Apple Silicon (M1 / M2 / M3 / M4+) · macOS 15.0+ (Sequoia)
crates: cowsh-cli, guest/cowsh-init
protocol: com.apple.security.hypervisor · base-0.2.0
keywords: [install, installation, codesign, entitlements, doctor, brew, source, musl, kernel, initramfs, base-0.2.0]
related:
  - cli-reference | CLI Reference
  - architecture | Architecture & VM Lifecycle
  - contributing | Development & Docs Sync
---

Running `cowsh` requires **macOS 15.0 (Sequoia) or newer** on an **Apple Silicon** processor (`arm64`) with `Hypervisor.framework` enabled (`kern.hv_support == 1`). No Apple Developer Program membership or paid code-signing certificate is required because `cowsh` only requests the un-restricted `com.apple.security.hypervisor` entitlement.

## Host prerequisites

Verify that the running Mac exposes hardware hypervisor support before installing:

```bash
sysctl kern.hv_support uname -m
```

Expected output: `kern.hv_support: 1` and `arm64`.

> [!WARNING]
> Virtualized CI runners or nested macOS guests often report `kern.hv_support: 0`. Unit tests and workspace builds run without hardware virtualization, but `cowsh freeze`, `cowsh doctor`, `--cold`, and E2E guest suites require `kern.hv_support=1`.

## Binary installation

### Guided installer script (Recommended)

The upstream installer in `scripts/install.sh` fetches the official release tarball (`cowsh-darwin-arm64.tar.gz`), verifies its SHA-256 digest, checks archive members safely before extraction, signs the binary with the bundled `entitlements.plist`, verifies the Hypervisor entitlement, installs into `/usr/local/bin` (configurable via `COWSH_INSTALL_DIR`), and runs `cowsh doctor`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

Pin a specific release tag or choose a custom directory in home without `sudo`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | \
  COWSH_VERSION=v0.2.0 COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

The `v0.2.0` release artifact (`cowsh-darwin-arm64.tar.gz`) carries SHA-256 digest:

```text
0f1e2e4dd9b77e75d439963f11e713028ad0d46f4a59ce1888ce1bd6b8a7d661
```

### Entitlements and ad-hoc signing

If you relocate, recompile, or unpack the binary manually on macOS, it **must** retain an ad-hoc signature embedding `entitlements.plist`; otherwise `hv_vm_create` fails with `HV_DENIED` or `EPERM`:

```bash
./scripts/sign.sh /path/to/cowsh
codesign -d --entitlements - /path/to/cowsh
```

The minimal `entitlements.plist` contains only:

```xml
<key>com.apple.security.hypervisor</key>
<true/>
```

## First-run base image provisioning (`base-0.2.0`)

On the first invocation of `cowsh`, `cowsh freeze`, or `cowsh --cold`, `crates/cowsh-cli/src/fetch.rs` checks whether `$COWSH_HOME/kernels/linux-arm64/Image` and `initramfs.cpio.gz` already exist. If missing, it acquires an exclusive file lock (`.fetch-linux-arm64.lock`), downloads `cowsh-base-arm64.tar.gz` into a private staging directory via `/usr/bin/curl`, checks its SHA-256 checksum, validates tar entries (`Image`, `initramfs.cpio.gz`, `SHA256SUMS`) with no path traversal, verifies inner digests, and atomically publishes `$COWSH_HOME/kernels/linux-arm64/`.

| Artifact | Value in `cowsh v0.2.0` |
| :--- | :--- |
| Pinned URL (`DEFAULT_BASE_URL`) | `https://github.com/suhaibbinyounis/cowsh/releases/download/base-0.2.0/cowsh-base-arm64.tar.gz` |
| Pinned SHA-256 (`DEFAULT_BASE_SHA256`) | `5a795e29d4b0740170b3ff056b320de9aa2f3f9d66b74904aa0ab6f7e7c95035` |
| Guest kernel release | Uncompressed ARM64 Linux `6.12.11` built with `guest/kernel/cowsh_arm64_defconfig` |
| Guest initramfs | Static `aarch64-unknown-linux-musl` `cowsh-init` + `busybox-static` |
| Cache location | `$COWSH_HOME/kernels/linux-arm64/` (default `~/.cowsh/kernels/linux-arm64/`) |

> [!TIP]
> Override the upstream tarball URL and expected digest cleanly in offline environments via `COWSH_BASE_URL` and `COWSH_BASE_SHA256`, or pass custom `--kernel PATH` and `--initrd PATH` flags directly to `cowsh freeze` (or export `COWSH_KERNEL` / `COWSH_INITRD`).

### Automatic first-run `default` snapshot

When running `cowsh -c "..."` (or `cowsh`) with no flags targeting a snapshot and `default` does not exist yet, `cowsh` ensures base images are present and runs `cowsh freeze default` automatically before executing your command.

### Legacy Milestone 001 kernel fallback

When paired with an older kernel lacking `CONFIG_VIRTIO_VSOCKETS` / `CONFIG_VIRTIO_BLK` (for example Alpine `virt` fetched via `./guest/rootfs/fetch-alpine-base.sh`), `guest/cowsh-init` detects the absence of vsock and falls back transparently to the dual PL011 UART + physical guest mailbox (`COWSHMB1`) transport.

## Building from source

### Host VMM and CLI toolchain

Requirements:
* Xcode Command Line Tools (`xcode-select --install`) for Apple SDK frameworks and `codesign`
* Rust `stable` (`cargo`, `rustc`)

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh

# Build optimized release binary and ad-hoc sign with entitlements.plist
make build

# Binary emitted at: ./target/release/cowsh
```

### Rebuilding guest `cowsh-init` and initramfs

The guest agent runs as PID `/init` statically linked against musl:

```bash
rustup target add aarch64-unknown-linux-musl

# Option A: using a musl linker or cross-compiler available on macOS/Linux
make guest-init

# Option B: fetch Alpine ARM64 BusyBox + build local initramfs into build/initramfs.cpio.gz
./guest/rootfs/fetch-alpine-base.sh
make image
```

### Rebuilding the Linux 6.12.11 ARM64 kernel (`build-kernel.sh`)

To reproduce the exact `base-0.2.0` kernel image on an ARM64 Linux host (or CI `ubuntu-24.04-arm`):

```bash
./guest/kernel/build-kernel.sh 6.12.11
```

Key kernel configuration options live in [`guest/kernel/cowsh_arm64_defconfig`](https://github.com/suhaibbinyounis/cowsh/blob/main/guest/kernel/cowsh_arm64_defconfig) and include built-in PL011 UART (`CONFIG_SERIAL_AMBA_PL011=y`), VirtIO-MMIO (`CONFIG_VIRTIO_MMIO=y`), VirtIO sockets (`CONFIG_VIRTIO_VSOCKETS=y`), VirtIO block (`CONFIG_VIRTIO_BLK=y`), and ext4 filesystem support.

## Host verification with `cowsh doctor`

Run diagnostics immediately after installation or upgrades:

```bash
cowsh doctor
```

`cowsh doctor` checks macOS `kern.hv_support`, checks/initializes `$COWSH_HOME`, reports custom `COWSH_KERNEL` / `COWSH_INITRD` overrides if set, probes minimal VM creation (`hv_vm_create`), and validates local prerequisites.

## Troubleshooting

### Upgrading snapshots from `cowsh v0.1.x`

`cowsh v0.2.0` upgraded the state serializer to `COWSHST6` (format version `6`, device layout version `3`). Pre-existing `v0.1.x` snapshots (`COWSHST1`–`COWSHST5`) are rejected with an upgrade message rather than failing unpredictably during register/VirtIO restore. Rebuild any saved snapshots cleanly:

```bash
cowsh freeze default --force
```

### `HV_DENIED` or Hypervisor permission errors

If a self-compiled binary fails with a Hypervisor entitlement denial:

1. Re-run `./scripts/sign.sh target/release/cowsh`.
2. Verify the embedded entitlement XML with `codesign -d --entitlements - target/release/cowsh`.
3. Ensure the binary is not quarantined without execute permissions (`xattr -c` if manually unpacked from a browser download).
