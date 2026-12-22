---
title: Matrix Testing & MCP
subtitle: Run commands concurrently across multiple Linux distros with cowsh matrix, or connect AI coding agents via the built-in JSON-RPC 2.0 MCP server.
keywords: [matrix, parallel testing, CI, MCP, Model Context Protocol, AI agents, cowsh_exec, cowsh_matrix, cowsh_list_snapshots, cowsh_pool_status, JSON-RPC]
related:
  - distros-and-cowfile | Distros & Cowfile
  - sdk | Rust SDK
  - cli | CLI & Environment
---

## Parallel Matrix Testing

`cowsh matrix` executes a single command concurrently across multiple Linux distro snapshots. Because Apple's `Hypervisor.framework` permits only one VM per OS process, `cowsh matrix` spawns one isolated child `cowsh` process per target, bounded by `--jobs`, so every target runs simultaneously with its own Copy-on-Write memory and APFS-cloned disk.

```bash
# Test across three distros in parallel
cowsh matrix -d alpine,debian,ubuntu --copy .:/work -w /work -- "cargo test"
```

### How `--copy` Isolation Works

When you pass `--copy <host_dir>:<guest_dir>`, `cowsh` packs the host path once into an in-memory POSIX `ustar` archive (filtering out any `--exclude` patterns) and streams it into each target VM over stdin before running your command. Each distro gets an independent writable copy with zero risk of cross-target race conditions or host directory mutation.

### Common Matrix Patterns

```bash
# Auto-create any missing distro snapshots before running
cowsh matrix -d alpine,debian,ubuntu --auto-create --copy .:/work -w /work -- "pytest -q"

# Stop remaining targets as soon as one fails
cowsh matrix -d alpine,debian,fedora --fail-fast -- "make check"

# Set working directory, environment variables, exclusions, and per-target timeout
cowsh matrix -d alpine,debian -w /workspace -e CI=1 --exclude target --exclude .git --timeout 60 --copy .:/workspace -- "./test.sh"

# Emit structured JSON for CI scripts or tooling
cowsh matrix -d alpine,debian --json -- "uname -a"
```

### Cowfile `MATRIX` Integration

If your project root contains a `Cowfile` with a `MATRIX` directive, `cowsh matrix` picks up the targets automatically when `-d`/`-s` is omitted:

```cowfile
FROM alpine
MATRIX alpine debian ubuntu
```

```bash
cowsh matrix --copy .:/work -w /work -- "sh ./scripts/verify.sh"
```

### Matrix Flags

| Flag | Description |
| --- | --- |
| `-d, --distro <list>` / `-s, --snapshot <list>` | Comma-separated snapshot or distro names (e.g. `alpine,debian,ubuntu`) |
| `--copy <host_path:guest_path>` | Pack and extract a host path into an isolated guest path inside each target VM |
| `--exclude <pattern>` | Exclude paths from `--copy` (repeatable, e.g. `--exclude target --exclude .git`) |
| `-w, --workdir <path>` | Absolute working directory inside each guest VM |
| `-e, --env <KEY=VAL>` | Export environment variables in every target (repeatable) |
| `-j, --jobs <N>` | Maximum concurrent microVMs (`0` for auto) |
| `--fail-fast` | Cancel remaining queued targets on first failure |
| `--auto-create` | Pull and freeze missing distro snapshots automatically |
| `--net` | Enable user-space NAT networking inside each target VM |
| `--timeout <secs>` | Per-target execution timeout in seconds |
| `--json` | Emit a structured `MatrixReport` JSON document |

### JSON Output Schema (`--json`)

`cowsh matrix --json` serializes the `cowsh_sdk::MatrixReport` struct directly:

```json
{
  "command": "uname -sr",
  "total": 2,
  "passed": 2,
  "failed": 0,
  "cancelled": 0,
  "duration_ms": 41,
  "results": [
    {
      "target": "alpine",
      "status": "passed",
      "exit_code": 0,
      "duration_ms": 18,
      "stdout": "Linux 6.12.11\n",
      "stderr": ""
    },
    {
      "target": "debian",
      "status": "passed",
      "exit_code": 0,
      "duration_ms": 22,
      "stdout": "Linux 6.12.11\n",
      "stderr": ""
    }
  ]
}
```

Per-target `status` is one of `passed`, `failed`, `timed_out`, `cancelled`, or `error`.

## MCP Server for AI Agents

