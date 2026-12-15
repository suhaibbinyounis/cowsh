---
title: Install, Update & Uninstall
subtitle: Installing, updating, and removing cowsh on Apple Silicon, refreshing snapshots and base images, verifying Hypervisor entitlements, and compiling from source
applies_to: cowsh v0.5.0
platform: macOS 15.0+ (Sequoia) · Apple Silicon (M1–M4+)
crates: cowsh-sdk, cowsh-cli, guest/cowsh-init
protocol: com.apple.security.hypervisor · Homebrew Formula · base-0.3.0
keywords: [install, installation, homebrew, brew, update, upgrade, uninstall, delete, remove, codesign, entitlements, doctor, source, musl, kernel, initramfs]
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

### Homebrew

Tap the repository directly (`Formula/cowsh.rb` applies `codesign` with `entitlements.plist` during installation). `brew install cowsh` installs the latest tagged binary release, while `--HEAD` builds `main` from source using Rust:

```bash
brew tap suhaibbinyounis/cowsh https://github.com/suhaibbinyounis/cowsh
brew install cowsh
# Or build HEAD from main:
# brew install --HEAD suhaibbinyounis/cowsh/cowsh
```

### One-line install script

The install script runs a clear 7-step flow: checks macOS 15+ arm64 prerequisites, resolves the newest stable `v*` release carrying `cowsh-darwin-arm64.tar.gz` via the GitHub Releases API (with `Cache-Control: no-cache`, falling back to a cache-busted `/releases/latest` probe if rate-limited), downloads directly from the immutable release tag URL with live `curl` progress (size, speed, ETA, and final transfer summary), verifies the SHA-256 checksum and archive entries, signs the binary with `com.apple.security.hypervisor`, stops any running worker pool before replacing `/usr/local/bin/cowsh`, warns if another `cowsh` earlier on `PATH` shadows the new install, and runs `cowsh doctor`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

Install into `~/.local/bin` (without `sudo`) or pin a specific version with environment variables:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | \
  COWSH_VERSION=v0.3.0 COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

Verify the install and run your first Linux command:

```bash
cowsh --version
cowsh doctor
cowsh -c "uname -a"
```

## Updating cowsh

### Self-update (`cowsh --update`)

On `v0.3.0` and builds from `main`, `cowsh` updates itself atomically with `Cache-Control: no-cache` release probing, live download progress, and step-by-step status output (verifying SHA-256 and archive entries, signing with `com.apple.security.hypervisor`, stopping running pools, replacing the binary, refreshing any outdated plain `default` snapshot, and running `cowsh doctor`):

```bash
cowsh --update                 # or: cowsh update
cowsh --update --version v0.3.0
cowsh --update --refresh       # also clears ~/.cowsh/kernels/linux-arm64 and rebuilds `default`
cowsh --update --force         # reinstall even when already on the latest tag
```

### Manual update (or updating from `v0.2.0` and earlier)

#### 1. Stop any running worker pools

Before replacing the binary, stop active pool daemons so old coordinator and worker processes exit cleanly:

```bash
cowsh pool stop
```

*(If you started pools for additional named snapshots, stop each with `cowsh pool stop <name>`.)*

#### 2. Update the binary

Re-run the install script (passing `COWSH_INSTALL_DIR` if you previously installed outside `/usr/local/bin`, or `COWSH_VERSION=...` to target a specific tag):

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

If you run `cowsh` from a source checkout, pull, rebuild, replace your installed binary, and re-sign it:

```bash
git pull
make build
sudo install -m 755 target/release/cowsh /usr/local/bin/cowsh
./scripts/sign.sh /usr/local/bin/cowsh
```

> [!TIP]
> Run `which cowsh` and `cowsh --version` if an older copy still answers—for example, if both `/usr/local/bin/cowsh` and `~/.local/bin/cowsh` exist on your `PATH`.

#### 3. Check compatibility and refresh snapshots

Run diagnostics after updating:

```bash
cowsh doctor
```

* **Outdated `default` snapshot:** `cowsh` checks `format_version`, `vmm_version`, `device_layout_version`, and host GIC parameters. On `v0.2.0` release builds upgrading from `v0.1.x` (where an older `~/.cowsh/snapshots/default/` already exists), rebuild `default` once with:

  ```bash
  cowsh freeze default --force
  ```

  *(Builds on `main` after `v0.2.0` also auto-refresh plain, diskless `default` snapshots automatically when outdated.)*

