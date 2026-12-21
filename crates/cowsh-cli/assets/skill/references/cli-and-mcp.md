# cowsh CLI & MCP Quick Reference

## MCP Tools (`cowsh mcp`)

| Tool | Purpose | Key Parameters |
| --- | --- | --- |
| `cowsh_exec` | Run one ephemeral command | `command`, `snapshot`, `mount`, `workdir`, `env`, `net`, `net_allow`, `timeout_secs` |
| `cowsh_list_snapshots` | List available snapshots | *(none)* |
| `cowsh_pool_status` | Inspect warm worker pool | `snapshot` (optional) |
| `cowsh_matrix` | Parallel multi-distro test run | `targets` (array), `command`, `copy_path`, `workdir`, `env`, `net`, `net_allow`, `fail_fast` |
| `cowsh_session_start` | Start stateful CoW session | `snapshot`, `mount`, `net`, `net_allow` |
| `cowsh_session_exec` | Run command inside session | `session_id`, `command`, `workdir`, `env`, `timeout_secs` |
| `cowsh_session_diff` | Unified diff vs base snapshot | `session_id` |
| `cowsh_session_close` | Close session (discard or commit) | `session_id`, `commit` (`bool`) |

## Common CLI Subcommands

- `cowsh distro list | create <preset> | rm <name>` — Manage built-in ARM64 distros (`alpine`, `ubuntu`, `debian`, `fedora`, `arch`, `rocky`, `alma`, `opensuse`, `kali`, `void`, `gentoo`, `nixos`).
- `cowsh snapshot ls | default <name> | inspect <name> | verify <name> | rm <name>` — Manage snapshots.
- `cowsh build [dir] [--tag NAME] [--build-arg K=V]` — Build a cached snapshot from `Cowfile` or `Dockerfile`.
- `cowsh matrix --targets a,b [--copy PATH] [--json] -- "<cmd>"` — Run a command concurrently across distros.
- `cowsh pool start [name] [--size N] | status [--json] | stop` — Manage pre-warmed microVM workers.
- `cowsh shim add <tool> [-d DISTRO] | list | rm <tool>` — Expose Linux CLI tools on macOS `PATH`.
- `cowsh ide up [path] [-d DISTRO] [--open vscode|cursor|zed]` — Launch Remote-SSH IDE bridge.
- `cowsh apt|apk|dnf|flatpak install|remove|search <pkg>` — Install/manage Linux GUI apps in `/Applications`.
- `cowsh app list | launch <slug> [--x11|--wayland] [--no-sandbox] [--software-gl] [-v] | doctor <slug> | repair <slug>|--all | logs <slug> | reset <slug> | rm <slug>` — Manage & troubleshoot Linux apps.
- `cowsh skill install [-a AGENT|all] [-g|--project] | list | remove | print` — Install or manage this Agent Skill across AI coding agents.
