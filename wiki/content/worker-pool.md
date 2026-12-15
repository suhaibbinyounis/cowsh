---
title: Worker Pool & Benchmarks
subtitle: Pre-warmed CWPL v4 worker pool architecture, batch execution, verified Apple M4 benchmarks, and startup tracing.
keywords: [worker pool, CWPL v4, SCM_RIGHTS, benchmarks, Apple M4, latency, trace-startup, batch]
related:
  - architecture | Architecture & SDK
  - cli | CLI & Environment
---

## How the Worker Pool Works

`cowsh` works out of the box with zero background daemons (`12.8 ms` daemonless CoW thaw). When you want sub-7 ms CLI execution or `2.3 ms` embedded SDK dispatch, start the optional pre-warmed worker pool:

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

All numbers below were measured on an **Apple M4** (`macOS 27.2.1`, ARM64 Linux `6.12.11`, `128 MiB` guest RAM, `-c true`, `n=100` interleaved iterations, recorded in `benchmarks/latest-interleaved.csv`).

{{diagram:benchmarks}}

| Mode | Median | p95 | p99 | Speedup vs Cold |
| --- | ---: | ---: | ---: | ---: |
| **Pooled Direct (`PoolClient`)** | **2.3 ms** | 2.9 ms | 5.8 ms | **31.5x** |
| **Pooled CLI (`cowsh -s default -c true`)** | **6.7 ms** | 7.0 ms | 7.1 ms | **11.0x** |
| **Daemonless CoW Thaw (`COWSH_NO_POOL=1`)** | **12.8 ms** | 14.6 ms | 14.8 ms | **5.8x** |
| **Cold Boot (`cowsh --cold -c true`)** | **74.0 ms** | 77.6 ms | 80.7 ms | 1.0x |

Initial snapshot creation (`cowsh freeze`) completes in **216 ms** and writes a sparse `base.mem` consuming **29 MiB** on disk for a `128 MiB` guest.

### Reproduce Locally

```bash
./scripts/bench.sh
```

## Startup Tracing

Inspect exact microsecond timings for memory mapping, `Hypervisor.framework` vCPU restore, GICv3/VirtIO setup, and vsock handshake on any invocation:

```bash
cowsh --trace-startup -c true
```
