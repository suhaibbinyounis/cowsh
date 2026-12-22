SHELL := /bin/zsh
ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
BIN_RELEASE := $(ROOT)/target/release/cowsh
BIN_DEBUG := $(ROOT)/target/debug/cowsh

.PHONY: all build debug sign macos-app macos-dmg test test-smoke test-e2e test-release-pool bench bench-update fmt clippy guest-init image clean

all: build

build:
	cargo build --release -p cowsh
	./scripts/sign.sh $(BIN_RELEASE)

macos-app:
	./macos/build.sh

macos-dmg: build
	./macos/build.sh --dmg

debug:
	cargo build -p cowsh
	./scripts/sign.sh $(BIN_DEBUG)

sign:
	./scripts/sign.sh $(BIN_RELEASE)

guest-init:
	cd guest/cowsh-init && cargo build --release --target aarch64-unknown-linux-musl

image: guest-init
	./guest/rootfs/build-initramfs.sh

test:
	cargo test --workspace

test-smoke:
	cargo test -p cowsh-vmm --test m1_vcpu_smoke

test-e2e:
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh-vmm --test m1_thaw_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh-vmm --test m2_vsock_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh-vmm --test m2_blk_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh-vmm --test m5_virtio_fs_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh-sdk --test sdk_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test pool_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test self_manage_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m3_diff_commit_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m3_warm_freeze_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m3_smp_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m3_net_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m4_matrix_cowfile_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m5_app_e2e -- --nocapture
	COWSH_REQUIRE_E2E=1 cargo test -p cowsh --test m5_shim_e2e -- --nocapture

test-release-pool: build
	COWSH_REQUIRE_E2E=1 COWSH_TEST_BIN="$(BIN_RELEASE)" COWSH_TEST_SKIP_FAULT_INJECTION=1 cargo test -p cowsh --test pool_e2e -- --nocapture

bench: build
	./scripts/bench.sh

bench-update: build
	./scripts/bench.sh --update-readme

fmt:
	cargo fmt --all --check
	cd guest/cowsh-init && cargo fmt --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings
	cd guest/cowsh-init && cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings

clean:
	cargo clean
	cd guest/cowsh-init && cargo clean
	rm -rf build/
