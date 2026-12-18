# cowsh v0.10.0

## Highlights

- **One-command Linux GUI app installer (`cowsh apt|apk|dnf|flatpak install`):** Install Linux desktop apps straight into macOS `/Applications` with a single command (`cowsh apt install kolourpaint`, `cowsh apk install firefox`, `cowsh dnf install gimp`, `cowsh flatpak install org.gimp.GIMP`). `cowsh` auto-provisions a GUI-ready `4096 MiB` / `4 vCPU` snapshot, installs multilingual Noto and emoji fonts, conditionally installs matching Qt5/Qt6 Wayland plugins (`qtwayland5`, `qt6-wayland`, `qt5-qtwayland`, `qt6-qtwayland`) and Alpine `bash` when needed, extracts the app's PNG icon into `Contents/Resources/AppIcon.icns`, and creates a Spotlight-indexable `.app` bundle.
- **Persistent vs. ephemeral app state (`--persist`, `--ephemeral`, `cowsh app reset`):** Installed apps default to `--persist` (per-app `$HOME` and XDG config/data/cache stored under `~/.cowsh/apps/<slug>/home` while the Linux rootfs stays Copy-on-Write). Pass `--ephemeral` for a fresh clean session on every launch, or run `cowsh app reset <slug>` anytime to wipe saved state. `cowsh app launch|reset|rm` also matches apps by slug, display name, or reverse-DNS short tail, and non-TTY launches write diagnostics to `~/.cowsh/apps/<slug>/launch.log`.
- **Zero-setup Linux audio (`virtio-snd`):** Added a VirtIO 1.2 Sound MMIO device (Slot 4, IRQ 52) with `CONFIG_SND_VIRTIO=y` in the `base-0.10.2` ARM64 Linux kernel, bridged to macOS `AudioToolbox` `AudioQueue` on a dedicated lazily-spawned `cowsh-audio` worker thread with a `CarbonCore` preflight guard and generation-tagged TX completions. Strictly gated behind `--gui` with zero overhead on non-GUI runs.
- **Native Retina 2x HiDPI graphics & fullscreen:** Propagated macOS `backingScaleFactor` to the guest Wayland compositor, added `wl_surface.enter(wl_output)`, `wp_viewporter` v1 (`wp_viewport.set_destination`), `wl_subcompositor` + `zxdg_decoration_manager_v1` subsurface tree compositing, 1:1 HiDPI subsurface blitting, `xdg_toplevel.set_fullscreen` native macOS fullscreen sync, dirty-strip delta encoding, and 60 Hz frame pacing.
- **VirtIO-fs root ownership & automatic snapshot refresh:** Mapped VirtIO-fs reported `uid`/`gid` to `0:0` inside the guest so root-run Linux desktop apps (Firefox, Chromium, git) accept mounted host directories cleanly, and added automatic disk-preserving snapshot refresh when upgrading across VMM versions.
- **Base image auto-refresh fix:** Fixed `resolve_base_images` in the CLI so pinned base bundle upgrades (`base-0.10.2`) refresh automatically.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- Guest `cowsh-init` `cargo fmt --check` and `cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings`
- End-to-end Apple Silicon GUI verification: Firefox (Alpine, 1h25m Retina 2x + fullscreen + YouTube audio), Remmina (Alpine), and KolourPaint (Debian Qt/KDE), plus clean `cowsh app reset` and `cowsh apk/apt remove` roundtrips.
