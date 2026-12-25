<p align="center">
  <img src="assets/logo.png" alt="cowsh official logo" width="120" height="120">
</p>

<h1 align="center">cowsh</h1>

[![Indexed on TensorBlock MCP Index](https://mcp-index.tensorblock.co/v1/servers/github-suhaibbinyounis-cowsh-8494fef8/badge.svg)](https://www.tensorblock.co/mcp/servers/github-suhaibbinyounis-cowsh-8494fef8)

<p align="center">
  <strong>Run Linux on your Mac. Use it like it's part of macOS.</strong>
</p>

<p align="center">
  Linux applications. Real Linux environments. Native macOS integration.<br>
  <code>v0.10.3</code> · Apple Silicon (macOS 15+) · Apache-2.0 · Zero Docker · Zero XQuartz · Zero Root
</p>

<p align="center">
  <a href="https://github.com/suhaibbinyounis/cowsh/actions/workflows/ci.yml"><img src="https://github.com/suhaibbinyounis/cowsh/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/suhaibbinyounis/cowsh/releases/latest"><img src="https://img.shields.io/github/v/release/suhaibbinyounis/cowsh" alt="Latest release"></a>
  <a href="https://crates.io/crates/cowsh"><img src="https://img.shields.io/crates/v/cowsh" alt="crates.io"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="Apache-2.0 License"></a>
  <a href="https://cowsh.suhaib.in"><img src="https://img.shields.io/badge/docs-cowsh.suhaib.in-0ea5e9" alt="Documentation"></a>
  <a href="https://github.com/suhaibbinyounis/cowsh/stargazers"><img src="https://img.shields.io/github/stars/suhaibbinyounis/cowsh?style=flat" alt="GitHub stars"></a>
  <a href="https://glama.ai/mcp/servers/suhaibbinyounis/cowsh"><img src="https://glama.ai/mcp/servers/suhaibbinyounis/cowsh/badges/score.svg" alt="Glama MCP Server"></a>
</p>

<p align="center">
  <a href="https://cowsh.suhaib.in">Documentation</a> ·
  <a href="#install-linux-apps-on-your-mac">Linux Apps on Mac</a> ·
  <a href="#find-what-you-need">All Features</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#under-the-hood-our-stack--how-gui-apps-work">Stack &amp; How It Works</a> ·
  <a href="docs/release-0.10.3.md">Release v0.10.3</a>
</p>

<p align="center">
  <img src="assets/cowsh-demo.gif" alt="cowsh demo showing live CLI microVMs, Alpine Linux with --net-allow firewall, M4 benchmark comparison, Linux GUI bridge, and Cowsh.app Control Center" width="880">
</p>

```bash
# Install a Linux desktop app into macOS /Applications and open it from Spotlight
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

Ever needed a Linux-only app, a real Linux terminal, or a clean Linux environment, without leaving your Mac or managing a separate virtual machine?

**`cowsh` is a native Linux environment for Apple Silicon Macs.** It runs real ARM64 Linux (`6.12.11`) in lightweight, hardware-virtualized microVMs so Linux desktop apps open from Finder, Spotlight, and `/Applications` like Mac apps, and fresh Linux environments for commands, development, testing, and AI agents start in milliseconds.

No separate Linux computer. No full VM desktop window to live inside. **No Docker Desktop, no QEMU, no XQuartz, no PulseAudio, no background daemon, and no root.**

## What You Can Do With `cowsh`

1. **Run Linux apps on your Mac:** Install desktop apps from Debian (`apt`), Alpine (`apk`), Fedora (`dnf`), or Flathub (`flatpak`). They appear in `/Applications` with their real icon and open as native macOS windows with Retina 2x HiDPI, fullscreen, and audio. Keep app state (`--persist`, default) or launch completely clean every time (`--ephemeral`).
2. **Use a real Linux terminal & clean environments:** Work with Ubuntu, Debian, Alpine, Fedora, or any ARM64 OCI image without installing separate virtual machines. Mount macOS folders live (`--mount .:/work`), put Linux tools like `gcc`, `pytest`, or `strace` directly on your macOS `PATH` (`cowsh shim`), and open VS Code, Cursor, or Zed over Remote-SSH (`cowsh ide`).
3. **Automate, test, and build with programmable Linux:** Build SHA-256 cached snapshots from `Cowfile` or `Dockerfile` (`cowsh build`), run tests across multiple distros in parallel (`cowsh matrix`), restrict egress (`--net-allow`), or drive isolated Linux execution from Rust, Python, TypeScript, and AI agents (`cowsh mcp`).

## How `cowsh` Is Different

`cowsh` is not trying to replace Docker or be another traditional VM manager. Each tool answers a different question:

| Category | Primary question | Experience |
| --- | --- | --- |
| **Docker** | *How do I run this app in a container?* | Runs containers sharing a single Linux kernel inside a background VM. |
| **Traditional VM software** | *How do I run another operating system?* | Boot and manage a full separate desktop computer inside a window. |
| **Linux VM managers (e.g. Lima)** | *How do I provision a Linux VM on macOS?* | Create and manage long-lived Linux VMs from the terminal. |
| **`cowsh`** | ***How do I use Linux directly from my Mac?*** | **Linux apps become Mac apps; commands and workflows run in fast, dedicated Linux microVMs.** |

- **Linux apps become part of the Mac workflow:** Click a Linux app in `/Applications` or launch it from Spotlight. You do not boot a desktop VM or open VNC.
- **Each execution gets its own real ARM64 Linux VM:** Powered by Apple's `Hypervisor.framework` with snapshot-restored Copy-on-Write memory (`1.5 ms` pooled to `6.9 ms` daemonless), idling at **0.0% CPU** and **~3.1 MiB** per standby pool worker.
- **Disposable or persistent by choice:** Discard changes automatically on exit, retain per-app state, branch from live snapshots, or build reusable environments with `Cowfile`.
- **Connects Linux to macOS instead of isolating you inside a guest desktop:** Live `virtio-fs` mounts, `PATH` shims, IDE integration, native Cocoa windows, and audio forwarding all share one engine.
- **Programmable from day one:** The CLI, Rust/Python/TypeScript SDKs, and MCP server all expose the exact same execution engine. *(Note: hardware virtualization provides a strong OS-level isolation boundary per run, though `cowsh` has not yet undergone an independent security audit for arbitrary hostile workloads.)*

## Find What You Need

| What you want to do | Command | Guide |
| --- | --- | --- |
| **Install Linux GUI apps into macOS `/Applications`** | `cowsh apt install kolourpaint` | [Linux Apps & Native GUI](wiki/content/linux-apps.md) |
| **Run a disposable Linux browser (fresh VM every launch)** | `cowsh apk install firefox --ephemeral` | [Linux Apps & Native GUI](wiki/content/linux-apps.md) |
| **Open an instant ephemeral Linux shell** | `cowsh` or `cowsh -c "uname -a"` | [Quick Start](#quick-start) |
| **Live-mount a macOS folder into Linux (`virtio-fs`)** | `cowsh --mount .:/work -c "ls /work"` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Use Linux CLI tools directly on your macOS `PATH`** | `cowsh shim add gcc -d debian` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Code inside Linux with Cursor, VS Code, or Zed** | `cowsh ide up . -d debian --open cursor` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Pull Alpine, Debian, Ubuntu, Fedora, or any OCI image** | `cowsh distro create ubuntu` | [Distros & Cowfile](wiki/content/distros-and-cowfile.md) |
| **Build cached snapshots from `Cowfile` / `Dockerfile`** | `cowsh build -t myapp .` | [Distros & Cowfile](wiki/content/distros-and-cowfile.md) |
| **Run tests across multiple Linux distros in parallel** | `cowsh matrix -d alpine,debian,ubuntu -- "pytest"` | [Matrix & MCP](wiki/content/matrix-and-mcp.md) |
| **Inspect exact disk diffs and commit atomically** | `cowsh diff <clone>` / `cowsh snapshot commit` | [Disks, Diffs & Networking](wiki/content/storage-and-networking.md) |
| **Give AI agents hardware-isolated Linux sandboxes** | `cowsh mcp` | [Matrix & MCP](wiki/content/matrix-and-mcp.md) |
| **Embed 1.5 ms microVMs in Rust, Python, or TypeScript** | `cowsh-sdk = "0.10"` | [Rust SDK](wiki/content/sdk.md) |
| **Fix outdated snapshots, GUI logs, or entitlements** | `cowsh doctor` / `cowsh freeze --force` | [Troubleshooting & FAQ](wiki/content/troubleshooting.md) |

## Install

Requires Apple Silicon (`arm64`) and macOS 15+.

### Recommended: Cargo, Homebrew, or Shell Script (Zero Gatekeeper Warning)

```bash
# Cargo (crates.io — builds locally)
cargo install cowsh

# Homebrew
brew install suhaibbinyounis/tap/cowsh

# Shell script (pin with COWSH_VERSION=v0.10.3)
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

On first launch, `cowsh` applies its macOS `com.apple.security.hypervisor` ad-hoc signature automatically and downloads the signed ARM64 Linux `6.12.11` kernel and initramfs bundle.

### Optional: Native macOS App (`Cowsh.app` / `.dmg`)

- **Build locally (recommended, zero Gatekeeper warning):** `git clone` this repo and run `make build && ./macos/build.sh --install`.
- **Prebuilt `.dmg` (no Rust/Homebrew required):** Download **`Cowsh-darwin-arm64.dmg`** (with **`Cowsh-darwin-arm64.dmg.sha256`**) from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases) and drag **Cowsh.app** to **Applications**.
  > **Note on macOS 15+ Gatekeeper:** Because `Cowsh.app` is free open-source software without a paid Apple Developer notarization certificate, macOS will show *"Apple could not verify Cowsh.app is free of malware"* when opening the prebuilt `.dmg`. Allow it once via **System Settings → Privacy & Security → Open Anyway**, or run `xattr -cr /Applications/Cowsh.app` in Terminal after dragging it to Applications.

Verify your environment anytime (or remove everything cleanly later with `cowsh uninstall`):

```bash
cowsh doctor
```

## Native macOS Control Center (`Cowsh.app`)

Manage live telemetry, warm pools, 12 built-in Linux distros, the Linux App Store (with ARM64 compatibility pre-flight checks), host `PATH` shims, Remote-SSH IDE sessions, `Cowfile` builds, parallel `matrix` runs, and one-click MCP setup from a native SwiftUI app and menu bar companion:

<table>
  <tr>
    <td><img src="assets/screenshots/app-overview.png" alt="Cowsh Control Center Overview"><br><sub><b>Overview:</b> Live CPU/RAM telemetry, APFS disk cleanup &amp; warm pools</sub></td>
    <td><img src="assets/screenshots/app-snapshots.png" alt="Cowsh Snapshots and 12 Linux Distros"><br><sub><b>Snapshots &amp; 12 Distros:</b> One-click ARM64 distros, custom OCI, repair &amp; branch</sub></td>
  </tr>
  <tr>
    <td><img src="assets/screenshots/app-store.png" alt="Cowsh Linux App Store"><br><sub><b>Linux App Store:</b> Search apt/apk/dnf/flatpak with ARM64 pre-flight check</sub></td>
    <td><img src="assets/screenshots/app-powertools.png" alt="Cowsh Build and Matrix PowerTools"><br><sub><b>Build &amp; Matrix:</b> Parallel multi-distro test runner, Cowfile builder &amp; MCP</sub></td>
  </tr>
</table>

## Install Linux Apps on Your Mac

Want a Linux-only app on macOS, a clean Linux browser, or a native desktop tool from Debian, Alpine, Fedora, or Flathub? Install it in one command and launch it from **Spotlight** or **`/Applications`** like any Mac app:

```bash
# Install from Debian (apt), Alpine (apk), Fedora (dnf), or Flathub (flatpak)
cowsh apt install kolourpaint
cowsh apt install meld
cowsh apk install remmina
cowsh apk install firefox
cowsh dnf install gimp
cowsh flatpak install org.libreoffice.LibreOffice

# Disposable mode: every launch starts completely clean with zero saved state
cowsh apk install firefox --ephemeral

# Open from Spotlight, Finder, or terminal
open "/Applications/KolourPaint.app"
cowsh app launch kolourpaint

# List installed apps, diagnose/repair GUI issues, view logs, or uninstall cleanly
cowsh app list
cowsh app doctor firefox
cowsh app repair firefox            # installs Xwayland, D-Bus, Mesa GL, Qt Wayland, fonts & machine-id
cowsh app logs firefox              # view ~/.cowsh/apps/<slug>/launch.log
cowsh app launch firefox --x11      # force Xwayland (--wayland, --no-sandbox, --software-gl, -v)
cowsh app reset firefox
cowsh apt remove kolourpaint
```

What `cowsh` handles automatically behind the scenes:
- **Zero-config GUI snapshot:** Auto-creates a `4096 MiB` RAM / `4 vCPU` snapshot on first install, adds multilingual Noto and emoji fonts, installs Alpine `bash` for `.desktop` wrappers, and conditionally installs matching Qt5/Qt6 Wayland plugins (`qtwayland5`, `qt6-wayland`, `qt5-qtwayland`, `qt6-qtwayland`) whenever Qt GUI libraries are installed.
- **Native macOS experience:** Extracts each app's PNG icon into `Contents/Resources/AppIcon.icns`, renders in a native Cocoa `NSWindow` with **Retina 2x HiDPI** and **native macOS fullscreen**, and streams audio directly to your Mac speakers via `virtio-snd`.
- **Persistent or ephemeral state:** Defaults to `--persist` (per-app `$HOME` and XDG directories stored under `~/.cowsh/apps/<slug>/home` while the Linux rootfs stays Copy-on-Write). Pass `--ephemeral` for a clean sandbox on every launch, or run `cowsh app reset <slug>` anytime.
- **Zero overhead on CLI runs:** The Wayland compositor, AppKit event loop, and `cowsh-audio` thread only activate with `--gui`. Standard CLI runs and warm pool workers add `0 ms` overhead.
- **Safe `/Applications` cleanup:** Every `cowsh`-created bundle embeds `# cowsh-app v1`; uninstalling never touches non-`cowsh` apps.

## Quick Start

```bash
# Interactive ephemeral ARM64 Linux shell (exits cleanly, discards all mutations)
cowsh

# Run a single isolated command
cowsh -c "uname -a"

# Pull a real Linux distro and freeze a reusable snapshot
cowsh distro create alpine
cowsh -s alpine -c "cat /etc/os-release"

# Live-mount your current macOS folder into a thawed snapshot over virtio-fs
cowsh --mount .:/work -c "ls -la /work"

# Expose any Linux tool directly on your macOS PATH (auto-mounts $PWD & rewrites paths)
cowsh shim add gcc -d debian
eval "$(cowsh shim path)"

# Connect VS Code, Cursor, or Zed to a live-mounted Linux snapshot over Remote-SSH
cowsh ide ssh-config --install
cowsh ide up . -d debian --open cursor

# Run a test suite across Alpine, Debian, and Ubuntu in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "pytest -q"

# Air-gapped by default; opt into NAT, domain/IP egress allowlists, or port forwarding
cowsh -s alpine --net-allow pypi.org,*.pythonhosted.org -c "pip install requests"
cowsh -s alpine -p 8080:8000 -c "python3 -m http.server 8000"
```

## Benchmarks

<!-- BENCHMARKS:START -->
Measured on Apple M4 (`cowsh 0.10.3`, `macOS 27.3`, ARM64 Linux `6.12.11`, `128 MiB` RAM, `-c true`, `n=100` interleaved runs, [`benchmarks/resource-baseline-2026-12-21.md`](benchmarks/resource-baseline-2026-12-21.md)):

| Mode | Median | p95 | p99 | Speedup vs Cold |
| --- | ---: | ---: | ---: | ---: |
| **Pooled Direct (`PoolClient`)** | **1.5 ms** | 1.8 ms | 1.9 ms | **35.4x** |
| **Pooled CLI (`cowsh -s default -c true`)** | **4.0 ms** | 4.5 ms | 4.7 ms | **13.6x** |
| **Daemonless CoW Thaw (`COWSH_NO_POOL=1`)** | **6.9 ms** | 7.5 ms | 7.6 ms | **7.9x** |
| **Cold Boot (`cowsh --cold -c true`)** | **54.6 ms** | 60.4 ms | 60.7 ms | 1.0x |
<!-- BENCHMARKS:END -->

Initial default snapshot freeze (`cowsh freeze`) completes in **120 ms**; sustained warm-pool throughput peaks at **928.7 ops/s** (`8 × 8`, 0 failures across 2,400 requests) at **~3.1 MiB** idle RAM per standby worker. Reproduce locally with `cowsh bench -n 100 --pool`.

## Under the Hood: Our Stack & How GUI Apps Work

We keep the entire stack transparent so you know exactly what runs on your Mac, what we built from scratch, and what upstream components we rely on.

### Built from Scratch in Pure Rust

- **`cowsh-hv`:** Safe Rust bindings directly to Apple's `Hypervisor.framework` (`hv_vm_*`, `hv_vcpu_*`, `hv_gic_*`).
- **`cowsh-fdt`:** Deterministic ARM64 Flattened Device Tree compiler.
- **`cowsh-vmm`:** Custom ARM64 microVM engine, `COWSHST7` snapshot freeze/thaw, vTimer rebasing, CSPRNG reseeding, five VirtIO-MMIO v2 devices (`virtio-vsock`, `virtio-blk`, `virtio-net`, `virtio-fs` FUSE v7.31, `virtio-snd` 1.2), pure-Rust `ext4` filesystem creator/resizer/differ, user-space TCP/UDP/DNS NAT + `--net-allow` egress firewall, and `CWPL v4` worker pool protocol.
- **`guest/cowsh-init`:** Static musl ARM64 Linux PID 1 init binary with PTY/signal/resize forwarding, automatic `Xwayland` launch, and a **built-in pure-Rust Wayland compositor**.
- **`cowsh-sdk` & `cowsh`:** Embeddable Rust SDK, native macOS AppKit/CoreGraphics `NSWindow` GUI host (`GuiHost`), `AudioToolbox` `AudioQueue` bridge, `.icns`/`.app` bundler, OCI registry puller + SHA-256 layer cache, multi-stage `Cowfile`/`Dockerfile` builder, parallel `matrix` runner, `shim`, `ide`, and JSON-RPC 2.0 `mcp` server.

### Built On (Platform & Open-Source Foundations)

- **macOS Platform Frameworks:** Apple `Hypervisor.framework` (ARM64 hardware virtualization), APFS `fclonefileat(2)` (instant CoW disk clones), `mmap(MAP_PRIVATE)` (CoW guest RAM), AppKit & CoreGraphics (native windows), and `AudioToolbox` (native audio output).
- **Linux Guest Kernel & Distros:** Upstream ARM64 Linux `6.12.11` (`Image` with `CONFIG_SND_VIRTIO=y`), minimal musl/BusyBox initramfs, and standard ARM64 OCI distro images (`alpine`, `debian`, `ubuntu`, `fedora`, `rocky`, `opensuse`).
- **Minimal Workspace Dependencies:** Rust 2024 with `libc`, `serde`, and `serde_json` at the workspace level. Zero external VMM, container daemon, or cross-platform GUI toolkit dependencies.

### How Linux GUI Apps & Audio Work (Zero XQuartz, Zero VNC)

1. **Guest Wayland Compositor (`cowsh-init`):** When `--gui` is enabled, `cowsh-init` runs a pure-Rust Wayland server at `/run/cowsh/wayland-0` (`wl_compositor`, `wl_shm`, `xdg_wm_base`, `wp_viewporter` v1, `wl_subcompositor`, `zxdg_decoration_manager_v1`, `wl_seat`, clipboard) and starts `Xwayland :0 -rootless` automatically if installed for legacy X11 apps.
2. **Retina 2x HiDPI Delta Streaming (`virtio-vsock`):** macOS reports its `backingScaleFactor` (`2x` on Retina) into the guest. `cowsh-init` composites subsurfaces at 1:1 HiDPI resolution and streams only changed horizontal strips at up to 60 Hz over `virtio-vsock`.
3. **Native macOS Window (`GuiHost`):** `cowsh-sdk` renders each window into a real Cocoa `NSWindow` via AppKit and CoreGraphics, syncs native macOS fullscreen (`xdg_toplevel.set_fullscreen`), maps macOS keycodes to Linux evdev/XKB, and bridges the clipboard.
4. **Native macOS Audio (`virtio-snd`):** Guest ALSA/PulseAudio/PipeWire audio streams through the VirtIO 1.2 Sound MMIO device (Slot 4, IRQ 52) directly into macOS `AudioToolbox` `AudioQueue` on a dedicated `cowsh-audio` thread.

Read the full technical deep dive in [Architecture & Stack](wiki/content/architecture.md) and [Linux Apps & Native GUI](wiki/content/linux-apps.md).

## Cowfile Example

```dockerfile
FROM alpine
MEMORY 512M
CPUS 2
DISK 2G
NET on

RUN apk add --no-cache python3 git
WORKDIR /app
COPY . /app
MATRIX alpine debian ubuntu
```

```bash
cowsh build -t myapp .
cowsh -s myapp
```

## SDKs & AI Agent Integration (MCP)

### Rust SDK (`cowsh-sdk`)

```toml
[dependencies]
cowsh-sdk = "0.10"
```

```rust
use cowsh_sdk::{Cowsh, ExecOptions};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;
    let out = sdk.exec("alpine", "uname -sr", &ExecOptions::new())?;
    println!("exit={} pooled={} out={}", out.exit_code, out.used_pool, String::from_utf8_lossy(&out.stdout));
    Ok(())
}
```

Zero-dependency **Python** and **TypeScript** SDKs are included in [`sdks/python`](sdks/python/) and [`sdks/typescript`](sdks/typescript/). For AI coding agents (Claude Desktop, Cursor, Windsurf), run `cowsh mcp` to expose stateless and stateful hardware-isolated Linux sandboxes over JSON-RPC 2.0 stdio.

#### Glama MCP Directory

`cowsh` is listed on [Glama](https://glama.ai/mcp/servers/suhaibbinyounis/cowsh) where you can browse its MCP tools, check the quality score, and test it using [MCP Inspector](https://glama.ai/mcp/inspector).

<a href="https://glama.ai/mcp/servers/suhaibbinyounis/cowsh">
  <img width="380" height="200" src="https://glama.ai/mcp/servers/suhaibbinyounis/cowsh/badges/card.svg" alt="cowsh MCP server" />
</a>

## Workspace & Crates

All five crates are published on crates.io (`0.10.3`):

- `cowsh`: CLI binary, `apt/apk/dnf/flatpak` app installer, `app`, `shim`, `ide`, `Cowfile` builder, `matrix` runner, and `mcp` server
- `cowsh-sdk`: Embeddable Rust SDK (`Cowsh`, `PoolClient`, `GuiHost`, `app`, `shim`, `ide`, `Cowfile`, `MatrixConfig`, `oci`, `ext4` helpers)
- `cowsh-vmm`: ARM64 VMM, `COWSHST7` snapshots, VirtIO-MMIO v2 devices (`vsock`, `blk`, `net`, `fs`, `snd`), user-space NAT, pure-Rust `ext4`
- `cowsh-hv`: Safe Rust bindings for Apple Silicon `Hypervisor.framework`
- `cowsh-fdt`: Deterministic ARM64 Flattened Device Tree builder

## Documentation

Full guides, CLI reference, benchmarks, and internals live at **[cowsh.suhaib.in](https://cowsh.suhaib.in)** (source in `wiki/content/`):

- [Install & Setup](wiki/content/install.md)
- [Linux Apps & Native GUI](wiki/content/linux-apps.md)
- [Live Mounts, Shims & IDE](wiki/content/macos-integration.md)
- [Distros & Cowfile](wiki/content/distros-and-cowfile.md)
- [Matrix Testing & MCP](wiki/content/matrix-and-mcp.md)
- [Disks, Diffs & Networking](wiki/content/storage-and-networking.md)
- [CLI & Environment Reference](wiki/content/cli.md)
- [Rust SDK (`cowsh-sdk`)](wiki/content/sdk.md)
- [Worker Pool & Benchmarks](wiki/content/worker-pool.md)
- [Architecture & Stack](wiki/content/architecture.md)
- [Troubleshooting & FAQ](wiki/content/troubleshooting.md)

## License

Apache-2.0. Built by [Suhaib Bin Younis](https://suhaibbinyounis.com/).
