# M4 Pool Resource Baseline

Collected 2026-12-13 on the working tree based on `677d646`, on Apple M4, macOS 27.2.1 (build 26B131, kernel 27.2.0), with Linux 7.3.8-0-virt and 128 MiB guest RAM. The release binary reports `cowsh 0.1.2-dev`. These are validation measurements, not evidence of a code-driven performance change. The separate serial latency dataset in the README is from source commit `677d646`.

## Startup, memory, and shutdown

Five independent pool start/stop cycles were measured at each pool size. `startup_wall_ms` covers the `pool start` CLI call; `full_ready_ms` is the coordinator's time to all requested workers ready. Shutdown completion is measured until the coordinator and recorded workers exit and the socket/PID files are gone.

| Pool size | Full ready median | Start CLI median | Shutdown complete median | Worker physical footprint median |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 5.17 ms | 12.91 ms | 16.09 ms | 2.94 MiB |
| 2 | 5.49 ms | 13.20 ms | 16.26 ms | 5.89 MiB |
| 4 | 7.14 ms | 14.63 ms | 16.17 ms | 11.74 MiB |
| 8 | 12.01 ms | 19.24 ms | 16.54 ms | 23.93 MiB |

The refreshed size-8 start CLI samples ranged from 17.87 to 21.47 ms. Per-run samples and metadata are in [CSV](pool-lifecycle-2026-12-13.csv) and [JSON metadata](pool-lifecycle-2026-12-13.metadata.json). Reproduce with:

```bash
python3 scripts/pool-lifecycle-bench.py --runs 5 --output benchmarks/pool-lifecycle.csv
```

## Sustained concurrency and replenishment

The pool matrix was run three times. Each pool size (1, 2, 4, 8) was measured at concurrency 1, 2, 4, 8, and 16. Each window ran 60 commands, or 64 at concurrency 16. Every pool hit restores and executes in a fresh one-shot worker; BUSY responses use the daemonless fallback. Throughput and combined tail latency include both paths.

| Selected pool size × concurrency | Combined throughput median (range) | Pool hit fraction | Combined p95 / p99 median | Pool-path p95 median | Mean / max replenishment median |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 4 × 1 | 363.7 ops/s (361.8–364.5) | 100% | 3.4 / 3.8 ms | 3.4 ms | 6.3 / 7.9 ms |
| 4 × 4 | 526.1 ops/s (486.4–530.2) | 53% | 13.1 / 17.1 ms | 8.0 ms | 8.9 / 12.6 ms |
| 8 × 2 | 515.7 ops/s (498.2–532.0) | 100% | 5.5 / 6.3 ms | 5.5 ms | 9.1 / 14.9 ms |
| 8 × 8 | 574.7 ops/s (574.0–585.9) | 58% | 24.7 / 26.7 ms | 14.7 ms | 15.0 / 25.5 ms |
| 8 × 16 | 582.1 ops/s (576.2–582.6) | 39% | 45.1 / 56.2 ms | 21.5 ms | 20.3 / 38.0 ms |

The median summarizes three separate runs; ranges are included because startup and tail latency vary. At concurrency 16 the combined workload reaches similar throughput across sizes 4 and 8 while the pool-hit fraction changes with capacity and replenishment.

The matrix prints nearest-rank p95/p99 and per-path p50/p95; combined even-sized p50 averages its two center samples. Full outputs: [run 1](pool-matrix-2026-12-13-run1.txt), [run 2](pool-matrix-2026-12-13-run2.txt), [run 3](pool-matrix-2026-12-13-run3.txt), plus [run metadata](pool-matrix-2026-12-13.metadata.json).
