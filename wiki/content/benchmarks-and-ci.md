---
title: Benchmarks, Tracing & CI Boundaries
subtitle: Apple M4 v0.3.0 latency numbers, --trace-startup stage profiler, pool lifecycle economics, and hosted CI vs. hardware HV boundaries
applies_to: cowsh v0.3.0 · Linux 6.12.11
platform: Apple M4 · macOS 27.2.1 (26B131)
crates: crates/cowsh-cli/src/main.rs · scripts/{bench.sh, pool-lifecycle-bench.py}
protocol: cowsh bench · --trace-startup
keywords: [benchmarks, latency, trace-startup, M4, CI, kern.hv_support, rusage, pool-matrix, p95, p99]
related:
  - index | Main Page
  - worker-pool | Pre-Warmed Worker Pool
  - contributing | Development & Documentation Sync
---

Published `cowsh` benchmarks separate **full CLI process wall-clock latency** from **direct `PoolClient` socket dispatch**, **daemonless CoW thaw**, and **cold boot**. Raw CSV datasets and JSON metadata live in [`benchmarks/`](https://github.com/suhaibbinyounis/cowsh/tree/main/benchmarks).

## Apple M4 serial latency (`cowsh v0.3.0`)

Measured **2026-12-14** on **Apple M4**, **macOS 27.2.1** (`26B131`), guest **Linux `6.12.11`** (`base-0.3.0`), **128 MiB** guest RAM, pool size **4**, executing `-c true` (`n=100` samples per mode in `benchmarks/latest-interleaved.csv`):

{{diagram:benchmarks}}

| Mode | Median (p50) | p95 | p99 | Speedup vs. cold |
| :--- | ---: | ---: | ---: | ---: |
| **Pooled direct socket (`PoolClient`)** | **2.3 ms** | **2.9 ms** | **5.8 ms** | **31.5x** (`96/100` pool hits) |
| **Pooled CLI (`cowsh -c true`)** | **6.7 ms** | **7.0 ms** | **7.1 ms** | **11.0x** |
| **Daemonless CoW thaw (`COWSH_NO_POOL=1`)** | **12.8 ms** | **14.6 ms** | **14.8 ms** | **5.8x** |
| **Cold boot (`--cold`)** | **74.0 ms** | **77.6 ms** | **80.7 ms** | `1.0x` |
| **Initial freeze (`cowsh freeze`)** | **216 ms** | — | — | One-time (`29M` sparse `base.mem`) |

Cold and thaw runs interleave pairwise (`n=100`, alternating which runs first). Percentiles (`p95`, `p99`) use nearest rank; even-sized medians average the two middle samples.

### Pool lifecycle & warm trace (`v0.3.0`, commit `a0da3c5`, 2026-12-14)

Measured on the same Apple M4 (`benchmarks/pool-lifecycle.csv`, `runs=5` per pool size, and `cowsh --trace-startup -c "true"`):

* **Pool shutdown (`cowsh pool stop`, `kqueue` `EVFILT_PROC`/`NOTE_EXIT`):** Median complete shutdown **8.43–9.66 ms** across pool sizes `1`, `2`, `4`, and `8` (`9.66 ms` at size 1, `8.43 ms` at size 2, `9.02 ms` at size 4, `9.21 ms` at size 8), down from **16.09–16.54 ms** in the `2026-12-13` baseline.
* **Warm pooled trace (`COWSH_TRACE_STARTUP=1 cowsh -c "true"`):** `pool_client_e2e` **2.878 ms** (`client_to_coord_ipc=0.046 ms`, `coord_dispatch=0.018 ms`, `coord_to_worker_ipc=0.024 ms`, `worker_in_proc_span=2.638 ms`, `vcpu_run=2.287 ms`, `exits=10`, `minflt=1189`, `majflt=0`).
* **Serial warm pool (`4 x 1`, `n=60`):** **373.2 ops/s**, `100%` pool hits, `p50=2.6 ms`, `p95=3.0 ms`, `p99=3.1 ms`.

### Run your own benchmarks

```bash
# Build signed release binary, refresh README callout, and save latest CSV + metadata
make bench-update

# Sweep pool sizes 1..8 across concurrencies 1..16
cowsh bench --pool-matrix -n 60
```

## Phase profiling (`--trace-startup`)

Inspect exact stage latency, Hypervisor VM exits, page faults, and IPC hops on any invocation:

```bash
cowsh --trace-startup -c "true"
COWSH_TRACE_STARTUP=1 cowsh pool exec -c "true"
```

* **Restore phases:** `cli_startup`, `gic_params`, `snapshot_open` (`lock+manifest`, `sha256+decode`), `mmap_cow_fd`, `vm_setup`, and `state_restore` (`sys`, `gic`, `icc`, `core`, `timer+uart`). Pre-warmed pool workers show `0.000` for pre-completed setup steps.
* **Execution & teardown:** `vcpu_run` (`to_exit_pkt`, `exits`, `mmio`, `hvc`, `msr`, `wfx`, `vtimer`, `canceled`), `vm_teardown`, and `rusage` (`minflt`, `majflt`, `maxrss`).
* **Pool IPC hops:** End-to-end client, coordinator receive, coordinator dispatch, and worker timestamps from `mach_absolute_time()`.

## Hosted CI vs. live Apple Silicon E2E

> [!WARNING]
> Virtualized GitHub `macos-15` runners do not expose hardware virtualization (`kern.hv_support == 0`). Never treat **Hosted CI passed** as proof that live guest VMs booted on Apple Silicon.

| Suite | Environment | What passing proves |
| :--- | :--- | :--- |
| **Hosted CI (`.github/workflows/ci.yml`)** | GitHub `macos-15` + `ubuntu-24.04-arm` | Formatting, Clippy (`host` + `aarch64-unknown-linux-musl`), workspace unit tests, reproducible Linux `6.12.11` + `cowsh-init` builds (`cowsh-guest-base`), and SHA-256 checksums. |
| **Live HV E2E (`COWSH_REQUIRE_M2=1 make test-e2e`)** | Apple Silicon Mac (`kern.hv_support=1`) | Live VM cold boot, `freeze`, M1 smoke/thaw, `m2_vsock_e2e` streams/signals/`SIGWINCH`, `m2_blk_e2e` APFS cloning + `ChrootRootfs`, `sdk_e2e`, `self_manage_e2e`, `m3_diff_commit_e2e`, `m3_warm_freeze_e2e`, `m3_smp_e2e`, `m3_net_e2e`, and `pool_e2e` crashes/concurrency. |
| **Release pool smoke (`COWSH_REQUIRE_M2=1 make test-release-pool`)** | Apple Silicon Mac (`kern.hv_support=1`) | Signed `--release` binary passes `pool_e2e` normal and block paths. |
