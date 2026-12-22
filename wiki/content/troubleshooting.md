---
title: Troubleshooting & Common Issues
subtitle: How to fix outdated snapshots after upgrades, debug Linux GUI app launches, resolve hypervisor entitlements, reclaim APFS disk space, and reset the worker pool.
applies_to: cowsh v0.10.3+
platform: Apple Silicon macOS 15+
keywords: [troubleshooting, outdated snapshot, incompatible snapshot, cowsh freeze --force, cowsh doctor, launch.log, Qt wayland, HV_DENIED, entitlements, disk full, fstrim, worker pool]
related:
  - install|Install & Setup
  - linux-apps|Linux Apps & Native GUI
  - storage-and-networking|Disks, Diffs & Networking
  - cli|CLI & Environment
---

Start with `cowsh doctor` whenever something looks wrong. It checks Apple Silicon `Hypervisor.framework` access, ad-hoc entitlements, the signed Linux `6.12.11` kernel/initramfs bundle, snapshot store health, and worker pool status in one shot:

```bash
cowsh doctor
```

## Outdated or Incompatible Snapshots

When you upgrade `cowsh` across a `major.minor` release (for example `0.9.x` to `0.10.x`), or if macOS changes Hypervisor.framework GIC parameters across a major OS update, you may see:

```text
cowsh: snapshot was created by cowsh 0.9.1 (current VMM is 0.10.0); rebuild with `cowsh freeze <name> --force`
```

> [!NOTE]
> Patch releases in the same `major.minor` series (such as `0.10.0` to `0.10.2`) remain fully compatible with existing snapshots. You do not need to rebuild snapshots for patch upgrades.

### How `cowsh` handles upgrades automatically

- **Plain `default` snapshot** (no custom RAM, disk, or kernel): automatically rebuilt on next run.
- **Disk-backed GUI/distro snapshots** used by `cowsh apt|apk|dnf|flatpak` and `cowsh app`: automatically refreshed in place while preserving your installed packages in `base.ext4`.
- **Custom `default` snapshot** (created with custom `--ram`, `--disk`, or kernel): `cowsh` intentionally refuses to overwrite it automatically so it does not discard your sizing.

### How to fix each case

```bash
# 1. Inspect all snapshots and their VMM versions
cowsh snapshot ls

# 2. Rebuild the default snapshot (add --ram / --disk if you use custom sizing)
cowsh freeze default --force

# 3. Rebuild a named distro snapshot cleanly from OCI
cowsh distro create ubuntu --force
cowsh distro create debian --force
cowsh distro create alpine --force

# 4. Verify integrity (SHA-256 over base.state, base.mem, and base.ext4)
cowsh snapshot verify default

# 5. Remove a broken or unused snapshot cleanly
cowsh snapshot rm <name>
```

> [!TIP]
> If you have a custom disk-backed snapshot whose packages you want to keep while updating the VMM state, copy its `base.ext4` out (or back it up), re-freeze with `--disk`, and pass `--force`.

## Linux GUI App Issues

### App fails to open or closes immediately from Spotlight / Finder

When launched from Finder or Spotlight (no TTY attached), `cowsh` writes stdout/stderr to `~/.cowsh/apps/<slug>/launch.log` and displays a native macOS alert with the error tail if the app exits immediately. Run the built-in diagnostics and auto-repair tools:

```bash
# 1. Inspect executable, missing shared libraries, Xwayland, D-Bus, Mesa GL, and log hints
cowsh app doctor <slug>

# 2. Install missing GUI runtime dependencies (Xwayland, dbus-x11, Mesa GL, Qt Wayland, fonts, machine-id)
cowsh app repair <slug>
# Or repair every snapshot used by your installed apps:
cowsh app repair --all

# 3. View or clear the recorded launch log
cowsh app logs <slug>
cowsh app logs <slug> --clear

# 4. Retry with explicit runtime overrides + verbose output
cowsh app launch <slug> --x11 -v
cowsh app launch <slug> --no-sandbox --software-gl -v
```

You can also click the **`…`** menu on any installed app card inside **`Cowsh.app`** to run **Diagnose**, **Repair GUI Runtime**, **View Launch Log**, or **Launch with X11 / --no-sandbox** without opening a terminal.

### Qt error: `Could not find the Qt platform plugin "wayland"`

`cowsh` automatically enables `QT_QPA_PLATFORM='wayland;xcb'` and installs Qt5/Qt6 Wayland plugins + `Xwayland` during `cowsh apt|apk|dnf install`. On older snapshots or manually installed Qt apps, run `cowsh app repair <slug>` (or install `qtwayland5`/`qt6-wayland` for Debian/Ubuntu, `qt5-qtwayland`/`qt6-qtwayland` for Alpine/Fedora).

### Corrupted app profile or stuck settings

Because persistent apps store their `$HOME` under `~/.cowsh/apps/<slug>/home` separately from the Copy-on-Write Linux rootfs, you can wipe an app's saved settings without uninstalling the app:

```bash
cowsh app reset <slug>
```

### Missing audio in a Linux GUI app

Audio requires a snapshot created with `cowsh v0.10.0+` (which exposes `virtio-snd` Slot 4 and boots Linux `6.12.11` with `CONFIG_SND_VIRTIO=y`). Check `cowsh snapshot ls` and rebuild the snapshot if its VMM version is older than `0.10.0`.

