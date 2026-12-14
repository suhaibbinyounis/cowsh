---
title: VirtIO Devices & Host-Guest Protocols
subtitle: VirtIO-MMIO vsock, blk, and net user-space NAT devices, bounded queues, separated stdout/stderr framing, signals, M1 PL011 fallback, and CWPL v4
applies_to: cowsh v0.3.0
platform: VirtIO-MMIO v2 + ARM PL011
crates: crates/cowsh-vmm/src/{protocol.rs, devices/} · crates/cowsh-sdk/src/pool.rs
protocol: VS_FRAME (1..8) · COWSHWK1 · CWPL v4
keywords: [virtio, vsock, virtio-blk, virtio-net, nat, virtqueue, pl011, mailbox, WakePacket, ExitPacket, CWPL, SCM_RIGHTS]
related:
  - architecture | Architecture & VM Lifecycle
  - storage-and-rootfs | CoW Storage & Rootfs
  - worker-pool | Pre-Warmed Worker Pool
---

`cowsh` keeps its command contract (`WakePacket` and `ExitPacket`) independent of the underlying transport. On modern Linux `6.12.11` kernels, I/O, storage, and networking run over upstream **`virtio-vsock`**, **`virtio-blk`**, and **`virtio-net`**. When booted with older M1 kernels lacking VirtIO drivers, `cowsh` transparently falls back to dual PL011 UARTs (`ttyAMA0`/`ttyAMA1`) and a physical guest mailbox (`COWSHMB1`).

## Hardened split virtqueues (`virtio_queue.rs`)

Before copying or allocating host memory on any device request, `virtio_queue.rs` checks every descriptor address range `[addr, addr + len)` against valid guest RAM bounds with checked arithmetic and fallible `try_reserve()` allocations. Descriptor chains up to 8 segments stay stack-allocated in `SegList::Inline` (spilling to `Vec` only for longer chains), `read_all_bounded` copies directly from guest RAM slices without zero-fill `resize`, and `write_slices` / `push_used` batch relaxed DMA writes (`write_dma_relaxed_at_ipa`) behind a single `Release` fence before updating `used_idx`:

* `MAX_VIRTQ_INDIRECT_DESCS = 1024`
* `MAX_VIRTQ_CHAIN_BYTES = 16 MiB`
* `MAX_BLK_IO_BYTES = 8 MiB` (`virtio-blk` aggregate I/O cap)
* `MAX_VSOCK_TX_BYTES = 44 + 256 KiB` (`virtio-vsock` transmit packet cap)
* `MAX_PENDING_CTRL = 256` (control packet queue cap)

## `virtio-vsock` (`0x0A00_0000`, Slot 0, SPI 16)

Guest `/init` connects on port `1024` between guest CID `3` and host CID `2` across three queues (`RX`, `TX`, `Event`), with credit flow control (`HOST_BUF_ALLOC = 256 KiB`, credit update threshold `64 KiB`, max RX chunk `32 KiB`). Single-segment TX chains read directly from guest RAM (`host_slice_at_ipa`) without copying into a scratch vector, and RX delivery writes directly from `outbound_stream.as_slices()` into guest descriptors.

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
5. `mode` (`u8`: low bits `mode & 0x03` encode `0 = Interactive`, `1 = Exec`, `2 = WarmSetupInteractive`, `3 = WarmSetupExec`; bit `0x80` encodes `--net` opt-in), `rows` (`u16` LE), `cols` (`u16` LE)
6. `cmd_len` (`u32` LE) + UTF-8 command bytes
7. `env_count` (`u32` LE) + `(len: u32, UTF-8)` entries
8. `crc32`: `u32` LE checksum across preceding bytes

</details>

## `virtio-blk` (`0x0A00_4000`, Slot 1, SPI 17)

When a snapshot or run attaches an ext4 disk, `virtio_blk.rs` services read and write chains directly against guest RAM using scatter/gather `libc::preadv` and `libc::pwritev` without intermediate host scratch buffers. Ephemeral CoW disk clones (`!keep_disk`) skip `sync_data()` on `VIRTIO_BLK_T_FLUSH` and teardown, while `--keep-disk` runs preserve full flush durability.

## `virtio-net` user-space NAT (`0x0A00_8000`, Slot 2, SPI 18)

`cowsh` exposes `VIRTIO_ID_NET = 1` (`VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS | VIRTIO_F_VERSION_1`, `12`-byte virtio-net header, `2048`-byte frame limit, guest MAC `52:54:00:12:34:56`, gateway MAC `52:54:00:12:34:02`) with zero privileged Apple entitlements (`com.apple.vm.networking` is not required):

* **Default offline isolation:** Without `--net` or `-p`, `WakePacket` keeps `net = false`, `cowsh-init` brings `eth0` down (even across warm snapshots), and no `NetPump` host sockets are created.
* **Enabled networking (`--net` or `-p SPEC`):** `cowsh-init` configures `lo` and `eth0` at `10.0.2.15/24` with gateway `10.0.2.2` and DNS `10.0.2.3` via `AF_INET` `ioctl`s (no `AF_PACKET` required). `net_nat.rs` handles ARP, ICMP echo (`10.0.2.2` / `10.0.2.3`), DHCP, UDP forwarding (`MAX_UDP_FLOWS = 128`, DNS `10.0.2.3:53` proxied to host `/etc/resolv.conf` or `1.1.1.1`), non-blocking TCP sockets (`MAX_TCP_CONNS = 256`, translating `10.0.2.2 -> 127.0.0.1` for local host services), and `-p HOST:GUEST` localhost listeners.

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