`cowsh mcp` runs a Model Context Protocol (MCP) JSON-RPC 2.0 server over `stdio` (protocol version `2024-11-05`). It gives AI coding agents hardware-isolated ARM64 Linux sandboxes with millisecond startup, no host directories exposed unless explicitly passed via `mount` or `copy`, automatic warm-pool dispatch, a `512 KiB` per-stream output cap, and clamped timeouts (`0.1s` to `300s`, default `30s`).

```bash
cowsh mcp
```

### Client Configuration

Add `cowsh` to any MCP-compatible client configuration (Claude Desktop, Cursor, Windsurf, or custom agent harnesses):

```json
{
  "mcpServers": {
    "cowsh": {
      "command": "cowsh",
      "args": ["mcp"]
    }
  }
}
```

### Exposed MCP Tools

#### `cowsh_exec`

Execute a shell command inside a fresh, hardware-isolated Copy-on-Write ARM64 Linux microVM. Automatically uses the warm VM pool when running (including with `net: true` when `net_allow` is empty).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `command` | `string` | Yes | Shell command to execute inside the Linux microVM |
| `snapshot` | `string` | No | Frozen snapshot name (defaults to the active default snapshot) |
| `timeout_secs` | `number` | No | Finite positive timeout in seconds (clamped to `0.1` to `300`, default `30`) |
| `net` | `boolean` | No | Enable user-space NAT networking (default `false`) |
| `net_allow` | `string[]` | No | Egress allowlist rules (domains, wildcards like `*.github.com`, IPs, or CIDRs; blocks LAN/metadata and implies `net: true`) |
| `stdin` | `string` | No | Optional UTF-8 stdin payload passed to the command |
| `mount` | `string` | No | Optional live VirtIO-fs host mount in `HOST_DIR:GUEST_PATH[:ro\|rw]` format (bypasses the warm worker pool) |
| `workdir` | `string` | No | Absolute guest working directory to `cd` into before running the command |
| `env` | `string[]` \| `object` | No | Optional `KEY=VALUE` environment variables exported in the guest (or key/value JSON object) |

Returns JSON with `exit_code`, `used_pool`, `stdout`, and `stderr`.

#### Stateful Sessions (`cowsh_session_*`)

For multi-step agent workflows (edit code, install dependencies, run tests, inspect diff, commit or discard), use the stateful session tools backed by a private APFS Copy-on-Write clone of a disk-backed snapshot's `base.ext4`:

- `cowsh_session_start`: Clones a disk-backed snapshot (`snapshot`, optional) with optional default `mount` (`HOST_DIR:GUEST_PATH[:ro|rw]`), `net`, and `net_allow` inherited by `cowsh_session_exec`, and returns `{ session_id, snapshot, ram_mib, vcpu_count, disk_path, net, net_allow, mount }`.
- `cowsh_session_exec`: Runs `command` against `session_id` (supports `workdir`, `env`, `net`, `net_allow`, `mount`, `timeout_secs`, `stdin`; pass `mount: null` to disable an inherited mount for a single call), persisting filesystem changes across calls.
- `cowsh_session_diff`: Returns the pure-Rust `ext4` diff (`added`, `modified`, `deleted`, optional unified `patch: true`) relative to the base snapshot.
- `cowsh_session_close`: Closes `session_id` and removes its cloned disk, or atomically commits changes back into the base snapshot when `commit: true`. All open sessions are automatically cleaned up when the MCP server exits.

#### `cowsh_matrix`

Run a shell command in parallel across multiple frozen snapshots or distros and return the full `MatrixReport`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `targets` | `string[]` | Yes | Snapshot or distro names to run against |
| `command` | `string` | Yes | Shell command to execute inside each target microVM |
| `jobs` | `integer` | No | Maximum concurrent microVMs (default auto) |
| `fail_fast` | `boolean` | No | Cancel remaining targets on first failure (default `false`) |
| `net` | `boolean` | No | Enable user-space NAT networking (default `false`) |
| `copy` | `string` | No | Optional host file/directory copied into each guest (`HOST_PATH:GUEST_PATH`) |
| `excludes` | `string[]` | No | Optional glob patterns excluded when packing `copy` |
| `timeout_secs` | `number` | No | Per-target finite positive timeout in seconds (clamped to `0.1` to `300`, default `30`) |
| `workdir` | `string` | No | Absolute guest working directory |
| `env` | `string[]` \| `object` | No | `KEY=VALUE` environment variables exported in each guest (or key/value JSON object) |

#### `cowsh_list_snapshots`

