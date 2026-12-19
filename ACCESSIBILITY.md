# Accessibility Statement

`cowsh` aims to be usable by as many people as possible across its command-line interface, documentation website, and macOS desktop integration.

## Supported Environments

- **CLI (`cowsh`):** Works with standard macOS terminals (Terminal.app, iTerm2, Ghostty, WezTerm) and screen readers such as macOS VoiceOver. All primary commands produce plain, structured text output without requiring interactive TUI navigation, and machine-readable JSON output is available on commands such as `cowsh matrix --json` and `cowsh mcp`.
- **Documentation Website (`wiki/`):** Built with semantic HTML5 landmarks (`header`, `nav`, `main`, `article`, `aside`, `footer`), a skip-to-content link, single `<h1>` per page with non-skipped heading hierarchy (enforced automatically during build), keyboard-accessible search (`/` and `Esc`), keyboard-navigable dialogs, `aria-live` status updates, and high-contrast light/dark/system themes.
- **macOS App Integration:** Linux apps installed via `cowsh apt|apk|dnf|flatpak install` create standard `.app` bundles in `/Applications` that work with macOS Spotlight, Finder, keyboard shortcuts (`Cmd+Q`, `Ctrl+Cmd+F`), and Retina 2x HiDPI scaling.

## Known Limitations

- **Linux GUI accessibility tree (AT-SPI to NSAccessibility):** Linux desktop applications rendered inside `--gui` currently stream pixel buffers and keyboard/pointer events over `virtio-vsock`, and do not yet bridge Linux AT-SPI2 accessibility trees into macOS VoiceOver / `NSAccessibility`. Users relying on VoiceOver for Linux workflows will currently get the best experience through the `cowsh` CLI, `cowsh shim`, and `cowsh ide` (native macOS VS Code, Cursor, or Zed).
- **Keyboard layouts:** The built-in Wayland input bridge currently maps ANSI macOS keycodes to Linux evdev/XKB; non-ANSI international layouts may need manual keymap adjustments inside the guest.

## Reporting Accessibility Barriers

If you run into an accessibility barrier in the CLI, documentation site, or macOS integration, please open a GitHub issue with the details of your macOS version, assistive technology (if applicable), and the specific command, page, or app involved, or email `suhaibbinyounis@gmail.com`.
