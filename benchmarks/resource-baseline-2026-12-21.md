# M4 Performance & Pool Resource Baseline (`cowsh 0.10.3`)

Collected 2026-12-21 on `cowsh 0.10.3`, Apple M4, macOS 27.3 (build `26C62`), ARM64 Linux `6.12.11`, `128 MiB` guest RAM. Zero failures across all 2,400 matrix requests; warm worker pool stopped cleanly afterward (`running: false`).

## Interleaved serial latency (`n=100` per mode)

Measured with `cowsh bench -n 100 --pool` (`-c true` on the `default` BusyBox snapshot):

| Mode | Median | p95 | p99 | Min – Max | Speedup vs Cold |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Pooled Direct (`PoolClient`)** | **1.5 ms** | 1.8 ms | 1.9 ms | 1.3 – 2.3 ms | **35.4×** |
| **Pooled CLI (`cowsh -s default -c true`)** | **4.0 ms** | 4.5 ms | 4.7 ms | 3.7 – 5.0 ms | **13.6×** |
| **Daemonless CoW Thaw (`COWSH_NO_POOL=1`)** | **6.9 ms** | 7.5 ms | 7.6 ms | 5.9 – 7.7 ms | **7.9×** |
| **Cold Boot (`cowsh --cold -c true`)** | **54.6 ms** | 60.4 ms | 60.7 ms | 43.6 – 66.0 ms | 1.0× |

- Direct pool hits: `100/100`.
- Initial default snapshot freeze (`cowsh freeze`): **120 ms** (one-time).
- Compared to the archived `0.3.0` / macOS 27.2.1 baseline (`latest-interleaved.csv`): cold boot `-26%` (`74.0 → 54.6 ms`), CoW thaw `-46%` (`12.8 → 6.9 ms`), pool CLI `-40%` (`6.7 → 4.0 ms`), pool direct `-36%` (`2.35 → 1.5 ms`).

## Pool startup & idle memory footprint

| Pool size | Full ready | Idle phys / worker | Total pool phys RAM |
| ---: | ---: | ---: | ---: |
| 1 | 4.3 ms | 3.05 MiB | 4.69 MiB |
| 4 | 4.9 ms | 3.03 MiB | 13.78 MiB |
| 8 | 7.8 ms (5.0 ms first) | 3.11 MiB | 26.60 MiB |

## Sustained concurrency & replenishment (`cowsh bench --pool-matrix`)

Each window ran `n=100` commands across pool sizes and concurrency levels (2,400 total requests, 0 failures). Pool hits execute in a fresh one-shot worker; `BUSY` responses fall back transparently to daemonless CoW thaw.

| Pool size × concurrency | Throughput | Pool hit rate | Combined p50 / p95 / p99 |
| ---: | ---: | ---: | ---: |
| 4 × 1 | 561.3 ops/s | 99% | 1.7 / 2.3 / 2.6 ms |
| 8 × 1 | 651.2 ops/s | 100% | 1.5 / 1.7 / 1.9 ms |
| 8 × 2 | 884.4 ops/s | 99% | 2.1 / 3.0 / 3.2 ms |
| 8 × 8 | **928.7 ops/s** | 60% | 5.5 / 16.6 / 18.6 ms |
| 8 × 16 | 828.3 ops/s | 43% | 19.0 / 34.4 / 40.7 ms |

At `8 × 8`, peak throughput improved **+62%** over the 2026-12-13 baseline (`574.7 → 928.7 ops/s`). Beyond concurrency 8, callers outpace the 8-worker pool's replenishment rate and more requests fall back to daemonless CoW thaw.

## Reproduce locally

```bash
cowsh bench -n 100 --pool
cowsh bench --pool-matrix
```
