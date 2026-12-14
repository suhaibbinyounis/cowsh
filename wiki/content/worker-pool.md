---
title: Pre-Warmed Worker Pool
subtitle: CWPL v4 coordinator architecture, one-shot disposable VM invariant, SCM_RIGHTS handoff, --batch mode, live reload, and crash recovery
infobox_title: Worker Pool Architecture
applies_to: cowsh v0.2.0
platform: macOS 15.0+ · Unix domain socket (AF_UNIX)
crates: crates/cowsh-cli/src/pool.rs · crates/cowsh-vmm/src/lib.rs
protocol: CWPL v4 · SCM_RIGHTS (4..=6 FDs)
keywords: [pool, coordinator, worker, CWPL, SCM_RIGHTS, batch, reload, replenishment, stagnation, recovery, isolation]
related:
  - virtio-and-protocols | VirtIO & Protocols
  - benchmarks-and-ci | Benchmarks & CI
  - cli-reference | CLI & Environment Reference
---

Fresh `cowsh` invocations pay host process launch (~6 ms) plus per-invocation Hypervisor object creation and `hv_gic_set_state` (~2.8 ms on M4). `cowsh pool` eliminates both from the critical path by keeping a coordinator process and a standby roster of **`__pool-worker`** processes already mapped (`MAP_PRIVATE`), APFS-cloned (`base.ext4`), and GIC/vCPU-restored ahead of demand.

{{diagram:pool}}

## The one-shot freshness invariant

As documented in `docs/resource-lifecycle.md`:

> **A pool worker is strictly single-use (`one-shot`).** Pooling saves setup latency *before* a command arrives; it **never** executes two commands inside the same guest kernel or VM instance.

Every `OP_EXEC` dispatch hands execution to one waiting worker VM whose memory mapping (`MAP_PRIVATE`) and unlinked APFS disk clone (`fclonefileat(2)`) are completely untouched by prior workloads. Immediately after delivering `RESP_EXIT`, the worker destroys its `Machine` and exits, while the coordinator spawns a fresh replacement worker in the background.

## Coordinator lifecycle and concurrency control

* **Worker states:** Each managed child process moves cleanly through `Warming` -> `Ready` -> `Busy` -> reaped exit.
* **Nonblocking handshakes (`poll(2)`):** The coordinator accepts up to `MAX_PENDING_CLIENTS = 128` simultaneous client connections using `MSG_DONTWAIT`. Incomplete or stalled client socket handshakes time out after `CLIENT_HANDSHAKE_TIMEOUT = 250 ms` (`client_timeouts` telemetry counter) so one slow client cannot head-of-line block unrelated clients or worker replenishment.
* **Descriptor ownership (`SCM_RIGHTS`):** Clients attach guest `stdin`, `stdout`, `stderr`, a client-liveness pipe read end (`fds[3]`), plus optional `signal_fd` (`fds[4]`) and `resize_fd` (`fds[5]`). Every received FD is immediately wrapped in `OwnedFd` with `FD_CLOEXEC`.
* **No duplicate execution on busy drops:** Before starting execution, the coordinator writes `RESP_DISPATCHED` (`6`). Once sent, client tools know the guest is live and **never** silently fall back and re-execute the command on transport errors.
* **Empty ready queue (`RESP_BUSY`):** If all workers are currently warming or busy, the coordinator returns `RESP_BUSY` immediately so `cowsh` transparently falls back to daemonless direct thaw (~7.6 ms on M4) unless `--no-fallback` is passed.

## Operating the pool

### Starting, inspecting, and stopping

```bash
# Start default pool (4 workers for `default` snapshot)
cowsh pool start

# Start a custom pool for a snapshot with attached base.ext4
cowsh pool start myrootfs --size 8

# Live machine-readable status (ready/warming/busy PIDs, replenishment stats, proc_pid_rusage bytes)
cowsh pool status --json

# Graceful stop (cancels active commands, waits, stops standby workers, removes sock/PID)
cowsh pool stop
```

Wait bounds: `--size` accepts `1..=64` (default `4` or `COWSH_POOL_SIZE`).

### Persistent `--batch` execution

When invoking hundreds of sequential isolated microVMs from scripts or agent orchestrators, host CLI binary startup adds ~2.7 ms per invocation (`4.1 ms` pooled CLI vs `1.4 ms` pooled direct socket on M4). Pass `--batch` to read newline-delimited commands over a single `PoolClient` session while still dispatching **one isolated disposable VM per line**:

```bash
printf 'uname -r\nwhoami\ncat /proc/sys/kernel/random/uuid\n' | cowsh pool exec --batch
```

### Updating snapshots live (`freeze --force`)

When you run `cowsh freeze <name> --force` while a pool is running for `<name>`:
1. Standby workers capture `(mtime, len)` of `manifest.json` when warming.
2. `OP_EXEC` detects any snapshot modification and returns `RESP_STALE` (or `cowsh freeze --force` triggers `OP_RELOAD` automatically).
3. Stale standby workers are torn down and replaced cleanly, while any in-flight `Busy` worker completes normally on its already-mapped snapshot before exiting.

## Failure handling & recovery guarantees

The `pool_e2e` and `scripts/pool-stress.py` suites verify recovery across abrupt failures:

* **Idle worker killed (`SIGKILL`):** Coordinator detects `POLLIN`/EOF on the standby channel, reaps the dead child, and immediately spawns a replacement worker to maintain `target_size`.
* **Busy worker killed mid-run:** Client receives a clean error (`RESP_ERROR`) without hanging, duplicate execution, or corrupting pool state.
* **Client disconnects mid-command:** Kernel closes the client write end of `fds[3]` (the client-liveness pipe); the worker's watcher thread detects EOF, requests immediate vCPU cancellation (`hv_vcpus_exit`), unmounts/flushes cleanly, and exits.
* **Coordinator killed (`SIGKILL`):** Kernel closes worker control sockets at descriptor `3`. Warming and ready workers detect EOF and exit without leaving orphans; active busy workers cancel cleanly. On the next `cowsh pool start`, flock-guarded stale socket cleanup recovers cleanly.
* **Shutdown (`pool stop` / `Coordinator::Drop`):** Escalates cleanly through cancellation grace (`250 ms`), `SIGTERM` (`250 ms`), and `SIGKILL` + `waitpid`, leaving zero orphaned processes or descriptor leaks.

## Pool sizing economics

Measured on Apple M4 (baseline study `benchmarks/resource-baseline-2026-12-13.md`, `v0.1.2-dev` baseline methodology — note that later `v0.2.0` improved absolute latencies further):
* Each idle standby worker uses roughly **~2.9–3.0 MiB physical memory** (`proc_pid_rusage`) because shared text and untouched `base.mem` pages stay shared in the macOS page cache.
* Keeping `--size 4` consumes ~11.7 MiB worker physical footprint while keeping serial workloads at 100% pool hits and burst replenishment fast (~7.1 ms to `full_ready` for size 4 on the baseline).
* Under heavy concurrency bursts (`8` or `16` concurrent clients), replenishment latency rises (~15–20 ms), so requests exceeding ready standby capacity drop safely to daemonless CoW thaw rather than queueing indefinitely.
