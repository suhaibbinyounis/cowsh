# `cowsh` Pre-Warmed Pool Socket Protocol (`CWPL` v3)

This document specifies the local Unix domain socket protocol exposed by `cowsh pool start` for external agent runtimes, test harnesses, and direct `PoolClient` integrations.

## Overview

- **Transport:** `AF_UNIX`, `SOCK_STREAM` socket at `$COWSH_HOME/run/pool-<snapshot>.sock` (mode `0600` inside `0700` directory).
- **Execution model:** Single-use disposable VMs. Every `OP_EXEC` request is dispatched to one pre-warmed `__pool-worker` process that runs exactly one command in a fresh `Hypervisor.framework` VM restored from the immutable snapshot and exits afterward.
- **Framing:** Every request and response frame is length-prefixed in little-endian order:
  ```text
  [payload_len: u32 LE][payload: [u8; payload_len]]
  ```
  (`1 <= payload_len <= 1_048_576`). Ancillary file descriptors (`SCM_RIGHTS`) are attached to the first byte of the request frame via `sendmsg(2)`.

## Request Header

All client requests start with a 6-byte header:

```text
Offset  Size  Field
0       4     magic   = b"CWPL"
4       1     version = 3
5       1     op      = 1 (OP_EXEC) | 2 (OP_STATUS) | 3 (OP_RELOAD) | 4 (OP_STOP)
```

### `OP_STATUS` (`op = 2`), `OP_RELOAD` (`op = 3`), `OP_STOP` (`op = 4`)

Control operations carry no `SCM_RIGHTS` descriptors. `OP_STATUS` has one body byte, `reset_window` (`0` or `1`); `OP_RELOAD` and `OP_STOP` have no body:
- `OP_STATUS` replies with `[RESP_STATUS (4)][json_bytes...]` reporting `ready`, `warming`, `busy`, `ready_pids`, `busy_pids`, startup timings (`first_ready_ms`, `full_ready_ms`), replenishment statistics (`avg_replenish_ms`, `last_replenish_ms`, `max_replenish_ms`, `replenish_samples`, `replenish_total_ms`, `window_min_ready`, `window_max_replenish_ms`), dispatch counters (`hits`, `busy_rejects`, `stale_rejects`, `worker_failures`, `client_timeouts`), and macOS `proc_pid_rusage(RUSAGE_INFO_V2)` memory accounting (`coordinator_phys_bytes`, `coordinator_rss_bytes`, `workers_phys_bytes`, `workers_rss_bytes`, `idle_worker_phys_avg_bytes`, `idle_worker_rss_avg_bytes`).
- `OP_RELOAD` discards stale standby workers, re-captures `manifest.json` metadata, refills to `target_size`, and replies `[RESP_OK (5)]` only when the full requested capacity is ready; otherwise it replies `[RESP_ERROR (3)]`.
- `OP_STOP` replies `[RESP_OK (5)]`, cancels active guest commands, reaps busy workers, shuts down idle and warming standby workers, then removes socket/PID files.

### `OP_EXEC` (`op = 1`)

Requires **exactly 3 passed file descriptors** via `SCM_RIGHTS`:
1. `fds[0]`: Guest `stdin` readable file descriptor (e.g. TTY, pipe read end, or `/dev/null`).
2. `fds[1]`: Guest `stdout` writable file descriptor.
3. `fds[2]`: Read end of a client-liveness pipe. The client keeps the write end open for the command lifetime; EOF cancels the guest if the client process exits.

Payload bytes starting at offset `6` (all integers little-endian):

```text
Offset  Size  Field
6       1     mode                      (0 = Interactive, 1 = Exec)
7       2     rows                      (PTY rows)
9       2     cols                      (PTY cols)
11      1     enable_stdin              (0 = disabled, 1 = pump fds[0] -> UART0)
12      8     timeout_ms                (0 = none, >0 = guest deadline in ms)
20      1     trace_startup             (0 = disabled, 1 = collect cross-process timings)
21      8     trace_client_ticks        (`mach_absolute_time()` captured by client before sendmsg)
29      8     trace_coord_recv_ticks    (0 from client; patched by coordinator on receive)
37      8     trace_coord_dispatch_ticks(0 from client; patched by coordinator before worker handoff)
45      4     cmd_len                   (`u32` byte length)
49      cmd_len command                 (UTF-8 shell command for `-c` when mode=1)
...     4     env_count                 (`u32` number of env strings)
...     ...   env_entries               (`env_count` × `(len: u32 LE, utf8_bytes)`)
```

## Response Codes

Frames returned over the client socket begin with a 1-byte response tag:

| Tag | Name | Payload | Fallback Safety |
| :--- | :--- | :--- | :--- |
| `0` | `RESP_EXIT` | `[exit_code: i32 LE][trace_flag: u8]` (+ optional 5×`u64` timestamps + trace report UTF-8 if `trace_flag == 1`) | Guest executed cleanly; do **not** retry. |
| `1` | `RESP_BUSY` | empty | Zero ready workers; safe to fall back to `COWSH_NO_POOL=1` direct thaw. |
| `2` | `RESP_STALE` | empty | Snapshot on disk changed/removed; safe to fall back. |
| `3` | `RESP_ERROR` | `[err_kind: u8 (0=Other, 1=TimedOut, 2=Canceled)][utf8_msg...]` | Runtime or malformed request error; do **not** blind-retry guest code. |
| `4` | `RESP_STATUS` | JSON telemetry payload | Returned for `OP_STATUS`. |
| `5` | `RESP_OK` | empty | Returned for `OP_RELOAD` / `OP_STOP`. |
| `6` | `RESP_DISPATCHED` | empty | Worker accepted the request; subsequent transport failure is an execution error and must not trigger fallback retry. |

`RESP_ERROR` payload error kinds are `0=Other`, `1=TimedOut`, and `2=Canceled`.

## Non-Blocking & Isolation Guarantees

- The coordinator monitors pending client handshakes with non-blocking `recvmsg(..., MSG_DONTWAIT)` in its `poll(2)` loop and expires incomplete/stalled connections after 250 ms (`client_timeouts`), preventing head-of-line blocking of healthy clients or worker replenishment.
- Each dispatched worker keeps its coordinator control channel as a supervisor signal and monitors it alongside the client-liveness pipe. Coordinator death or client process exit cancels the guest; a request socket write-half-close does not affect client liveness. Workers generate fresh host entropy (`getentropy(2)`) and `CLOCK_REALTIME` at dispatch, re-synchronize `hv_vcpu_set_vtimer_offset`, execute one guest session, and exit.
