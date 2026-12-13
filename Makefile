SHELL := /bin/zsh
ROOT := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
BIN_RELEASE := $(ROOT)/target/release/cowsh
BIN_DEBUG := $(ROOT)/target/debug/cowsh

.PHONY: all build debug sign test test-smoke test-e2e bench bench-update fmt clippy guest-init image clean

all: build

build:
	cargo build --release -p cowsh-cli
	./scripts/sign.sh $(BIN_RELEASE)

debug:
	cargo build -p cowsh-cli
	./scripts/sign.sh $(BIN_DEBUG)

sign:
	./scripts/sign.sh $(BIN_RELEASE)

guest-init:
	cd guest/cowsh-init && cargo build --release --target aarch64-unknown-linux-musl

image: guest-init
	./guest/rootfs/build-initramfs.sh

test:
	cargo test --workspace

bench: build
	./scripts/bench.sh

bench-update: build
	./scripts/bench.sh --update-readme

fmt:
	cargo fmt --all --check
	cd guest/cowsh-init && cargo fmt --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

clean:
	cargo clean
	cd guest/cowsh-init && cargo clean
	rm -rf build/
