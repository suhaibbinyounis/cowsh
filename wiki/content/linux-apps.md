---
title: Linux Apps & Native GUI
subtitle: Install Linux desktop apps straight into macOS /Applications in one command, with Retina 2x HiDPI windows, native fullscreen, and zero-setup audio.
keywords: [Linux apps, GUI, Wayland, Xwayland, apt, apk, dnf, flatpak, Applications, icns, Retina, HiDPI, fullscreen, virtio-snd, audio, persist, ephemeral]
related:
  - macos-integration | Mounts, Shims & IDE
  - architecture | Architecture & Stack
  - cli | CLI & Environment
---

## One-Command Linux App Installer

Install Linux GUI apps directly into macOS `/Applications` using standard Linux package managers (`apt`, `apk`, `dnf`, or `flatpak`). No XQuartz, no `xhost`, no PulseAudio, and no manual VM setup.

```bash
# Debian / Ubuntu (apt)
cowsh apt install kolourpaint
cowsh apt install meld

# Alpine Linux (apk)
cowsh apk install firefox
cowsh apk install remmina

# Fedora (dnf)
cowsh dnf install gimp

# Flathub (flatpak)
cowsh flatpak install org.libreoffice.LibreOffice
```

Once installed, open the app from **Spotlight**, **Finder (`/Applications`)**, or your terminal:

```bash
open "/Applications/KolourPaint.app"
cowsh app launch kolourpaint
```

### What Happens Automatically

When you run `cowsh apt|apk|dnf|flatpak install <pkg>`, `cowsh` handles the entire Linux desktop setup for you:

1. **Auto-provisions a GUI-ready snapshot:** If the target distro snapshot (`debian`, `alpine`, `fedora`, or `debian` with Flathub for `flatpak`) does not exist yet, `cowsh` creates a `4096 MiB` RAM / `4 vCPU` snapshot (`8 GiB` sparse ext4 for Alpine, `16 GiB` for Debian/Fedora) automatically. If an existing disk-backed snapshot was frozen by an older `cowsh` version, `cowsh` refreshes it in place while preserving its disk.
2. **Installs fonts, certs, and toolkit/GL bridges:** Automatically adds `ca-certificates`, multilingual Noto and emoji fonts, and `librsvg2-bin` (`rsvg-convert` / `librsvg2-tools`) for SVG icon rendering. On Alpine, installs `bash` so `.desktop` wrapper scripts (`#!/usr/bin/env bash`) launch cleanly. Whenever Qt5 or Qt6 GUI libraries are installed, `cowsh` conditionally installs the matching Wayland platform plugin (`qtwayland5` / `qt6-wayland` on Debian/Ubuntu, `qt5-qtwayland` / `qt6-qtwayland` on Alpine and Fedora). Whenever OpenGL/SDL libraries are installed, `cowsh` conditionally installs Mesa software EGL/GLES (`libegl1`, `libegl-mesa0`, `libgles2` on Debian/Ubuntu; `mesa-egl`, `mesa-gles`, `mesa-dri-gallium` on Alpine; `mesa-libEGL`, `mesa-libGLES`, `mesa-dri-drivers` on Fedora), sets `LIBGL_ALWAYS_SOFTWARE=1`, and includes `/usr/local/games` and `/usr/games` on `PATH`.
3. **Extracts real `.icns` app icons:** Scans the guest's `.desktop` entries, finds the highest-resolution PNG (`512x512` down to `32x32`), SVG (`scalable/apps/*.svg`, rasterized to `512x512` PNG via `rsvg-convert`, ImageMagick, or `GdkPixbuf`), XPM, or symlinked/theme fallback icon (up to 2 MiB), packs it into `Contents/Resources/AppIcon.icns`, touches the `.app` bundle mtime so Finder refreshes immediately, and writes a native macOS `.app` bundle to `/Applications` (falling back to `~/Applications/cowsh Apps` if `/Applications` is not writable, or the path set by `--dir` / `COWSH_APPS_DIR`).
4. **Commits atomically:** Commits the installed packages back into the snapshot so every launch restores in milliseconds.

## Persistent vs. Ephemeral App State

By default, every app installed with `cowsh apt|apk|dnf|flatpak install` uses **`--persist`** mode:

- **Persistent (default):** Each app gets its own isolated home directory on macOS at `~/.cowsh/apps/<slug>/home`, mounted into the guest via `virtio-fs` and wired to `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME`. Logins, bookmarks, themes, and preferences survive across launches while the Linux root filesystem stays strictly Copy-on-Write.
- **Ephemeral (`--ephemeral`):** Pass `--ephemeral` during install (or `cowsh app sync` / `cowsh app add`) to launch a brand-new, stateless Copy-on-Write session every single time. Ideal for disposable browsing or testing untrusted files.

```bash
# Disposable browser: every launch starts completely clean
cowsh apk install firefox --ephemeral

# Wipe saved state for any persistent app anytime
cowsh app reset firefox
```

## Managing Installed Apps

