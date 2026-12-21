# cowsh CLI & MCP Quick Reference

## MCP Tools (`cowsh mcp`)

| Tool | Purpose | Key Parameters |
| --- | --- | --- |
| `cowsh_exec` | Run one ephemeral command | `command` (req), `snapshot`, `timeout_secs`, `net`, `net_allow`, `stdin`, `mount` (`HOST:GUEST[:ro\|rw]`), `workdir`, `env` (array or object) |
| `cowsh_list_snapshots` | List available snapshots | *(none)* |
| `cowsh_pool_status` | Inspect warm worker pool | `snapshot` (optional) |
| `cowsh_matrix` | Parallel multi-distro test run | `targets` (req array), `command` (req), `jobs`, `fail_fast`, `net`, `copy` (`HOST:GUEST`), `excludes`, `timeout_secs`, `workdir`, `env` (array or object) |
| `cowsh_session_start` | Start stateful CoW session | `snapshot`, `mount` (`HOST:GUEST[:ro\|rw]`), `net`, `net_allow` *(inherited by `cowsh_session_exec`)* |
| `cowsh_session_exec` | Run command inside session | `session_id` (req), `command` (req), `timeout_secs`, `net`, `net_allow`, `stdin`, `mount` (override or `null`), `workdir`, `env` (array or object) |
| `cowsh_session_diff` | Diff session vs base snapshot | `session_id` (req), `patch` (`bool`, default `false` for unified diffs) |
| `cowsh_session_close` | Close session (discard or commit) | `session_id` (req), `commit` (`bool`, default `false`) |

Notes:
- `timeout_secs` must be a finite positive number (clamped to `0.1..=300.0`, default `30`).
- `mount` bypasses the warm worker pool on `cowsh_exec` and runs over VirtIO-fs (`HOST_DIR:GUEST_PATH[:ro|rw]`).
- `net_allow` implies `net: true`, blocks private LAN/metadata egress, and is supported on `cowsh_exec`, `cowsh_session_start`, and `cowsh_session_exec`.

## Common CLI Subcommands

- `cowsh distro list | create <preset> [name] | rm <name>` — Manage built-in ARM64 distros (`alpine`, `ubuntu`, `debian`, `fedora`, `kali`, `void`, `rocky`, `alma`, `opensuse`, `centos`, `amazon`, `oracle`).
- `cowsh snapshot ls | default <name> | inspect <name> | verify <name> | rm <name>` — Manage snapshots.
- `cowsh build [dir] [-t|--tag NAME] [--build-arg K=V]` — Build a cached snapshot from `Cowfile` or `Dockerfile`.
- `cowsh matrix -d a,b [--copy HOST:GUEST] [--exclude PAT] [-w DIR] [-e K=V] [--net] [--json] -- "<cmd>"` — Run a command concurrently across distros.
- `cowsh pool start [name] [--size N] | status [--json] | stop` — Manage pre-warmed microVM workers.
- `cowsh shim add <tool> [-d DISTRO] | list | rm <tool>` — Expose Linux CLI tools on macOS `PATH`.
- `cowsh ide up [path] [-d DISTRO] [--open vscode|cursor|zed]` — Launch Remote-SSH IDE bridge.
- `cowsh apt|apk|dnf|flatpak install|remove|search <pkg>` — Install/manage Linux GUI apps in `/Applications`.
- `cowsh app list | launch <slug> [--x11|--wayland] [--no-sandbox] [--software-gl] [-v] | doctor <slug> | repair <slug>|--all | logs <slug> | reset <slug> | rm <slug>` — Manage & troubleshoot Linux apps.
- `cowsh skill install|update|list|remove|print [-a AGENT|all] [-g|--global | --all] [--dir PATH] [--dry-run] [--force] [--json] [--ref]` — Manage this Agent Skill across AI coding agents (`--project PATH` is an alias for `--dir PATH`; cannot combine `--global` with `--all` or `--dir`).
