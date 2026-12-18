<p align="center">
  <img src="assets/logo.png" alt="cowsh official logo" width="112" height="112">
</p>

<h1 align="center">cowsh</h1>

<p align="center">
  <strong>Millisecond Copy-on-Write ARM64 Linux microVMs for Apple Silicon.</strong>
</p>

<p align="center">
  <a href="https://cowsh.suhaib.in">Documentation</a> ·
  <a href="wiki/content/sdk.md">Rust SDK</a> ·
  <a href="docs/release-0.10.0.md">Release v0.10.0</a> ·
  <a href="LICENSE">License</a>
</p>

`cowsh` boots real ARM64 Linux (`6.12.11`) directly on Apple's `Hypervisor.framework`, freezes live VMs into sparse memory snapshots, and restores isolated shells in milliseconds. Every session gets private `MAP_PRIVATE` memory and an instant APFS-cloned `ext4` disk. No Docker daemon. No root.

## Install

Requires Apple Silicon (`arm64`) and macOS 15+.

```bash
# Cargo (crates.io)
cargo install cowsh

# Homebrew
brew install suhaibbinyounis/tap/cowsh

# Shell script
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | bash
```

On first launch, `cowsh` applies its macOS `com.apple.security.hypervisor` ad-hoc signature automatically and downloads the signed ARM64 Linux `6.12.11` kernel and initramfs bundle.

Verify your setup (or remove everything cleanly later with `cowsh uninstall`):

```bash
cowsh doctor
```

## Quick Start

```bash
# Interactive ephemeral ARM64 Linux shell
cowsh

# Run a single isolated command
cowsh -c "uname -a"

# Pull a real Linux distro and freeze a snapshot
cowsh distro create alpine
cowsh -s alpine -c "cat /etc/os-release"

# Live-mount your current macOS folder into a thawed Linux snapshot over virtio-fs
cowsh --mount .:/work -c "ls -la /work"

# Expose any Linux tool directly on your macOS PATH
cowsh shim add gcc -d debian
eval "$(cowsh shim path)"

# Connect VS Code, Cursor, or Zed to a live-mounted Linux snapshot
cowsh ide ssh-config --install
cowsh ide up . -d debian --open cursor

# Install any Linux GUI app into macOS /Applications with one command
cowsh apt install firefox
cowsh apk install firefox --ephemeral
cowsh flatpak install org.gimp.GIMP

# Run Linux GUI apps directly or sync existing snapshot apps
cowsh -d debian --gui -c "weston-terminal"
cowsh app sync debian

# Run a command across multiple distros in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "pytest -q"
```

## What It Does

- **Millisecond snapshot thaw:** Freeze once, restore isolated VMs in `12.8 ms` daemonless or `6.7 ms` via the optional `CWPL v4` worker pool (`2.3 ms` via `cowsh-sdk` `PoolClient`).
- **Live host directory mounts (`virtio-fs`):** Attach macOS project folders zero-copy into thawed or cold-booted guests with `--mount HOST:GUEST[:ro]`, with strict host root confinement and `:ro` enforcement.
- **Transparent macOS `PATH` shims (`cowsh shim`):** Run Linux tools like `gcc`, `pytest`, or `strace` directly from your macOS shell with automatic `$PWD` `virtio-fs` mounting and host-to-guest path rewriting.
- **IDE Remote-SSH bridges (`cowsh ide`):** Launch a `virtio-fs`-mounted Linux snapshot with auto-generated Ed25519 keys, localhost SSH forwarding, and one-command VS Code, Cursor, or Zed attachment.
- **One-command Linux app installs, native macOS windows & audio (`cowsh apt|apk|dnf|flatpak`, `--gui`, `cowsh app`):** Install Linux desktop apps with `cowsh apt install`, `cowsh apk install`, `cowsh dnf install`, or `cowsh flatpak install`. `cowsh` auto-provisions a GUI-ready snapshot with Noto/emoji fonts, extracts the app's icon into a native `.icns` bundle in `/Applications`, and runs it in a native macOS window (`NSWindow`) with Retina 2x HiDPI, fullscreen, and zero-setup `virtio-snd` audio (no XQuartz, no PulseAudio). Choose `--persist` (default, per-app state saved across launches, reset anytime with `cowsh app reset`) or `--ephemeral` (fresh CoW state every launch).
- **Real Linux distros & OCI images:** Pull Alpine, Ubuntu, Debian, Fedora, Rocky, openSUSE, or any ARM64 OCI image with `cowsh distro create` (with verified persistent OCI layer caching and pure-Rust `ext4` packing).
- **Multi-stage Cowfile & Dockerfile builds:** Compile a `Cowfile` or `Dockerfile` into a SHA-256 cached microVM snapshot with `cowsh build -t myapp .`.
- **Parallel cross-distro matrix:** Run one test suite across multiple distros concurrently with `cowsh matrix`, isolated project copies, `--fail-fast`, and `--json`.
- **APFS CoW disks & diffs:** Instant `fclonefileat(2)` disk clones, synced volumes (`-v`), `--persist`, and exact pure-Rust filesystem inspection with `cowsh diff` and `cowsh snapshot commit`.
- **User-space NAT, egress allowlists & port forwarding:** Air-gapped by default; opt into outbound networking with `--net`, restrict egress domains/IPs/CIDRs with `--net-allow`, and forward ports with `-p 8080:8000`.
- **Native MCP server & SDKs:** Run `cowsh mcp` for AI coding agents (stateless + stateful sessions), embed `cowsh-sdk` in Rust, or use the zero-dependency Python and TypeScript SDKs in `sdks/`.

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

## Embed in Rust (`cowsh-sdk`)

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

See the [Rust SDK guide](wiki/content/sdk.md) and full docs at [cowsh.suhaib.in](https://cowsh.suhaib.in) for `2.3 ms` `PoolClient` dispatch, `FreezeConfig` warm branching, `Cowfile` hashing, `MatrixConfig`, and pure-Rust `ext4` diffs.

## Workspace & Crates

All five crates are published on crates.io (`0.10.0`):

- `cowsh`: CLI binary, `Cowfile` builder, `matrix` runner, and `mcp` server
- `cowsh-sdk`: Embeddable Rust SDK (`Cowsh`, `PoolClient`, `Cowfile`, `MatrixConfig`, `oci`, `ext4` helpers)
- `cowsh-vmm`: ARM64 VMM, `COWSHST7` snapshots, VirtIO-MMIO v2 devices, user-space NAT, pure-Rust `ext4`
- `cowsh-hv`: Safe Rust bindings for Apple Silicon `Hypervisor.framework`
- `cowsh-fdt`: Deterministic ARM64 Flattened Device Tree builder

## License

Apache-2.0. Built by [Suhaib Bin Younis](https://suhaibbinyounis.com/).