```bash
# Search a distro's package index without installing
cowsh apt search editor
cowsh apk search terminal

# List all registered macOS app launchers and their state mode
cowsh app list

# Launch, reset state, or remove by slug, display name, or short reverse-DNS name
cowsh app launch remmina
cowsh app reset remmina
cowsh app rm remmina

# Uninstall packages from the snapshot and automatically prune orphaned .app bundles
cowsh apt remove kolourpaint
cowsh apk remove firefox remmina

# Sync .desktop apps already installed inside a snapshot, or add a custom command
cowsh app sync debian --prune
cowsh app add "weston-terminal" --name "Linux Terminal" -d debian

# Diagnose, repair missing GUI runtime deps, view logs, or override launch backend
cowsh app doctor firefox
cowsh app repair firefox            # or: cowsh app repair --all
cowsh app logs firefox -n 80        # or: cowsh app logs firefox --clear
cowsh app launch firefox --x11      # force Xwayland (--wayland, --no-sandbox, --software-gl, -v)
```

> [!NOTE]
> **Safe `/Applications` cleanup:** Every `cowsh`-generated `.app` bundle embeds a `# cowsh-app v1` marker in `Contents/MacOS/launcher`. `cowsh app rm`, `cowsh <pm> remove`, and `cowsh uninstall` strictly verify that marker and never modify or delete non-`cowsh` applications in `/Applications`.

> [!TIP]
> **Built-in GUI compatibility & crash alerts:** `cowsh` automatically configures Wayland-to-X11 fallback (`GDK_BACKEND=wayland,x11`, `QT_QPA_PLATFORM='wayland;xcb'`, `SDL_VIDEODRIVER=wayland,x11`), Mesa software GL (`llvmpipe`/`cairo`/WebKit/Qt/Electron), D-Bus (`dbus-run-session`), `/etc/machine-id`, `.desktop` `Path=` working directories, Chromium/Electron `--no-sandbox`, and VLC root fallback. If an app launched from Spotlight or Finder exits immediately with an error, macOS shows a crash dialog with the log tail and recovery commands — or open the `…` menu on any app card in **`Cowsh.app`** for one-click **Diagnose**, **Repair GUI Runtime**, **View Launch Log**, or **Launch with X11**.

## One-Off `--gui` Sessions

You can run any Linux GUI command directly from the terminal without creating an `.app` bundle:

```bash
cowsh -d debian --gui -c "weston-terminal"
cowsh -d alpine --gui --net -c "firefox"
```

### Why `apt`, `apk`, `dnf`, and `flatpak` (and Not `snap`)?

Snap (`snapd`) requires `systemd` as PID 1, squashfs loop mounts, and AppArmor confinement, which conflicts with `cowsh`'s minimal millisecond `cowsh-init` microVM design. Use `cowsh apt`, `cowsh apk`, `cowsh dnf`, or `cowsh flatpak` for fast, clean native installs.

## How Linux GUI Apps & Audio Work Under the Hood

`cowsh` does **not** run XQuartz, VNC, RDP, or a remote desktop server. Everything is built directly into the Rust VMM (`cowsh-vmm`), guest init (`cowsh-init`), and macOS SDK (`cowsh-sdk`):

1. **Built-in Wayland compositor in the guest (`cowsh-init`):** When `--gui` is enabled, `cowsh-init` starts a pure-Rust Wayland server at `/run/cowsh/wayland-0` implementing `wl_compositor`, `wl_shm`, `xdg_wm_base`, `wp_viewporter` v1, `wl_subcompositor`, `zxdg_decoration_manager_v1`, `wl_seat` (keyboard, pointer, scroll), and `wl_data_device_manager` (clipboard). If `Xwayland` is installed in the guest distro, `cowsh-init` starts `Xwayland :0 -rootless` automatically and promotes bare root-level Xwayland `wl_surface` windows directly to macOS host windows (while excluding cursor and drag-icon surfaces). OpenGL/GLES apps render via Mesa software rendering (`llvmpipe` with `LIBGL_ALWAYS_SOFTWARE=1`), so 2D desktop apps and 2D games run smoothly without external GPU drivers.
2. **Retina 2x HiDPI & dirty-strip streaming over `virtio-vsock`:** On startup, the macOS host reports its native `backingScaleFactor` (`2x` on Retina displays) to the guest compositor (`wl_surface.enter(wl_output)` + `wl_output.scale`). As the Linux app draws frames, `cowsh-init` composites subsurfaces at 1:1 HiDPI resolution, delta-encodes only changed horizontal strips at up to 60 Hz, and streams them over `virtio-vsock` to the host.
3. **Native macOS `NSWindow` rendering (`GuiHost`):** On macOS, `cowsh-sdk`'s `GuiHost` renders each top-level Linux window into a real Cocoa `NSWindow` via AppKit and CoreGraphics, handles native macOS fullscreen sync (`xdg_toplevel.set_fullscreen`), maps macOS keycodes and modifiers to Linux evdev/XKB, and bridges the system clipboard.
4. **Zero-setup Linux audio (`virtio-snd`):** When `--gui` is active, the VMM exposes a VirtIO 1.2 Sound MMIO device (Slot 4, IRQ 52) backed by `CONFIG_SND_VIRTIO=y` in the ARM64 Linux kernel. Guest ALSA/PulseAudio/PipeWire playback streams PCM frames directly into macOS `AudioToolbox` `AudioQueue` on a dedicated lazily-spawned `cowsh-audio` worker thread.
5. **Strict zero-overhead gating:** Non-GUI CLI runs, snapshot thaws, and warm pool workers never start the guest Wayland server, never initialize macOS AppKit or `AudioToolbox`, never flash a Dock icon, and incur `0 ms` overhead.
