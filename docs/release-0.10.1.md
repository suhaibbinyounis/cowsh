# cowsh v0.10.1

Patch release focused on idle CPU efficiency, hot-path memory allocations, APFS disk space reclamation, and documentation clarity. Fully compatible with existing `0.10.0` snapshots (no snapshot rebuild required).

## Highlights

- **Adaptive WFI vCPU backoff**: Single-vCPU guests now sleep up to 50 ms on armed timers (10 ms unarmed), and SMP guests start at 250 µs for zero active/IPI latency before ramping smoothly (`250 µs -> 1 ms -> 4 ms -> 10 ms`) across consecutive idle WFIs. Reduces idle VM exits by ~40x to 200x; a 4 GiB Ubuntu microVM idles at **0.0% CPU** and **26.5 MiB host RSS** on Apple Silicon.
- **Event-driven audio, network, and GUI loops**: `virtio-snd` poll thread now blocks with `-1` timeout when silent (0 wakeups/sec), `virtio-net` relaxes to 500 ms when no host sockets are open (25x fewer wakeups), and the AppKit `NSEvent` loop backs off smoothly up to 50 ms when static while still waking immediately on any input event.
- **Zero-allocation FUSE & zero-copy audio handoff**: `virtio-fs` reuses a bounded request buffer across FUSE calls (shrinking after >256 KiB bursts), and `virtio-snd` strips the 4-byte TX header in-place without cloning PCM buffers.
- **APFS hole-punching (`DISCARD` / `WRITE_ZEROES`)**: `virtio-blk` now exposes `VIRTIO_BLK_F_DISCARD` and `VIRTIO_BLK_F_WRITE_ZEROES`, backed by macOS `fcntl(F_PUNCHHOLE)` on 4 KiB-aligned ranges so freed blocks inside persistent disks and Linux apps return immediately to APFS.
- **README & wiki hero refresh**: Leads with one-command Linux desktop apps on macOS (`cowsh pkg install ...`) and full stack transparency.

## Verification

- `./scripts/check-versions.sh`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --lib --bins` (113 unit tests passing)
- `cowsh bench`: 72.3 ms cold boot median, 13.8 ms CoW thaw median (11.4 ms min, n=100)
