# cowsh v0.9.0

## Highlights

- **Built-in Rootless Wayland-to-macOS GUI Host (`--gui` / `cowsh_sdk::GuiHost`):** Replaced the old XQuartz X11 bridge with a zero-dependency, zero-external-setup native GUI stack built directly into `cowsh`.
  - **Guest Wayland Compositor (`guest/cowsh-init/src/wayland.rs`):** Pure-Rust Wayland server on `/run/cowsh/wayland-0` supporting `wl_compositor`, `wl_shm` (`ARGB8888`/`XRGB8888` via `SCM_RIGHTS` + `mmap`), `xdg_wm_base` (`xdg_toplevel`, `xdg_popup`, `xdg_positioner`), `wl_seat` (`wl_pointer`, `wl_keyboard` with built-in US XKB keymap), `wl_output`, and `wl_data_device_manager` UTF-8 clipboard sync. Automatically starts `Xwayland :0 -rootless -noreset` if installed in the guest distro.
  - **VMM Transport (`cowsh_vmm::gui_proto`):** Compact binary GUI RPC over `virtio-vsock` (`VS_FRAME_GUI_C2H`, `VS_FRAME_GUI_H2C`) with chunked BGRA8888 frame strips, pointer/keyboard/scroll/resize/close events, and clipboard sync. `--gui` no longer requires `--net`.
  - **Native macOS Window Host (`cowsh_sdk::gui::GuiHost`):** Direct FFI to macOS `AppKit`, `CoreGraphics`, `Foundation`, and `objc` rendering frames via `CALayer.contents` and syncing `NSPasteboard`.
  - **Zero Impact on Non-GUI Runs:** Strictly gated behind `--gui` / `wake.gui`. Standard CLI runs, CoW snapshot thaws, and warm pool workers never initialize Cocoa, never flash a Dock icon, and incur 0 ms overhead.
- **Removed Old XQuartz / X11 Code (Breaking `cowsh-sdk` Change):** Removed `X11Target`, `parse_x11_display`, `resolve_host_x11_target`, and `GuiBridge` from `cowsh_sdk::app` (replaced by `cowsh_sdk::GuiHost`). `cowsh app` Spotlight `.app` bundle management remains intact.
- **Hardened `cowsh uninstall` Host Cleanup:** Stops running pools and `cowsh ide` sessions, force-removes read-only trees cleanly, removes generated `.app` bundles and `~/.ssh/config` hooks, and sweeps leftover temp/staging files.

## Verification

- `cargo fmt --all -- --check`
- `cargo fmt --manifest-path guest/cowsh-init/Cargo.toml -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo clippy --manifest-path guest/cowsh-init/Cargo.toml --target aarch64-unknown-linux-musl --all-targets -- -D warnings`
- `cargo test --workspace --lib --bins`
- `node wiki/build.mjs`
