---
title: Matrix Testing & MCP
subtitle: Run commands concurrently across multiple Linux distros with cowsh matrix, or connect AI coding agents via cowsh mcp.
keywords: [matrix, parallel, testing, CI, MCP, Model Context Protocol, AI agents, cowsh_exec, cowsh_matrix, JSON]
related:
  - distros-and-cowfile | Distros & Cowfile
  - cli | CLI & Environment
---

## Parallel Matrix Testing

`cowsh matrix` runs a single command concurrently across multiple Linux distro snapshots. Each target runs in its own isolated microVM with its own Copy-on-Write disk and optional isolated copy of your project directory.

```bash
# Test across three distros in parallel
cowsh matrix -t alpine,debian,ubuntu --copy . -- "cargo test"
```

### Common Matrix Patterns

```bash
# Auto-create any missing distro snapshots before running
cowsh matrix -t alpine,debian,ubuntu --auto-create --copy . -- "pytest -q"

# Stop remaining targets as soon as one fails
cowsh matrix -t alpine,debian,fedora --fail-fast -- "make check"

# Set working directory, environment variables, and per-target timeout
cowsh matrix -t alpine,debian -w /workspace -e CI=1 --timeout 60 --copy . -- "./test.sh"

# Emit structured JSON for CI scripts or tooling
cowsh matrix -t alpine,debian --json -- "uname -a"
```

### Cowfile `MATRIX` Integration

If your project root contains a `Cowfile` with a `MATRIX` directive, `cowsh matrix` picks up the targets automatically when `-t` is omitted:

```cowfile
FROM alpine
MATRIX alpine debian ubuntu
```

```bash
cowsh matrix --copy . -- "sh ./scripts/verify.sh"
```

### Matrix Flags

| Flag | Description |
| --- | --- |
| `-t, --targets <list>` | Comma-separated snapshot or distro names (e.g. `alpine,debian,ubuntu`) |
| `--copy <host_dir>` | Copy a host directory into an isolated workspace inside each target VM |
| `-w, --workdir <path>` | Working directory inside each guest VM |
| `-e, --env <KEY=VAL>` | Pass environment variables into every target (repeatable) |
| `-j, --jobs <N>` | Maximum concurrent VMs |
| `--fail-fast` | Cancel remaining targets on first non-zero exit |
| `--auto-create` | Pull and freeze missing distro snapshots automatically |
| `--timeout <secs>` | Per-target execution timeout in seconds |
| `--json` | Output structured JSON summary with per-target exit code, duration, stdout, and stderr |

## MCP Server for AI Agents

`cowsh mcp` runs a Model Context Protocol (MCP) server over `stdio`, giving AI coding agents isolated Linux sandboxes with millisecond startup and zero host filesystem risk.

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

| Tool | Purpose |
| --- | --- |
| `cowsh_exec` | Execute a command inside an isolated microVM snapshot with optional `--net`, `ram_mb`, `cpus`, `workdir`, `env`, and `timeout_secs`. Returns `exit_code`, `stdout`, `stderr`, and `duration_ms`. |
| `cowsh_matrix` | Run a command concurrently across multiple snapshots or distros with `targets`, `copy`, `workdir`, `env`, `fail_fast`, `auto_create`, and `timeout_secs`. |
| `cowsh_list_snapshots` | List all available snapshots with RAM size, vCPU count, disk attachment, and status. |
| `cowsh_pool_status` | Report active worker pool state, standby worker count, hit counters, and socket health. |
