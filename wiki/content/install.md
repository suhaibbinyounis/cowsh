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

## Download macOS Installer (`.dmg`, Zero Setup)

For the fastest setup without installing Rust, Cargo, or Homebrew, download **`Cowsh-darwin-arm64.dmg`** (and its matching **`Cowsh-darwin-arm64.dmg.sha256`** checksum) from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases).

Open the `.dmg`, drag **Cowsh.app** into **Applications**, and launch it. `Cowsh.app` bundles the signed `cowsh` ARM64 microVM engine (`com.apple.security.hypervisor`) inside the app bundle so you can spin up Linux distros, install Linux GUI apps, run warm pools, and open Linux shells immediately.

> [!NOTE]
> Verify the download anytime with `shasum -a 256 -c Cowsh-darwin-arm64.dmg.sha256`.
>
> **First launch on macOS 15+ (Gatekeeper):** Because `Cowsh.app` is open-source and ad-hoc signed (not yet Apple-notarized), macOS may show *"Apple could not verify Cowsh.app is free of malware"*. To allow it once:
>
> 1. Click **Done**, open **System Settings → Privacy & Security**, scroll down to **Security**, and click **Open Anyway** next to `Cowsh.app` (confirm with Touch ID or your password).
> 2. **Or via Terminal:** run `xattr -cr /Applications/Cowsh.app` once after dragging it to Applications, then open `Cowsh.app` normally.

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
COWSH_VERSION=v0.10.2 curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

## Build `Cowsh.app` & `.dmg` from Source

If you prefer building the native macOS app or `.dmg` installer locally:

```bash
# Build signed Cowsh.app (bundles target/release/cowsh automatically)
make build
make macos-app
./macos/build.sh --install

# Or build both Cowsh.app and dist/Cowsh-darwin-arm64.dmg + .sha256
make macos-dmg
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

Remove `cowsh` and everything it created (stops running pools and `cowsh ide` sessions, uninstalls binaries across `PATH`/Homebrew/Cargo, deletes `~/.cowsh`, removes `cowsh`-generated `.app` bundles under `/Applications` or `~/Applications/cowsh Apps`, cleans the `Include` hook from `~/.ssh/config`, and sweeps leftover temp files):

```bash
# Full interactive removal (pass --yes to skip confirmation)
cowsh uninstall

# Remove binaries only and keep ~/.cowsh, app launchers, and SSH hooks
cowsh uninstall --keep-data

# Remove ~/.cowsh, app launchers, SSH hooks, and temp files while keeping binaries
cowsh uninstall --data-only
```

> [!NOTE]
> `cowsh uninstall` only untaps `suhaibbinyounis/tap` when no other formulae from that tap are installed, never removes third-party apps, and does not edit `~/.zshrc` or `~/.bashrc` (if you added `eval "$(cowsh shim path)"` to your shell rc file, remove that line manually).
