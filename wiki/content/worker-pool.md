---
title: Pre-Warmed Worker Pool
subtitle: CWPL v4 coordinator architecture, one-shot disposable VM isolation, --batch execution, crash recovery, and memory economics
applies_to: cowsh v0.3.0
platform: macOS 15.0+ · Unix Domain Socket (AF_UNIX)
crates: crates/cowsh-sdk/src/pool.rs · docs/pool-protocol.md
protocol: CWPL v4 · SCM_RIGHTS
keywords: [pool, coordinator, worker, CWPL, SCM_RIGHTS, batch, reload, recovery, isolation, economics]
related:
  - virtio-and-protocols | VirtIO Devices & Protocols
  - benchmarks-and-ci | Benchmarks & CI Boundaries
  - cli-reference | CLI & Environment Reference
---

Fresh `cowsh` runs spend ~6 ms in host process launch plus ~2.8 ms restoring Hypervisor/GICv3 state on Apple M4. `cowsh pool` removes both from the critical path by keeping standby single-use workers already initialized with `MAP_PRIVATE` RAM, GICv3 state, and unlinked APFS disk clones before requests arrive.

{{diagram:pool}}

## One-shot freshness guarantee

As audited in [`docs/resource-lifecycle.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/docs/resource-lifecycle.md):

> **Every pool worker runs at most one command.** Pooling eliminates VM setup latency before dispatch; it never reuses a booted guest kernel or memory space across requests.

After a worker executes one command and returns `RESP_EXIT`, it tears down its Hypervisor VM and exits immediately while the coordinator spawns a clean replacement worker in the background.

## Managing the pool

```bash
# Start 4 pre-warmed workers for `default` (supports disks too)
cowsh pool start

# Start 8 workers for a custom snapshot and inspect status JSON
cowsh pool start workspace --size 8
cowsh pool status workspace --json

# Execute directly over one persistent client socket (still 1 fresh VM per line!)
printf 'uname -r\nid\ncat /proc/sys/kernel/random/uuid\n' | cowsh pool exec --batch

# Cleanly stop coordinator and standby workers
cowsh pool stop
```

## Reliability and failure recovery

* **Nonblocking handshakes (`poll(2)`):** Up to `MAX_PENDING_CLIENTS = 128` client sockets are read nonblockingly (`MSG_DONTWAIT`) and expired after `250 ms` so one stalled client cannot block other requests or worker replenishment.
* **Empty queue (`RESP_BUSY`):** If bursts exhaust ready workers, `cowsh` receives `RESP_BUSY` immediately and falls back to daemonless direct CoW thaw (~12.8 ms) unless `--no-fallback` is set.
* **Daemonless bypass cases:** Invocations passing `--keep-disk`, `--net`, `-p/--publish`, `--cold`, or `COWSH_NO_POOL=1` bypass the pool automatically so network NAT sockets or preserved disk clones run cleanly in the direct VMM path.
* **No silent retry after dispatch:** Once a worker accepts execution, the coordinator writes `RESP_DISPATCHED` (`6`). Subsequent transport failures surface as errors so guest side effects never execute twice.
* **Live snapshot updates (`freeze --force`):** Standby workers snapshot `manifest.json` metadata when warming. Re-freezing triggers `OP_RELOAD` cleanly (and stale workers return `RESP_STALE`), while any in-flight busy worker finishes safely on its already-mapped snapshot.
* **Fast worker spawn & shutdown (`posix_spawn` + `kqueue`):** On macOS, the coordinator spawns replacement workers via `libc::posix_spawn` with `POSIX_SPAWN_CLOEXEC_DEFAULT` (`0x4000`) and explicit `file_actions` (inheriting only `stderr` and `WORKER_CHANNEL_FD`, eliminating `fork` + 4096-FD close loops). `cowsh pool stop` waits for coordinator exit using `kqueue` (`EVFILT_PROC` / `NOTE_EXIT`) rather than fixed sleep polling, cutting shutdown latency from ~16.1–16.5 ms to ~8.4–9.7 ms on Apple M4.
* **Crash & disconnect handling:**
  * Killing an idle standby worker causes immediate `POLLIN`/EOF reap and replenishment.
  * Disconnecting a client closes its `fds[3]` liveness pipe, cancelling the running vCPU cleanly.
  * Killing the coordinator (`SIGKILL`) closes worker sockets so standby/busy workers exit with zero orphan processes; the next `cowsh pool start` cleans stale socket files safely under `flock`.
  * `cowsh pool stop` escalates cleanly through cancel grace (`250 ms`), `SIGTERM` (`250 ms`), and `SIGKILL` + `wait`.

## Pool memory & throughput trade-offs

Measured on Apple M4 in the `benchmarks/resource-baseline-2026-12-13.md` baseline study (Linux `7.3.8-0-virt`, `0.1.2-dev` — note `v0.2.0` reduced absolute latencies further):

* **Idle memory per worker:** Roughly **~2.9–3.0 MiB physical footprint** (`proc_pid_rusage`), since untouched snapshot RAM stays shared in the macOS page cache (~11.7 MiB total worker footprint at `--size 4`, ~23.9 MiB at `--size 8`).
* **Default `--size 4`:** Keeps 100% pool hits for serial calls cleanly at ~11.7 MiB physical memory; bursts above standby capacity overflow smoothly to daemonless CoW thaw (`582.1 ops/s` combined median at size `8` x concurrency `16`, `39%` pool hits).
