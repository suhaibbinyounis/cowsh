# cowsh v0.10.2

Native macOS Control Center & Menu Bar App (`Cowsh.app`), self-contained `.dmg` installer, 6 additional built-in Linux distros (12 total), and Wayland `wl_seat` compatibility fix for `mpv`. Fully compatible with existing `0.10.x` snapshots.

## Highlights

- **Self-Contained `Cowsh.app` & `.dmg` Installer (`Cowsh-darwin-arm64.dmg`):** Native SwiftUI + AppKit Control Center and menu bar app bundling the signed `cowsh` ARM64 microVM engine (`com.apple.security.hypervisor`). Drag `Cowsh.app` to `Applications` and run Linux distros and GUI apps with zero Rust, Cargo, or Homebrew installation required.
- **Full Visual Control Center:** Live CPU (% of total Mac capacity & cores), RAM, APFS disk footprint, running process manager, warm pool controls, Linux App Store with ARM64 compatibility pre-flight checks, host `PATH` shims, Remote-SSH IDE launcher, visual `Cowfile` builder, parallel `matrix` runner, one-click MCP setup, `cowsh bench`, snapshot verification & repair, auto/manual updates, `⌘K` Command Palette, and `⌘,` Settings.
- **12 Built-In ARM64 Linux Distros:** Added `kali`, `void`, `alma`, `centos`, `amazon`, and `oracle` alongside `alpine`, `ubuntu`, `debian`, `fedora`, `rocky`, and `opensuse`.
- **Wayland `wl_seat` Fix (`mpv` & Strict Clients):** Fixed `wl_seat` listener/capability handling in `guest/cowsh-init/src/wayland.rs` so `mpv` and other strict Wayland clients launch cleanly without `listener function for opcode 1 of wl_seat is NULL`.
- **Docs & Website Updates:** Added real `Cowsh.app` screenshots and `.dmg` download instructions to `README.md` and `cowsh.suhaib.in`.

## Verification

- `./scripts/check-versions.sh`
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (113 unit tests passing)
- `make macos-dmg` + `codesign --verify --deep --strict dist/Cowsh.app`
- `node wiki/build.mjs`