Takes no parameters. Returns an array of snapshots with `name`, `ram_mib`, `disk_mib`, `vcpu_count`, `vmm_version`, and `created_at_unix`.

#### `cowsh_pool_status`

Accepts an optional `snapshot` string (defaults to the active default snapshot). Returns live `PoolStatus` telemetry (`ready`, `warming`, `busy`, `hits`, memory footprint) or `{"running": false, "snapshot": "..."}` when no pool is active.

## Agent Skills (`SKILL.md` for Claude Code, Codex, Cursor, Gemini CLI & More)

`cowsh` ships a built-in open Agent Skill (`skills/cowsh/SKILL.md` + `references/cli-and-mcp.md`) following the **Agent Skills (`skills.sh` / Vercel `skills`)** standard, teaching AI coding agents when and how to use `cowsh` via both **MCP** and the **CLI**.

### Install with Native Rust CLI (Zero Node.js Required)

The skill is embedded directly inside the `cowsh` binary, so you can install it offline into any supported AI agent:

```bash
# Auto-detect installed agents globally (~/.claude, ~/.cursor, ~/.gemini, ~/.gemini/antigravity, ~/.codex, ~/.agents, etc.)
cowsh skill install --global

# Preview changes without touching disk, or emit machine-readable JSON
cowsh skill install --global --dry-run
cowsh skill install --global --json

# Install into a specific agent (claude-code, codex, cursor, gemini-cli, antigravity, windsurf, opencode, github-copilot, openclaw, universal, or all)
cowsh skill install --global -a claude-code,cursor

# Install into the current project (.agents/skills/cowsh — shared by Codex, Cursor, Gemini CLI, Antigravity, OpenCode, Copilot, Warp, Zed)
cowsh skill install

# Check installed skill locations (SKILL.md + references/cli-and-mcp.md) and update outdated copies
cowsh skill list --global
cowsh skill list --all --json
cowsh skill update --all

# Print SKILL.md (or --ref for references/cli-and-mcp.md, --all for both), or safely remove installed copies
cowsh skill print
cowsh skill print --ref
cowsh skill remove --global --dry-run
cowsh skill remove --global
```

`cowsh skill remove` protects both the repository's own `skills/cowsh` source directory (labeled `repo-source` in `list`) and any non-`cowsh` `SKILL.md` or symlink unless `--force` is passed. `cowsh skill list` verifies both `SKILL.md` and `references/cli-and-mcp.md` against the binary's bundled assets.

### Install with Vercel's `skills` CLI (`npx skills`)

Because `skills/cowsh/SKILL.md` follows the standard repository layout, Node.js users can also install it directly from GitHub with Vercel's CLI:

```bash
npx skills add suhaibbinyounis/cowsh
# Or target a specific agent globally:
npx skills add suhaibbinyounis/cowsh -g -a claude-code
```

### Supported Agent Paths

| Agent (`-a`) | Project Path | Global Path (`-g`) |
| --- | --- | --- |
| `claude-code` | `.claude/skills/cowsh` | `~/.claude/skills/cowsh` |
| `codex` (Cline, Warp, Zed) | `.agents/skills/cowsh` | `~/.agents/skills/cowsh` *(also discovers legacy `~/.codex/skills/cowsh`)* |
| `cursor` | `.agents/skills/cowsh` | `~/.cursor/skills/cowsh` |
| `gemini-cli` | `.agents/skills/cowsh` | `~/.gemini/skills/cowsh` |
| `antigravity` (`agy`) | `.agents/skills/cowsh` | `~/.gemini/config/skills/cowsh` |
| `windsurf` | `.windsurf/skills/cowsh` | `~/.codeium/windsurf/skills/cowsh` |
| `opencode` | `.agents/skills/cowsh` | `~/.config/opencode/skills/cowsh` |
| `github-copilot` | `.agents/skills/cowsh` | `~/.copilot/skills/cowsh` |
| `openclaw` | `skills/cowsh` | `~/.openclaw/skills/cowsh` |
| `universal` | `.agents/skills/cowsh` | `~/.config/agents/skills/cowsh` |

> [!TIP]
> **Best agent setup:** Pair the **`cowsh` MCP server** (`cowsh mcp`) with the **`cowsh` Agent Skill** (`cowsh skill install --global`). The MCP `initialize` response also includes built-in `instructions` so connected clients immediately know when to choose `cowsh_exec`, stateful `cowsh_session_*`, or `cowsh_matrix`.
