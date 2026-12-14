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
| **Pooled direct socket (`PoolClient`)** | **3.9 ms** | **7.3 ms** | **7.5 ms** | **18.9x** (`75/100` pool hits) |
| **Pooled CLI (`cowsh -c true`)** | **7.4 ms** | **8.1 ms** | **8.6 ms** | **10.0x** |
| **Daemonless CoW thaw (`COWSH_NO_POOL=1`)** | **14.6 ms** | **19.3 ms** | **27.7 ms** | **5.1x** |
| **Cold boot (`--cold`)** | **73.5 ms** | **80.9 ms** | **121.8 ms** | `1.0x` |
| **Initial freeze (`cowsh freeze`)** | **230 ms** | — | — | One-time (`29M` sparse `base.mem`) |

Cold and thaw runs interleave pairwise (`n=100`, alternating which runs first). Percentiles (`p95`, `p99`) use nearest rank; even-sized medians average the two middle samples.

### Post-optimization M4 verification (`v0.3.0`, commit `a0da3c5`, 2026-12-14)

Measured on the same Apple M4 after enabling fat LTO + `panic = "abort"`, event-driven `WfiWake` / `io_pending` exit gating, stack-allocated `SegList`, zero-copy `virtio-blk`/`virtio-vsock`, and `posix_spawn` + `kqueue` pool lifecycle:

* **Built-in `cowsh bench --iters 20`:** Cold boot median **72.4 ms** (p95 **76.0 ms**, min **69.5 ms**); daemonless CoW thaw median **13.8 ms** (min **12.0 ms**, p95 **14.9 ms**, **5.2x** speedup vs. cold).
* **Warm-cache `--trace-startup -c "echo hi"`:** `vcpu_run` **2.011 ms**, `total_in_process` **6.186 ms**, `minflt=1300`, `maxrss=14.80 MiB` (down from 2.294–2.733 ms `vcpu_run`, `minflt=1313`, `maxrss=15.03 MiB` before `a0da3c5`).
* **Pool shutdown (`cowsh pool stop`, 3 runs per pool size):** Median **7.46 ms** (size 4), **8.10 ms** (size 8), and **9.87 ms** (size 1) with `kqueue` `EVFILT_PROC`/`NOTE_EXIT`, down from **16.09–16.54 ms** in the `2026-12-13` baseline.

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
