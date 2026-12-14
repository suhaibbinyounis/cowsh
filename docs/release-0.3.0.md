# cowsh v0.3.0 Release Gates

`0.3.0` delivers Milestone 003 on top of the M1 dual-UART fallback and M2 `virtio-vsock` / `virtio-blk` + APFS `clonefile(2)` foundation:

- **Embeddable `cowsh-sdk` crate** separating store/fetch/pool/VMM execution (`Cowsh`, `Store`, `PoolClient`) from `cowsh-cli`.
- **Snapshot format `COWSHST7` (`format_version = 7`, `device_layout_version = 4`)** supporting `1..=8` vCPUs and VirtIO-MMIO `virtio-net` state alongside PL011, `virtio-vsock`, and `virtio-blk`.
- **Pure-Rust `ext4` inspection & branching (`cowsh diff`, `cowsh snapshot commit`, `cowsh disk discard`)** for `--keep-disk` APFS clones without external `e2fsprogs`/`mount` dependencies.
- **Warm runtime snapshots (`cowsh freeze --from-running` & `--from-snapshot BASE`)** preserving live RAM processes, page cache, and writable disk state across interactive or scripted setup.
- **Multi-vCPU SMP (`--cpus 1..=8`)** across `cold` and frozen snapshots using PSCI `CPU_ON` / `CPU_OFF` / `AFFINITY_INFO` and GICv3 redistributors.
- **User-space NAT networking (`virtio-net`, `--net`, `-p/--publish HOST:GUEST`)** on VirtIO-MMIO slot 2 (`0x0A00_8000`, SPI 18 / INTID 50) with default offline isolation and zero elevated entitlements.
- **Self-management & Homebrew packaging** (`cowsh update`, `cowsh uninstall`, `Formula/cowsh.rb`).

## Required before tagging `v0.3.0`

- [x] Run `make fmt`, `make clippy`, `guest/cowsh-init` `cargo fmt --check`, and `guest/cowsh-init` `cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings`.
- [x] Run `make test` across `cowsh-hv`, `cowsh-fdt`, `cowsh-vmm`, `cowsh-sdk`, and `cowsh-cli` (unit + integration suites).
- [x] Run `COWSH_REQUIRE_E2E=1 COWSH_REQUIRE_M2=1 make test-e2e` on Apple Silicon (`kern.hv_support=1`) including `m3_diff_commit_e2e`, `m3_warm_freeze_e2e`, `m3_smp_e2e`, `m3_net_e2e`, `sdk_e2e`, `self_manage_e2e`, and `pool_e2e`.
- [x] Run `COWSH_REQUIRE_M2=1 make test-release-pool` against the signed release binary.
- [x] Publish M3 base bundle (`base-0.3.0` via `build-base-image.yml` with `CONFIG_NETDEVICES=y`, `CONFIG_NET_CORE=y`, `CONFIG_VIRTIO_NET=y`, and updated `cowsh-init`, SHA-256 `5d0372736328720aa8ecc02ea3f0bca80a9619ddc407fb8c6dde1e3e90a32cb6`) and pin `DEFAULT_BASE_URL` / `DEFAULT_BASE_SHA256` in `crates/cowsh-sdk/src/fetch.rs`.
- [x] Refresh Apple M4 serial benchmark dataset (`make bench-update`) and verify `npm --prefix wiki run build`.
- [x] Tag `v0.3.0` on `main` (`a0da3c5`) and verify `release.yml` assets (`cowsh-darwin-arm64.tar.gz`, `.sha256`, and `cowsh.rb`).
