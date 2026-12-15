---
title: Install & Setup
subtitle: Install cowsh via Cargo, Homebrew, or shell script on Apple Silicon macOS 15+, verify your environment, and manage updates.
keywords: [install, cargo, homebrew, brew, macOS, Apple Silicon, Hypervisor.framework, cowsh doctor, update, uninstall]
related:
  - distros-and-cowfile | Distros & Cowfile
  - cli | CLI & Environment
---

## Requirements

- **Hardware:** Apple Silicon Mac (`arm64`: M1, M2, M3, M4, or newer)
- **OS:** macOS 15.0 or newer with `Hypervisor.framework` (`sysctl -n kern.hv_support` returns `1`)
- **Filesystem:** APFS (standard on macOS) for instant `fclonefileat(2)` Copy-on-Write disk clones

## Install via Cargo

```bash
cargo install cowsh
```

On first run, `cowsh` automatically signs its binary with `com.apple.security.hypervisor` using macOS ad-hoc `codesign` and fetches the signed ARM64 Linux `6.12.11` kernel and initramfs bundle into `~/.cowsh/base/`.

## Install via Homebrew

```bash
brew install suhaibbinyounis/tap/cowsh
```

## Install via Shell Script

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

To pin a specific release version:

```bash
COWSH_VERSION=v0.8.0 curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

## Verify Your Setup

Run `cowsh doctor` to confirm Apple Silicon hypervisor support, entitlements, base kernel/initramfs presence, and pool socket health:

```bash
cowsh doctor
```

Then run your first ephemeral command:

```bash
cowsh -c "uname -a"
```

## Build from Source

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
cargo build --release --bin cowsh
codesign --entitlements entitlements.plist --force -s - target/release/cowsh
./target/release/cowsh doctor
```

> [!NOTE]
> The macOS `com.apple.security.hypervisor` entitlement is required by `Hypervisor.framework`. When installed via `cargo install cowsh`, `cowsh` applies this ad-hoc signature automatically on first launch.

## Update & Uninstall

Update to the latest release in place:

```bash
cowsh update
```

Remove the `cowsh` binary cleanly (keeps `~/.cowsh` snapshots unless `--purge` is passed):

```bash
cowsh uninstall

# Remove binary AND all snapshots, disks, and cached base images
cowsh uninstall --purge
```
