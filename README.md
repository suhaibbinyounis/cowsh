<div align="center">

# cowsh

**Copy-on-Write Linux microVM shell for Apple Silicon.**

Boot a minimal ARM64 Linux kernel once, freeze its live memory and CPU state, and thaw hardware-isolated clones in milliseconds.

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Release](https://img.shields.io/badge/release-v0.1.0%20(M1)-0ea5e9?style=flat-square)](https://github.com/suhaibbinyounis/cowsh/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

</div>

---

<!-- BENCHMARKS:START -->
> **Latest Benchmark Callout** (`cowsh v0.1.0`, `Apple M4`, macOS `27.2.1`, `2026-12-13`):
> - **CoW thaw (`cowsh -s default -c true`):** **14.4 ms** median / **16.5 ms** p95 (`n=20`)
> - **Cold boot (`cowsh --cold -c true`):** **195.3 ms** median / **203.2 ms** p95 (`n=20`)
> - **Speedup:** **13.5x** faster than cold boot
> - **Snapshot freeze (`cowsh freeze`):** **269 ms** (sparse `base.mem`: `73M` on disk for 128 MiB guest RAM)
<!-- BENCHMARKS:END -->

## Why `cowsh`?

Running Linux on macOS today forces a bad trade-off:

- **Long-lived VMs (Docker Desktop, OrbStack, Lima)** stay warm in the background, consuming RAM and accumulating dirty state across weeks of work.
- **Cold-boot microVMs (Apple `container`, `vfkit`, `libkrun`)** give you clean kernel isolation, but pay a 250 to 500 ms boot tax on every invocation and discard live runtime state every time they exit.

`cowsh` takes a different path. Instead of wrapping `Virtualization.framework`, it builds a minimal ARM64 Virtual Machine Monitor directly on Apple's raw **`Hypervisor.framework`**. Owning the guest physical memory map lets `cowsh` stop booting Linux on every run and start **Copy-on-Write cloning frozen live memory**.

## Install

### Requirements

- Mac with Apple Silicon (`M1`, `M2`, `M3`, `M4`, or newer)
- macOS 15.0 (Sequoia) or later (required for native `hv_gic_*` state serialization APIs)

### Option 1: One-Line Installer (Recommended)

Downloads the latest signed `cowsh` binary from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases), verifies its SHA-256 checksum, applies the `com.apple.security.hypervisor` entitlement, and verifies your host environment:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

