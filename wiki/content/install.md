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

Compiles the **CLI binary** locally from crates.io with zero macOS Gatekeeper prompts. On first run, `cowsh` automatically signs its binary with `com.apple.security.hypervisor` using macOS ad-hoc `codesign` and fetches the signed ARM64 Linux `6.12.11` kernel and initramfs bundle into `~/.cowsh/kernels/linux-arm64/`.

> [!NOTE]
> `cargo install cowsh`, Homebrew, and the shell script install the **`cowsh` CLI only** (package registries do not ship the SwiftUI `Cowsh.app` desktop app). To install **`Cowsh.app`** without any Gatekeeper warning, follow **Build `Cowsh.app` Locally from Source** below.

## Install via Homebrew (CLI Only — Zero Gatekeeper Warning)

```bash
brew install suhaibbinyounis/tap/cowsh
```

## Install via Shell Script (CLI Only — Zero Gatekeeper Warning)

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

To pin a specific release version:

```bash
COWSH_VERSION=v0.10.3 curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

## Build & Install `Cowsh.app` (Native macOS App)

### Option 1: Build `Cowsh.app` Locally from Source (Recommended — Zero Gatekeeper Warning)

Building `Cowsh.app` on your own Mac takes ~15 seconds and produces a natively signed app in `/Applications/Cowsh.app` with **zero Gatekeeper prompts** (no Apple notarization bypass needed).

**Prerequisites:**
- **Xcode Command Line Tools** (provides `swiftc` and `codesign`): if not already installed, run `xcode-select --install`.
- **Rust toolchain** (only needed if you also want to compile the `cowsh` CLI from source): install via [rustup.rs](https://rustup.rs/) if needed.

**Full build (CLI + `Cowsh.app`):**

```bash
# 1. Clone the repository
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh

# 2. Build and sign the Rust CLI binary
make build

# 3. Build Cowsh.app, bundle the signed CLI, install to /Applications, and launch it
./macos/build.sh --install --open
```

**Already installed the `cowsh` CLI via Cargo or Homebrew?** You can skip `make build` — `./macos/build.sh` automatically detects, bundles, and signs your installed `cowsh` binary (or pass `--cli-bin /path/to/cowsh`):

```bash
git clone --depth 1 https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
./macos/build.sh --install --open
```

`./macos/build.sh --install` installs directly to `/Applications/Cowsh.app`, excludes `dist/` from Spotlight, and removes the temporary `dist/Cowsh.app` copy so Spotlight never shows duplicates.

### Option 2: Prebuilt `.dmg` Installer (No Xcode CLT or Rust Required)

If you do not want to build locally, you can download the self-contained **`Cowsh-darwin-arm64.dmg`** (and **`Cowsh-darwin-arm64.dmg.sha256`**) from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases), open it, and drag **Cowsh.app** into **Applications**. It bundles the signed `cowsh` engine inside the app bundle.

> [!WARNING]
> **Expected macOS Gatekeeper Alert on Prebuilt `.dmg`:** Because `cowsh` is a free open-source project and is **not notarized with a paid Apple Developer license**, macOS 15+ will block the first launch with *"Apple could not verify Cowsh.app is free of malware"*.
>
> To open it after verifying the SHA-256 checksum (`shasum -a 256 -c Cowsh-darwin-arm64.dmg.sha256`), do **either** of the following once:
> 1. **System Settings:** Click **Done**, open **System Settings → Privacy & Security**, scroll to **Security**, and click **Open Anyway** next to `Cowsh.app`.
> 2. **Terminal:** Run `xattr -cr /Applications/Cowsh.app` once, then open `Cowsh.app` normally.
>
> To avoid Gatekeeper completely, use **Option 1: Build `Cowsh.app` Locally from Source** above.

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
