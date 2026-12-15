# Release 0.4.1

`v0.4.1` follows `v0.4.0` with default snapshot selection, complete uninstall and snapshot-removal cleanup, and faster Linux distro and `ext4` packing ergonomics.

## Highlights

- **Default snapshot selection (`cowsh distro use <name>`, `cowsh snapshot default [name|--reset]`):**
  - Persists the active default snapshot in `$COWSH_HOME/default-snapshot` so `cowsh`, `cowsh -c`, and `cowsh pool start|status|stop|exec` use it directly without repeating `-d` / `-s`.
  - Explicitly passing `-s default` or `-d <name>` overrides the active default for a single command.
  - Removing the active default snapshot via `cowsh distro rm` or `cowsh snapshot rm` automatically resets the default back to `default`.
  - Displayed in `cowsh distro list` (`yes (default)`), `cowsh snapshot list`, and `cowsh doctor`.
- **Complete uninstall and removal cleanup:**
  - `cowsh --uninstall` forcefully clears read-only files/directories inside `$COWSH_HOME`, sweeps `$TMPDIR` runtime staging entries (`cowsh-oci-*`, `cowsh-update-*`, `cowsh-resize-stage-*`, `cowsh-disk-*`), removes leftover binary staging files (`.cowsh.update.*`, `.cowsh.tmp.*`), and prints a Homebrew Cellar notice when installed under Homebrew.
  - `cowsh distro rm` and `cowsh snapshot rm` stop and clean up per-snapshot pool artifacts (`pool-<name>.sock`/`.pid`/`.lock`/`.start.lock`/`.log`) and leftover atomic staging/trash directories.
- **Distro and `ext4` performance optimizations:**
  - `prepare_distro_rootfs` writes lean non-interactive `apt` defaults (`APT::Install-Recommends "false"`, `APT::Install-Suggests "false"`, `Dpkg::Options` non-interactive conf defaults, and `APT::Sandbox::User "root"`).
  - `cowsh-init` normalizes unknown forwarded `LANG`/`LC_ALL` values to `C.UTF-8` in `ChrootRootfs` mode and sets `DEBIAN_FRONTEND=noninteractive` on non-interactive runs.
  - `Ext4Builder::populate_file` uses contiguous block allocation with a reusable 256 KiB copy buffer and a 0-byte fast path.

## Release gates

- [x] `cargo fmt --all -- --check`
- [x] `cargo clippy --workspace --all-targets -- -D warnings`
- [x] `cargo test --workspace --lib --bins`
- [x] `cargo test -p cowsh-cli --test self_manage_e2e`
- [x] Release build (`cargo build --release -p cowsh-cli`) signed with `scripts/sign.sh`
- [ ] Tag `v0.4.1` to trigger `.github/workflows/release.yml` (publishes `cowsh-darwin-arm64.tar.gz`, `.sha256`, and updated `Formula/cowsh.rb`)
