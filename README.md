<div align="center">

# cowsh

**Copy-on-Write Linux microVM shell for Apple Silicon.**

Boot a real ARM64 Linux kernel once, freeze its live memory and CPU state, and thaw hardware-isolated clones in milliseconds.

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Release](https://img.shields.io/badge/release-v0.1.0%20(M1)-0ea5e9?style=flat-square)](https://github.com/suhaibbinyounis/cowsh/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

</div>

---

<!-- BENCHMARKS:START -->
> **Latest Benchmark Callout** (`cowsh v0.1.0`, `Apple M4`, macOS `27.2.1`, `2026-12-13`):
> - **CoW thaw (`cowsh -s default -c true`):** **14.6 ms** median / **17.4 ms** p95 (`n=20`)
> - **Cold boot (`cowsh --cold -c true`):** **195.9 ms** median / **201.0 ms** p95 (`n=20`)
> - **Speedup:** **13.5x** faster than cold boot
> - **Snapshot freeze (`cowsh freeze`):** **278 ms** (sparse `base.mem`: `73M` on disk for 128 MiB guest RAM)
<!-- BENCHMARKS:END -->

## What Is `cowsh`?

`cowsh` is a **Copy-on-Write Linux microVM shell** for Apple Silicon Macs (`macOS 15.0+`). It runs native ARM64 Linux commands and interactive shells inside hardware-isolated virtual machines without paying the Linux kernel boot penalty on every run.

Instead of wrapping Apple's high-level `Virtualization.framework` (which hides guest memory inside an opaque XPC service), `cowsh` is a lean Rust Virtual Machine Monitor built directly on Apple's raw **`Hypervisor.framework`**. Because the `cowsh` process directly owns the guest's physical memory buffer, it can freeze a booted Linux machine to disk once and thaw fresh clones instantaneously with `mmap(..., MAP_PRIVATE)`.

## What `cowsh` Is Trying to Accomplish

Running Linux workloads on macOS today forces developers and AI/sandbox tools into an uncomfortable trade-off:

- **Always-on "pet" VMs** (Docker Desktop, OrbStack, Lima, Colima) feel fast when you `exec` into them, but they keep a background daemon and VM eating RAM 24/7, share a single Linux kernel across every workload, and accumulate dirty filesystem/process state over weeks.
- **Cold-boot microVMs** (Apple `container`, `vfkit`, `libkrun`) give you a clean kernel per run with zero idle RAM, but they pay a **200–500 ms cold boot tax** on every single invocation and wipe all live memory on exit.

**`cowsh` eliminates this trade-off.** Its goal is to make spinning up a brand-new, hardware-isolated Linux kernel feel as fast and composable as running a local Unix command (`cowsh -c "..."`), with **zero idle overhead** and **Copy-on-Write cloning of both memory and state**.

## Comparison with Existing Solutions

| Capability | Docker Desktop | OrbStack | Lima / Colima | Apple `container` / `vfkit` | `libkrun` | **`cowsh`** |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Virtualization Layer** | `Virtualization.framework` | Custom Linux VM (`Virtualization.framework`) | QEMU / `Virtualization.framework` | `Virtualization.framework` | `Hypervisor.framework` | **Raw `Hypervisor.framework`** |
| **Kernel Isolation per Run** | Shared VM kernel | Shared VM kernel | Shared VM kernel | Dedicated kernel | Dedicated kernel | **Dedicated kernel per command** |
| **Invocation Model** | `exec` into always-on VM | `exec` into always-on VM | SSH / `exec` into VM | Cold boot every run | Cold boot every run | **CoW snapshot thaw (no boot)** |
| **Startup Latency** | Fast `exec` (VM must stay running) | Fast `exec` (VM stays running) | Fast `exec` (VM stays running) | ~250–500 ms cold boot | ~150–300 ms cold boot | **~14–15 ms end-to-end (M4)** |
| **Idle Daemon / Background RAM** | Yes (hundreds of MB to GBs) | Yes (lightweight background VM) | Yes (background VM) | Zero | Zero | **Zero** |
| **Preserves Live Initialized RAM?** | No (filesystem layers only) | No (filesystem layers only) | No | No (wiped on exit) | No (wiped on exit) | **Yes (`base.mem` + vCPU + GICv3)** |
| **Cross-Instance RAM Sharing** | N/A (single shared VM) | N/A (single shared VM) | N/A (single shared VM) | None (independent boots) | None (independent boots) | **Automatic via macOS page cache** |
| **Dirty State Cleanup on Exit** | Persists in shared VM | Persists in shared VM | Persists in shared VM | Clean kernel; disk depends on setup | Clean kernel | **All dirty CoW pages vanish on exit** |
| **Unix Pipe & Shell Composition** | `docker run -i` wrapper | `orb` / `docker` wrapper | `limactl shell` / SSH | Container CLI wrapper | Embedded library / wrapper | **Native `cowsh`, `-c`, stdin/stdout, exit code** |
| **Build from Source (Signing)** | Closed source | Closed source | Open source (`vm.networking` for some modes) | Requires macOS entitlements | Ad-hoc `hypervisor` | **Ad-hoc `com.apple.security.hypervisor`** |

## Key Advantages

- **Order-of-magnitude faster isolated spawns:** Skips kernel decompression, device probing, and init scripts on normal runs (`14.4 ms` CoW thaw vs `195.3 ms` cold boot on Apple M4).
- **Zero background tax:** No daemon, no menu-bar app, no idle VM burning battery or memory when you are not running Linux commands.
- **True per-command hardware isolation:** Every invocation runs in its own ARM64 Linux kernel inside `Hypervisor.framework`. When the command finishes, the process exits and every dirty 16 KiB guest page disappears.
- **Shared memory across parallel workers:** Spawn 10 or 50 concurrent `cowsh` instances and macOS keeps untouched guest RAM pages shared in the unified page cache—only modified 16 KiB pages allocate private memory.
- **Safe parallel randomness & accurate clocks:** Every thawed clone automatically receives 64 bytes of fresh macOS CSPRNG entropy (`RNDADDENTROPY`) and synchronized UTC wall-clock time before user code runs, preventing duplicate UUIDs or nonces across clones.
- **No paid Apple Developer certificate needed:** Uses only the standard `com.apple.security.hypervisor` entitlement, so anyone can compile and ad-hoc sign `cowsh` locally.

## What You Can Use `cowsh` For

- **Sandboxing untrusted commands & scripts:** Run untrusted shell commands, generated scripts, or build steps in a disposable Linux kernel that discards every memory modification on exit.
- **AI coding agent sandboxes:** Give autonomous agents fast (~15 ms), isolated Linux execution per tool call without managing long-lived containers or paying a 200+ ms cold boot tax on every step.
- **High-frequency test & CI fan-out:** Launch parallel isolated Linux workers concurrently while sharing untouched read-only guest RAM through the macOS page cache.
- **Native macOS Unix pipelines:** Mix macOS commands with Linux tools directly in your shell (`printf "10\n20\n" | cowsh -c "awk '{sum+=\$1} END {print sum}'"`) with exact exit code propagation.
- **Warm runtime snapshots *(roadmap M2/M3)*:** Freeze snapshots *after* loading heavy runtimes (Python/ML imports, compilers, databases) and pair them with APFS `clonefile(2)` CoW disks so workloads wake up warm in RAM.

## What `cowsh` Does Today (`v0.1.0` — Milestone 001)

`v0.1.0` delivers the full Milestone 001 engine:

- Zero-config first-run bootstrap: automatically downloads and SHA-256 verifies the pinned ARM64 Linux `7.3.8-0-virt` kernel + BusyBox `1.38.0` + `cowsh-init` bundle (`cowsh-base-arm64.tar.gz`) and freezes the default snapshot in ~260–280 ms.
- `cowsh` interactive Linux shell and `cowsh -c "<cmd>"` one-shot execution with Unix pipe I/O and exact exit codes.
- Full machine freeze/thaw: sparse APFS `base.mem`, ARM64 GP + SIMD/FP + EL1 system registers, `mach_absolute_time()` virtual timer drift compensation, and Apple GICv3 + ICC CPU interface state (`COWSHST2`).
- Per-clone kernel CSPRNG reseeding (`RNDADDENTROPY`) and UTC wall-clock sync (`clock_settime`) on every thaw.
- Built-in snapshot management (`freeze`, `snapshot list`, `snapshot inspect`, `snapshot rm`), `--cold` boot comparison, `cowsh doctor`, and `cowsh bench`.

*(Upcoming in Milestone 002 & 003: VirtIO `vsock` for `SIGWINCH`/signal forwarding/separate `stderr`, APFS `clonefile(2)` writable `ext4` disks, and live user-session checkpointing + `cowsh diff`.)*

## Install

### Requirements

- Mac with Apple Silicon (`M1`, `M2`, `M3`, `M4`, or newer)
- macOS 15.0 (Sequoia) or later (required for native `hv_gic_*` state serialization APIs)

### Option 1: One-Line Installer (Recommended)

Downloads the signed `cowsh` binary from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases), verifies its SHA-256 checksum, applies the `com.apple.security.hypervisor` entitlement, and verifies your host environment:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

