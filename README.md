<div align="center">

# cowsh

**Snapshot-restored Copy-on-Write Linux microVM execution engine for Apple Silicon.**

Boot Linux once, save its machine state, and run each command in a fresh VM restored from that snapshot over `Hypervisor.framework` with `virtio-vsock` I/O, optional APFS `clonefile(2)` writable `ext4` disks, host directory volumes, OCI image imports, native MCP server mode, and opt-in `virtio-net` NAT. On Apple M4 (`cowsh v0.3.0`, Linux `6.12.11`), the latest serial baseline measured **12.8 ms daemonless CoW thaw**, **6.7 ms pooled CLI**, and **2.3 ms pooled direct socket** (vs **74.0 ms** cold boot).

[![Platform](https://img.shields.io/badge/platform-macOS%2015%2B%20Apple%20Silicon-000000?style=flat-square)](https://developer.apple.com/documentation/hypervisor)
[![Architecture](https://img.shields.io/badge/arch-ARM64%20%2F%20AArch64-2563eb?style=flat-square)](#architecture)
[![Latest release](https://img.shields.io/badge/latest%20release-v0.2.0-0ea5e9?style=flat-square)](https://github.com/suhaibbinyounis/cowsh/releases/tag/v0.2.0)
[![Wiki](https://img.shields.io/badge/docs-cowsh.suhaib.in-1793d1?style=flat-square)](https://cowsh.suhaib.in/)
[![License](https://img.shields.io/badge/license-Apache--2.0-16a34a?style=flat-square)](LICENSE)

**Full Documentation Wiki:** [cowsh.suhaib.in](https://cowsh.suhaib.in/) (Markdown sources in [`wiki/content/`](wiki/content/index.md), kept synchronized automatically via [`AGENTS.md`](AGENTS.md) and [`.agents/skills/cowsh-wiki-maintainer/SKILL.md`](.agents/skills/cowsh-wiki-maintainer/SKILL.md))

Created by [Suhaib Bin Younis](https://suhaibbinyounis.com/) · [Personal notes](https://suhaib.in/) · [GitHub](https://github.com/suhaibbinyounis)

</div>

---

## Release status

**Release `0.4.1`** builds on `0.4.0` with default snapshot selection, complete uninstall and snapshot-removal cleanup, and faster distro/ext4 workflows:

- **Default snapshot selection (`cowsh distro use <name>`, `cowsh snapshot default [name|--reset]`)** stored in `$COWSH_HOME/default-snapshot` so `cowsh`, `cowsh -c`, and `cowsh pool` target your preferred distro without repeating `-d`.
- **First-class Linux distros (`cowsh distro list|create|use|rm`, `-d`/`--distro`, `--persist`)** with curated `linux/arm64` presets (`alpine`, `ubuntu`, `debian`, `fedora`, `rocky`, `opensuse`), lean non-interactive `apt` defaults, `C.UTF-8` locale normalization, faster 256 KiB chunked `ext4` packing, and clean-exit auto-commit.
- **Complete cleanup on `cowsh --uninstall` and `cowsh distro rm`/`snapshot rm`** covering read-only trees, `$TMPDIR` runtime staging files, `.cowsh.update.*` binary leftovers, and per-snapshot pool/staging artifacts.
- **Zero-dependency OCI Registry v2 import (`cowsh freeze <name> --image <ref>`)**, **host directory sharing (`-v HOST:GUEST[:ro]`)**, **`cowsh disk import`/`resize`**, and **native MCP stdio server (`cowsh mcp`)**.
- **Multi-vCPU SMP (`--cpus 1..=8`), warm runtime branching, `virtio-net` NAT (512 TCP / 256 UDP), `CWPL` v4 pools, `cowsh-sdk`, and self-management** (`cowsh update`, `cowsh uninstall`, `Formula/cowsh.rb`).

See [docs/release-0.4.1.md](docs/release-0.4.1.md) and [docs/release-0.4.0.md](docs/release-0.4.0.md) for release gates. When upgrading snapshots across formats (`COWSHST1`–`COWSHST6` -> `COWSHST7`), plain diskless `default` snapshots auto-refresh automatically; run `cowsh freeze <name> --force` for custom snapshots.

## Quick start

### Requirements

- Apple Silicon Mac (`M1` or newer)
- macOS 15.0 (Sequoia) or later

### Install via Homebrew or install script

Tap the repository formula (supports both tagged releases and `--HEAD` builds from `main`) or run the one-line installer:

```bash
# Homebrew (installs entitlements & applies codesign automatically)
brew tap suhaibbinyounis/cowsh https://github.com/suhaibbinyounis/cowsh
brew install cowsh
# Or build HEAD from main:
# brew install --HEAD suhaibbinyounis/cowsh/cowsh

# Or zero-dependency curl installer (downloads v0.2.0 latest release into /usr/local/bin)
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
```

By default this installs the latest published GitHub Release (`v0.2.0`) into `/usr/local/bin`. Install without `sudo` or pin a release using environment variables:

```bash
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | \
  COWSH_VERSION=v0.2.0 COWSH_INSTALL_DIR="$HOME/.local/bin" sh
```

Run a command or open a Linux shell:

```bash
cowsh doctor
cowsh -c "uname -a"
cowsh
```

On first use, `cowsh` downloads and verifies its pinned base kernel and initramfs, then freezes the default snapshot. Later invocations thaw from that snapshot.

### Updating cowsh

On builds from `main` (and releases after `v0.2.0`), `cowsh` can update itself in place—stopping running pools, downloading and SHA-256-verifying the signed release tarball, re-signing with the Hypervisor entitlement, swapping the binary atomically, and checking `cowsh doctor`:

```bash
cowsh --update            # or: cowsh update
cowsh --update --refresh  # also clears cached base kernel/initramfs and rebuilds `default`
```

If you are currently on `v0.2.0` or earlier (before self-update was added) or want to update manually:

1. **Stop any running worker pools** so old coordinator/worker processes do not linger:

   ```bash
   cowsh pool stop
   ```

2. **Update the binary** by re-running the installer (matching `COWSH_INSTALL_DIR` if you installed outside `/usr/local/bin`):

   ```bash
   curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
   ```

   If you built from source, pull and rebuild/install instead:

   ```bash
   git pull
   make build
   sudo install -m 755 target/release/cowsh /usr/local/bin/cowsh
   ./scripts/sign.sh /usr/local/bin/cowsh
   ```

3. **Verify and refresh snapshots & base images:**

   ```bash
   cowsh doctor
   ```

   * **Upgrading snapshots:** Whenever a release changes snapshot format (`COWSHST*`) or VMM version, regenerate existing snapshots. On `v0.2.0` release binaries upgrading from `v0.1.x` (or for any custom/named snapshot), run:

     ```bash
     cowsh freeze default --force
     # Repeat for custom snapshots (re-passing --disk / -m as needed):
     # cowsh freeze <name> --force
     ```

     *(Builds on `main` after `v0.2.0` automatically refresh plain, diskless `default` snapshots on the next `cowsh` run or during `cowsh --update`.)*

   * **Refreshing the cached kernel/initramfs bundle:** To re-download the pinned Linux `Image` + `initramfs.cpio.gz` into `~/.cowsh/kernels/linux-arm64/`:

     ```bash
     rm -rf ~/.cowsh/kernels/linux-arm64
     cowsh freeze default --force
     ```

### Uninstalling cowsh

On builds from `main` (and releases after `v0.2.0`), stop pools, remove the `cowsh` binary, and delete `$COWSH_HOME` (`~/.cowsh`) in one command:

```bash
cowsh --uninstall               # interactive confirmation
cowsh --uninstall --yes         # skip prompt
cowsh --uninstall --keep-data   # delete binary only; keep ~/.cowsh
cowsh --uninstall --data-only   # delete ~/.cowsh only; keep binary
```

To uninstall manually (or on `v0.2.0` and earlier binaries):

1. **Stop any running worker pools** and (optionally) delete individual snapshots first:

   ```bash
   cowsh pool stop
   # Optional: remove individual snapshots instead of everything
   # cowsh snapshot list && cowsh snapshot rm <name>
   ```

2. **Delete the binary** from your install path (default `/usr/local/bin/cowsh`, or `~/.local/bin/cowsh` if you set `COWSH_INSTALL_DIR`):

   ```bash
   # Check which binary path(s) are installed:
   which -a cowsh

   # Default system install:
   sudo rm -f /usr/local/bin/cowsh
   # Or user-local install:
   rm -f ~/.local/bin/cowsh
   ```

3. **Delete cached snapshots, kernels, pool runtime files, and preserved `--keep-disk` clones** under `$COWSH_HOME` (default `~/.cowsh`):

   ```bash
   rm -rf "${COWSH_HOME:-$HOME/.cowsh}"
   ```

   `cowsh` installs no background launch agents, kernel extensions, or files outside the binary and `$COWSH_HOME`.

### Build from source (including Milestone 002/003 VirtIO features)

Use Xcode Command Line Tools; install the `aarch64-unknown-linux-musl` Rust target to rebuild guest `/init`:

```bash
git clone https://github.com/suhaibbinyounis/cowsh.git
cd cowsh
# `cowsh` auto-downloads the pinned Linux 6.12.11 bundle on first run, or build locally via:
# ./guest/kernel/build-kernel.sh 6.12.11 && make image
make build
```

## What cowsh does

`cowsh` runs native ARM64 Linux commands in independent hardware-virtualized VMs restored from saved machine memory and optional CoW disk images. It uses Apple's low-level `Hypervisor.framework`, maps snapshot RAM with `mmap(..., MAP_PRIVATE)`, and clones attached `base.ext4` images per run via APFS `fclonefileat(2)`, so untouched RAM pages and disk blocks remain shared while writes stay isolated to each run.

**Default mode is daemonless:** each invocation starts its VM process and exits after the command; non-`--keep-disk` APFS disk clones are unlinked immediately on open so zero temp files linger even on crash. **Optional pool mode keeps a coordinator and standby workers running until `cowsh pool stop`**, trading modest idle memory (~3 MiB physical per idle worker) for lower dispatch latency. Both modes guarantee a fresh single-use VM per command.

### Why cowsh?

Running Linux workloads on macOS usually means choosing between persistent reuse and per-run isolation:

- **Always-on VMs** such as Docker Desktop, OrbStack, Lima, and Colima make commands quick after startup, but retain a background VM and share one long-lived Linux kernel across workloads.
- **Cold-boot microVMs** such as Apple `container`, `vfkit`, and `libkrun` give each invocation a new kernel, but repeat the boot sequence.
- **cowsh** restores each command from a prepared Linux snapshot (plus optional APFS `clonefile(2)` writable rootfs/data disk). In default mode, the host process exits after the run; pool mode adds a persistent coordinator and standby workers.

`cowsh` is a focused Linux machine-state restoration engine with a Unix shell interface. It is not a full Docker or container platform replacement.

#### Execution model and product capabilities

| Tool | Primary abstraction | What it excels at | Storage, streams, networking | Host layer |
| :--- | :--- | :--- | :--- | :--- |
| **Docker Desktop** | Container platform in VM | Docker, Compose, BuildKit ecosystem | OCI images, volumes, port forwarding | `Virtualization.framework` |
| **OrbStack** | Lightweight Linux VM + containers | macOS integration and daemon-backed UX | Docker, Linux machines, host file integration | Custom `Virtualization.framework` VM |
| **Lima / Colima** | General Linux VMs + containerd/Docker | Flexible VM customization | Persistent disks, virtiofs/9p, SSH, networking | QEMU / `Virtualization.framework` |
| **Apple `container` / `vfkit`** | Per-container / embedded microVMs | Native Apple platform integration | OCI / disk images via host frameworks | `Virtualization.framework` |
| **`libkrun`** | Embeddable microVM library | Embedding Linux VMs in tools | VirtIO block, filesystem, networking | `Hypervisor.framework` |
| **`cowsh` (`0.4.1`)** | CoW snapshot thaw + warm branching + distros | Fresh disposable VM per command (`1..=8` vCPUs) | `virtio-vsock` streams + APFS CoW `ext4` disks + `-v` volumes + OCI/distros + opt-in `virtio-net` NAT | Raw `Hypervisor.framework` |

#### VM lifecycle and memory sharing

| Aspect | Always-on VMs | Cold-boot microVMs | **cowsh** |
| :--- | :--- | :--- | :--- |
| Startup path | `exec` into an already-booted VM | Full Linux boot per invocation | Restore `base.mem`, `base.state`, optional APFS `clonefile` disk |
| Per-run VM isolation | Shared guest kernel across containers | Fresh VM and kernel per run | Independent VM restored from the snapshot |
| Background processes | VM remains running | None after invocation | None by default; pool coordinator and standby workers remain until stopped |
| RAM & disk reuse | Shared inside one VM kernel | Reset at each exit | Unchanged snapshot RAM (`MAP_PRIVATE`) and ext4 blocks (`clonefile(2)`) stay shared |
| Dirty state cleanup | Persists inside shared VM | Fresh boot state | Private RAM and disk writes vanish on exit unless `--keep-disk` is requested |
| Signing | Varies | Apple entitlements where used | Ad-hoc `com.apple.security.hypervisor` entitlement |

## Capabilities and limits

`cowsh` (`0.4.1`) includes:

- Transactional `COWSHST7` snapshots (`format_version = 7`, `device_layout_version = 4`) supporting `1..=8` ARM64 vCPUs via PSCI SMP (`CPU_ON`, `CPU_OFF`, `AFFINITY_INFO`), SHA-256 integrity checks (`base.mem`, `base.state`, optional `base.ext4`), CRC32 state framing, GICv3 redistributor/ICC validation, `O_NOFOLLOW` symlink rejection, and `cowsh snapshot verify`.
- Warm runtime freezing & branching (`cowsh freeze --from-running` and `--from-snapshot BASE`), keeping setup files, packages, and resident processes ready in RAM across interactive or `-c` scripted provisioning.
- VirtIO-MMIO v2 `virtio-vsock` transport (`port 1024`) with binary-clean `stdin`, separated `stdout`/`stderr`, exact guest exit codes, timeouts, signal forwarding (`SIGINT`, `SIGTERM`, `SIGHUP`, `SIGQUIT`), and `SIGWINCH` PTY window resize (falling back transparently on M1 kernels).
- VirtIO-MMIO v2 `virtio-blk` with a built-in pure-Rust sparse `ext4` formatter, directory importer, and resizer (`cowsh disk create`, `cowsh disk import`, `cowsh disk resize`, `cowsh freeze --disk` / `--disk-size` / `--image`), per-run APFS `fclonefileat(2)` CoW cloning, `--keep-disk` clone preservation, host directory sharing (`-v HOST:GUEST[:ro]`), automatic `/mnt` data vs `chroot` rootfs detection, and pure-Rust `cowsh diff` / `cowsh snapshot commit` / `cowsh disk discard` workflows.
- First-class Linux distro snapshots (`cowsh distro list|create|rm`, `-d`/`--distro`, `--persist`) with curated `linux/arm64` presets (`alpine`, `ubuntu`, `debian`, `fedora`, `rocky`, `opensuse`), zero-dependency OCI Registry v2 pulling (`cowsh freeze <name> --image ...`), `/dev/shm` + loopback + `apt` sandbox ergonomics, interactive `bash`/`ash` preference, and clean-exit auto-commit via `--persist`.
- Native MCP stdio server (`cowsh mcp`, JSON-RPC 2.0) exposing `cowsh_exec`, `cowsh_list_snapshots`, and `cowsh_pool_status` for AI agents and IDE clients.
- Opt-in VirtIO-MMIO v2 `virtio-net` (`--net`, `-p HOST:GUEST`) backed by a pure-Rust user-space NAT (`10.0.2.15/24`, gw `10.0.2.2`, DNS `10.0.2.3`, up to 512 TCP connections and 256 UDP flows, optional `COWSH_TRACE_NET=1` diagnostics) with default offline isolation and zero elevated entitlements.
- Optional pre-warmed worker pool (`CWPL` v4) with `SCM_RIGHTS` descriptor passing (`stdin`/`stdout`/`stderr`/cancel/signal/resize), nonblocking coordinator handshakes, worker replacement, cancellation/crash recovery, batch execution, and daemonless fallback.
- Embeddable `cowsh-sdk` Rust library (`Cowsh`, `Store`, `pool`, `oci`) plus fresh `getentropy(2)` -> `RNDADDENTROPY` CSPRNG reseeding and `CLOCK_REALTIME` synchronization on every thaw.

**Security scope:** treat `cowsh` as a disposable local isolated execution environment, not a hardened sandbox for hostile, untrusted, multi-tenant workloads.

## Usage

```bash
# Multi-vCPU SMP & warm runtime branching (Milestone 003)
cowsh freeze smp4 --cpus 4 --disk-size 128
cowsh -s smp4 -c "nproc && grep -c '^processor' /proc/cpuinfo"
cowsh freeze app-warm --from-running -c "echo ready > /tmp/state"
cowsh freeze app-branch --from-snapshot app-warm -c "sleep 30 &"

# Opt-in networking (`virtio-net` NAT) & host localhost port forwarding
cowsh --net -c "ip -4 addr show dev eth0"
cowsh -s app-warm -p 8080:80 -c "busybox httpd -f -p 80"

# First-class Linux distros, persistent package installs, host volumes & MCP
cowsh distro list                                   # List built-in ARM64 distro presets
cowsh distro create alpine                          # Pull alpine:3.21 into sparse ext4 & freeze
cowsh distro create ubuntu                          # Pull ubuntu:24.04 (512 MiB RAM, 4 GiB sparse ext4)
cowsh -d ubuntu --net --persist -c "apt-get update && apt-get install -y curl"
cowsh -d ubuntu                                     # Instant interactive bash shell with curl baked in
cowsh -v ./project:/workspace -c "ls /workspace && echo done > /workspace/out.txt"
cowsh -v ./project:/app:ro -c "cat /app/out.txt"    # Read-only mount; host stays untouched
cowsh freeze custom --image ghcr.io/org/img:tag     # Pull any linux/arm64 OCI image into sparse ext4
cowsh mcp                                           # Start JSON-RPC 2.0 MCP stdio server for AI agents

# Writable CoW ext4 disks, import/resize, diff inspection & atomic commit
cowsh disk create work.ext4 --size 64
cowsh disk import ./src work.ext4 --size 64         # Pack a host directory directly into sparse ext4
cowsh disk resize work.ext4 --size 256              # Resize an ext4 image cleanly on macOS
cowsh --cold --disk work.ext4 -c "echo persisted > /workspace/hello && sync"
cowsh freeze blkdev --disk-size 64                  # Inline empty ext4 mounted at /mnt (and /workspace)
cowsh freeze myrootfs --disk rootfs.ext4            # Rootfs with /bin/sh + /etc or /usr auto-chroots to /
cowsh -s blkdev --keep-disk -c "echo out > /mnt/f"  # Preserves writable clone in ~/.cowsh/tmp/ and prints path
cowsh diff blkdev ~/.cowsh/tmp/run-*.ext4 --patch   # Diff ext4 changes on macOS without mounting
cowsh snapshot commit blkdev ~/.cowsh/tmp/run-*.ext4 # Commit changes into blkdev cleanly
cowsh disk discard ~/.cowsh/tmp/run-*.ext4           # Or discard preserved clone

# Optional pre-warmed worker pool
cowsh pool start                                    # Start 4 standby workers for `default`
cowsh pool start blkdev --size 4                    # Also supports snapshots with attached base.ext4
cowsh pool status --json                            # Inspect ready, busy, warming workers & memory
cowsh -c "uname -a"                                 # Uses pool when available; otherwise thaws directly
cowsh pool exec --no-fallback -c "id"               # Require a pool worker
printf 'uname -r\necho isolated\n' | cowsh pool exec --batch
cowsh pool stop                                     # Stop coordinator and standby workers

# Snapshots and diagnostics
cowsh freeze
cowsh freeze default --force
cowsh snapshot list
cowsh snapshot verify default
cowsh --cold --cpus 2 -c "uname -r"
cowsh --trace-startup -c "true"
```

### Environment variables

- `COWSH_HOME`: Runtime and snapshot storage directory (default `~/.cowsh`).
- `COWSH_KERNEL` / `COWSH_INITRD`: Override kernel and initramfs paths during `freeze` or `--cold`.
- `COWSH_BASE_URL` / `COWSH_BASE_SHA256`: Override first-run base bundle tarball URL and expected SHA-256 digest.
- `COWSH_POOL_SIZE`: Default worker count for pool start and `bench --pool` (default `4`).
- `COWSH_NO_POOL=1`: Force daemonless thaw when a pool is running.
- `COWSH_BENCH_ITERS`: Default iteration count for `cowsh bench` (default `100`).
- `COWSH_TRACE_STARTUP=1`: Emit startup phase and `getrusage` details to stderr.
- `COWSH_DEBUG=1`: Print guest boot console logs during `freeze` and `--cold`.

## Benchmarks

<!-- BENCHMARKS:START -->
> **Latest Benchmark Callout** (`cowsh v0.3.0`, `Apple M4`, macOS `27.2.1`, `2026-12-14`):
> - **Pooled direct socket (`cowsh pool` worker):** **2.3 ms** median / **2.9 ms** p95 / **5.8 ms** p99 (**31.5x** faster than cold boot, `n=100`, `96/100` pool hits)
> - **Pooled CLI (`cowsh -s default -c true` with active pool):** **6.7 ms** median / **7.0 ms** p95 / **7.1 ms** p99 (**11.0x** faster than cold boot, `n=100`)
> - **Daemonless CoW thaw (`COWSH_NO_POOL=1 cowsh -s default -c true`):** **12.8 ms** median / **14.6 ms** p95 / **14.8 ms** p99 (**5.8x** faster than cold boot, `n=100`)
> - **Cold boot (`cowsh --cold -c true`):** **74.0 ms** median / **77.6 ms** p95 / **80.7 ms** p99 (`n=100`)
> - **Initial snapshot freeze (`cowsh freeze`):** **216 ms** one-time setup (sparse `base.mem`: `29M` on disk for 128 MiB guest RAM; excludes initial one-time bundle download)
> - Raw samples: [`latest-interleaved.csv`](benchmarks/latest-interleaved.csv) (cold, thaw, pool CLI, direct pool); run metadata: [`latest-interleaved.metadata.json`](benchmarks/latest-interleaved.metadata.json)
<!-- BENCHMARKS:END -->

The cold and thaw figures measure full CLI wall-clock time for identical `-c true` commands after the base images are present. Each cold/thaw pair runs adjacent samples and alternates which mode runs first; pool CLI and direct socket samples follow with an active pool. The CSV records phase, iteration, order, mode, duration in milliseconds, and whether a pool worker handled each pooled sample. Its JSON sidecar records the host model, OS version and build, host and guest kernel versions, guest RAM, pool size, and sample counts. p95/p99 and pool-path p50/p95 use nearest rank: after sorting, p is the sample at 1-based index `ceil(p × n / 100)`. The serial benchmark's even-sized median averages the two middle samples.

For a separate concurrent-load experiment, run `cowsh bench --pool-matrix -n 60`. It reports worker memory footprint, pool hits and fallbacks, per-path latency, readiness and replenishment, and worker failures.

The [M4 resource baseline](benchmarks/resource-baseline-2026-12-13.md) includes repeated pool startup/shutdown, memory by pool size, concurrency throughput, replenishment latency, raw samples, and the reproduction command. It is a dated measurement, not a performance guarantee. Release gates are tracked in [docs/release-0.1.2.md](docs/release-0.1.2.md) and [docs/release-0.2.0.md](docs/release-0.2.0.md).

Record a new full benchmark sample file with:

```bash
cowsh bench --pool --raw-csv benchmarks/run.csv -n 100
```

`make bench-update` refreshes the README benchmark callout and saves cold, thaw, and pool samples plus run metadata to `benchmarks/latest-interleaved.csv` and `benchmarks/latest-interleaved.metadata.json`.

## Architecture

At a high level, `cowsh freeze` boots ARM64 Linux to a clean pause point and saves RAM, vCPU state, timer state, GICv3 state, optional VirtIO device state, and optional `base.ext4`. A later command maps saved RAM privately (`MAP_PRIVATE`), APFS-clones `base.ext4` if attached (`fclonefileat`), restores machine state, injects fresh entropy and time, streams `stdin`/`stdout`/`stderr`, signals, and terminal resizes over `virtio-vsock`, runs the command, then exits. Untouched memory pages and unmodified disk blocks remain shared; dirty writes disappear with the VM process unless `--keep-disk` preserves the clone.

The optional pool keeps a coordinator and pre-warmed worker processes alive between commands. Each worker prepares one VM ahead of time (including its unlinked per-worker disk clone if `base.ext4` exists), handles one command, exits, and is replaced.

See the [cowsh Wiki](https://cowsh.suhaib.in/) (`wiki/`) for complete multi-page guides across all subsystems, [DESIGN.md](DESIGN.md) for the detailed execution sequence, IPA memory map, register state, timer restoration, entropy injection, and snapshot schema, [docs/resource-lifecycle.md](docs/resource-lifecycle.md) for the ownership audit and fresh-dispatch invariant, and [docs/pool-protocol.md](docs/pool-protocol.md) for the pool socket protocol (`CWPL` v4).

## Roadmap

### Milestone 001: Boot Once, Freeze, and CoW-Thaw

- [x] Bare-metal `Hypervisor.framework` vCPU harness and ad-hoc signing
- [x] Guest IPA memory map and Flattened Device Tree builder
- [x] PL011 UART MMIO device and interactive BusyBox ARM64 Linux boot
- [x] Transactional, compatibility-checked snapshot serialization (SHA-256 + CRC32)
- [x] `MAP_PRIVATE` CoW thaw and cold/thaw benchmarks

### Milestone 002: Real Unix Ergonomics

- [x] Kernel CSPRNG reseeding (`RNDADDENTROPY`) on every thaw
- [x] VirtIO `vsock` transport, signal forwarding, `SIGWINCH`, and separate `stdout`/`stderr`
- [x] APFS `clonefile(2)` CoW root/data disks (`virtio-blk`) and pure-Rust sparse `ext4` formatter
- [x] Publish M2 `cowsh-base-arm64` GitHub Release artifact (`base-0.2.0`) and tag `v0.2.0`

### Milestone 003: Live Machine Branching, SMP, NAT Networking & SDK

- [x] Warm runtime snapshots such as `cowsh freeze --from-running` and `--from-snapshot`
- [x] Pure-Rust `ext4` diff inspection (`cowsh diff`) and `snapshot commit` / `disk discard` workflows
- [x] Embeddable `cowsh-sdk` Rust library split from `cowsh-cli`
- [x] Multi-vCPU SMP guest support (`--cpus 1..=8`, PSCI `CPU_ON`/`CPU_OFF`, `COWSHST7`)
- [x] Opt-in `virtio-net` user-space NAT (`--net`, `-p/--publish HOST:GUEST`)
- [x] Optional pre-spawned worker pool (`CWPL` v4) with `SCM_RIGHTS`, automatic fallback, and `freeze --force` reload
- [x] Homebrew formula (`Formula/cowsh.rb`) and self-management (`cowsh update` / `cowsh uninstall`)

## Testing and CI boundaries

A green GitHub Actions run (**CI passed**) and a live VM hardware run (**Hypervisor E2E executed**) establish different guarantees and should not be conflated:

| Verification level | Where it runs | What a pass establishes | What it does **not** establish |
| :--- | :--- | :--- | :--- |
| **Hosted CI (`ci.yml`)** | GitHub `macos-15` + `ubuntu-24.04-arm` | `cargo fmt`, Clippy (host + guest `aarch64-unknown-linux-musl`), workspace unit tests, branch Linux `6.12.11` kernel + `cowsh-init` initramfs build (`cowsh-guest-base`), and artifact SHA-256 verification | Live `Hypervisor.framework` vCPU/GIC/VirtIO execution when the hosted runner reports `kern.hv_support=0` (the `guest-e2e` job explicitly logs this and exits `0` without running HV guests) |
| **Live Hypervisor E2E (`COWSH_REQUIRE_M2=1 make test-e2e`)** | Apple Silicon Mac or HV-enabled runner (`kern.hv_support=1`) | Live VM boot, `cowsh freeze`, `m1_vcpu_smoke`, `m1_thaw_e2e`, `m2_vsock_e2e`, `m2_blk_e2e`, `sdk_e2e`, `self_manage_e2e`, `m3_diff_commit_e2e`, `m3_warm_freeze_e2e`, `m3_smp_e2e`, `m3_net_e2e`, and `pool_e2e` | Hostile multi-tenant sandboxing |
| **Release pool smoke (`COWSH_REQUIRE_M2=1 make test-release-pool`)** | Apple Silicon Mac (`kern.hv_support=1`) | Signed `--release` binary (`target/release/cowsh`) passes `pool_e2e` normal & `virtio-blk` paths without debug fault-injection hooks | Debug-only fault-injection retry paths (tested separately in `make test-e2e`) |

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
