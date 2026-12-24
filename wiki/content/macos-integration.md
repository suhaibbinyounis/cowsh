---
title: Live Mounts, Shims & IDE
subtitle: Mount macOS folders live over virtio-fs, put Linux tools directly on your macOS PATH, and attach VS Code, Cursor, or Zed over Remote-SSH.
keywords: [virtio-fs, mount, shim, PATH, IDE, VS Code, Cursor, Zed, Remote-SSH, macOS integration]
related:
  - linux-apps | Linux Apps & Native GUI
  - storage-and-networking | Disks, Diffs & Networking
  - cli | CLI & Environment
---

## Live Host Directory Mounting (`--mount` / `virtio-fs`)

Mount any macOS directory directly into a Linux microVM with `--mount <host_dir>:<guest_path>[:ro]`, powered by `cowsh`'s built-in pure-Rust VirtIO-fs (FUSE v7.31) server:

```bash
# Live read-write mount on a thawed snapshot (instant, zero copy)
cowsh --mount .:/work -c "ls -la /work && echo from-linux > /work/out.txt"

# Live read-only mount (guest writes fail with EROFS)
cowsh --mount .:/work:ro -c "cat /work/README.md"

# Works identically with --cold
cowsh --cold --mount .:/work -c "ls /work"
```

### Key Properties

- **Works on thawed snapshots:** Newly frozen snapshots probe the VirtIO-fs MMIO device (`tag = "host"`) while idle during freeze, so `--mount` attaches any host directory at thaw time with zero cold-boot penalty.
- **Strict host root confinement:** The in-VMM FUSE backend rejects `..` traversal components and refuses to open symlinks that resolve outside the mounted host directory. Read-only mounts enforce `-EROFS` in both the guest mount (`-o ro`) and the host FUSE backend.
- **Guest root ownership compatibility:** VirtIO-fs reports host files as `uid 0 / gid 0` inside the guest so Linux tools running as root (such as `git`, Firefox, and Chromium) work cleanly without ownership errors while macOS file permissions remain unchanged on the host.
- **`--mount` vs. `-v`/`--volume`:** Use `--mount` for live, zero-copy bidirectional access to host project folders. Use `-v`/`--volume` when you want an isolated sparse `ext4` copy that only syncs back on clean exit (or discards all writes with `:ro`).

## Transparent macOS `PATH` Shims (`cowsh shim`)

Expose any Linux binary from any snapshot directly on your macOS `PATH` so terminals, Makefiles, scripts, and editors invoke Linux tools seamlessly without typing `cowsh`:

```bash
# Register Linux tools as host shims in ~/.cowsh/shims/
cowsh shim add gcc -d debian
cowsh shim add pytest --as lpytest -d python --ro
cowsh shim add strace -d ubuntu

# Add ~/.cowsh/shims to your shell PATH (or add this line to ~/.zshrc)
eval "$(cowsh shim path)"

# Call them directly from any macOS project directory
gcc -O2 main.c -o app
lpytest tests/
```

When you invoke a shim:

1. `cowsh` live-mounts your current macOS working directory (`$PWD`) into `/work` (customizable with `--guest-dir`) over `virtio-fs`.
2. Sets the guest working directory to `/work`.
3. Rewrites absolute macOS paths inside `$PWD` (including `--flag=/host/path`) into `/work/...` so build tools and IDEs work unmodified.

Manage shims anytime with `cowsh shim list` and `cowsh shim rm <alias>`.

## IDE Remote-SSH Bridge (`cowsh ide`)

Connect **VS Code**, **Cursor**, **Zed**, **JetBrains**, or plain `ssh` directly into a `cowsh` Linux snapshot with your macOS project live-mounted at `/work`:

```bash
# One-time setup: add `Include "~/.cowsh/ide/ssh_config"` to ~/.ssh/config
cowsh ide ssh-config --install

# Start a Remote-SSH bridge for the current folder (requires openssh-server or dropbear in the snapshot)
cowsh ide up . -d debian --open cursor

# Other editors
cowsh ide up . -d debian --open vscode
cowsh ide up . -d debian --open zed

# Inspect or stop running IDE bridges
cowsh ide list
cowsh ide down --all
```

`cowsh ide up` automatically:

- Generates a per-session Ed25519 SSH keypair under `~/.cowsh/ide/<name>/`.
- Binds a free localhost port forwarded to guest `sshd` (or `dropbear`) on port `2222`.
- Enables outbound `--net` and live-mounts your project directory over `virtio-fs`.
- Writes a ready-to-use `Host cowsh-<name>` entry into `~/.cowsh/ide/ssh_config`.

## Native macOS Control Center & Menu Bar App (`Cowsh.app`)