* **Custom or named snapshots:** Re-freeze any custom snapshot with `--force`, re-passing original options such as `--disk`, `--disk-size`, or `-m`:

  ```bash
  cowsh freeze <name> --force
  ```

* **Refreshing cached base kernel & initramfs:** Because `cowsh` caches the downloaded kernel bundle in `~/.cowsh/kernels/linux-arm64/`, clear that directory before re-freezing if you want to fetch the latest pinned bundle cleanly:

  ```bash
  rm -rf ~/.cowsh/kernels/linux-arm64
  cowsh freeze default --force
  ```

## Uninstalling cowsh

`cowsh` stores no launch agents, kernel extensions, or system-wide daemons—everything lives in the installed `cowsh` binary and `$COWSH_HOME` (default `~/.cowsh`).

### Built-in uninstall (`cowsh --uninstall`)

On builds from `main` (and releases after `v0.2.0`), remove `cowsh` directly:

```bash
cowsh --uninstall              # prompts for confirmation
cowsh --uninstall --yes        # non-interactive confirmation
cowsh --uninstall --keep-data  # remove binary only; keep ~/.cowsh
cowsh --uninstall --data-only  # remove ~/.cowsh only; keep binary
```

`cowsh --uninstall` stops all running pools under `$COWSH_HOME/run/`, deletes `$COWSH_HOME` including all snapshots, installed distros, cached kernels, pool state, and temp disks (unless `--keep-data`), sweeps any leftover `cowsh-*` runtime temp artifacts from `$TMPDIR`, unlinks the running binary and any leftover `.cowsh.update.*`/`.cowsh.tmp.*` staging files (using `sudo` if required, unless `--data-only`), and warns if any extra `cowsh` binaries remain on `PATH`.

> [!TIP]
> To remove a single distro or snapshot cleanly (including its running pool and `$COWSH_HOME/run/pool-<name>.*` files) without uninstalling `cowsh`, run `cowsh distro rm <name>` or `cowsh snapshot rm <name>`.

### Manual uninstall (or `v0.2.0` and earlier)

1. **Stop any running worker pools** (repeat `cowsh pool stop <name>` if you started pools for non-default snapshots):

   ```bash
   cowsh pool stop
   ```

2. **Delete the `cowsh` binary** (check `which -a cowsh` if you installed to a custom `COWSH_INSTALL_DIR`):

   ```bash
   sudo rm -f /usr/local/bin/cowsh
   rm -f ~/.local/bin/cowsh
   ```

3. **Delete cached kernels, snapshots, pool state, and preserved `--keep-disk` clones**:

   ```bash
   rm -rf "${COWSH_HOME:-$HOME/.cowsh}"
   ```

> [!TIP]
> To free space or delete only one named snapshot without uninstalling `cowsh`, run `cowsh snapshot list` and `cowsh snapshot rm <name>` instead of deleting `~/.cowsh`.

## First-run base bundle (`base-0.3.0`)

The first time you run `cowsh`, `cowsh freeze`, or `cowsh --cold`, `cowsh` downloads the pinned Linux `6.12.11` kernel and initramfs bundle into `~/.cowsh/kernels/linux-arm64/` and verifies all SHA-256 digests before moving them into place.

| Property | Value (`v0.3.0`) |
| :--- | :--- |
| Guest kernel | ARM64 Linux `6.12.11` (`guest/kernel/cowsh_arm64_defconfig`, `CONFIG_VIRTIO_NET=y`, `SMP`) |
| Initramfs | Static `aarch64-unknown-linux-musl` `cowsh-init` + `busybox-static` |
| Tarball SHA-256 | `5d0372736328720aa8ecc02ea3f0bca80a9619ddc407fb8c6dde1e3e90a32cb6` |
| Release tag | `base-0.3.0` (`cowsh-base-arm64.tar.gz`) |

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

`cowsh` uses snapshot format `COWSHST7` (v0.3.0). Plain auto-bootstrapped `default` snapshots rebuild automatically when an older format (`COWSHST1`–`COWSHST6`) is detected, while named or customized snapshots are cleanly rejected so machine registers never mismatch. Recreate any saved custom snapshot once:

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
