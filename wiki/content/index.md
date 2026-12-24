---
title: cowsh
subtitle: Run Linux on your Mac and use it like it's part of macOS. Open Linux apps from /Applications and Spotlight, or run fast, clean Linux environments in milliseconds.
keywords: [cowsh, real Linux on Mac, install Linux apps on Mac, Apple Silicon, Hypervisor.framework, ARM64, Linux, microVM, Copy-on-Write, Wayland, Cowfile, matrix, MCP, cowsh-sdk, Rust]
---

{{stats-hero}}

<figure class="screenshot-card" style="margin: 22px 0 26px;">
  <img src="./assets/cowsh-demo.gif" alt="cowsh demo showing live CLI microVMs, Alpine Linux with --net-allow firewall, M4 benchmark comparison, Linux GUI bridge, and Cowsh.app Control Center" loading="lazy" decoding="async">
  <figcaption><strong>CLI, Internet Firewall, M4 Speed &amp; Native macOS GUI</strong>Real microVM runs, Alpine HTTPS with <code>--net-allow</code>, verified Apple M4 latency bars, and <code>Cowsh.app</code> Control Center.</figcaption>
</figure>

## Your Mac Can Run Linux Programs. `cowsh` Makes It Feel Natural.

Ever needed a Linux-only app, a real Linux terminal, or a clean Linux environment, without wanting to leave your Mac or manage a separate desktop VM? That is what `cowsh` is for.

`cowsh` runs real ARM64 Linux (`6.12.11`) on Apple Silicon Macs and brings it directly into macOS. You do not need to learn hypervisors, kernels, or container daemons to use it. Linux applications and Linux environments become a natural part of your Mac workflow.

```bash
# Install a Linux desktop app straight into macOS /Applications (icon, Retina 2x, audio included)
cowsh apt install kolourpaint
cowsh apk install firefox --ephemeral
cowsh flatpak install org.gimp.GIMP

# Run Linux commands directly from your Mac terminal (instant, feels completely natural)
cowsh -c "uname -a"
cowsh -s ubuntu -c "apt --version"
cowsh --mount .:/work -c "ls /work"

# Or drop into a real, clean ARM64 Linux shell in milliseconds
cowsh
```

## Three Ways to Use One Linux Engine

### 1. Linux Apps on Your Mac

Install a Linux desktop app from Debian (`apt`), Alpine (`apk`), Fedora (`dnf`), or Flathub (`flatpak`). `cowsh` creates a real `.app` bundle in `/Applications` with the app's icon so you can open it from **Finder** or **Spotlight** alongside your regular Mac apps. Windows render natively with Retina 2x HiDPI, fullscreen, and working macOS audio. Keep app data across launches (`--persist`, default) or start clean every time (`--ephemeral`). See [Linux Apps & Native GUI](./linux-apps.md).

### 2. Real Linux Environments Whenever You Need One

Open a real Linux terminal in milliseconds. Work with Ubuntu, Debian, Alpine, Fedora, or any ARM64 OCI image without installing separate virtual machines. Keep your work in persistent snapshots or throw an environment away and start fresh. Mount macOS folders live (`--mount`), expose Linux CLI tools directly on your macOS `PATH` (`cowsh shim`), and attach VS Code, Cursor, or Zed over Remote-SSH (`cowsh ide`). See [Mounts, Shims & IDE](./macos-integration.md) and [Distros & Cowfile](./distros-and-cowfile.md).

### 3. Programmable Linux for Developers & AI Agents

Build reproducible environments from `Cowfile` or `Dockerfile` (`cowsh build`), run one test suite across multiple Linux distros in parallel (`cowsh matrix`), control network egress with domain/IP allowlists (`--net-allow`), or drive isolated Linux execution programmatically through `cowsh-sdk` (Rust), the zero-dependency Python and TypeScript SDKs, and the built-in JSON-RPC 2.0 MCP server (`cowsh mcp`). See [Matrix & MCP](./matrix-and-mcp.md) and [Rust SDK](./sdk.md).