`Cowsh.app` is a self-contained native SwiftUI macOS companion app (menu bar popover + full Control Center window) that bundles the signed `cowsh` engine. You can build it locally with zero Gatekeeper warnings (`make build && ./macos/build.sh --install`), or download the prebuilt **`Cowsh-darwin-arm64.dmg`** from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases) and drag `Cowsh.app` to `Applications`.

> [!WARNING]
> Because the prebuilt `.dmg` is open-source and ad-hoc signed (not Apple-notarized), macOS 15+ Gatekeeper will warn *"Apple could not verify Cowsh.app"* on first launch. Allow it once via **System Settings → Privacy & Security → Open Anyway** or run `xattr -cr /Applications/Cowsh.app` (or build locally from source for zero warnings).

- **Live Performance & Cleanup:** Real-time CPU (% of total Mac capacity and core count), RAM footprint, APFS disk usage, running process list with one-click kill, warm pool worker controls, and one-click memory/cache cleanup.
- **Snapshots & 12 Built-In Distros:** Visual distro cards for all 12 built-in Linux presets plus custom ARM64 OCI images with RAM/disk/vCPU sliders, snapshot verification and one-click repair, branching (`--from-snapshot`), disk resizing, kept-clone diff/commit/discard, and a custom **Open Shell With...** launcher (`--mount`, `:ro`, `--net`, `--net-allow`, `--persist`, `-p`).
- **Linux App Store & Pre-Flight Check:** Search `apt`, `apk`, `dnf`, and `flatpak` repositories, pre-check ARM64 compatibility and download size before installing, toggle `--ephemeral` and `--no-home`, wrap custom commands (`cowsh app add`), and launch or stop apps directly.
- **Shims & Remote-SSH IDE:** Create and remove host `PATH` shims, copy the shell `PATH` snippet, install `~/.ssh/config` integration, and launch new Cursor, VS Code, or Zed sessions with a folder picker.
- **Build & Matrix (`PowerTools`):** Run `cowsh matrix` visually across multiple distros in parallel, build `Cowfile`/`Dockerfile` snapshots with live streaming logs, and install the `cowsh mcp` server into Claude Desktop, Cursor, or Windsurf in one click.
- **Diagnostics, Updates & Shortcuts:** Live streaming command logs, `cowsh doctor`, `cowsh bench` latency runner, auto/manual CLI and app updates, native macOS notifications, `⌘,` Settings (Launch at Login, Dock vs. menu-bar-only, preferred terminal & editor), `⌘1`–`⌘6` tab switching, and `⌘K` Command Palette.

### Screenshots

<figure class="screenshot-card" style="margin: 18px 0 22px;">
  <img src="../assets/cowsh-demo.gif" alt="cowsh demo showing live CLI microVMs, Alpine Linux with --net-allow firewall, M4 benchmark comparison, Linux GUI bridge, and Cowsh.app Control Center" loading="lazy" decoding="async">
  <figcaption><strong>Full Demo (CLI + GUI + Benchmarks)</strong>Live M4 terminal runs, Alpine HTTPS and <code>--net-allow</code> firewall, speed comparison, and all four <code>Cowsh.app</code> views.</figcaption>
</figure>

<div class="screenshot-grid">
  <figure class="screenshot-card">
    <img src="../assets/app-overview.png" alt="Cowsh Control Center Overview — Live telemetry, memory cleanup, and warm pools" loading="lazy" decoding="async">
    <figcaption><strong>Control Center Overview</strong>Live telemetry, memory cleanup, running VMs, and warm pools.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="../assets/app-snapshots.png" alt="Cowsh Snapshots & 12 Built-In ARM64 Linux Distros" loading="lazy" decoding="async">
    <figcaption><strong>Snapshots &amp; 12 Built-In Distros</strong>Create, inspect, branch, resize, and repair ARM64 Linux snapshots.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="../assets/app-store.png" alt="Cowsh Linux App Store — Search, ARM64 compatibility check, and featured apps" loading="lazy" decoding="async">
    <figcaption><strong>Linux App Store</strong>Search apt/apk/dnf/flatpak, pre-check ARM64 support, diagnose, and repair apps.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="../assets/app-powertools.png" alt="Cowsh Build & Matrix — Parallel multi-distro test runner, Cowfile builder, and MCP setup" loading="lazy" decoding="async">
    <figcaption><strong>Build, Matrix &amp; MCP</strong>Run multi-distro test matrices, build Cowfiles, and configure MCP clients.</figcaption>
  </figure>
</div>

Build and install `Cowsh.app` locally (recommended — zero Gatekeeper warning; requires Xcode Command Line Tools via `xcode-select --install`):

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
make build                      # skip if cowsh CLI is already installed via Cargo/Homebrew
./macos/build.sh --install --open
```

See the full step-by-step guide (including the optional `.dmg` installer) in [Install & Setup](./install.md).

