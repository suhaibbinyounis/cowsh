<div align="center">

# cowsh

**Snapshot-restored Copy-on-Write Linux microVM execution engine for Apple Silicon.**

Boot a real ARM64 Linux kernel once, freeze its live memory and machine state, and run commands inside independent CoW-restored Linux VMs in **6.7 ms daemonless** (or **2.3 ms** direct socket / **4.8 ms** CLI with optional `cowsh pool`) on Apple M4.

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Release](https://img.shields.io/badge/release-v0.1.1%20(M1)-0ea5e9?style=flat-square)](https://github.com/suhaibbinyounis/cowsh/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

</div>

---

<!-- BENCHMARKS:START -->
> **Latest Benchmark Callout** (`cowsh v0.1.1`, `Apple M4`, macOS `27.2.1`, `2026-12-13`; 100 interleaved cold/thaw pairs):
> - **Pooled direct socket (`cowsh pool` worker):** **2.2 ms** median / **2.8 ms** p95 / **2.9 ms** p99 (**41.3x** faster than cold boot, `n=100`, `100/100` pool hits)
> - **Pooled CLI (`cowsh -s default -c true` with active pool):** **4.6 ms** median / **5.3 ms** p95 / **5.5 ms** p99 (**19.9x** faster than cold boot, `n=100`)
> - **Daemonless CoW thaw (`COWSH_NO_POOL=1 cowsh -s default -c true`):** **7.7 ms** median / **8.6 ms** p95 / **8.9 ms** p99 (**12.0x** faster than cold boot, `n=100`)
> - **Cold boot (`cowsh --cold -c true`):** **92.2 ms** median / **94.6 ms** p95 / **96.6 ms** p99 (`n=100`)
> - **Initial snapshot freeze (`cowsh freeze`):** **235 ms** one-time setup (sparse `base.mem`: `73M` on disk for 128 MiB guest RAM; excludes initial one-time bundle download)
>
> Raw cold/thaw samples: [`benchmarks/interleaved-2026-12-13.csv`](benchmarks/interleaved-2026-12-13.csv).
<!-- BENCHMARKS:END -->

## What Is `cowsh`?

`cowsh` is a **snapshot-based Linux microVM shell and execution engine** for Apple Silicon Macs (`macOS 15.0+`). It runs native ARM64 Linux commands and interactive shells inside hardware-virtualized VMs restored directly from saved machine memory without repeating the Linux kernel boot sequence.

Instead of wrapping Apple's high-level `Virtualization.framework` (which keeps guest memory inside a separate XPC process), `cowsh` is a lean Rust Virtual Machine Monitor built directly on Apple's raw **`Hypervisor.framework`**. Because the `cowsh` host process directly owns the guest physical RAM buffer, it can freeze a booted Linux machine once and restore fresh clones on subsequent runs using `mmap(..., MAP_PRIVATE)` over `base.mem`.

## What `cowsh` Is Trying to Accomplish

Running Linux workloads on macOS typically forces a trade-off between warm reuse and per-run isolation:

- **Always-on "pet" VMs** (Docker Desktop, OrbStack, Lima, Colima) make `exec` fast once running, at the cost of a persistent background VM consuming memory while idle and sharing one long-lived Linux kernel across workloads.
- **Cold-boot microVMs** (Apple `container`, `vfkit`, `libkrun`) give each invocation an independent kernel boot with zero idle daemon, at the cost of repeating kernel boot and resetting guest RAM on exit.

**`cowsh` explores a third point in the design space:** a snapshot-based execution engine that provides an **independent Linux VM instance per invocation restored from a prepared base snapshot**, with **zero background daemon** and **Copy-on-Write guest RAM cloning (`base.mem` + `base.state`)**. *(Persistent APFS `clonefile(2)` writable rootfs disks are planned for Milestone 002; Milestone 001 currently runs an ephemeral initramfs + tmpfs.)*

## Comparison with Existing Solutions

`cowsh` is **not** a full Docker or container platform replacement today—it is a focused Linux machine-state restoration engine with a Unix shell interface. The two tables below separate product capabilities from VM lifecycle mechanics.

### 1. Execution Model & Product Capabilities

| Tool | Primary Abstraction | What It Excels At Today | Persistent Volumes, OCI Images & Networking | Host Layer |
| :--- | :--- | :--- | :--- | :--- |
| **Docker Desktop** | Container platform in VM | Full Docker/Compose/BuildKit ecosystem | Full OCI images, volumes, port forwarding | `Virtualization.framework` |
| **OrbStack** | Lightweight Linux VM + containers | Mature macOS integration and fast daemon-backed UX | Full Docker + Linux machines + host file integration | Custom `Virtualization.framework` VM |
| **Lima / Colima** | General Linux VMs + containerd/Docker | Flexible VM customization and broad tooling | Persistent VM disks, virtiofs/9p, SSH/networking | QEMU / `Virtualization.framework` |
| **Apple `container` / `vfkit`** | Per-container / embedded microVMs | Native Apple platform integration | OCI / disk images via host frameworks | `Virtualization.framework` |
| **`libkrun`** | Embeddable microVM library | Embedding Linux VMs cleanly inside tools | VirtIO block/fs/net infrastructure | `Hypervisor.framework` |
| **`cowsh` (`v0.1.1`)** | **Snapshot-restored Linux microVM shell** | **Millisecond CoW RAM restore from saved Linux state** | Minimal initramfs (`v0.1`); VirtIO-vsock + APFS `clonefile` disks planned (`M2`) | **Raw `Hypervisor.framework`** |

### 2. VM Lifecycle, Memory Sharing & Isolation Scope

| Aspect | Always-On VMs (Docker / OrbStack / Lima) | Cold-Boot MicroVMs (`container` / `vfkit` / `libkrun`) | **`cowsh` (`v0.1.1`)** |
| :--- | :--- | :--- | :--- |
| **Startup Path** | `exec` into already-booted VM | Full cold Linux boot per invocation | **Restore `base.mem` + `base.state` from prepared snapshot** |
| **Per-Run VM Isolation** | Shared guest kernel across containers | Fresh VM & kernel boot per run | **Independent VM & restored kernel instance per run** |
| **Background Daemon / Idle RAM** | Persistent background VM process | Zero | **Zero** |
| **Pre-Initialized Live RAM** | Lost when daemon stops; Docker layers cache disk only | Reset on every exit | **Preserved in `base.mem` (`MAP_PRIVATE` CoW on thaw)** |
| **Cross-Instance RAM Sharing** | Shared inside one VM kernel | Separate boots; distinct guest allocations | **Read-only frozen pages stay shared in macOS page cache** |
| **Dirty State Cleanup** | Persists inside shared VM | Clean kernel; disk depends on mounts | **Private dirty RAM/tmpfs pages vanish on exit** *(CoW disk branches in M2)* |
| **Signing Requirement** | Varies (bundled apps or Apple entitlements) | Apple entitlements (`vm.networking` where used) | **Ad-hoc `com.apple.security.hypervisor` only** |

## Key Advantages

- **Fast snapshot-restored execution:** Skips kernel decompression, hardware probing, and init setup once a snapshot exists (`cowsh freeze` once; thaw in ~13–15 ms daemonless, or ~3.1 ms direct / ~7.9 ms CLI via `cowsh pool` on M4).
- **Zero idle overhead:** No daemon, no menu-bar app, and zero resident memory consumed between invocations.
- **Per-command hardware virtualization:** Every invocation runs in its own ARM64 VM via `Hypervisor.framework`. On exit, private Copy-on-Write guest RAM and `tmpfs` mutations are discarded cleanly.
- **Page-cache RAM sharing across concurrent instances:** Multiple parallel `cowsh` processes map the same `base.mem` with `MAP_PRIVATE`; untouched 16 KiB host pages stay shared in the macOS page cache while writes fault private pages per VM.
- **Kernel CSPRNG reseeding & UTC time sync:** On thaw, the host injects 64 bytes of fresh macOS CSPRNG entropy (`RNDADDENTROPY`) and the current `CLOCK_REALTIME` timestamp before `cowsh-init` launches user commands, diversifying Linux `/dev/urandom`, `/dev/random`, and generated UUIDs across parallel clones. *(Note: custom snapshots carrying pre-initialized userspace PRNG state in future milestones still require application-level reseeding.)*
- **Verified, transactional snapshots:** Snapshots are written to a staging directory under an exclusive advisory lock, verified with SHA-256 digests (`base.mem` and `base.state`) and CRC32 state framing, and stamped with host/VMM/GIC compatibility fingerprints (`COWSHST3`).
- **Simple ad-hoc local builds:** Uses only `com.apple.security.hypervisor`, requiring zero paid Apple Developer certificates.

## What You Can Use `cowsh` For

- **Disposable isolated Linux execution:** Run build steps, one-off tooling, scripts, or experiments inside an ephemeral hardware-virtualized Linux VM that discards memory changes on exit. *(Treat `cowsh v0.1.1` as a disposable isolated execution environment—not yet a hardened sandbox for hostile untrusted multi-tenant code until formal MMIO/device security review and M2/M3 isolation boundaries land.)*
- **High-frequency local tool & AI agent loops:** Run repeated command invocations without maintaining a stateful container or paying a ~195 ms cold Linux boot per step once warmed.
- **Parallel isolated worker fan-out:** Spawn concurrent `cowsh` processes sharing read-only `base.mem` pages in host memory.
- **Native macOS Unix composition:** Pipe macOS stdin directly into Linux commands (`printf "10\n20\n" | cowsh -c "awk '{sum+=\$1} END {print sum}'"`) with exact exit code propagation.
- **Warm runtime snapshots *(roadmap M2/M3)*:** Pair VirtIO `vsock` and APFS `clonefile(2)` CoW disks with snapshots frozen after pre-loading heavy runtimes.

## What `cowsh` Does Today (`v0.1.1`)

- **Transactional snapshot engine (`COWSHST4`):**
  - Reader/writer advisory locking (`LOCK_SH`/`LOCK_EX` on `.freeze-<name>.lock`) paired with macOS `RENAME_SWAP` atomic directory replacement (`--force`) and `dir_fd` + `openat(O_NOFOLLOW)` descriptor-bound `mmap` to close TOCTOU gaps between validation and restore.
  - SHA-256 integrity digests for `base.mem`, `base.state`, kernel `Image`, and `initramfs.cpio.gz` alongside `cowsh snapshot verify <name>`, plus single-pass `mincore` sparse write/hashing during freeze.
  - Compatibility fingerprint validation (`format_version`, `vmm_version`, `device_layout_version`, `memory_page_size`, `vcpu_count`, `gic_version`, and live Hypervisor.framework GIC topology).
- **Hardened base bundle bootstrap & installer:**
  - `cowsh` auto-downloads and verifies the pinned ARM64 Linux `7.3.8-0-virt` + BusyBox `1.38.0` + `cowsh-init` archive (`cowsh-base-arm64.tar.gz`) with archive member traversal/symlink validation and atomic installation.
  - `scripts/install.sh` validates release tarball members, verifies SHA-256 checksums, signs with bundled/pinned `entitlements.plist`, and verifies `codesign` entitlement presence before moving the binary into place.
- **Zero-boot CoW thaw & diagnostics:**
  - `cowsh` interactive shell and `cowsh -c "<cmd>"` with `MAP_PRIVATE` RAM mapping, optional `COWSHMB1` shared-memory control mailbox (`85` vs `384` MMIO exits on empty commands with automatic UART1 fallback), pre-opened `/dev/urandom` reseeding (`RNDADDENTROPY`), GP/SIMD/sysreg + GICv3 + `ICC_*` restore, `mach_absolute_time()` vTimer drift compensation, bounded stdin backpressure, optional execution timeout watchdog (`-T, --timeout`), and PSCI `SYSTEM_OFF` shutdown.
  - `cowsh freeze [--force]`, `cowsh snapshot list|inspect|verify|rm`, `cowsh pool start|status|stop`, `cowsh --cold`, `cowsh --trace-startup`, `cowsh doctor`, and `cowsh bench [-n ITERS] [--pool]`.
- **Optional pre-warmed worker pool (`cowsh pool`):**
  - Pre-spawns fresh disposable single-use worker processes parked at the restored snapshot point (`PrewarmedVm::prepare`), passing client `stdin`/`stdout` and a client-liveness pipe via `SCM_RIGHTS` Unix domain sockets (`$COWSH_HOME/run/pool-<name>.sock`) and syncing `vtimer_offset`, `CLOCK_REALTIME`, and fresh 64-byte CSPRNG entropy right at dispatch.
  - Each invocation still runs in its own isolated VM process and exits immediately after completion; workers automatically reload on `freeze --force` or stale `manifest.json`, and seamlessly fall back to direct daemonless thaw when busy or stopped.

## Install

### Requirements

- Mac with Apple Silicon (`M1`, `M2`, `M3`, `M4`, or newer)
- macOS 15.0 (Sequoia) or later (required for native `hv_gic_*` state serialization APIs)

### Option 1: One-Line Installer (Recommended)

Downloads the release tarball from [GitHub Releases](https://github.com/suhaibbinyounis/cowsh/releases), checks archive entries, verifies its SHA-256 digest, applies and verifies the `com.apple.security.hypervisor` entitlement, and runs `cowsh doctor`:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

To install into a custom directory without `sudo` (e.g. `~/.local/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

**First-run latency breakdown:**
1. Initial run only: downloads `cowsh-base-arm64.tar.gz` (~11 MB compressed) once into `~/.cowsh/kernels/linux-arm64/` and verifies SHA-256.
2. Initial snapshot freeze once: `cowsh freeze default` boots Linux once and writes `base.mem` + `base.state` (~380–400 ms on M4, including SHA-256 verification and `fsync`).
3. Every run after that: skips download and boot completely, thawing directly from `~/.cowsh/snapshots/default/`.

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

# 4. Run unit + mandatory E2E tests on Apple Silicon
make test-e2e
```

## Usage

```bash
# Verify macOS version, Apple Silicon support, and Hypervisor entitlement
cowsh doctor

# Drop into an isolated interactive Linux shell (auto-bootstraps default snapshot on first run)
cowsh

# Run a one-shot command with optional wall-clock timeout and exact exit code propagation
cowsh -c "uname -a"
cowsh -T 5 -c "while :; do :; done"
cowsh -c "exit 42" ; echo "exit=$?"

# Compose with native macOS Unix pipes
printf "10\n20\n30\n" | cowsh -c "awk '{sum+=\$1} END {print sum}'"

# Manage snapshots manually
cowsh freeze                           # Freeze default snapshot
cowsh freeze default --force           # Atomically rebuild an existing snapshot
cowsh freeze my-snap -m 256            # Freeze a named snapshot with 256 MiB RAM
cowsh -s my-snap -c "free -m"          # Thaw from a named snapshot
cowsh snapshot list
cowsh snapshot inspect default
cowsh snapshot verify default          # Verify compatibility + full SHA-256 of base.mem & base.state
cowsh snapshot rm my-snap

# Optional pre-warmed worker pool (bypasses process launch + XNU GIC restore)
cowsh pool start                       # Start 4 pre-warmed standby workers for `default`
cowsh pool start --size 6              # Customize pool standby count (1..=32)
cowsh pool status                      # Inspect ready/warming/busy counts, replenish time & phys RAM
cowsh pool status --json               # Machine-readable pool telemetry
cowsh -c "uname -a"                    # Auto-dispatches through the pool (falls back if busy)
cowsh pool exec --no-fallback -c "id"  # Explicitly require a pooled worker (error if busy/stopped)
printf 'uname -r\necho isolated\n' | cowsh pool exec --batch  # Persistent CLI client over one socket session
cowsh pool stop

# Benchmark & profile startup phases, pool economics, and concurrency scaling
cowsh --cold -c "uname -r"
cowsh --trace-startup -c "true"        # Shows VM timings + cross-process IPC hop breakdown when pooled
cowsh bench --pool -n 100
cowsh bench --pool --raw-csv benchmarks/run.csv -n 100  # Interleaved cold/thaw samples plus pool timings
cowsh bench --pool-matrix -n 60
```

### Environment Variables

- `COWSH_HOME`: Override runtime/snapshot storage directory (default `~/.cowsh`).
- `COWSH_KERNEL` / `COWSH_INITRD`: Override kernel `Image` / initramfs paths during `freeze` or `--cold`.
- `COWSH_POOL_SIZE`: Override default worker count for `cowsh pool start` and `cowsh bench --pool` (default `4`).
- `COWSH_NO_POOL=1`: Force direct daemonless CoW thaw even when a pool is running.
- `COWSH_BENCH_ITERS`: Override default iteration count for `cowsh bench` (default `100`).
- `COWSH_TRACE_STARTUP=1`: Emit `--trace-startup` phase, VM exit, and `getrusage` telemetry to `stderr`.
- `COWSH_DEBUG=1`: Print guest kernel boot console logs during `freeze` and `--cold`.

## Benchmarks

`cowsh bench` measures full wall-clock time for identical `-c true` commands after snapshot preparation (`Linux 7.3.8-0-virt`, 128 MiB guest RAM, `n=100` iterations per mode). Cold boot and daemonless thaw run as adjacent pairs; the first mode alternates on each pair to reduce ordering bias. `--raw-csv PATH` records each sample with its iteration, position in the pair, mode, and duration in milliseconds. `make bench-update` also saves the raw samples to `benchmarks/latest-interleaved.csv`.
- **Cold boot (`--cold -c true`)** and **Daemonless CoW thaw (`COWSH_NO_POOL=1 -s default -c true`)** measure full CLI process launch to guest shutdown.
- **Pooled CLI (`cowsh -s default -c true`)** and **Pooled direct socket (`PoolClient` / `cowsh pool exec --batch`)** measure dispatch to an already-prewarmed single-use VM worker over `$COWSH_HOME/run/pool-default.sock` using `SCM_RIGHTS` fd passing ([protocol spec](docs/pool-protocol.md)).

### Pool Economics & Concurrency (`cowsh bench --pool-matrix`)

- **Memory footprint (`proc_pid_rusage`):** An idle pre-warmed worker adds **~2.94–2.99 MiB** physical footprint (`ri_phys_footprint`, **~7.67–7.72 MiB** resident size RSS) while guest RAM remains untouched read-only CoW; the coordinator uses **~1.64 MiB** physical footprint (`4` standby workers = **~13.38 MiB** total physical memory; `8` workers = **~25.57 MiB**).
- **Startup & replenishment:** First worker ready in **5.7–7.8 ms**; full pool ready in **5.7–12.2 ms** (sizes 1–8). Mean replenishment ranged from **5.8 ms** at light load to **18.3 ms** at size 1/concurrency 16; the largest observed replenishment was **32.9 ms** at size 8/concurrency 16.
- **Persistent CLI & IPC overhead:** `mach_absolute_time()` hop tracing across client -> coordinator -> worker -> client measures **~0.08–0.10 ms** total IPC overhead (`~3.1–3.9 ms` end-to-end inside `PoolClient` / `cowsh pool exec --batch`); the remaining **~5 ms** gap vs single-shot `cowsh` CLI invocations is macOS Mach-O process launch.
- **Saturation & fallback:** In a 60-operation burst, pool size 4 handled concurrency 1 with **60/60 hits** and **420 pool hits/sec**. At concurrency 16 it recorded **17/64 hits**; pool size 8 recorded **24/64 hits**. Combined throughput includes daemonless fallback and is not pool-only throughput.
- **Split load reporting:** `--pool-matrix` reports combined throughput alongside successful pool-hit throughput, separate pool/fallback latency percentiles, BUSY rejections, minimum ready workers, replenishment maximum, and worker failures. Fallback latency includes the direct thaw after an immediate BUSY response.

Representative tail latencies from that run: size 4/concurrency 16 had combined p99 **43.1 ms** and fallback p50/p95 **28.9/34.7 ms**; size 8/concurrency 16 had combined p99 **38.9 ms** and fallback p50/p95 **32.5/38.1 ms**. These are burst results, not sustained-load measurements.

These numbers establish `cowsh`'s own cold-boot vs CoW-thaw vs pooled-worker speedups on Apple M4; they are not cross-tool microbenchmarks against Docker, OrbStack, or `libkrun`.

Use `--trace-startup` to inspect where time and memory go inside each run (separating macOS process spawn and `hv_gic_set_state` restore from ~2.8–3.5 ms of guest `vcpu_run`, IPC hop timings, `ru_minflt` CoW faults, and ~17.5 MiB peak worker RSS).

Every commit updating the codebase refreshes the callout at the top of this README via:

```bash
make bench-update
```

## How It Works

1. **Native ARM64 execution:** Apple Silicon executes upstream ARM64 Linux machine code directly via `Hypervisor.framework` with zero binary translation.
2. **Freeze once:** `cowsh freeze` cold-boots ARM64 Linux until guest `/init` (`cowsh-init`, PID 1) mounts pseudo-filesystems, installs BusyBox applets, pre-opens `/dev/urandom`, locks a 4 KiB mailbox page via `/proc/self/pagemap` (`COWSHMB1`), and writes `COWSHFRZ` to the control PL011 UART (`ttyAMA1`). The host captures sparse guest RAM (`base.mem` via single-pass `mincore` + SHA-256), vCPU GP/SIMD/system registers, vTimer state, GICv3 distributor/redistributor state (`hv_gic_state_get_data`), and `ICC_*` CPU interface registers (`base.state`), computes Slice-by-8 CRC-32 + SHA-256 checksums, and publishes the snapshot directory atomically.
3. **Copy-on-Write thaw:** On invocation, `cowsh` acquires `LOCK_SH`, opens snapshot artifacts via `dir_fd` + `openat(O_NOFOLLOW)`, validates compatibility metadata and `base.state`, maps `base.mem` directly from the opened fd with `mmap(..., MAP_PRIVATE)`, restores vCPU/GIC/ICC state, compensates virtual timer drift via `mach_absolute_time()`, writes the binary `WakePacket` (64-byte CSPRNG seed, UTC time, terminal size, command, environment) into the guest mailbox page (falling back to PL011-1 RX FIFO for payloads `> 4032` bytes), rings the 1-byte `ttyAMA1` doorbell (`'M'`), and enters `hv_vcpu_run`.
4. **Clean exit:** Guest `/init` wakes on `ttyAMA1`, reseeds the kernel CSPRNG via pre-opened `/dev/urandom` (`RNDADDENTROPY`), sets `CLOCK_REALTIME`, runs `/bin/sh` on `ttyAMA0`, drains output, writes CRC-protected `ExitPacket` to the mailbox (`'E'` doorbell muting `ttyAMA0`), and powers off cleanly via PSCI `SYSTEM_OFF`.

## Architecture

- **Hypervisor:** Apple `Hypervisor.framework` (`hv_vm_create`, `hv_vm_map`, `hv_vcpu_run`)
- **Interrupt Controller:** Apple native virtual GICv3 (`hv_gic_create`, `hv_gic_state_create`, `hv_gic_get_icc_reg`)
- **Guest Console & Control:** Dual PL011 UART MMIO devices (`ttyAMA0` I/O + `ttyAMA1` control channel in M1), with the `WakePacket`/`ExitPacket` contract designed to move cleanly onto VirtIO `vsock` in Milestone 002
- **Guest Kernel:** Upstream ARM64 Linux (`Image`) decoupled from persistent userspace
- **Host Isolation:** One VM per `cowsh` process, ad-hoc signed with `com.apple.security.hypervisor`

See [DESIGN.md](DESIGN.md) for the technical architecture, IPA memory map, and snapshot schema, and [docs/pool-protocol.md](docs/pool-protocol.md) for the Unix socket pool wire protocol (`CWPL` v3).

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw
- [x] Bare-metal `Hypervisor.framework` vCPU harness + `com.apple.security.hypervisor` signing
- [x] Fixed guest IPA memory map and minimal Flattened Device Tree (FDT) builder
- [x] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [x] Transactional, compatibility-checked snapshot serialization (`COWSHST4`, SHA-256 + CRC32)
- [x] `cowsh` CoW thaw via `MAP_PRIVATE` `mmap` + wall-clock `n=100` cold vs thaw benchmarks

### Milestone 002: Real Unix Ergonomics
- [x] Kernel CSPRNG reseeding (`RNDADDENTROPY`) on every thaw
- [ ] VirtIO `vsock` transport keeping `WakePacket`/`ExitPacket` independent of UART for `SIGWINCH`, signal forwarding, and separate `stdout`/`stderr`
- [ ] APFS `clonefile(2)` Copy-on-Write `ext4` rootfs disks (`virtio-blk`) for persistent, branchable machine environments

### Milestone 003: Live Machine Branching
- [ ] Warm runtime snapshots (`cowsh freeze python-ml` after user/runtime initialization)
- [ ] Filesystem diff inspection (`cowsh diff`) and commit/discard workflows
- [ ] Library/SDK split separating `cowsh-vmm` engine execution APIs from CLI UX
- [x] Optional `cowsh pool` pre-spawned worker pool (`SCM_RIGHTS` standby VMs with automatic fallback and `freeze --force` reload)

## Testing & CI Boundaries

- **Unit CI (`unit-and-lint`):** Runs `rustfmt`, `clippy`, guest `/init` cross-build, and workspace library + binary unit tests (`--lib --bins`) on `macos-15`.
- **Mandatory Apple Silicon E2E (`make test-e2e`):** Requires `Hypervisor.framework` access (`kern.hv_support=1`) and guest artifacts (`COWSH_REQUIRE_E2E=1` fails fast if missing). Covers both direct snapshot lifecycle (`m1_thaw_e2e`) and pooled worker lifecycle (`pool_e2e`: `SCM_RIGHTS` I/O, `pool exec --no-fallback` and `--batch`, concurrent `pool start`, stalled-client isolation, idle and dispatched worker crashes, client-disconnect cancellation, burst concurrency overflow, `freeze --force` live reload, active `pool stop` cancellation/reaping, coordinator `SIGKILL` cancellation and stale-socket recovery, and no-fallback-after-dispatch semantics). *(Note: virtualized GitHub hosted runners report `kern.hv_support=0` when nested hypervisor access is unavailable, so CI separates `unit-and-lint` from hardware E2E transparently.)*

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
