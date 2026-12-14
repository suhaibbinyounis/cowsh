---
title: Benchmarks, Tracing & CI Boundaries
subtitle: Verified Apple M4 v0.2.0 serial numbers, --trace-startup profiling guide, M4 concurrency baseline, and hosted CI vs. hardware HV verification matrix
infobox_title: Reference Numbers (M4, v0.2.0)
applies_to: cowsh v0.2.0 · Linux 6.12.11
platform: Apple M4 · macOS 27.2.1 (26B131)
crates: crates/cowsh-cli/src/main.rs · scripts/{bench.sh, pool-lifecycle-bench.py}
protocol: cowsh bench · --trace-startup
keywords: [benchmarks, latency, trace-startup, M4, CI, kern.hv_support, rusage, pool-matrix, p95, p99, verification]
related:
  - index | Home Portal
  - worker-pool | Pre-Warmed Worker Pool
  - contributing | Development & Docs Sync
---

Every performance metric published for `cowsh` distinguishes **full end-to-end CLI wall-clock timing** from **direct socket dispatch**, **daemonless CoW thaw**, and **cold boot**. Raw CSV samples and JSON environment sidecars are archived in [`benchmarks/`](https://github.com/suhaibbinyounis/cowsh/tree/main/benchmarks).

## Apple M4 serial execution baseline (`v0.2.0`)

Measured **2026-12-14** on **Apple M4**, **macOS 27.2.1** (`26B131`, host kernel `27.2.0`), guest **Linux `6.12.11`**, **128 MiB** guest RAM, pool size **4**, invoking identical `-c true` workloads (`n=100` samples per mode in `benchmarks/latest-interleaved.csv`):

{{diagram:benchmarks}}

| Mode | Command / interface | Median (p50) | p95 | p99 | Speedup vs. cold | Notes |
| :--- | :--- | ---: | ---: | ---: | ---: | :--- |
| **Pooled direct socket** | `PoolClient` (`CWPL` v4) | **1.4 ms** | **3.7 ms** | **3.9 ms** | **39.9x** | `n=100`, **`81/100`** pool hits (`19` fell back to CoW thaw during rapid burst) |
| **Pooled CLI** | `cowsh -s default -c true` | **4.1 ms** | **5.1 ms** | **15.7 ms** | **13.7x** | Includes full macOS CLI launch + `CWPL` v4 socket handshake |
| **Daemonless CoW thaw** | `COWSH_NO_POOL=1 cowsh -s default -c true` | **7.6 ms** | **9.4 ms** | **11.0 ms** | **7.3x** | Zero persistent daemon; full VM creation/restore/run/destroy per process |
| **Cold boot** | `cowsh --cold -c true` | **55.8 ms** | **65.9 ms** | **69.3 ms** | `1.0x` | Full ARM64 Linux decompression, driver probe, and `/init` setup |
| **Initial freeze** | `cowsh freeze` | **148 ms** | — | — | One-time | Sparse `base.mem`: **`28M`** physical disk usage for 128 MiB guest RAM |

> [!NOTE]
> Cold and thaw samples execute in interleaved paired loops (`n=100`, alternating run order) followed by pooled CLI and direct socket runs. p95/p99 and pool per-path percentiles use nearest rank (`ceil(p * n / 100)`), while even-sized combined medians average the two center samples.

## Reproducing benchmarks cleanly

```bash
# Build signed release binary and run 100-sample interleaved suite (+ README update)
make bench-update

# Or capture custom raw CSV without altering README.md
cowsh bench --pool -n 100 --raw-csv benchmarks/custom-run.csv

# Sweep concurrency 1..16 across pool sizes 1..8 (reports RSS/phys footprint, hits, replenishment)
cowsh bench --pool-matrix -n 60
```

## Phase profiling with `--trace-startup`

Diagnose per-stage timing, Hypervisor exits, IPC latency, and macOS page faults (`minflt`/`majflt`, `maxrss`) on any command:

```bash
cowsh --trace-startup -c "true"
# Or via environment variable:
COWSH_TRACE_STARTUP=1 cowsh pool exec -c "true"
```

Diagnostic counters emitted to `stderr` include:
* `cli_startup`: argument parsing, store path resolution, and snapshot lock open setup
* `gic_params`: distributor/redistributor configuration queries
* `snapshot_open`: manifest decode + SHA-256 verification + `COWSHST6` parse & CRC-32 (`lock+manifest`, `sha256+decode`)
* `mmap_cow_fd`: `mmap(..., MAP_PRIVATE)` latency
* `vm_setup`: `hv_vm_create` + `hv_gic_create` + `hv_vm_map` + `hv_vcpu_create`
* `state_restore`: breakdown into `sys`, `gic`, `icc`, `core`, `timer+uart` (Note: pre-warmed pool workers report `0.000` for already-completed `vm_setup`/`gic` stages!)
* `vcpu_run`: time inside `hv_vcpu_run` broken into `to_exit_pkt`, total VM exits (`mmio`, `hvc`, `msr`, `wfx`, `vtimer`, `canceled`)
* `vm_teardown`: destruction of vCPU, GIC, VM, and `munmap`
* `rusage`: `minflt`, `majflt`, `maxrss`
* `pool_client_e2e` / cross-process ticks (`mach_absolute_time()` client send -> coordinator recv -> coordinator dispatch -> worker recv) when dispatched through `CWPL` v4

## M4 pool lifecycle & concurrency economics (Baseline study)

A separate dated lifecycle & concurrency study (`benchmarks/resource-baseline-2026-12-13.md`, Linux `7.3.8-0-virt`, `0.1.2-dev`) measured resource scaling across pool sizes `1..8`:

| Pool size | Full ready median | Start CLI median | Shutdown median | Total worker physical footprint |
| :---: | :---: | :---: | :---: | :---: |
| `1` | `5.17 ms` | `12.91 ms` | `16.09 ms` | `2.94 MiB` |
| `2` | `5.49 ms` | `13.20 ms` | `16.26 ms` | `5.89 MiB` |
| `4` | `7.14 ms` | `14.63 ms` | `16.17 ms` | `11.74 MiB` |
| `8` | `12.01 ms` | `19.24 ms` | `16.54 ms` | `23.93 MiB` |

Under concurrency bursts (`pool_matrix`, `60` cmds / `64` at c=16) on that baseline:
* `size=4, concurrency=1`: `100%` pool hits (`363.7 ops/s` combined median, `3.4 / 3.8 ms` p95/p99).
* `size=8, concurrency=2`: `100%` pool hits (`515.7 ops/s` combined median, `5.5 / 6.3 ms` p95/p99).
* `size=8, concurrency=16`: `582.1 ops/s` combined throughput (`39%` pool hits; remaining dispatches handled safely via daemonless CoW thaw fallback).

## Testing guarantees & hosted CI boundaries

> [!WARNING]
> **Do not conflate "Hosted CI passed" with "Live Hypervisor E2E executed".** Virtualized GitHub `macos-15` runners do not expose `Hypervisor.framework` (`kern.hv_support == 0`).

| Verification level | Where it runs | What a pass guarantees | What it does **not** establish |
| :--- | :--- | :--- | :--- |
| **Hosted CI (`.github/workflows/ci.yml`)** | GitHub `macos-15` + `ubuntu-24.04-arm` | `cargo fmt` (host + guest), Clippy `-D warnings` (host + `aarch64-unknown-linux-musl`), workspace unit tests, reproducible Linux `6.12.11` kernel + initramfs build (`cowsh-m2-base`), and artifact SHA-256 verification | Live `Hypervisor.framework` vCPU/GIC/VirtIO execution when runner reports `kern.hv_support=0` |
| **Live HV E2E (`COWSH_REQUIRE_M2=1 make test-e2e`)** | Apple Silicon Mac (`kern.hv_support=1`) | Live VM cold boot, `freeze`, `m1_vcpu_smoke`, `m1_thaw_e2e`, `m2_vsock_e2e` (separated streams, signals, `SIGWINCH`), `m2_blk_e2e` (APFS `fclonefileat`, `--keep-disk`, `ChrootRootfs`), and `pool_e2e` (crashes, concurrency, FD zero-leak) | Hardened sandboxing against malicious multi-tenant workloads |
| **Release pool smoke (`COWSH_REQUIRE_M2=1 make test-release-pool`)** | Apple Silicon Mac (`kern.hv_support=1`) | Signed optimized release binary (`target/release/cowsh`) passes `pool_e2e` normal + block paths | Debug-only fault-injection retry paths (verified separately in debug `make test-e2e`) |

Also verify legacy M1 backward compatibility before releases with `COWSH_REQUIRE_E2E=1 COWSH_KERNEL=build/Image.m1 cargo test -p cowsh-vmm --test m1_thaw_e2e`.
