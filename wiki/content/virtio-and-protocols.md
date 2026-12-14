---
title: VirtIO Devices & Host-Guest Protocols
subtitle: VirtIO-MMIO vsock and blk devices, bounded queues, separated stdout/stderr framing, signals, M1 PL011 fallback, and CWPL v4
applies_to: cowsh v0.2.0
platform: VirtIO-MMIO v2 + ARM PL011
crates: crates/cowsh-vmm/src/{protocol.rs, devices/} · crates/cowsh-cli/src/pool.rs
protocol: VS_FRAME (1..8) · COWSHWK1 · CWPL v4
keywords: [virtio, vsock, virtio-blk, virtqueue, pl011, mailbox, WakePacket, ExitPacket, CWPL, SCM_RIGHTS]
related:
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - worker-pool | Pre-Warmed Worker Pool
---

`cowsh` keeps its command contract (`WakePacket` and `ExitPacket`) independent of the underlying transport. On modern M2 Linux `6.12.11` kernels, I/O and control run over upstream **`virtio-vsock`** and **`virtio-blk`**. When booted with older M1 kernels lacking VirtIO drivers, `cowsh` transparently falls back to dual PL011 UARTs (`ttyAMA0`/`ttyAMA1`) and a physical guest mailbox (`COWSHMB1`).

## Hardened split virtqueues (`virtio_queue.rs`)

Before copying or allocating host memory on any device request, `virtio_queue.rs` checks every descriptor address range `[addr, addr + len)` against valid guest RAM bounds with checked arithmetic and fallible `try_reserve()` allocations:

* `MAX_VIRTQ_INDIRECT_DESCS = 1024`
* `MAX_VIRTQ_CHAIN_BYTES = 16 MiB`
* `MAX_BLK_IO_BYTES = 8 MiB` (`virtio-blk` aggregate I/O cap)
* `MAX_VSOCK_TX_BYTES = 44 + 256 KiB` (`virtio-vsock` transmit packet cap)
* `MAX_PENDING_CTRL = 256` (control packet queue cap)

## `virtio-vsock` (`0x0A00_0000`, Slot 0, SPI 16)

Guest `/init` connects on port `1024` between guest CID `3` and host CID `2` across three queues (`RX`, `TX`, `Event`), with credit flow control (`HOST_BUF_ALLOC = 256 KiB`, credit update threshold `64 KiB`, max RX chunk `32 KiB`).

### Length-prefixed stream frames (`VS_FRAME_*`)

Every frame starts with `[kind: u8][payload_len: u32 LE]`, processed incrementally by `VsockStreamDecoder::feed` (`VS_FRAME_MAX_PAYLOAD = 4 MiB` per individual frame):

| Frame (`kind`) | Direction | Payload |
| :--- | :--- | :--- |
| `VS_FRAME_WAKE` (`1`) | Host -> Guest | Encoded `WakePacket` (`COWSHWK1`) |
| `VS_FRAME_STDIN` / `EOF` (`2`, `3`) | Host -> Guest | Raw `stdin` bytes or half-close signal |
| `VS_FRAME_SIGNAL` (`4`) | Host -> Guest | Signal byte (`SIGINT`, `SIGTERM`, `SIGHUP`, `SIGQUIT`) |
| `VS_FRAME_RESIZE` (`5`) | Host -> Guest | `[rows: u16 LE, cols: u16 LE]` -> guest `SIGWINCH` |
| `VS_FRAME_STDOUT` / `STDERR` (`6`, `7`) | Guest -> Host | Separated standard output & error binary streams |
| `VS_FRAME_EXIT` (`8`) | Guest -> Host | `[exit_code: i32 LE]` followed by clean shutdown |

<details>
<summary>Expand WakePacket (COWSHWK1) binary field layout</summary>

1. `magic`: `[u8; 8] = b"COWSHWK1"`
2. `payload_len`: `u32` LE
3. `entropy`: `[u8; 64]` (fresh host `getentropy(2)`)
4. `unix_sec` (`i64` LE), `unix_nsec` (`u32` LE)
5. `mode` (`u8`: `0 = Interactive`, `1 = Exec`), `rows` (`u16` LE), `cols` (`u16` LE)
6. `cmd_len` (`u32` LE) + UTF-8 command bytes
7. `env_count` (`u32` LE) + `(len: u32, UTF-8)` entries
8. `crc32`: `u32` LE checksum across preceding bytes

</details>

## Legacy M1 fallback (PL011 + Mailbox)

If a kernel lacks `CONFIG_VIRTIO_VSOCKETS`:
* **Console UART (`ttyAMA0`)** carries merged terminal I/O.
* **Control UART (`ttyAMA1`) + `GuestMailbox`:** On boot, `cowsh-init` pins a `4 KiB` page via `mlock()`, looks up its physical IPA in `/proc/self/pagemap`, and reports `COWSHMB1` + IPA to the host. On thaw, the host copies `WakePacket` directly into guest RAM (`ipa + 64`) and writes a 1-byte doorbell `'M'` to minimize UART exits.

## Pool Unix socket protocol (`CWPL` v4)

Exposed at `$COWSH_HOME/run/pool-<snapshot>.sock` (`AF_UNIX`, `SOCK_STREAM`, mode `0600`). Full specification lives in [`docs/pool-protocol.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/docs/pool-protocol.md).

```text
[payload_len: u32 LE][magic = b"CWPL"][version = 4][op: u8][body...]
```

* **`OP_EXEC = 1`**: Carries `4..=6` `SCM_RIGHTS` descriptors (`stdin`, `stdout`, `stderr`, client-liveness cancel pipe, optional signal/resize pipes), PTY size, timeout, trace timestamps, command, and environment. Ancillary headers are parsed with explicit length/alignment bounds, wrapped in `OwnedFd` with `FD_CLOEXEC`, and capped at `MAX_SCM_FDS = 8`.
* **`OP_STATUS = 2` / `OP_RELOAD = 3` / `OP_STOP = 4`**: Control queries carrying zero descriptors.

| Response tag | Meaning & safe client behavior |
| :--- | :--- |
| `RESP_EXIT` (`0`) | Guest finished with exit code (+ optional trace). Never retry. |
| `RESP_BUSY` (`1`) / `RESP_STALE` (`2`) | No ready worker or snapshot updated on disk — safe to fall back to `COWSH_NO_POOL=1`. |
| `RESP_DISPATCHED` (`6`) | Worker accepted request; treat subsequent drops as errors rather than retrying. |
| `RESP_ERROR` (`3`) | Malformed request or timeout/cancellation (`0=Other`, `1=TimedOut`, `2=Canceled`). |
