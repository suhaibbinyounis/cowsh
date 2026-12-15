# cowsh v0.8.0

## Highlights

- **X11 GUI Display Forwarding (`--gui` / `GuiBridge`):** Added a pure-Rust, zero-dependency in-process X11 display bridge (`cowsh_sdk::app::GuiBridge`) that binds `127.0.0.1:(6000 + D)` (`D` in `10..=99`), injects `DISPLAY=10.0.2.2:<D>` into both cold-boot and thawed guests, and bidirectionally proxies guest X11 connections over `cowsh`'s `10.0.2.2` NAT gateway to macOS XQuartz's launchd Unix domain socket (`$DISPLAY` or `/tmp/.X11-unix/X0`) without requiring XQuartz TCP listening.
- **Native macOS `.app` Launchers (`cowsh app`):** Added `cowsh app sync|add|list|launch|rm` to scan FreeDesktop `/usr/share/applications/*.desktop` entries inside any frozen Linux snapshot (stripping `%f`/`%F`/`%u`/`%U` field codes and skipping `NoDisplay`/`Hidden`) or register manual commands, generating Spotlight-indexable macOS `.app` bundles under `~/Applications/cowsh Apps/` (overridable via `--dir` or `COWSH_APPS_DIR`). Each bundle mounts `$HOME` at `/host-home` over `virtio-fs` and automatically rewrites host file arguments into `/host-home/...`.
- **Tests & Documentation:** Added 4 unit tests in `cowsh_sdk::app`, CLI parser tests in `cowsh-cli::args`, a real E2E test (`crates/cowsh-cli/tests/m5_app_e2e.rs`) executing a generated `.app/Contents/MacOS/launcher` against a host `$HOME` file over `virtio-fs`, and updated the `wiki/` reference pages (`cli.md`, `sdk.md`, `storage-and-networking.md`).

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `COWSH_REQUIRE_E2E=1 cargo test --workspace`
- `node wiki/build.mjs`