## Native macOS App (`Cowsh.app`)

Prefer a visual interface? `Cowsh.app` is a native SwiftUI Control Center and menu bar app for managing live telemetry, warm pools, 12 Linux distros, the Linux App Store, Shims, IDE bridges, `Cowfile` builds, and parallel matrix runs.

- **Build locally (recommended, zero macOS warning):** `git clone` the repo and run `make build && ./macos/build.sh --install`.
- **Prebuilt `.dmg` (no Rust/Homebrew required):** Download **`Cowsh-darwin-arm64.dmg`** from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases) and drag `Cowsh.app` to `Applications`. *Note: because `Cowsh.app` is open-source and ad-hoc signed (not Apple-notarized), macOS Gatekeeper will show an "Apple could not verify Cowsh.app" alert on first launch — allow it once via **System Settings → Privacy & Security → Open Anyway** or `xattr -cr /Applications/Cowsh.app`.*

<div class="screenshot-grid">
  <figure class="screenshot-card">
    <img src="./assets/app-overview.png" alt="Cowsh Control Center Overview showing live CPU, RAM, APFS disk footprint, and warm pools" loading="lazy" decoding="async">
    <figcaption><strong>Control Center Overview</strong>Live CPU, RAM, APFS disk footprint, and warm pool controls.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="./assets/app-snapshots.png" alt="Cowsh Snapshots and 12 built-in ARM64 Linux distros gallery" loading="lazy" decoding="async">
    <figcaption><strong>Snapshots &amp; 12 Linux Distros</strong>Visual ARM64 distro presets, OCI images, branching, and repair.</figcaption>
  </figure>
</div>

See all app screenshots and details in [Mounts, Shims, IDE & Cowsh.app](./macos-integration.md) or [Install & Setup](./install.md).

## How `cowsh` Is Different

`cowsh` is not trying to be another container daemon or a traditional desktop VM manager. Each tool asks a different question:

| Category | Primary question | Experience |
| --- | --- | --- |
| **Docker** | *How do I package and run this app in a container?* | Runs containers sharing one Linux kernel inside a background VM. |
| **Traditional VM software** | *How do I run another operating system?* | Boot and manage a full separate computer inside a desktop window. |
| **Linux VM managers (e.g. Lima)** | *How do I provision a Linux VM on macOS?* | Create and manage long-lived Linux VMs from the terminal. |
| **`cowsh`** | ***How do I use Linux directly from my Mac?*** | **Linux apps open like Mac apps; commands and workflows run in fast, dedicated ARM64 Linux microVMs.** |

- **Linux apps become part of macOS:** Installed apps live in `/Applications` and launch from Spotlight rather than inside a remote desktop window.
- **Each execution gets its own real Linux VM:** Hardware-virtualized on Apple's `Hypervisor.framework` with snapshot-restored Copy-on-Write memory (`1.5 ms` pooled to `6.9 ms` daemonless), idling at `0.0%` CPU and `~3.1 MiB` per standby pool worker.
- **Disposable or persistent by choice:** Run clean one-off environments, keep per-app state, branch from live snapshots, or build cached environments with `Cowfile`.
- **Connects Linux to macOS:** Live `virtio-fs` mounts, `PATH` shims, IDE Remote-SSH, native Cocoa windows, and `AudioToolbox` sound forwarding are built in with zero XQuartz, zero PulseAudio, and zero root.

## Core Capabilities

{{feature-grid}}

## Quick Taste

```bash
# 1. Install
cargo install cowsh

# 2. Install a Linux desktop app straight into /Applications
cowsh apt install kolourpaint
cowsh apk install firefox --ephemeral

# 3. Open a real Linux terminal (downloads signed base kernel on first run)
cowsh

# 4. Live-mount your folder, shim Linux tools onto PATH, or attach your IDE
cowsh --mount .:/work -c "ls -la /work"
cowsh shim add gcc -d debian && eval "$(cowsh shim path)"
cowsh ide up . -d debian --open cursor

# 5. Test across Alpine, Debian, and Ubuntu in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "pytest -q"
```

