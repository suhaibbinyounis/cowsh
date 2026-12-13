<div align="center">

# cowsh

**Copy-on-Write Linux microVM shell for Apple Silicon.**

Boot a minimal ARM64 Linux kernel once, freeze its live memory and CPU state, and thaw hardware-isolated clones in milliseconds.

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Status](https://img.shields.io/badge/status-pre--alpha-d97706?style=flat-square)](#roadmap)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

</div>

---

## Why `cowsh`?

Running Linux on macOS today forces a bad trade-off:

- **Long-lived VMs (Docker Desktop, OrbStack, Lima)** stay warm in the background, consuming RAM and accumulating dirty state across weeks of work.
- **Cold-boot microVMs (Apple `container`, `vfkit`, `libkrun`)** give you clean kernel isolation, but pay a 250 to 500 ms boot tax on every invocation and discard live runtime state every time they exit.

`cowsh` takes a different path. Instead of wrapping `Virtualization.framework`, it builds a minimal ARM64 Virtual Machine Monitor directly on Apple's raw **`Hypervisor.framework`**. Owning the guest physical memory map lets `cowsh` stop booting Linux on every run and start **Copy-on-Write cloning frozen live memory**.

## Target Interface

> **Note:** `cowsh` is in active pre-alpha development. The commands below describe the target CLI interface currently being built in Milestone 001.

```bash
# 1. Boot the minimal ARM64 Linux base image once and freeze RAM + vCPU + GIC state
cowsh freeze

# 2. Thaw a fresh, isolated Linux shell from the frozen snapshot
cowsh

# 3. Run an isolated one-shot command inside a disposable kernel
cowsh -c "python3 test_untrusted.py"

# 4. Compose with native macOS Unix pipes
cat data.csv | cowsh -c "awk '{sum+=\$1} END {print sum}'"
```

When a `cowsh` process exits, its private Copy-on-Write memory pages and disk diffs vanish cleanly. The frozen base image remains untouched.

## How It Works

1. **Native ARM64 execution:** Your Apple Silicon chip executes upstream ARM64 Linux machine code directly via `Hypervisor.framework`. There is zero CPU emulation or instruction translation.
2. **Freeze once:** `cowsh freeze` boots a stripped ARM64 Linux kernel until `/init` signals readiness via a hypercall trap, then serializes guest RAM (`base.mem`), vCPU registers, timer state, and Apple's in-kernel GIC v3 state (`hv_gic_state_get_data`) to disk.
3. **Copy-on-Write thaw:** On invocation, `cowsh` skips kernel boot entirely. It maps `base.mem` with `mmap(..., MAP_PRIVATE)`, clones any backing disk image instantaneously via APFS `clonefile(2)`, restores register and GIC state, adjusts the virtual timer offset, reseeds guest entropy, and calls `hv_vcpu_run`.
4. **Shared physical memory:** Untouched memory pages stay shared in the macOS page cache across parallel `cowsh` instances. Only dirty pages written by a fork allocate private RAM.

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
- **Interrupt Controller:** Apple native virtual GIC v3 (`hv_gic_create`, `hv_gic_state_create`)
- **Guest Console:** Minimal PL011 UART MMIO trap (Milestone 001), evolving to VirtIO `vsock` for PTY resize, signal forwarding, and clean exit codes
- **Guest Kernel:** Upstream ARM64 Linux (`Image`) decoupled from persistent userspace
- **Host Isolation:** One VM per `cowsh` process, signed with `com.apple.security.hypervisor`

## Requirements

- Mac with Apple Silicon (M1, M2, M3, M4 or newer)
- macOS 15.0 (Sequoia) or later (required for native `hv_gic_*` state serialization APIs)
- Xcode Command Line Tools (`xcode-select --install`)

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw
- [ ] Bare-metal `Hypervisor.framework` vCPU harness + `com.apple.security.hypervisor` ad-hoc signing
- [ ] Fixed guest IPA memory map and minimal Flattened Device Tree (FDT) builder
- [ ] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [ ] `cowsh freeze`: full RAM, vCPU, vTimer, and GIC v3 state serialization
- [ ] `cowsh` CoW thaw via `MAP_PRIVATE` `mmap` + cold boot vs. thaw latency benchmarks

### Milestone 002: Real Unix Ergonomics
- [ ] Entropy reseeding on thaw (preventing cloned CSPRNG state across parallel forks)
- [ ] Minimal VirtIO `vsock` guest agent for `SIGWINCH`, raw exit codes, and clean stdin/stdout piping
- [ ] APFS `clonefile(2)` Copy-on-Write rootfs disks for persistent, branchable snapshots

### Milestone 003: Live Machine Branching
- [ ] Named snapshots (`cowsh freeze python-ml`, `cowsh -s python-ml`)
- [ ] Filesystem diff inspection and commit/discard workflows for speculative runs and AI agent sandboxes

## Design Principles

- **Bricks, not houses:** Do one job cleanly so `cowsh` composes with standard Unix pipes and shells.
- **Zero emulation:** Never translate instructions when the silicon runs ARM64 natively.
- **Real benchmarks only:** Measure end-to-end wall-clock time from host process launch to first guest command output, never synthetic API timings.

## Contributing

`cowsh` is early and deliberately focused on Milestone 001. Issues, low-level ARM64/macOS hypervisor insights, and focused PRs are welcome once the core harness lands.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
