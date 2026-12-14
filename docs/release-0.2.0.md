# cowsh v0.2.0 Release Gates

The `0.2.0` release advances `cowsh` from Milestone 001 (dual-PL011 UART) to Milestone 002 (VirtIO-MMIO `virtio-vsock` + APFS `clonefile(2)` writable `ext4` disks on `virtio-blk`) while keeping M1 dual-UART compatibility.

## Required before tagging `v0.2.0`

- [x] Run `make fmt`, `make clippy`, `guest/cowsh-init` `cargo fmt --check`, and `guest/cowsh-init` `cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings`.
- [x] Run `make test` and verify workspace unit + integration suites pass (`cowsh-cli`, `cowsh-fdt`, `cowsh-hv`, `cowsh-vmm`, `m1_vcpu_smoke`, `m1_thaw_e2e`, `m2_vsock_e2e`, `m2_blk_e2e`, `pool_e2e`).
- [x] Run `COWSH_REQUIRE_E2E=1 COWSH_REQUIRE_M2=1 make test-e2e` on Apple Silicon hardware with `kern.hv_support=1` and the Linux `6.12.11` kernel + updated `cowsh-init` initramfs (`make image`) — hosted CI runners reporting `kern.hv_support=0` validate build/unit/kernel-image generation, not live Hypervisor execution.
- [x] Run `COWSH_REQUIRE_M2=1 make test-release-pool` against the signed optimized release binary on that same HV-capable hardware.
- [x] Verify M1 kernel backwards compatibility (`COWSH_REQUIRE_E2E=1 COWSH_KERNEL=build/Image.m1`) on `m1_thaw_e2e` and `pool_e2e`.
- [x] Verify CI-reproducible Linux `6.12.11` + `cowsh-init` `cowsh-base-arm64.tar.gz` artifact from `.github/workflows/build-base-image.yml` and branch CI kernel build in `.github/workflows/ci.yml`.
- [x] Align `README.md`, `DESIGN.md`, `docs/pool-protocol.md`, and `docs/resource-lifecycle.md` with `COWSHST6`, `CWPL` v4, `virtio-vsock`, `virtio-blk`, and explicit hosted-CI vs live-HV testing boundaries.
- [x] Refresh Apple M4 serial benchmark dataset (`make bench-update`) and record `latest-interleaved.csv` + metadata.
- [x] Publish the M2 base image (`base-0.2.0` tag via `build-base-image.yml`, `cowsh-base-arm64.tar.gz` SHA-256 `5a795e29d4b0740170b3ff056b320de9aa2f3f9d66b74904aa0ab6f7e7c95035`) and pin `DEFAULT_BASE_URL` / `DEFAULT_BASE_SHA256` in `crates/cowsh-cli/src/fetch.rs`.
- [x] Bump workspace version (`0.2.0-dev` -> `0.2.0`), tag `v0.2.0` on `main`, and verify the `release.yml` signed `cowsh-darwin-arm64.tar.gz` asset + checksum.

## State and disk isolation acceptance

- Every thaw and pool dispatch creates an independent `Hypervisor.framework` VM, `MAP_PRIVATE` RAM mapping, and (for disk snapshots) an unlinked APFS `fclonefileat(2)` copy of `base.ext4` unless `--keep-disk` is requested.
- Guest `/init` reseeds `/dev/urandom` (`RNDADDENTROPY`) and sets `CLOCK_REALTIME` before spawning user commands, and syncs/unmounts `/mnt` (and chroot bind mounts) before closing the control channel.
- Symlinked snapshot components (including `base.ext4`) and manifest/state digest mismatches are rejected before VM execution.
