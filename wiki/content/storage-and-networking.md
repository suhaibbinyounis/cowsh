---
title: Disks, Diffs & Networking
subtitle: APFS Copy-on-Write ext4 disks, pure-Rust filesystem diffs and cache-coherent commits, warm runtime branching, user-space NAT, and host port forwarding.
keywords: [APFS, fclonefileat, ext4, disk, cowsh diff, commit, branch, virtio-blk, virtio-net, NAT, port forwarding, page cache]
related:
  - distros-and-cowfile | Distros & Cowfile
  - sdk | Rust SDK
  - architecture | Architecture & Internals
---

## APFS Copy-on-Write Disks

Every disk-backed `cowsh` session clones the snapshot's `ext4` disk image on APFS using macOS `fclonefileat(2)`. Cloning completes in microseconds and consumes zero additional disk blocks until the guest writes to a block.

All `ext4` operations (creation from a host directory, superblock validation, image resizing, directory extraction, and two-image diffing) are implemented in **pure Rust** inside `cowsh-vmm`. No `mke2fs`, loopback mounts, or root privileges are required.

```bash
# Create a sparse 1 GiB ext4 disk in pure Rust
cowsh disk create data --size 1G

# Pack a host directory directly into a new sparse ext4 disk image
cowsh disk import ./my-app --name app-disk

# Grow an existing sparse ext4 disk image
cowsh disk resize data --size 4G

# Attach a disk to a snapshot freeze
cowsh freeze -s dev --disk data
```

## Live Host Directory Mounting (`--mount` / `virtio-fs`)

Mount a macOS directory directly into the Linux guest with `--mount <host_dir>:<guest_path>[:ro]` over `cowsh`'s built-in VirtIO-fs (FUSE v7.31) device:

```bash
# Live read-write mount on a thawed snapshot (instant, zero copy)
cowsh --mount .:/work -c "ls -la /work && echo from-linux > /work/out.txt"

# Live read-only mount (guest writes fail with EROFS)
cowsh --mount .:/work:ro -c "cat /work/README.md"

# Also works with --cold
cowsh --cold --mount .:/work -c "ls /work"
```

- **Works on thawed snapshots:** Newly frozen snapshots probe the VirtIO-fs MMIO device (`tag = "host"`) while idle during freeze, so `--mount` attaches any host directory at thaw time with zero cold-boot penalty. If you pass `--mount` against an older snapshot created before `virtio-fs` support, re-freeze it once with `cowsh freeze --force` (or pass `--cold`).
- **Strict host root confinement:** The VMM rejects `..` traversal components and refuses to open symlinks that resolve outside the mounted host directory. Read-only mounts enforce `-EROFS` both in the guest mount (`-o ro`) and in the host FUSE backend.
- **`--mount` vs `-v`/`--volume`:** Use `--mount` for live, zero-copy bidirectional access to host project trees. Use `-v`/`--volume` when you want an isolated sparse `ext4` copy that only syncs back on exit (or stays completely discarded with `:ro`).

## Linux Command Shims (`cowsh shim`)

Expose Linux tools from any snapshot directly on your macOS `PATH` so terminals, build scripts, and IDEs can invoke them without prefixing `cowsh`:

```bash
# Register Linux tools as host shims in ~/.cowsh/shims/
cowsh shim add gcc -d debian
cowsh shim add pytest --as lpytest -d python --ro
cowsh shim add strace -d ubuntu

# Add ~/.cowsh/shims to your shell PATH (or put this line in ~/.zshrc)
eval "$(cowsh shim path)"

# Call them directly from any macOS project folder
gcc -O2 main.c -o app
lpytest tests/
```

Every shim automatically live-mounts your current macOS working directory into `/work` (customizable via `--guest-dir`) over `virtio-fs`, sets guest `PWD` to `/work`, and rewrites absolute macOS paths inside `$PWD` (including `--flag=/host/path`) to `/work/...` so IDE and build-tool arguments work unmodified. Manage registered shims anytime with `cowsh shim list` and `cowsh shim rm <alias>`.

## IDE Remote-SSH Bridge (`cowsh ide`)

Connect VS Code, Cursor, Zed, JetBrains, or plain `ssh` directly into a `cowsh` Linux snapshot with your macOS project live-mounted at `/work` over `virtio-fs`:

```bash
# One-time setup: add `Include "~/.cowsh/ide/ssh_config"` to ~/.ssh/config
cowsh ide ssh-config --install

# Start a Remote-SSH bridge for the current folder (requires openssh-server or dropbear in the snapshot)
cowsh ide up . -d debian --open cursor

# Check active sessions or tear them down
cowsh ide list
cowsh ide down --all
```

