---
title: VirtIO Devices & Host-Guest Protocols
subtitle: VirtIO-MMIO v2 vsock and blk devices, bounded descriptor chains, frame protocol, WakePacket/ExitPacket, M1 PL011 fallback, and CWPL v4
infobox_title: Protocol Matrix
applies_to: cowsh v0.2.0
platform: VirtIO-MMIO v2 + ARM PL011
crates: crates/cowsh-vmm/src/{protocol.rs, devices/} · crates/cowsh-cli/src/pool.rs
protocol: VS_FRAME (1..8) · COWSHWK1 · CWPL v4
keywords: [virtio, vsock, virtio-blk, virtqueue, splitq, pl011, ttyAMA1, mailbox, WakePacket, ExitPacket, CWPL, SCM_RIGHTS, protocol]
related:
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - worker-pool | Pre-Warmed Worker Pool
---

`cowsh` separates the host–guest payload protocol (`WakePacket` and `ExitPacket`) from the underlying MMIO transport. On Linux `6.12.11` (Milestone 002), `cowsh` uses upstream **`virtio-vsock`** and **`virtio-blk`** over VirtIO-MMIO v2. When booting an older M1 kernel without VirtIO-vsock, it falls back seamlessly to dual PL011 UARTs paired with an optional physical guest mailbox (`COWSHMB1`).

## Bounded split virtqueues (`virtio_queue.rs`)

Both `VirtioVsock` and `VirtioBlk` share hardened split-virtqueue parsing in `crates/cowsh-vmm/src/devices/virtio_queue.rs`:

* **Range validation before allocation:** Every descriptor's `[addr, addr + len)` is checked against guest RAM (`RAM_BASE .. RAM_BASE + ram_size`) with checked arithmetic before reserving or copying bytes.
* **Chain & indirect limits:**
  * `MAX_VIRTQ_INDIRECT_DESCS = 1024`
  * `MAX_VIRTQ_CHAIN_BYTES = 16 MiB`
  * `MAX_BLK_IO_BYTES = 8 MiB` (block device aggregate I/O limit)
  * `MAX_VSOCK_TX_BYTES = 44 + 256 KiB` (vsock header + payload limit)
  * `MAX_PENDING_CTRL = 256` (control event ring cap)
* **Fallible host allocations:** Buffers reserve space via `try_reserve()` so malformed guest descriptors return `OutOfMemory` / `InvalidData` rather than triggering abortive host memory exhaustion.

## VirtIO-MMIO v2 `virtio-vsock` (`0x0A00_0000`, SPI 16)

Exposed unconditionally in VirtIO-MMIO slot 0 (`VIRTIO_ID_VSOCK = 19`, vendor `0x4357_5348` `"CWSH"`):

* **Guest CID:** `3` (`VIRTIO_VSOCK_GUEST_CID`)
* **Host CID:** `2` (`VIRTIO_VSOCK_HOST_CID`)
* **Control & stream port:** `1024` (`VSOCK_CONTROL_PORT`)
* **Virtqueues (`3`):** `0 = RX`, `1 = TX`, `2 = Event`
* **Credit-based flow control:** Host advertises `HOST_BUF_ALLOC = 256 KiB` and emits `VIRTIO_VSOCK_OP_CREDIT_UPDATE` at `CREDIT_UPDATE_THRESHOLD = 64 KiB`, with RX chunks bounded to `MAX_RX_CHUNK = 32 KiB`.

### Incremental framed stream protocol (`VS_FRAME_*`)

Once guest `cowsh-init` announces `b"COWSHVS1"` during boot and opens its listening vsock socket on port `1024`, all messages use a 5-byte length-prefixed framing protocol (`VS_FRAME_HDR_SIZE = 5`):

```text
[kind: u8][payload_len: u32 LE][payload: [u8; payload_len]]
```

| `kind` | Constant | Direction | Payload format |
| :---: | :--- | :--- | :--- |
| `1` | `VS_FRAME_WAKE` | Host -> Guest | Encoded `WakePacket` (`COWSHWK1`) |
| `2` | `VS_FRAME_STDIN` | Host -> Guest | Raw `stdin` byte slice |
| `3` | `VS_FRAME_STDIN_EOF` | Host -> Guest | Empty (closes guest process `stdin` pipe) |
| `4` | `VS_FRAME_SIGNAL` | Host -> Guest | 1 byte signal number (`SIGINT`, `SIGTERM`, `SIGHUP`, `SIGQUIT`) |
| `5` | `VS_FRAME_RESIZE` | Host -> Guest | `[rows: u16 LE, cols: u16 LE]` triggers `SIGWINCH` on guest PTY |
| `6` | `VS_FRAME_STDOUT` | Guest -> Host | Separated guest `stdout` bytes (emitted cleanly on host fd 1) |
| `7` | `VS_FRAME_STDERR` | Guest -> Host | Separated guest `stderr` bytes (emitted cleanly on host fd 2) |
| `8` | `VS_FRAME_EXIT` | Guest -> Host | `[exit_code: i32 LE]` followed by `SHUT_WR` + EOF drain |

> [!NOTE]
> Both host and guest use the incremental `VsockStreamDecoder::feed` parser. Frame lengths are validated against `VS_FRAME_MAX_PAYLOAD` (`4 MiB`) immediately on reading the 5-byte header, and completed frames are dispatched inline so coalesced frames exceeding 4 MiB in aggregate never trigger artificial overflows.

## `WakePacket` (`COWSHWK1`) and `ExitPacket` (`COWSHEX1`)

Whether sent inside `VS_FRAME_WAKE` over vsock or injected over M1 mailbox/UART, `WakePacket` uses identical little-endian serialization:

