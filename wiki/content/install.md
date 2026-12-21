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

## Install via Cargo (Recommended — Zero Gatekeeper Warning)

```bash
cargo install cowsh
```

Compiles locally from crates.io with zero macOS Gatekeeper prompts. On first run, `cowsh` automatically signs its binary with `com.apple.security.hypervisor` using macOS ad-hoc `codesign` and fetches the signed ARM64 Linux `6.12.11` kernel and initramfs bundle into `~/.cowsh/base/`.

## Install via Homebrew (Zero Gatekeeper Warning)

```bash
brew install suhaibbinyounis/tap/cowsh
```

## Install via Shell Script (Zero Gatekeeper Warning)

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

To pin a specific release version:

```bash
COWSH_VERSION=v0.10.2 curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

## Native macOS App (`Cowsh.app`) & `.dmg` Installer

### Option 1: Build Locally from Source (Recommended — Zero Gatekeeper Warning)

Building on your own Mac avoids Apple's Gatekeeper warning completely:

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
make build
./macos/build.sh --install
```

### Option 2: Prebuilt `.dmg` Installer (No Rust / Homebrew Required)

If you do not want to install Rust or Homebrew, you can download the self-contained **`Cowsh-darwin-arm64.dmg`** (and **`Cowsh-darwin-arm64.dmg.sha256`**) from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases), open it, and drag **Cowsh.app** into **Applications**. It bundles the signed `cowsh` engine inside the app bundle.

> [!WARNING]
> **Expected macOS Gatekeeper Alert on Prebuilt `.dmg`:** Because `cowsh` is a free open-source project and is **not notarized with a paid Apple Developer license**, macOS 15+ will block the first launch with *"Apple could not verify Cowsh.app is free of malware"*.
>
> To open it after verifying the SHA-256 checksum (`shasum -a 256 -c Cowsh-darwin-arm64.dmg.sha256`), do **either** of the following once:
> 1. **System Settings:** Click **Done**, open **System Settings → Privacy & Security**, scroll to **Security**, and click **Open Anyway** next to `Cowsh.app`.
> 2. **Terminal:** Run `xattr -cr /Applications/Cowsh.app` once, then open `Cowsh.app` normally.
>
> If you prefer not to bypass Gatekeeper, install via **Cargo**, **Homebrew**, the **Shell Script**, or **Build from Source** above.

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