`cowsh ide up` automatically generates a per-session Ed25519 keypair under `~/.cowsh/ide/<name>/`, binds a free localhost port forwarded to guest `sshd` (or `dropbear`) on port `2222`, enables outbound `--net`, mounts your host project directory over `virtio-fs`, and updates `~/.cowsh/ide/ssh_config` with a ready-to-use `Host cowsh-<name>` entry.

## Linux Desktop Apps & Native macOS Windows (`cowsh apt|apk|dnf|flatpak`, `--gui`, `cowsh app`)

Install Linux GUI applications straight into macOS `/Applications` in a single command, or run any Wayland/Xwayland app directly in a native macOS window (`NSWindow`):

```bash
# One-command install into /Applications (auto-creates GUI snapshot + Noto/emoji fonts + .icns icon)
cowsh apt install firefox-esr
cowsh apk install firefox
cowsh dnf install gimp
cowsh flatpak install org.libreoffice.LibreOffice

# Ephemeral mode: every launch starts completely fresh with zero saved state
cowsh apk install firefox --ephemeral

# Search or uninstall packages (removes orphaned .app bundles automatically)
cowsh apt search gimp
cowsh apk remove firefox

# Manage registered apps, launch from CLI, or wipe saved per-app state
cowsh app list
cowsh app launch firefox
cowsh app reset firefox
cowsh app rm firefox

# Or run a one-off Wayland app directly without creating a bundle
cowsh -d debian --gui -c "weston-terminal"
cowsh app sync debian
```

- **One-command provisioning (`apt`, `apk`, `dnf`, `flatpak`):** Running `cowsh apt install`, `cowsh apk install`, `cowsh dnf install`, or `cowsh flatpak install` automatically creates a GUI-ready `4096 MiB` / `4 vCPU` snapshot (`debian`, `alpine`, `fedora`, or `debian` with Flathub for `flatpak`) if it does not already exist, installs multilingual Noto and emoji fonts so international scripts render cleanly, commits the installed packages into the snapshot, extracts each new `.desktop` entry's PNG icon into `Contents/Resources/AppIcon.icns`, and places the `.app` bundle directly in `/Applications` (falling back to `~/Applications/cowsh Apps` if `/Applications` is not writable, or `COWSH_APPS_DIR` / `--dir`).
- **Persistent vs. ephemeral app state:** Installed apps default to `--persist`, which stores each app's `$HOME` and XDG config/data/cache under `~/.cowsh/apps/<slug>/home` so logins, profiles, and settings survive across launches while the root filesystem remains Copy-on-Write. Pass `--ephemeral` during install (or `cowsh app sync` / `cowsh app add`) for a clean, stateless session on every launch, or run `cowsh app reset <slug>` anytime to wipe saved state.
- **Note on `snap`:** Snap (`snapd`) requires `systemd` as PID 1 along with squashfs, loop devices, and AppArmor confinement, which `cowsh`'s millisecond `cowsh-init` microVM intentionally avoids. Use `cowsh apt`, `cowsh flatpak`, or `cowsh apk` instead.
- **Zero external host setup:** `cowsh --gui` runs a built-in pure-Rust Wayland server inside `cowsh-init` (`/run/cowsh/wayland-0`, with automatic `Xwayland :0 -rootless` fallback if `Xwayland` is installed in the guest distro), streams dirty-strip 60 Hz window frames and mouse/keyboard/clipboard events over `virtio-vsock`, and presents native macOS windows via AppKit and CoreGraphics. No XQuartz, `xhost`, PulseAudio, or `--net` is required.
- **Native Retina 2x HiDPI & fullscreen:** Supports `backingScaleFactor`, `wl_surface.enter(wl_output)`, `wp_viewporter` v1, `wl_subcompositor` + `zxdg_decoration_manager_v1` subsurface compositing, and native macOS fullscreen sync (`xdg_toplevel.set_fullscreen`).
- **Zero-setup VirtIO sound (`virtio-snd`):** Exposes a VirtIO 1.2 Sound PCM playback device (`CONFIG_SND_VIRTIO=y` in the guest kernel) bridged to macOS `AudioToolbox` `AudioQueue` on a dedicated `cowsh-audio` worker thread so browser and media audio play directly through your Mac speakers.
- **Zero impact on non-GUI runs:** The Wayland server, macOS AppKit event loop, and `cowsh-audio` thread are strictly gated behind `--gui`. Standard CLI runs, CoW snapshot thaws, and warm pool workers never initialize Cocoa or AudioToolbox, never flash a Dock icon, and add 0 ms overhead.
- **Safe `/Applications` cleanup:** Every `cowsh`-generated bundle embeds `# cowsh-app v1` in `Contents/MacOS/launcher`. `cowsh app rm`, `cowsh <pm> remove`, and `cowsh uninstall` strictly verify that marker and never touch non-`cowsh` apps in `/Applications`.