### Missing fonts or square boxes (tofu) for emoji / CJK text

GUI snapshots created by `cowsh apt|apk|dnf|flatpak install` include Noto and emoji fonts automatically. On a manually created snapshot, install `fonts-noto` and `fonts-noto-color-emoji` (Debian/Ubuntu) or `font-noto` and `font-noto-emoji` (Alpine).

### Missing app icon in `/Applications`

`cowsh` extracts PNG (`512x512` down to `32x32`), SVG (`scalable/apps/*.svg`), XPM, and symlinked Flatpak/theme icons automatically. If an older snapshot was created before `librsvg2-bin` (`rsvg-convert`) was installed, install it once and re-sync the snapshot's app bundles:

```bash
cowsh apt install librsvg2-bin --no-bundle
cowsh app sync ubuntu
```

### Slow 3D or OpenGL apps

`cowsh` uses a pure-Rust Wayland pipeline with Mesa software OpenGL/GLES (`llvmpipe` via `LIBGL_ALWAYS_SOFTWARE=1`) rather than hardware 3D GPU passthrough. Native 2D Linux apps (browsers, editors, IDEs, office suites, and 2D games) run smoothly at 2x Retina, while heavy 3D games will be CPU-bound.

## Command Syntax & Shell Quoting

### `cowsh: use -c to pass a command string`

Pass commands after `-c` (just like `sh -c`):

```bash
# Correct
cowsh -c "uname -a"
cowsh -s ubuntu -c "sleep 5 && echo done"

# Interactive shell (no -c)
cowsh
cowsh -s ubuntu
```

## Hypervisor & Entitlement Errors

### `HV_DENIED` or `HV_UNSUPPORTED`

`cowsh` requires **Apple Silicon (`arm64`)** and **macOS 15+**, and the binary must carry the `com.apple.security.hypervisor` entitlement.

- `cargo install cowsh` and Homebrew installs apply the ad-hoc entitlement automatically on first launch.
- If you built from source with `cargo build --release` and see `HV_DENIED`, sign the binary manually:

```bash
codesign --entitlements entitlements.plist --force -s - target/release/cowsh
./target/release/cowsh doctor
```

## Networking & `--net-allow` Issues

### `Temporary failure in name resolution` or no internet inside the VM

MicroVMs are **air-gapped by default** (`--net` is off unless requested, except during `cowsh distro create`, `cowsh build`, and `cowsh apt|apk|dnf|flatpak install`).

```bash
# Enable outbound user-space NAT
cowsh -s alpine --net -c "apk update"

# Or allow only specific domains/IPs
cowsh -s alpine --net-allow pypi.org,*.pythonhosted.org -c "pip install requests"
```

When `--net-allow` is set, private LAN and link-local/metadata ranges (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.169.254`, `127.0.0.0/8`) are blocked by default unless explicitly allowlisted.

## Disk Space & APFS Footprint

### `No space left on device` inside a snapshot

Resize a snapshot's `ext4` image in place:

```bash
cowsh disk resize ~/.cowsh/snapshots/ubuntu/base.ext4 --size 24576
```

### Reclaiming disk space after deleting files or uninstalling packages

Since `v0.10.2`, `virtio-blk` supports `VIRTIO_BLK_F_DISCARD` (`TRIM`) and `VIRTIO_BLK_F_WRITE_ZEROES` backed by macOS APFS `fcntl(F_PUNCHHOLE)`.

- Inside a persistent disk session, running `fstrim -v /` punches sparse holes in the underlying `.ext4` image and returns freed 4 KiB blocks to macOS APFS immediately.
- To clear downloaded OCI layer blobs from `~/.cowsh/cache/oci/sha256/`:

```bash
cowsh cache prune
```

- Remember that APFS sparse files report a large logical size in `ls -lh` while using much less physical SSD space. Check real physical usage with `du -sh`:

```bash
du -sh ~/.cowsh/snapshots/*
```

## Worker Pool Issues

If you run the optional `CWPL v4` worker pool and upgrade `cowsh` or see stale workers:

```bash
# Restart the pool cleanly
cowsh pool stop && cowsh pool start

# Check pool status
cowsh pool status

# Bypass the pool for a single run when debugging
COWSH_NO_POOL=1 cowsh -c "uname -a"
```

## Live Mounts, Shims & IDE Issues

- **Permissions on `--mount` folders:** Host directories mounted via `--mount HOST:GUEST` appear owned by `root:root` (`0:0`) inside Linux so `apt`, `npm`, `cargo`, and GUI apps do not fail on macOS UID/GID mismatches. Use `:ro` (`--mount .:/work:ro`) whenever you want read-only access.
- **`cowsh shim` command not found:** Make sure your shell profile includes `eval "$(cowsh shim path)"`, and verify registered shims with `cowsh shim list`.
- **`cowsh ide` Remote-SSH fails to connect:** Re-install the SSH config include block and check active sessions:

```bash
cowsh ide ssh-config --install
cowsh ide list
```

## Clean Reset or Full Uninstall

To remove `cowsh`, its snapshots, OCI cache, worker pool, and every `/Applications/*.app` bundle created by `cowsh` (without ever touching non-`cowsh` apps):

```bash
cowsh uninstall
```
