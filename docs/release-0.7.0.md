# cowsh v0.7.0

## Highlights

- **Live Host Directory Mounts (`virtio-fs` / `--mount`):** Added an in-VMM VirtIO-MMIO v2 `virtio-fs` device (slot 3, IRQ 51) with a FUSE v7.31 backend, strict host root confinement, read-only (`:ro`) enforcement (`EROFS`), and dynamic thaw-time directory attachment on sub-millisecond snapshots. Exposed via `--mount HOST:GUEST[:ro]` in `cowsh-cli` and `HostMount` in `cowsh-sdk`, while keeping full backward compatibility with existing `COWSHST7` snapshots.
- **Transparent macOS `PATH` Shims (`cowsh shim`):** Added `cowsh shim add|list|rm|path|exec` to generate native POSIX `/bin/sh` wrappers under `$COWSH_HOME/shims/` that invoke Linux tools inside a snapshot with automatic `$PWD` `virtio-fs` live-mounting and host-to-guest absolute path rewriting (including macOS `/var` <-> `/private/var`, `/tmp` <-> `/private/tmp`, symlinked workspaces, and `--flag=/path` arguments).
- **IDE Remote-SSH Bridge (`cowsh ide`):** Added `cowsh ide up|list|down|ssh-config` to launch a live `virtio-fs`-mounted Linux microVM with auto-generated Ed25519 keys, localhost SSH port forwarding (`sshd` or `dropbear`), a managed `$COWSH_HOME/ide/ssh_config` with idempotent `~/.ssh/config` `Include`, and optional `--open vscode|cursor|zed` direct editor launch.
- **Base Kernel `CONFIG_VIRTIO_FS=y`:** Updated `guest/kernel/build-kernel.sh` to enforce `CONFIG_FUSE_FS` and `CONFIG_VIRTIO_FS` in the ARM64 Linux 6.12.11 kernel build.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `COWSH_REQUIRE_E2E=1 cargo test --workspace`
- `node wiki/build.mjs`