## Inspecting Changes with Diff & Commit

Run a session with `--keep-disk` to retain the session's APFS clone after exit. You can then inspect every added, modified, or deleted file, symlink, or directory against the base snapshot before deciding whether to commit or discard it.

```bash
# Run a session and retain its cloned disk
cowsh -s alpine --keep-disk -c "echo hello > /etc/motd && apk add jq"

# Inspect exact filesystem changes (added, modified, deleted)
cowsh diff <session-disk>

# Commit the changes into the snapshot atomically
cowsh snapshot commit -s alpine <session-disk>

# Or discard the clone without touching the base snapshot
cowsh disk discard <session-disk>
```

> [!NOTE]
> **Page-cache coherence on commit:** Replacing `disk.ext4` underneath an existing frozen Linux RAM image would leave the guest kernel's in-memory page cache pointing at stale blocks. `cowsh snapshot commit` (and `Cowsh::commit_disk` in `cowsh-sdk`) automatically re-freezes the snapshot against the updated disk image and swaps the snapshot directory atomically, guaranteeing consistent reads on every subsequent thaw.

> [!TIP]
> For quick one-liners where you already know you want to keep the changes, pass `--persist` instead of `--keep-disk` + `commit`.

## Warm Runtime Branching

Fork a brand-new snapshot directly from an existing snapshot or a live running session without cold-booting from scratch:

```bash
# Branch from an existing snapshot
cowsh freeze -s dev-v2 --from-snapshot dev

# Branch from a live running session
cowsh freeze -s debug-point --from-running <session-id>
```

In `cowsh-sdk`, `FreezeConfig` supports combining `from_snapshot` with `setup_command` and `setup_stdin`, which is the same mechanism `cowsh build` uses to compile `Cowfile` layers cleanly into new frozen snapshots.

## Networking and Port Forwarding

By default, every microVM boots completely air-gapped with no `virtio-net` device attached.

### Outbound User-Space NAT

Pass `--net` to attach a `virtio-net` device backed by `cowsh`'s built-in user-space TCP/UDP/DNS NAT stack. Outbound connections terminate on normal unprivileged host sockets, so no root privileges, `vmnet` entitlements, or host network bridges are required. Host DNS resolvers are discovered automatically via macOS `scutil --dns` (with `/etc/resolv.conf` and `1.1.1.1` fallback), and `--net` also works over the pre-warmed worker pool (`CWPL v4`).

```bash
cowsh -s alpine --net -c "curl -sI https://cowsh.suhaib.in | head -n 5"
```

### Egress Allowlists (`--net-allow`)

For untrusted agent code or CI jobs that only need specific registries or APIs, restrict outbound traffic with `--net-allow` (repeatable or comma-separated; implies `--net`):

```bash
# Allow only PyPI and GitHub; block all other hosts, private LANs, and cloud metadata
cowsh -s alpine --net-allow pypi.org,*.pythonhosted.org,*.github.com \
  -c "pip install --no-cache-dir requests"
```

When `--net-allow` is set, the in-VMM NAT stack:
- Blocks private RFC 1918 LANs (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), loopback (`127.0.0.0/8`), CGNAT (`100.64.0.0/10`), and link-local/cloud metadata (`169.254.0.0/16`) unless explicitly allowed by IP or CIDR.
- Snoops guest DNS A-record responses to bind resolved IPs dynamically to matching domain and wildcard (`*.example.com`) rules.
- Immediately returns a TCP `RST` for blocked outbound SYNs (and drops blocked UDP) instead of hanging until timeout.

### Host-to-Guest Port Forwarding

Expose a service listening inside the guest onto macOS `127.0.0.1` with `-p <host_port>:<guest_port>` (repeatable, implies `--net`):

```bash
cowsh -s alpine -p 8080:8000 -c "python3 -m http.server 8000"
```

Traffic sent to `127.0.0.1:8080` on macOS is forwarded directly into guest port `8000` through the user-space NAT stack.
