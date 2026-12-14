---
title: Installation & Setup
subtitle: Installing cowsh on Apple Silicon, verifying Hypervisor entitlements, fetching base Linux images, and compiling from source
applies_to: cowsh v0.2.0
platform: macOS 15.0+ (Sequoia) · Apple Silicon (M1–M4+)
crates: cowsh-cli, guest/cowsh-init
protocol: com.apple.security.hypervisor · base-0.2.0
keywords: [install, installation, codesign, entitlements, doctor, source, musl, kernel, initramfs, base-0.2.0]
related:
  - cli-reference | CLI & Environment Reference
  - architecture | Architecture & VM Lifecycle
  - contributing | Development & Documentation Sync
---

`cowsh` requires **macOS 15.0 (Sequoia) or newer** on an **Apple Silicon** Mac (`arm64`) with hardware hypervisor access enabled. Because it only uses the standard `com.apple.security.hypervisor` entitlement, you do not need a paid Apple Developer account to build or sign it.

## Check host prerequisites

Run this command on the Mac where you plan to run VMs:

```bash
sysctl kern.hv_support uname -m
```

Look for `kern.hv_support: 1` and `arm64`.

> [!WARNING]
> Virtualized CI runners often report `kern.hv_support: 0`. Building and running Rust unit tests still works there, while `cowsh freeze`, `cowsh doctor`, `--cold`, and guest E2E tests require physical hardware with `kern.hv_support=1`.

## Quick binary install

The install script downloads `cowsh-darwin-arm64.tar.gz`, verifies its SHA-256 checksum, checks archive paths safely, applies the Hypervisor entitlement with `codesign`, installs to `/usr/local/bin`, and runs `cowsh doctor`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

Install into `~/.local/bin` (without `sudo`) or pin a specific version with environment variables:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | \
  COWSH_VERSION=v0.2.0 COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

### Release checksum (`v0.2.0`)

```text
0f1e2e4dd9b77e75d439963f11e713028ad0d46f4a59ce1888ce1bd6b8a7d661  cowsh-darwin-arm64.tar.gz
```

## First-run base bundle (`base-0.2.0`)

The first time you run `cowsh`, `cowsh freeze`, or `cowsh --cold`, `cowsh` downloads the pinned Linux `6.12.11` kernel and initramfs bundle into `~/.cowsh/kernels/linux-arm64/` and verifies all SHA-256 digests before moving them into place.

| Property | Value (`v0.2.0`) |
| :--- | :--- |
| Guest kernel | ARM64 Linux `6.12.11` (`guest/kernel/cowsh_arm64_defconfig`) |
| Initramfs | Static `aarch64-unknown-linux-musl` `cowsh-init` + `busybox-static` |
| Tarball SHA-256 | `5a795e29d4b0740170b3ff056b320de9aa2f3f9d66b74904aa0ab6f7e7c95035` |
| Release tag | `base-0.2.0` (`cowsh-base-arm64.tar.gz`) |

> [!TIP]
> For air-gapped or custom kernels, override the bundle download with `COWSH_BASE_URL` and `COWSH_BASE_SHA256`, or pass `--kernel PATH` and `--initrd PATH` to `cowsh freeze`.

## Building from source

Install Xcode Command Line Tools (`xcode-select --install`) and Rust `stable`, then clone and build:

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
make build
```

This compiles `target/release/cowsh` and runs `./scripts/sign.sh` with `entitlements.plist`.

### Rebuilding the guest agent, initramfs, and kernel

To hack on PID 1 `cowsh-init` or package a local initramfs:

```bash
rustup target add aarch64-unknown-linux-musl
./guest/rootfs/fetch-alpine-base.sh
make image
```

To rebuild Linux `6.12.11` from the repository defconfig on an ARM64 Linux host:

```bash
./guest/kernel/build-kernel.sh 6.12.11
```

## Troubleshooting

### Upgrading `v0.1.x` snapshots

`cowsh v0.2.0` uses snapshot format `COWSHST6`. Old `v0.1.x` snapshots (`COWSHST1`–`COWSHST5`) are cleanly rejected so machine registers never mismatch. Recreate any saved snapshot once:

```bash
cowsh freeze default --force
```

### Hypervisor permission or signing errors

If a locally copied binary fails on VM creation (`HV_DENIED` or `EPERM`), re-sign it with the Hypervisor entitlement and verify:

```bash
./scripts/sign.sh /path/to/cowsh
codesign -d --entitlements - /path/to/cowsh
cowsh doctor
```