| Offset / order | Field | Encoding | Purpose |
| :--- | :--- | :--- | :--- |
| `0..8` | `magic` | `b"COWSHWK1"` | Frame identifier |
| `8..12` | `payload_len` | `u32` LE | Byte length of fields below |
| — | `entropy` | `[u8; 64]` | Fresh 512-bit CSPRNG sample from host `getentropy(2)` |
| — | `unix_sec`, `unix_nsec` | `i64` LE, `u32` LE | Host `CLOCK_REALTIME` wall clock at dispatch |
| — | `mode` | `u8` (`0 = Interactive`, `1 = Exec`) | Controls shell spawn vs `/bin/sh -c` |
| — | `rows`, `cols` | `u16` LE, `u16` LE | Initial terminal dimensions |
| — | `cmd_len`, `command` | `u32` LE + UTF-8 bytes | Shell command for `Exec` mode |
| — | `env_count`, entries | `u32` LE + `(u32, UTF-8)[]` | Forwarded host environment variables |
| Trailer | `crc32` | `u32` LE | IEEE CRC-32 over header + payload |

In M1 fallback mode (`ExitPacket`), guest `/init` returns `[b"COWSHEX1", exit_code: i32 LE, crc32: u32 LE]` (`16` bytes total).

## Legacy M1 PL011 + Mailbox transport

When a kernel lacks `CONFIG_VIRTIO_VSOCKETS`, `cowsh-init` skips `COWSHVS1`:

* **UART 0 (`0x0900_0000`, `ttyAMA0`):** Carries merged console/user terminal I/O (`SPI 1`, `INTID 33`).
* **UART 1 (`0x0901_0000`, `ttyAMA1`):** Carries `COWSHFRZ` freeze signal, optional `COWSHMB1` mailbox IPA (`0x0901_0000`), wake/exit bytes (`SPI 2`, `INTID 34`).
* **Guest Mailbox (`GuestMailbox`, `4 KiB`):** On boot, `cowsh-init` allocates an `mlock`ed 4 KiB page, translates its virtual address to a Guest Physical Address via `/proc/self/pagemap`, and reports `[b"COWSHMB1", ipa: u64 LE]` to the host. On thaw, the host copies `WakePacket` directly into guest RAM at `ipa + 64` and rings a 1-byte doorbell `'M'` (and receives `'E'` on exit) to minimize UART MMIO exits.

## Pre-warmed pool socket protocol (`CWPL` v4)

Exposed at `$COWSH_HOME/run/pool-<snapshot>.sock` (`AF_UNIX`, `SOCK_STREAM`, socket mode `0600` inside `0700` directory). Complete wire layout lives in [`docs/pool-protocol.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/docs/pool-protocol.md).

```text
[payload_len: u32 LE][magic = b"CWPL"][version = 4][op: u8][body...]
  1 <= payload_len <= 1_048_576 bytes
```

### Coordinator operations (`op`)

* **`OP_EXEC = 1`:** Accompanied by `4..=6` `SCM_RIGHTS` file descriptors on the first byte of the frame (`stdin`, `stdout`, `stderr`, client-liveness pipe `fds[3]`, optional `signal_fd`, optional `resize_fd`), mode/PTY size/timeout/flags, `mach_absolute_time()` client/coordinator/dispatch trace ticks, command string, and environment list.
* **`OP_STATUS = 2`:** 1 body byte `reset_window` (`0 | 1`). Returns `RESP_STATUS` JSON with ready/warming/busy counts, PID lists, startup latencies, replenishment histograms, rejects, and `proc_pid_rusage(RUSAGE_INFO_V2)` memory accounting.
* **`OP_RELOAD = 3`:** Discards stale standby workers after `cowsh freeze --force`, re-reads snapshot manifest, refills standby pool to `target_size`, and responds `RESP_OK` (`5`) or `RESP_ERROR` (`3`).
* **`OP_STOP = 4`:** Responds `RESP_OK`, cancels busy runs (escalation grace `250 ms` + `SIGTERM` `250 ms` + `SIGKILL`), stops standby workers, and removes socket/PID files.

### Response codes & safe fallback semantics

| Tag | Name | Meaning & client action |
| :---: | :--- | :--- |
| `0` | `RESP_EXIT` | Clean guest exit `[exit_code: i32 LE][trace_flag]` (+ optional trace payload). **Never retry.** |
| `1` | `RESP_BUSY` | Zero ready workers. Safe to fall back cleanly to `COWSH_NO_POOL=1` direct thaw unless `--no-fallback`. |
| `2` | `RESP_STALE` | Snapshot changed/missing on disk. Trigger reload / safe fallback to fresh thaw. |
| `3` | `RESP_ERROR` | Malformed request or execution error (`0=Other`, `1=TimedOut`, `2=Canceled`). **Do not blind-retry.** |
| `4` | `RESP_STATUS` | JSON telemetry payload from `OP_STATUS`. |
| `5` | `RESP_OK` | Success acknowledgement for `OP_RELOAD` / `OP_STOP`. |
| `6` | `RESP_DISPATCHED` | Worker accepted execution; subsequent transport drop must surface as an error rather than retrying. |

> [!IMPORTANT]
> Bounded ancillary parsing (`extract_scm_rights`): `crates/cowsh-cli/src/pool.rs` iterates `msg_controllen` explicitly with strict header/alignment bounds, caps received descriptors at `MAX_SCM_FDS = 8`, wraps every FD immediately in `OwnedFd` with `FD_CLOEXEC`, and preserves received descriptors cleanly across partial `recvmsg_exact` socket reads.