To install into a custom directory without `sudo` (e.g. `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

On the very first run (`cowsh` or `cowsh -c "..."`), `cowsh` automatically downloads and SHA-256 verifies the pinned ARM64 Linux kernel + BusyBox initramfs bundle (`cowsh-base-arm64.tar.gz`) into `~/.cowsh/kernels/linux-arm64/`, freezes `~/.cowsh/snapshots/default/` once (~260 ms), and immediately runs your shell or command.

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

When a `cowsh` process exits, its private Copy-on-Write memory pages vanish cleanly. The frozen snapshot on disk remains untouched, and parallel `cowsh` invocations share untouched kernel/userspace pages in the macOS page cache while each clone receives fresh cryptographic entropy via `RNDADDENTROPY` and synchronized UTC wall-clock time.

### Environment Variables

- `COWSH_HOME`: Override runtime/snapshot storage directory (default `~/.cowsh`).
- `COWSH_KERNEL` / `COWSH_INITRD`: Override kernel `Image` / initramfs paths during `freeze` or `--cold`.
- `COWSH_DEBUG=1`: Print guest kernel boot console logs during `freeze` and `--cold`.

## Benchmarks

End-to-end wall-clock latency is measured from host process launch to guest exit using `cowsh bench` (`n=20` runs each, Linux `7.3.8-0-virt`, 128 MiB guest RAM).

Every commit that changes VMM, guest, or CLI performance should re-run the benchmark suite and refresh the callout at the top of this README:

```bash
make bench-update
```

## How It Works

1. **Native ARM64 execution:** Your Apple Silicon chip executes upstream ARM64 Linux machine code directly via `Hypervisor.framework`. There is zero CPU emulation or instruction translation.
2. **Freeze once:** `cowsh freeze` boots a stripped ARM64 Linux kernel until `/init` writes the `COWSHFRZ` marker to the control PL011 UART, then serializes guest RAM as a sparse APFS `base.mem`, vCPU registers, vTimer state, GIC ICC CPU registers, and Apple's in-kernel GIC v3 state (`hv_gic_state_get_data`) to disk.
3. **Copy-on-Write thaw:** On invocation, `cowsh` skips kernel boot entirely. It maps `base.mem` with `mmap(..., MAP_PRIVATE)`, restores vCPU/GIC/ICC state, adjusts the virtual timer offset using `mach_absolute_time()`, injects fresh host CSPRNG entropy + UTC time + command payload via `WakePacket`, and calls `hv_vcpu_run`.
4. **Shared physical memory:** Untouched memory pages stay shared in the macOS page cache across parallel `cowsh` instances. Only dirty 16 KiB host pages written by a clone allocate private RAM.

## Comparison

| Approach | Kernel Isolation | Spawn Model | Preserves Live RAM? | Idle Overhead |
| :--- | :--- | :--- | :--- | :--- |
| **Docker / OrbStack / Lima** | Shared Linux kernel | Always-on VM | No (disk layers only) | Background VM RAM |
| **Apple `container` / `vfkit`** | Dedicated kernel | Cold boot (`Virtualization.framework`) | No | Zero |
| **`libkrun`** | Dedicated kernel | Cold boot (`Hypervisor.framework`) | No | Zero |
| **`cowsh`** | Dedicated kernel | **CoW snapshot thaw (`Hypervisor.framework`)** | **Yes** | **Zero** |

## Architecture

`cowsh` keeps its virtual hardware surface intentionally minimal:

- **Hypervisor:** Apple `Hypervisor.framework` (`hv_vm_create`, `hv_vm_map`, `hv_vcpu_run`)
- **Interrupt Controller:** Apple native virtual GIC v3 (`hv_gic_create`, `hv_gic_state_create`, `hv_gic_get_icc_reg`)
- **Guest Console & Control:** Dual PL011 UART MMIO devices (`ttyAMA0` I/O + `ttyAMA1` control channel in Milestone 001), evolving to VirtIO `vsock` for PTY resize, signal forwarding, and clean stream separation
- **Guest Kernel:** Upstream ARM64 Linux (`Image`) decoupled from persistent userspace
- **Host Isolation:** One VM per `cowsh` process, signed with `com.apple.security.hypervisor`

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw
- [x] Bare-metal `Hypervisor.framework` vCPU harness + `com.apple.security.hypervisor` ad-hoc signing
- [x] Fixed guest IPA memory map and minimal Flattened Device Tree (FDT) builder
- [x] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [x] `cowsh freeze`: full RAM, vCPU, vTimer, and GIC v3 state serialization
- [x] `cowsh` CoW thaw via `MAP_PRIVATE` `mmap` + cold boot vs. thaw latency benchmarks

### Milestone 002: Real Unix Ergonomics
- [x] Entropy reseeding on thaw (preventing cloned CSPRNG state across parallel forks)
- [ ] Minimal VirtIO `vsock` guest agent for `SIGWINCH`, raw exit codes, and clean stdin/stdout piping
- [ ] APFS `clonefile(2)` Copy-on-Write rootfs disks for persistent, branchable snapshots

### Milestone 003: Live Machine Branching
- [ ] Named snapshots (`cowsh freeze python-ml`, `cowsh -s python-ml`)
- [ ] Filesystem diff inspection and commit/discard workflows for speculative runs and AI agent sandboxes

## Design Principles

- **Bricks, not houses:** Do one job cleanly so `cowsh` composes with standard Unix pipes and shells.
- **Zero emulation:** Never translate instructions when the silicon runs ARM64 natively.
- **Real benchmarks only:** Measure end-to-end wall-clock time from host process launch to guest command completion, never synthetic API timings.

## Contributing

`cowsh` is in active development following Milestone 001. Issues, low-level ARM64/macOS hypervisor insights, and focused PRs are welcome. For any performance-relevant PR, please run `make test` and `make bench-update` on Apple Silicon and include the updated benchmark callout.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
