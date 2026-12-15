# Release 0.4.0

`v0.4.0` adds first-class Linux distro workflows, host directory sharing, zero-dependency OCI image import, pure-Rust `ext4` directory import and resize, a native JSON-RPC 2.0 MCP server, and higher NAT concurrency limits on top of `v0.3.0`.

## Highlights

- **First-class Linux distros (`cowsh distro`, `-d`/`--distro`, `--persist`):**
  - Curated `linux/arm64` presets: `alpine` (`alpine:3.21`), `ubuntu` (`ubuntu:24.04`), `debian` (`debian:12-slim`), `fedora` (`fedora:41`), `rocky` (`rockylinux:9`), and `opensuse` (`opensuse/tumbleweed:latest`).
  - Automatic rootfs compatibility preparation (`APT::Sandbox::User "root";` for Debian/Ubuntu, `/etc/hosts`, sticky `/tmp`, `/root`).
  - `--persist` auto-commits APFS CoW disk clones back into the snapshot on exit `0` via child-process `snapshot commit`, and discards writes on non-zero exit.
  - Guest `cowsh-init` ergonomics: `/dev/shm` mount & bind-mount, unconditional `lo` up even offline, `/mnt/etc/hosts`, interactive `bash`/`ash` preference, and `TERM=xterm-256color` / `LANG=C.UTF-8` defaults.
- **Zero-dependency OCI Registry v2 import (`cowsh freeze --image`):**
  - Pulls `linux/arm64` manifests from Docker Hub, GHCR, and Quay with Bearer token auth and OCI `.wh.*` / `.wh..wh..opq` whiteout handling directly into sparse `ext4`.
- **Host directory sharing & pure-Rust `ext4` tooling:**
  - `-v HOST:GUEST[:ro]` syncs host directories into guests and diffs changes back to the host on exit (unless `:ro`).
  - `cowsh disk import SRC_DIR DEST.ext4 [--size MB]` and `cowsh disk resize PATH --size MB`.
- **Native MCP stdio server (`cowsh mcp`):**
  - Exposes `cowsh_exec`, `cowsh_list_snapshots`, and `cowsh_pool_status` over JSON-RPC 2.0 (`2024-11-05`) for AI agents and IDE clients.
- **Networking & pool reliability:**
  - Raised user-space NAT limits (`512` TCP connections, `256` UDP flows, `1024` RX queue) with optional `COWSH_TRACE_NET=1` diagnostics.
  - Trusted pool-worker snapshot opening (avoiding redundant SHA-256 hashing on warm worker spawn) and TFTP WRQ retransmission resilience in `m3_net_e2e`.
  - Guest kernel config updated with `CONFIG_FUSE_FS=y` and `CONFIG_VIRTIO_FS=y` ahead of `base-0.4.0`.

## Release gates

- [x] `cargo fmt --all` and `cargo clippy --workspace --all-targets -- -D warnings` clean
- [x] Workspace unit tests passing (`cowsh-hv`, `cowsh-fdt`, `cowsh-vmm`, `cowsh-sdk`, `cowsh-cli`)
- [x] `guest/cowsh-init` checks cleanly for `aarch64-unknown-linux-musl`
- [x] Signed release binary (`target/release/cowsh`) passes live Apple M4 `--persist` commit/discard smoke test and `cowsh distro list`
- [x] Wiki (`wiki/dist`) builds cleanly via `npm --prefix wiki run build`
- [ ] Optional: Tag `base-0.4.0` to publish updated Linux `6.12.11` (`CONFIG_VIRTIO_FS=y`) + `cowsh-init` bundle, then pin its SHA-256 in `crates/cowsh-sdk/src/fetch.rs`
- [ ] Tag `v0.4.0` to trigger `.github/workflows/release.yml` (publishes `cowsh-darwin-arm64.tar.gz`, `.sha256`, and updated `cowsh.rb`)
