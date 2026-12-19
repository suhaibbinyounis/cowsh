---
title: cowsh
subtitle: Install real Linux apps straight into macOS /Applications and boot hardware-isolated ARM64 Linux microVMs in milliseconds on Apple Silicon.
keywords: [cowsh, install Linux apps on Mac, Apple Silicon, Hypervisor.framework, ARM64, Linux, microVM, Copy-on-Write, Linux apps, Wayland, Cowfile, matrix, MCP, cowsh-sdk, Rust]
---

{{stats-hero}}

## Run Real Linux on Your Mac Like It's Native

`cowsh` lets you **install real Linux GUI apps straight into macOS `/Applications` in one command** and **boot hardware-isolated ARM64 Linux (`6.12.11`) microVMs in 2.3 ms to 12.8 ms** on Apple Silicon. No Docker Desktop, no QEMU, no XQuartz, no PulseAudio, and no root privileges.

```bash
# Install Linux desktop apps straight into macOS /Applications (real icon, Retina 2x, audio)
cowsh apt install kolourpaint
cowsh apk install firefox --ephemeral
cowsh flatpak install org.gimp.GIMP

# Or launch an ephemeral hardware-isolated ARM64 Linux shell in milliseconds
cowsh
```

- **Install Linux apps on macOS (`apt`, `apk`, `dnf`, `flatpak`):** Run `cowsh apt install`, `cowsh apk install`, `cowsh dnf install`, or `cowsh flatpak install`. `cowsh` auto-provisions a GUI-ready Linux snapshot, installs Noto/emoji fonts and Qt5/Qt6 Wayland plugins automatically, extracts the app's `.icns` icon into `/Applications`, and runs it in a native macOS `NSWindow` with Retina 2x HiDPI, fullscreen, and zero-setup `virtio-snd` audio. Choose persistent per-app state (`--persist`, default) or clean disposable sessions (`--ephemeral`). See [Linux Apps & Native GUI](./linux-apps.md).
- **Hardware isolation in milliseconds:** Every shell runs inside its own ARM64 Linux microVM with `MAP_PRIVATE` Copy-on-Write memory and an instant APFS-cloned `ext4` disk (`12.8 ms` daemonless thaw, `6.7 ms` pooled CLI, `2.3 ms` via `cowsh-sdk`).
- **Seamless macOS developer workflow:** Live-mount project folders zero-copy over `virtio-fs` (`--mount`), expose Linux binaries directly on your macOS `PATH` (`cowsh shim`), and attach VS Code, Cursor, or Zed over Remote-SSH (`cowsh ide`). See [Mounts, Shims & IDE](./macos-integration.md).
- **Real Linux distros & `Cowfile` builds:** Pull Alpine, Ubuntu, Debian, Fedora, Rocky, openSUSE, or any ARM64 OCI image with verified layer caching. Compile `Cowfile` or `Dockerfile` projects into SHA-256 cached snapshots with `cowsh build`. See [Distros & Cowfile](./distros-and-cowfile.md).
- **Parallel cross-distro testing & AI sandboxes:** Run one test suite across multiple Linux distros concurrently with `cowsh matrix`, enforce domain/IP/CIDR egress allowlists with `--net-allow`, or connect AI coding agents via `cowsh mcp` and the Rust, Python, and TypeScript SDKs. See [Matrix & MCP](./matrix-and-mcp.md).

## Core Capabilities

{{feature-grid}}

## Quick Taste

```bash
# 1. Install
cargo install cowsh

# 2. Install any Linux GUI app into macOS /Applications in one command
cowsh apt install kolourpaint
cowsh apk install firefox --ephemeral
cowsh flatpak install org.gimp.GIMP

# 3. Launch an interactive ARM64 Linux shell (downloads signed base kernel on first run)
cowsh

# 4. Live-mount your project folder, shim Linux tools onto PATH, or attach your IDE
cowsh --mount .:/work -c "ls -la /work"
cowsh shim add gcc -d debian && eval "$(cowsh shim path)"
cowsh ide up . -d debian --open cursor

# 5. Run your test suite across Alpine, Debian, and Ubuntu in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "pytest -q"
```

## Execution Lifecycle

{{diagram:lifecycle}}

## Documentation Map

{{category-portal}}

## Frequently Asked Questions

### Can I really install Linux-only GUI apps on my Mac with one command?

Yes. Run `cowsh apt install <pkg>` (Debian), `cowsh apk install <pkg>` (Alpine), `cowsh dnf install <pkg>` (Fedora), or `cowsh flatpak install <app-id>` (Flathub). `cowsh` provisions a GUI-ready snapshot, installs fonts and toolkit plugins, extracts the app's `.icns` icon, and places a native `.app` launcher in `/Applications` so you can open it from Spotlight or Finder. See [Linux Apps & Native GUI](./linux-apps.md).

### How do Linux GUI apps work without XQuartz or VNC?

`cowsh` includes a pure-Rust Wayland compositor inside its guest `cowsh-init` (with automatic `Xwayland` fallback) that streams dirty-strip 60 Hz Retina 2x frames over `virtio-vsock` to a native macOS AppKit/CoreGraphics `NSWindow`, paired with a `virtio-snd` device bridged to macOS `AudioToolbox` for zero-setup audio. See [Architecture & Stack](./architecture.md).

### How is cowsh different from Docker Desktop on macOS?

Docker Desktop runs a single long-lived Linux VM and shares its kernel across containers using namespaces. `cowsh` runs a dedicated, hardware-isolated ARM64 Linux microVM per invocation directly on Apple's `Hypervisor.framework` with zero background daemon required, restoring from sparse Copy-on-Write memory snapshots in `12.8 ms` (`6.7 ms` pooled, `2.3 ms` via `cowsh-sdk`).

### Does cowsh require root privileges or a background daemon?

No. `cowsh` runs completely unprivileged on macOS 15+ Apple Silicon using the standard `com.apple.security.hypervisor` ad-hoc entitlement, APFS `fclonefileat(2)` clones, pure-Rust `ext4` images, and a user-space NAT stack. The `CWPL v4` worker pool is strictly opt-in.

### Can cowsh build existing Dockerfiles?

Yes. `cowsh build` supports both `Cowfile` and standard `Dockerfile` syntax (`FROM`, `ARG`, `RUN`, `COPY`, `WORKDIR`, `ENV`, `CMD`, `ENTRYPOINT`, `LABEL`, plus accepted Dockerfile no-ops like `EXPOSE` and `USER`) and compiles them into SHA-256 cached microVM snapshots.

### Can I embed cowsh inside a Rust application or AI agent?

Yes. Add `cowsh-sdk = "0.10"` in Rust for programmatic snapshot execution, `2.3 ms` `PoolClient` dispatch, warm branching, `Cowfile` hashing, parallel `MatrixConfig` runs, and pure-Rust `ext4` diffs (see [Rust SDK](./sdk.md)). Thin zero-dependency Python and TypeScript SDKs also ship in `sdks/`, and `cowsh mcp` provides a ready-to-use JSON-RPC 2.0 MCP server for Claude Desktop, Cursor, and other AI agents (see [Matrix & MCP](./matrix-and-mcp.md)).
