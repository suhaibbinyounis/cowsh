---
title: Worker Pool & Benchmarks
subtitle: Pre-warmed CWPL v4 worker pool architecture, batch execution, verified Apple M4 benchmarks, and startup tracing.
keywords: [worker pool, CWPL v4, SCM_RIGHTS, benchmarks, Apple M4, latency, trace-startup, batch]
related:
  - architecture | Architecture & SDK
  - cli | CLI & Environment
---

## How the Worker Pool Works

`cowsh` works out of the box with zero background daemons (`6.9 ms` daemonless CoW thaw). When you want `4.0 ms` CLI execution or `1.5 ms` embedded SDK dispatch, start the optional pre-warmed worker pool:

```bash
cowsh pool start
cowsh pool status
cowsh pool stop
```

{{diagram:pool}}

### One-Shot Isolation Invariant

Workers are **never reused** across commands. Each standby worker thaws a snapshot onto private `MAP_PRIVATE` memory, parks before executing user code, receives one command + TTY/pipe file descriptors over Unix domain socket `SCM_RIGHTS` (`CWPL v4`), runs to completion, and exits. The coordinator immediately spawns a fresh replacement worker in the background.

If the pool is stopped, busy, or bypassed with `COWSH_NO_POOL=1`, `cowsh` falls back transparently to a direct daemonless CoW thaw.

### Batch Mode

Run a stream of commands sequentially inside one pooled execution context with `--batch`:

```bash
printf "uname -r\nid\npwd\n" | cowsh -s default --batch
```

## Benchmarks

All numbers below were measured on an **Apple M4** (`cowsh 0.10.3`, `macOS 27.3`, ARM64 Linux `6.12.11`, `128 MiB` guest RAM, `-c true`, `n=100` interleaved iterations, recorded in `benchmarks/resource-baseline-2026-12-21.md`).

{{diagram:benchmarks}}

| Mode | Median | p95 | p99 | Speedup vs Cold |
| --- | ---: | ---: | ---: | ---: |
| **Pooled Direct (`PoolClient`)** | **1.5 ms** | 1.8 ms | 1.9 ms | **35.4x** |
| **Pooled CLI (`cowsh -s default -c true`)** | **4.0 ms** | 4.5 ms | 4.7 ms | **13.6x** |
| **Daemonless CoW Thaw (`COWSH_NO_POOL=1`)** | **6.9 ms** | 7.5 ms | 7.6 ms | **7.9x** |
| **Cold Boot (`cowsh --cold -c true`)** | **54.6 ms** | 60.4 ms | 60.7 ms | 1.0x |

Initial default snapshot creation (`cowsh freeze`) completes in **120 ms**. Standby pool workers consume **~3.1 MiB** idle physical RAM each (`13.78 MiB` total for size 4, `26.60 MiB` for size 8), and sustained concurrency peaks at **928.7 ops/s** (`8 × 8`, 0 failures across 2,400 requests).

### Reproduce Locally

```bash
cowsh bench -n 100 --pool
cowsh bench --pool-matrix
```

## Startup Tracing

Inspect exact microsecond timings for memory mapping, `Hypervisor.framework` vCPU restore, GICv3/VirtIO setup, and vsock handshake on any invocation:

```bash
cowsh --trace-startup -c true
```