To install into a custom directory without `sudo` (e.g. `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

On the very first run (`cowsh` or `cowsh -c "..."`), `cowsh` automatically downloads and SHA-256 verifies `cowsh-base-arm64.tar.gz` into `~/.cowsh/kernels/linux-arm64/`, freezes `~/.cowsh/snapshots/default/` once (~260–280 ms), and immediately executes your shell or command.

### Option 2: Build from Source

Requires Rust (`rustup target add aarch64-unknown-linux-musl` if rebuilding guest `/init`) and Xcode Command Line Tools (`xcode-select --install`):

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh

# 1. Fetch & verify upstream Alpine ARM64 Linux Image + static BusyBox into build/
./guest/rootfs/fetch-alpine-base.sh

# 2. Build static guest /init (aarch64-unknown-linux-musl) + build/initramfs.cpio.gz
make image

# 3. Build cowsh and ad-hoc sign with entitlements.plist
make build

# Optional: verify host and install to /usr/local/bin
./target/release/cowsh doctor
sudo cp ./target/release/cowsh /usr/local/bin/cowsh
./scripts/sign.sh /usr/local/bin/cowsh
```

## Usage

```bash
# Verify macOS version, Apple Silicon support, and Hypervisor entitlement
cowsh doctor

# Drop into an isolated interactive Linux shell (auto-bootstraps default snapshot on first run)
cowsh

# Run a one-shot command and propagate its exact exit code
cowsh -c "uname -a"
cowsh -c "exit 42" ; echo "exit=$?"

# Compose with native macOS Unix pipes
printf "10\n20\n30\n" | cowsh -c "awk '{sum+=\$1} END {print sum}'"

# Manage snapshots manually
cowsh freeze                           # Re-freeze default snapshot (~260 ms)
cowsh freeze my-snap -m 256            # Freeze a named snapshot with 256 MiB RAM
cowsh -s my-snap -c "free -m"          # Thaw from a named snapshot
cowsh snapshot list
cowsh snapshot inspect default
cowsh snapshot rm my-snap

# Compare cold Linux boot vs Copy-on-Write thaw
cowsh --cold -c "uname -r"
cowsh bench
```

### Environment Variables

- `COWSH_HOME`: Override runtime/snapshot storage directory (default `~/.cowsh`).
- `COWSH_KERNEL` / `COWSH_INITRD`: Override kernel `Image` / initramfs paths during `freeze` or `--cold`.
- `COWSH_DEBUG=1`: Print guest kernel boot console logs during `freeze` and `--cold`.

## Benchmarks

End-to-end wall-clock latency is measured from host process launch to guest exit using `cowsh bench` (`n=20` runs each, Linux `7.3.8-0-virt`, 128 MiB guest RAM).

Every commit that updates the codebase should re-run the benchmark suite and refresh the callout at the top of this README:

```bash
make bench-update
```

## How It Works

1. **Native ARM64 execution:** Apple Silicon executes upstream ARM64 Linux machine code directly via `Hypervisor.framework`. There is zero CPU emulation or instruction translation.
2. **Freeze once:** `cowsh freeze` cold-boots ARM64 Linux until guest `/init` (`cowsh-init`, PID 1) mounts pseudo-filesystems, installs BusyBox applets, configures serial lines, and writes `COWSHFRZ` to the control PL011 UART (`ttyAMA1`). The host pauses the vCPU cleanly and serializes sparse guest RAM (`base.mem`), all vCPU registers, vTimer state, GICv3 state (`hv_gic_state_get_data`), and GIC ICC CPU registers (`base.state`).
3. **Copy-on-Write thaw:** On invocation, `cowsh` skips kernel boot completely. It `mmap(..., MAP_PRIVATE)`s `base.mem`, restores vCPU/GIC/ICC state, compensates virtual timer drift with `mach_absolute_time()`, pre-loads a binary `WakePacket` (64-byte CSPRNG seed, UTC timestamp, terminal size, command, and environment) into `ttyAMA1` RX + asserts SPI 2, and calls `hv_vcpu_run`.
4. **Clean exit:** Guest `/init` wakes inside `ttyAMA1`, reseeds `/dev/urandom` via `RNDADDENTROPY`, updates `CLOCK_REALTIME`, executes the command or interactive shell on `ttyAMA0`, drains serial output, sends a CRC-protected `ExitPacket`, and powers off via PSCI `SYSTEM_OFF`.

## Architecture

`cowsh` keeps its virtual hardware surface intentionally minimal:

- **Hypervisor:** Apple `Hypervisor.framework` (`hv_vm_create`, `hv_vm_map`, `hv_vcpu_run`)
- **Interrupt Controller:** Apple native virtual GIC v3 (`hv_gic_create`, `hv_gic_state_create`, `hv_gic_get_icc_reg`)
- **Guest Console & Control:** Dual PL011 UART MMIO devices (`ttyAMA0` I/O + `ttyAMA1` control channel in Milestone 001), evolving to VirtIO `vsock` for PTY resize, signal forwarding, and separate `stdout`/`stderr`
- **Guest Kernel:** Upstream ARM64 Linux (`Image`) decoupled from persistent userspace
- **Host Isolation:** One VM per `cowsh` process, signed with `com.apple.security.hypervisor`

See [DESIGN.md](DESIGN.md) for the complete technical specification, IPA memory map, and `base.state` binary format.

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw
- [x] Bare-metal `Hypervisor.framework` vCPU harness + `com.apple.security.hypervisor` ad-hoc signing
- [x] Fixed guest IPA memory map and minimal Flattened Device Tree (FDT) builder
- [x] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [x] `cowsh freeze`: full RAM, vCPU, vTimer, and GIC v3 state serialization
- [x] `cowsh` CoW thaw via `MAP_PRIVATE` `mmap` + cold boot vs. thaw latency benchmarks

### Milestone 002: Real Unix Ergonomics
- [x] Entropy reseeding on thaw (preventing cloned CSPRNG state across parallel forks)
- [ ] Minimal VirtIO `vsock` guest agent for `SIGWINCH`, raw exit codes, and clean stdin/stdout/stderr piping
- [ ] APFS `clonefile(2)` Copy-on-Write rootfs disks for persistent, branchable snapshots

### Milestone 003: Live Machine Branching
- [ ] Warm runtime snapshots (`cowsh freeze python-ml` after user/runtime setup)
- [ ] Filesystem diff inspection (`cowsh diff`) and commit/discard workflows for speculative runs and AI agent sandboxes
- [ ] Optional `cowsh pool` pre-warmed process helper to push thaw latency below 10 ms

## Design Principles

- **Bricks, not houses:** Do one job cleanly so `cowsh` composes with standard Unix pipes and shells.
- **Zero emulation:** Never translate instructions when the silicon runs ARM64 natively.
- **Real benchmarks only:** Measure end-to-end wall-clock time from host process launch to guest command completion, never synthetic API timings.

## Contributing

`cowsh` is in active development following Milestone 001 (`v0.1.0`). Issues, low-level ARM64/macOS hypervisor insights, and focused PRs are welcome. For any PR, please run `make test` and `make bench-update` on Apple Silicon so the benchmark callout stays current.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