## How It Works Under the Hood

You do not need to know any of this to use `cowsh`, which is the point. Under the hood, `cowsh` is built in pure Rust on Apple's `Hypervisor.framework`, combining a custom ARM64 VMM, snapshot-restored `MAP_PRIVATE` Copy-on-Write memory, APFS `fclonefileat(2)` disks with `F_PUNCHHOLE` space reclamation, a built-in pure-Rust Wayland compositor streamed over `virtio-vsock` to native macOS `NSWindow`s, and `virtio-snd` audio bridged to `AudioToolbox`. Hardware virtualization provides a strong OS-level isolation boundary per run (note that it has not yet undergone an independent third-party security audit for arbitrary untrusted workloads).

{{diagram:lifecycle}}

## Documentation Map

{{category-portal}}

## Frequently Asked Questions

### Can I really install Linux-only GUI apps on my Mac with one command?

Yes. Run `cowsh apt install <pkg>` (Debian), `cowsh apk install <pkg>` (Alpine), `cowsh dnf install <pkg>` (Fedora), or `cowsh flatpak install <app-id>` (Flathub). `cowsh` provisions a GUI-ready snapshot, installs fonts and toolkit plugins, extracts the app's `.icns` icon, and places a native `.app` launcher in `/Applications` so you can open it from Spotlight or Finder. See [Linux Apps & Native GUI](./linux-apps.md).

### How do Linux GUI apps work without XQuartz or VNC?

`cowsh` includes a pure-Rust Wayland compositor inside its guest `cowsh-init` (with automatic `Xwayland` fallback) that streams dirty-strip 60 Hz Retina 2x frames over `virtio-vsock` to a native macOS AppKit/CoreGraphics `NSWindow`, paired with a `virtio-snd` device bridged to macOS `AudioToolbox` for zero-setup audio. See [Architecture & Stack](./architecture.md).

### How is `cowsh` different from Docker Desktop on macOS?

Docker is built to package and run containers sharing a single Linux kernel. `cowsh` is built to make real Linux directly usable from macOS: Linux desktop apps open like native Mac apps, and commands or workflows run in dedicated hardware-virtualized ARM64 Linux microVMs with zero background daemon required.

### Does `cowsh` require root privileges or a background daemon?

No. `cowsh` runs completely unprivileged on macOS 15+ Apple Silicon using the standard `com.apple.security.hypervisor` ad-hoc entitlement, APFS `fclonefileat(2)` clones, pure-Rust `ext4` images, and a user-space NAT stack. The `CWPL v4` worker pool is strictly opt-in.

### Can `cowsh` build existing Dockerfiles?

Yes. `cowsh build` supports both `Cowfile` and standard `Dockerfile` syntax (`FROM`, `ARG`, `RUN`, `COPY`, `WORKDIR`, `ENV`, `CMD`, `ENTRYPOINT`, `LABEL`, plus accepted Dockerfile no-ops like `EXPOSE` and `USER`) and compiles them into SHA-256 cached microVM snapshots.

### Can I embed `cowsh` inside a Rust, Python, or TypeScript app or AI agent?

Yes. Add `cowsh-sdk = "0.10"` in Rust for programmatic snapshot execution, `1.5 ms` `PoolClient` dispatch, warm branching, `Cowfile` hashing, parallel `MatrixConfig` runs, and pure-Rust `ext4` diffs (see [Rust SDK](./sdk.md)). Zero-dependency Python and TypeScript SDKs also ship in `sdks/`, and `cowsh mcp` provides a ready-to-use JSON-RPC 2.0 MCP server for Claude Desktop, Cursor, and other AI agents (see [Matrix & MCP](./matrix-and-mcp.md)).
