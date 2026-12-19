# Contributing to `cowsh`

Thank you for your interest in contributing to `cowsh`. Bug reports, Linux app compatibility reports, documentation improvements, and pull requests are all welcome.

## Prerequisites

- **Hardware & OS:** Apple Silicon Mac (`arm64`) running macOS 15.0 or newer
- **Toolchain:** Rust (edition 2024, latest stable via `rustup`)
- **Docs site (optional):** Node.js 22+ (for rebuilding `wiki/dist`)

## Workspace Layout

`cowsh` is a 5-crate Rust workspace plus a static musl ARM64 guest init binary:

- `crates/cowsh-hv`: Safe Rust bindings to Apple's `Hypervisor.framework`
- `crates/cowsh-fdt`: Deterministic ARM64 Flattened Device Tree compiler
- `crates/cowsh-vmm`: ARM64 microVM engine, `COWSHST7` snapshots, VirtIO-MMIO v2 devices (`vsock`, `blk`, `net`, `fs`, `snd`), pure-Rust `ext4`, user-space NAT, and `CWPL v4` worker pool
- `crates/cowsh-sdk`: Embeddable Rust SDK, native macOS AppKit/CoreGraphics GUI host, `.app`/`.icns` bundler, OCI puller, `Cowfile` builder, `matrix`, `shim`, and `ide`
- `crates/cowsh-cli`: `cowsh` CLI binary and JSON-RPC 2.0 MCP server
- `guest/cowsh-init`: Static musl ARM64 PID 1 init binary and pure-Rust Wayland compositor
- `sdks/`: Zero-dependency Python and TypeScript SDK wrappers
- `wiki/`: Documentation source (`wiki/content/*.md`) and static site builder (`wiki/build.mjs`)

## Development Workflow

1. Fork the repository and create a feature branch from `main`.
2. Build and sign the binary locally when testing live microVMs:

```bash
cargo build --release
codesign --entitlements entitlements.plist --force -s - target/release/cowsh
./target/release/cowsh doctor
```

3. Run all required checks before opening a pull request:

```bash
./scripts/check-versions.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --bins
```

4. If your change affects user-facing CLI flags, behavior, or architecture, update the corresponding documentation in `README.md` and `wiki/content/*.md`, then rebuild and verify the docs site:

```bash
npm --prefix wiki ci
node wiki/build.mjs
```

## Design Guidelines

- **Minimal dependencies:** Keep the workspace lean (`libc`, `serde`, and `serde_json` at the workspace level). Please open an issue before introducing any new Cargo dependency.
- **Zero host setup:** Features must work without requiring Docker Desktop, QEMU, XQuartz, PulseAudio, or root privileges.
- **Zero overhead on non-GUI CLI paths:** Keep GUI/AppKit and audio initialization strictly lazy and gated behind `--gui`.
- **Snapshot compatibility:** Avoid breaking `COWSHST7` or `CWPL v4` compatibility unnecessarily; bump format constants and update tests when schema changes are intentional.

## Security Issues

Please do not report security vulnerabilities through public issues. Follow the private reporting process in [SECURITY.md](SECURITY.md).

## License

By contributing to `cowsh`, you agree that your contributions will be licensed under the Apache License, Version 2.0 (see [LICENSE](LICENSE)).
