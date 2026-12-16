# cowsh v0.9.1

## Highlights

- **Pinned `base-0.5.0` Guest Initramfs (Built-in Wayland Server):** Updated `DEFAULT_BASE_URL` and `DEFAULT_BASE_SHA256` in `cowsh_sdk::fetch` to `base-0.5.0`, which ships the updated `cowsh-init` with `WAKE_MODE_GUI_BIT` (`0x40`) support and the pure-Rust Wayland server (`/run/cowsh/wayland-0`).
- **Automatic Base Image Refresh on Upgrade:** `ensure_base_images` now records a `BUNDLE_SHA256` marker in `$COWSH_HOME/kernels/linux-arm64/` and automatically updates cached kernels/initramfs when the pinned base image changes (falling back cleanly to the existing cached bundle if offline).

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --lib --bins`
- `node wiki/build.mjs`
