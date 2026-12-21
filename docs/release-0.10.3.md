# cowsh v0.10.3

Release focused on Linux GUI app reliability, built-in diagnostics & auto-repair, native Rust Agent Skills support, and docs polish — while remaining 100% snapshot-compatible with `v0.10.x` snapshots.

## Highlights

- **Linux GUI App Reliability Fixes:**
  - Switched Wayland-only environment defaults to Wayland-with-X11 fallback (`GDK_BACKEND=wayland,x11`, `QT_QPA_PLATFORM='wayland;xcb'`, `SDL_VIDEODRIVER=wayland,x11`, `ELECTRON_OZONE_PLATFORM_HINT=auto`).
  - Added Xwayland socket readiness polling (`try_start_xwayland` in `guest/cowsh-init` and launch-plan wait) to prevent `Cannot open display :0` startup races.
  - Enabled comprehensive software GL/GPU-less VM defaults (`llvmpipe`, `GSK_RENDERER=cairo`, `WEBKIT_DISABLE_DMABUF_RENDERER=1`, `QT_QUICK_BACKEND=software`, `ELECTRON_DISABLE_GPU=1`).
  - Auto-bootstraps `/etc/machine-id`, wraps GUI apps with `dbus-run-session --`, honors `.desktop` `Path=` working directories, auto-adds `--no-sandbox --disable-gpu --disable-dev-shm-usage` for Chromium/Electron apps, and runs VLC via `su -s /bin/sh nobody` when UID 0.
  - Non-TTY macOS `.app` launchers now show a native macOS alert with the `launch.log` tail and recovery commands on immediate crash.
- **New App Diagnostics, Repair & Launch Override CLI + `Cowsh.app` UI:**
  - `cowsh app doctor <slug>` — inspects binary, missing `ldd` libraries, `Xwayland`, `dbus-run-session`, `/etc/machine-id`, Mesa software GL, Qt Wayland plugins, fonts, and log hints.
  - `cowsh app repair <slug>` / `cowsh app repair --all` — installs missing GUI runtime dependencies and refreshes `.app` launchers.
  - `cowsh app logs <slug> [-n N] [--clear]` — reads or clears `~/.cowsh/apps/<slug>/launch.log`.
  - `cowsh app launch <slug> [--x11|--wayland] [--no-sandbox] [--software-gl] [-v|--verbose]`.
  - Added `…` troubleshooting menu and **Diagnostics / Launch Log** modal sheet on installed app cards in `Cowsh.app`.
- **Native Rust Agent Skill CLI & Open `SKILL.md`:**
  - Added `skills/cowsh/SKILL.md` and `skills/cowsh/references/cli-and-mcp.md` compatible with Vercel's `npx skills add suhaibbinyounis/cowsh`.
  - Added built-in offline `cowsh skill install|list|remove|print` supporting Claude Code, Codex, Cursor, Gemini CLI, Windsurf, OpenCode, GitHub Copilot, OpenClaw, and Universal `.agents/skills`.
  - Added official MCP `instructions` to the `initialize` response in `cowsh mcp`.
- **Docs & Packaging Polish:**
  - Fixed responsive screenshot gallery layout + click-to-zoom lightbox on `cowsh.suhaib.in`.
  - Added step-by-step local `Cowsh.app` build instructions on `Install & Setup` and updated `macos/build.sh` to prevent duplicate `Cowsh.app` entries in Spotlight.
