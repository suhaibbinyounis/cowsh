# cowsh v0.10.0

## Highlights

- **Zero-setup Linux audio (`virtio-snd`):** Added a VirtIO 1.2 Sound MMIO device (Slot 4, IRQ 52) with `CONFIG_SND_VIRTIO=y` in the `base-0.10.2` ARM64 Linux kernel, bridged to macOS `AudioToolbox` `AudioQueue` on a dedicated lazily-spawned `cowsh-audio` worker thread with a `CarbonCore` preflight guard and generation-tagged TX completions. Strictly gated behind `--gui` with zero overhead on non-GUI runs.
- **Native Retina 2x HiDPI graphics:** Propagated macOS `backingScaleFactor` to the guest Wayland compositor, added `wl_surface.enter(wl_output)`, `wp_viewporter` v1 (`wp_viewport.set_destination`), `wl_subcompositor` + `zxdg_decoration_manager_v1` subsurface tree compositing, and 1:1 HiDPI subsurface blitting.
- **Native macOS fullscreen & responsive frame pacing:** Added `xdg_toplevel.set_fullscreen` / `GuiC2h::SetFullscreen` native macOS fullscreen sync, dirty-strip delta encoding, 60 Hz pacing, bounded host drain, hardened guest Wayland compositor error handling, and accurate pointer scaling across popups.
- **Base image auto-refresh fix:** Fixed `resolve_base_images` in the CLI so pinned base bundle upgrades (`base-0.10.2`) refresh automatically.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Guest `cowsh-init` `cargo fmt --check` and `cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings`
- End-to-end 1h25m Firefox `--gui` session on Apple Silicon (Retina 2x HiDPI, fullscreen, and YouTube audio/video with zero crashes)
