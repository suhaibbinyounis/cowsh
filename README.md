<p align="center">
  <img src="assets/logo.png" alt="cowsh official logo" width="116" height="116">
</p>

<h1 align="center">cowsh</h1>

<p align="center">
  <strong>Real ARM64 Linux on Apple Silicon in milliseconds, from instant microVM shells to native macOS Linux GUI apps.</strong>
</p>

<p align="center">
  <code>v0.10.0</code> · Apple Silicon (macOS 15+) · Apache-2.0
</p>

<p align="center">
  <a href="https://cowsh.suhaib.in">Documentation</a> ·
  <a href="#linux-desktop-apps-in-macos-applications">Linux GUI Apps</a> ·
  <a href="#find-what-you-need">Features</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#under-the-hood-our-stack--how-gui-apps-work">Stack &amp; How It Works</a> ·
  <a href="docs/release-0.10.0.md">Release v0.10.0</a>
</p>

`cowsh` boots real ARM64 Linux (`6.12.11`) directly on Apple's `Hypervisor.framework`, freezes live VMs into sparse Copy-on-Write snapshots, and restores isolated environments in **2.3 ms to 12.8 ms**. Every session gets private `MAP_PRIVATE` memory and an instant APFS-cloned `ext4` disk.

No Docker Desktop. No QEMU. No XQuartz. No PulseAudio. No root.

## Find What You Need

| If you want to... | Run this | Learn more |
| --- | --- | --- |
| **Install Linux GUI apps into macOS `/Applications`** | `cowsh apt install kolourpaint` | [Linux Apps & Native GUI](wiki/content/linux-apps.md) |
| **Launch an ephemeral Linux shell in milliseconds** | `cowsh` or `cowsh -c "uname -a"` | [Quick Start](#quick-start) |
| **Mount a macOS folder live into Linux (`virtio-fs`)** | `cowsh --mount .:/work -c "ls /work"` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Run Linux tools directly on your macOS `PATH`** | `cowsh shim add gcc -d debian` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Code inside Linux with VS Code, Cursor, or Zed** | `cowsh ide up . -d debian --open cursor` | [Mounts, Shims & IDE](wiki/content/macos-integration.md) |
| **Pull Alpine, Debian, Ubuntu, Fedora, or OCI images** | `cowsh distro create ubuntu` | [Distros & Cowfile](wiki/content/distros-and-cowfile.md) |
| **Build cached snapshots from `Cowfile` / `Dockerfile`** | `cowsh build -t myapp .` | [Distros & Cowfile](wiki/content/distros-and-cowfile.md) |
| **Test across multiple Linux distros in parallel** | `cowsh matrix -d alpine,debian,ubuntu -- "pytest"` | [Matrix & MCP](wiki/content/matrix-and-mcp.md) |
| **Inspect exact disk changes and commit atomically** | `cowsh diff <clone>` / `cowsh snapshot commit` | [Disks, Diffs & Networking](wiki/content/storage-and-networking.md) |
| **Give AI agents hardware-isolated Linux sandboxes** | `cowsh mcp` | [Matrix & MCP](wiki/content/matrix-and-mcp.md) |
| **Embed 2.3 ms microVMs in Rust, Python, or TS** | `cowsh-sdk = "0.10"` | [Rust SDK](wiki/content/sdk.md) |

## Install

Requires Apple Silicon (`arm64`) and macOS 15+.

```bash
# Cargo (crates.io)
cargo install cowsh

# Homebrew
brew install suhaibbinyounis/tap/cowsh

# Shell script (pin with COWSH_VERSION=v0.10.0)
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

On first launch, `cowsh` applies its macOS `com.apple.security.hypervisor` ad-hoc signature automatically and downloads the signed ARM64 Linux `6.12.11` kernel and initramfs bundle.

Verify your environment anytime (or remove everything cleanly later with `cowsh uninstall`):

```bash
cowsh doctor
```

## Linux Desktop Apps in macOS `/Applications`

Install real Linux GUI apps from **Debian (`apt`)**, **Alpine (`apk`)**, **Fedora (`dnf`)**, or **Flathub (`flatpak`)** in one command. They show up in **Spotlight** and **`/Applications`** with real `.icns` icons, open in native macOS windows (`NSWindow`) with **Retina 2x HiDPI**, **native fullscreen**, and **zero-setup audio** (`virtio-snd`).

```bash
# Install Linux apps straight into macOS /Applications
cowsh apt install kolourpaint
cowsh apk install firefox
cowsh dnf install gimp
cowsh flatpak install org.libreoffice.LibreOffice

# Disposable mode: every launch starts completely clean with zero saved state
cowsh apk install firefox --ephemeral

# Launch from Spotlight, Finder, or CLI
open "/Applications/KolourPaint.app"
cowsh app launch kolourpaint

# Manage apps, wipe saved per-app state, or uninstall cleanly
cowsh app list
cowsh app reset firefox
cowsh apt remove kolourpaint
```

What `cowsh` automates for you on every install:
- **Zero-config GUI snapshot:** Auto-creates a `4096 MiB` RAM / `4 vCPU` snapshot if needed, installs multilingual Noto and emoji fonts, installs Alpine `bash` for `.desktop` wrappers, and conditionally installs matching Qt5/Qt6 Wayland plugins (`qtwayland5`, `qt6-wayland`, `qt5-qtwayland`, `qt6-qtwayland`) whenever Qt GUI libraries are present.
- **Persistent or ephemeral state:** Defaults to `--persist` (isolated per-app `$HOME` and XDG dirs under `~/.cowsh/apps/<slug>/home` while the Linux rootfs stays Copy-on-Write). Pass `--ephemeral` for a clean sandbox on every launch, or wipe state anytime with `cowsh app reset <slug>`.
- **Zero overhead on CLI runs:** The Wayland compositor, macOS AppKit event loop, and `cowsh-audio` thread only activate with `--gui`. Standard shells and pooled commands add `0 ms` overhead.
- **Safe `/Applications` management:** Every generated bundle embeds `# cowsh-app v1`; uninstalling never touches non-`cowsh` apps.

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
Measured on Apple M4 (`macOS 27.2.1`, ARM64 Linux `6.12.11`, `128 MiB` RAM, `-c true`, `n=100` interleaved runs, `benchmarks/latest-interleaved.csv`):

| Mode | Median | p95 | p99 | Speedup vs Cold |
| --- | ---: | ---: | ---: | ---: |
| **Pooled Direct (`PoolClient`)** | **2.3 ms** | 2.9 ms | 5.8 ms | **31.5x** |
| **Pooled CLI (`cowsh -s default -c true`)** | **6.7 ms** | 7.0 ms | 7.1 ms | **11.0x** |
| **Daemonless CoW Thaw (`COWSH_NO_POOL=1`)** | **12.8 ms** | 14.6 ms | 14.8 ms | **5.8x** |
| **Cold Boot (`cowsh --cold -c true`)** | **74.0 ms** | 77.6 ms | 80.7 ms | 1.0x |
<!-- BENCHMARKS:END -->

Initial snapshot freeze (`cowsh freeze`) completes in **216 ms** with a `29 MiB` sparse `base.mem` on disk. Reproduce locally with `./scripts/bench.sh`.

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

## Workspace & Crates

All five crates are published on crates.io (`0.10.0`):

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

## License

Apache-2.0. Built by [Suhaib Bin Younis](https://suhaibbinyounis.com/).
