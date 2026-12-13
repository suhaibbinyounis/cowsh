<div align="center">

# cowsh

**Snapshot-restored Copy-on-Write Linux microVM execution engine for Apple Silicon.**

Boot Linux once, save its machine state, and run each command in a fresh VM restored from that snapshot. On Apple M4, the latest main-branch run measured **7.7 ms daemonless thaw**, or **2.3 ms** through the direct pool socket and **4.9 ms** through the pool CLI.

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Latest release](https://img.shields.io/badge/latest%20release-v0.1.1-0ea5e9?style=flat-square)](https://github.com/suhaibbinyounis/cowsh/releases/tag/v0.1.1)
[![Main](https://img.shields.io/badge/main-unreleased-development-orange?style=flat-square)](#release-status)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

</div>

---

## Release status

**Latest published binary: [`v0.1.1`](https://github.com/suhaibbinyounis/cowsh/releases/tag/v0.1.1)**, built from tag [`v0.1.1`](https://github.com/suhaibbinyounis/cowsh/tree/v0.1.1) at commit `337a406`. The one-line installer selects the latest published release by default. This release has the `COWSHST3` snapshot format and does not include the worker pool or `pool exec --batch`.

**The current `main` branch is unreleased development code** (package version `0.1.2-dev`). It includes the `COWSHST4` format, optional pre-warmed worker pool, cancellation and recovery handling, `pool exec --batch`, and pool protocol v3. Build from the `main` source checkout below to use these features; the installer does not install unreleased `main` builds.

## Quick start

### Requirements

- Apple Silicon Mac (`M1` or newer)
- macOS 15.0 (Sequoia) or later

### Install the latest published release

The installer downloads the published Apple Silicon binary, verifies its SHA-256 checksum, applies and verifies the Hypervisor entitlement, and runs `cowsh doctor`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

By default this installs `v0.1.1`. Pin a release with `COWSH_VERSION`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | COWSH_VERSION=v0.1.1 sh
```

Run a command or open a Linux shell:

```bash
cowsh doctor
cowsh -c "uname -a"
cowsh
```

On first use, `cowsh` downloads and verifies its pinned kernel and initramfs, then freezes the default snapshot. Later invocations thaw from that snapshot. The published `v0.1.1` binary supports this daemonless path.

### Build current `main` from source

Building from source is required for the unreleased pool features described below. Use Xcode Command Line Tools; install the `aarch64-unknown-linux-musl` Rust target if rebuilding the guest `/init`:

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
./guest/rootfs/fetch-alpine-base.sh
make image
make build
```

## What cowsh does

`cowsh` runs native ARM64 Linux commands in independent hardware-virtualized VMs restored from saved machine memory. It uses Apple's low-level `Hypervisor.framework` and maps the snapshot RAM with `mmap(..., MAP_PRIVATE)`, so untouched pages can remain shared in the macOS page cache while writes become private to each run.

**Default mode is daemonless:** each invocation starts its VM process and exits after the command; no background process remains. **Optional pool mode keeps a coordinator and standby workers running until `cowsh pool stop`**, trading some idle memory for lower dispatch latency. Both modes create a fresh single-use VM for each command.

### Why cowsh?

Running Linux workloads on macOS usually means choosing between persistent reuse and per-run isolation:

- **Always-on VMs** such as Docker Desktop, OrbStack, Lima, and Colima make commands quick after startup, but retain a background VM and share one long-lived Linux kernel across workloads.
- **Cold-boot microVMs** such as Apple `container`, `vfkit`, and `libkrun` give each invocation a new kernel, but repeat the boot sequence.
- **cowsh** restores each command from a prepared Linux snapshot. In default mode, the host process exits after the run; pool mode adds a persistent coordinator and standby workers.

`cowsh` is a focused Linux machine-state restoration engine with a Unix shell interface. It is not a full Docker or container platform replacement.

#### Execution model and product capabilities

| Tool | Primary abstraction | What it excels at | Persistent volumes, OCI images, networking | Host layer |
| :--- | :--- | :--- | :--- | :--- |
| **Docker Desktop** | Container platform in VM | Docker, Compose, BuildKit ecosystem | OCI images, volumes, port forwarding | `Virtualization.framework` |
| **OrbStack** | Lightweight Linux VM + containers | macOS integration and daemon-backed UX | Docker, Linux machines, host file integration | Custom `Virtualization.framework` VM |
| **Lima / Colima** | General Linux VMs + containerd/Docker | Flexible VM customization | Persistent disks, virtiofs/9p, SSH, networking | QEMU / `Virtualization.framework` |
| **Apple `container` / `vfkit`** | Per-container / embedded microVMs | Native Apple platform integration | OCI / disk images via host frameworks | `Virtualization.framework` |
| **`libkrun`** | Embeddable microVM library | Embedding Linux VMs in tools | VirtIO block, filesystem, networking | `Hypervisor.framework` |
| **`cowsh` main (unreleased)** | Snapshot-restored Linux microVM shell | Millisecond CoW RAM restore per command | Minimal initramfs today; vsock and APFS `clonefile` disks planned | Raw `Hypervisor.framework` |

#### VM lifecycle and memory sharing

| Aspect | Always-on VMs | Cold-boot microVMs | **cowsh** |
| :--- | :--- | :--- | :--- |
| Startup path | `exec` into an already-booted VM | Full Linux boot per invocation | Restore `base.mem` and `base.state` |
| Per-run VM isolation | Shared guest kernel across containers | Fresh VM and kernel per run | Independent VM restored from the snapshot |
| Background processes | VM remains running | None after invocation | None by default; pool coordinator and standby workers remain until stopped |
| RAM reuse | Shared inside one VM kernel | Reset at each exit | Unchanged snapshot pages stay shareable through `MAP_PRIVATE` |
| Dirty state cleanup | Persists inside shared VM | Fresh boot state | Private RAM and `tmpfs` changes disappear at exit |
| Signing | Varies | Apple entitlements where used | Ad-hoc `com.apple.security.hypervisor` entitlement |

## Main-branch capabilities and limits

The current unreleased `main` branch includes:

- Transactional `COWSHST4` snapshots with SHA-256 integrity checks, CRC32 state framing, compatibility validation, and `cowsh snapshot verify`.
- Independent one-shot Linux commands, interactive shells, stdin/stdout pipes, exact guest exit codes, and optional execution timeouts.
- An optional pre-warmed worker pool with `SCM_RIGHTS` descriptor passing, client/coordinator disconnect cancellation, worker replacement, reload handling, batch execution, and daemonless fallback when the pool is busy or stopped.
- Entropy reseeding and wall-clock synchronization on thaw; ARM64 execution through Apple's Hypervisor framework.

`cowsh` is intended for disposable local execution, build steps, scripts, experiments, and isolated tool loops. The guest currently uses an ephemeral initramfs and `tmpfs`; persistent APFS `clonefile` root disks, `vsock`, networking, and separate guest `stdout`/`stderr` remain planned work.

**Security scope:** treat `cowsh` as a disposable isolated execution environment, not a hardened sandbox for hostile, untrusted, multi-tenant code. Formal MMIO/device security review and the planned M2/M3 isolation boundaries have not been completed.

## Usage on current `main`

The following pool commands require a source build of unreleased `main`; they are not present in the `v0.1.1` release binary.

```bash
# Optional pre-warmed worker pool
cowsh pool start                       # Start 4 standby workers for `default`
cowsh pool start --size 6              # Customize the pool size
cowsh pool status --json               # Inspect ready, busy, and warming workers
cowsh -c "uname -a"                    # Uses the pool when available; otherwise thaws directly
cowsh pool exec --no-fallback -c "id"  # Require a pool worker
printf 'uname -r\necho isolated\n' | cowsh pool exec --batch
cowsh pool stop                        # Stop the coordinator and standby workers

# Snapshots and diagnostics
cowsh freeze
cowsh freeze default --force
cowsh snapshot list
cowsh snapshot verify default
cowsh --cold -c "uname -r"
cowsh --trace-startup -c "true"
```

### Environment variables

- `COWSH_HOME`: Runtime and snapshot storage directory (default `~/.cowsh`).
- `COWSH_KERNEL` / `COWSH_INITRD`: Override kernel and initramfs paths during `freeze` or `--cold`.
- `COWSH_POOL_SIZE`: Default worker count for pool start and `bench --pool` (default `4`).
- `COWSH_NO_POOL=1`: Force daemonless thaw when a pool is running.
- `COWSH_BENCH_ITERS`: Default iteration count for `cowsh bench` (default `100`).
- `COWSH_TRACE_STARTUP=1`: Emit startup phase and `getrusage` details to stderr.
- `COWSH_DEBUG=1`: Print guest boot console logs during `freeze` and `--cold`.

## Benchmarks

<!-- BENCHMARKS:START -->
> **Latest Serial Benchmark Dataset** (`cowsh v0.1.2-dev`, source commit `677d646`, `Apple M4`, macOS `27.2.1`, `2026-12-13`):
> - **Pooled direct socket (`cowsh pool` worker):** **2.3 ms** median / **3.0 ms** p95 / **3.3 ms** p99 (**41.8x** faster than cold boot, `n=100`, `100/100` pool hits)
> - **Pooled CLI (`cowsh -s default -c true` with active pool):** **4.9 ms** median / **5.9 ms** p95 / **6.2 ms** p99 (**19.5x** faster than cold boot, `n=100`)
> - **Daemonless CoW thaw (`COWSH_NO_POOL=1 cowsh -s default -c true`):** **7.7 ms** median / **9.2 ms** p95 / **9.8 ms** p99 (**12.5x** faster than cold boot, `n=100`)
> - **Cold boot (`cowsh --cold -c true`):** **96.2 ms** median / **100.1 ms** p95 / **108.7 ms** p99 (`n=100`)
> - **Initial snapshot freeze (`cowsh freeze`):** **211 ms** one-time setup (sparse `base.mem`: `73M` on disk for 128 MiB guest RAM; excludes initial one-time bundle download)
> - Raw samples: [`interleaved-2026-12-13.csv`](benchmarks/interleaved-2026-12-13.csv) (cold, thaw, pool CLI, direct pool); run metadata: [`interleaved-2026-12-13.metadata.json`](benchmarks/interleaved-2026-12-13.metadata.json)
<!-- BENCHMARKS:END -->

The cold and thaw figures measure full CLI wall-clock time for identical `-c true` commands after the base images are present. Each cold/thaw pair runs adjacent samples and alternates which mode runs first; pool CLI and direct socket samples follow with an active pool. The CSV records phase, iteration, order, mode, duration in milliseconds, and whether a pool worker handled each pooled sample. Its JSON sidecar records the host model, OS version and build, host and guest kernel versions, guest RAM, pool size, and sample counts. p95/p99 and pool-path p50/p95 use nearest rank: after sorting, p is the sample at 1-based index `ceil(p × n / 100)`. The serial benchmark's even-sized median and the matrix's combined p50 average the two middle samples. These measurements describe this run and do not attribute performance changes to a particular commit.

The **211 ms freeze measurement** is the time reported by `cowsh freeze` for cold guest boot, snapshot capture, and snapshot persistence, including its integrity work, once the kernel and initramfs have been resolved and read. It excludes base-bundle download and image-file loading, which occur before the freeze timer. The older 380–400 ms estimate did not include retained samples or enough run details for a like-for-like comparison; the 211 ms value is the measured result for this run, not evidence of a code-driven speedup.

For a separate concurrent-load experiment, run `cowsh bench --pool-matrix -n 60`. It reports worker memory footprint, pool hits and fallbacks, per-path latency, readiness and replenishment, and worker failures. These results use a different workload from the serial latency callout above.

The [M4 resource baseline](benchmarks/resource-baseline-2026-12-13.md) includes repeated pool startup/shutdown, memory by pool size, concurrency throughput, replenishment latency, raw samples, and the reproduction command. It is a dated measurement, not a performance guarantee. The next release gates are tracked in [docs/release-0.1.2.md](docs/release-0.1.2.md).

Record a new full benchmark sample file with:

```bash
cowsh bench --pool --raw-csv benchmarks/run.csv -n 100
```

`make bench-update` refreshes the README callout and saves cold, thaw, and pool samples plus run metadata to `benchmarks/latest-interleaved.csv` and `benchmarks/latest-interleaved.metadata.json`.

## Architecture

At a high level, `cowsh freeze` boots ARM64 Linux to a clean pause point and saves RAM, vCPU state, timer state, and GICv3 state. A later command maps the saved RAM privately, restores the machine state, injects fresh entropy and time, runs the command, then exits. Untouched memory pages can remain shared; command changes disappear with the VM process.

The optional pool keeps a coordinator and pre-warmed worker processes alive between commands. Each worker handles one command, exits, and is replaced. The coordinator owns the Unix socket and can stop, reload, and replenish workers.

See [DESIGN.md](DESIGN.md) for the detailed execution sequence, IPA memory map, register state, timer restoration, entropy injection, and snapshot schema. See [docs/resource-lifecycle.md](docs/resource-lifecycle.md) for the ownership audit and fresh-dispatch invariant, and [docs/pool-protocol.md](docs/pool-protocol.md) for the pool socket protocol (`CWPL` v3).

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw

- [x] Bare-metal `Hypervisor.framework` vCPU harness and ad-hoc signing
- [x] Guest IPA memory map and Flattened Device Tree builder
- [x] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [x] Transactional, compatibility-checked snapshot serialization (`COWSHST4`, SHA-256 + CRC32)
- [x] `MAP_PRIVATE` CoW thaw and cold/thaw benchmarks

### Milestone 002: Real Unix Ergonomics

- [x] Kernel CSPRNG reseeding (`RNDADDENTROPY`) on every thaw
- [ ] VirtIO `vsock` transport, signal forwarding, and separate `stdout`/`stderr`
- [ ] APFS `clonefile(2)` CoW root disks (`virtio-blk`) for persistent, branchable environments

### Milestone 003: Live Machine Branching

- [ ] Warm runtime snapshots such as `cowsh freeze python-ml`
- [ ] Filesystem diff inspection and commit/discard workflows
- [ ] Library/SDK split between VMM execution API and CLI
- [x] Optional pre-spawned worker pool with `SCM_RIGHTS`, automatic fallback, and `freeze --force` reload

## Testing and CI boundaries

- **Unit CI:** Runs formatting, clippy, guest `/init` cross-build, and workspace unit tests on `macos-15`.
- **Apple Silicon E2E (`make test-e2e`):** Requires `Hypervisor.framework` access (`kern.hv_support=1`) and guest artifacts. Covers direct snapshot lifecycle and pool startup/recovery fault injection, `SCM_RIGHTS` I/O, batch execution, worker crashes, CPU/sleep/output cancellation, concurrent cancellation, near-exit cancellation, reload, and stale-socket recovery. Shutdown checks cover idle, warming, executing, and cancellation states; they also verify descriptor counts, worker/coordinator exit, and socket/PID cleanup.
- **Release pool smoke (`make test-release-pool`):** Builds and signs `target/release/cowsh`, then runs the pool lifecycle E2E against that binary with debug fault injection disabled. This checks normal release startup, execution, signal handling, and shutdown paths.
- **Hosted-runner boundary:** Virtualized GitHub runners may report `kern.hv_support=0`; CI reports that hardware limitation separately instead of treating a hosted CI pass as a Hypervisor E2E pass.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
