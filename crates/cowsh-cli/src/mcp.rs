use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cowsh_sdk::{ColdOptions, Cowsh, ExecOptions, MatrixConfig};
use serde_json::{Value, json};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_MCP_TIMEOUT_SECS: f64 = 30.0;
const MAX_MCP_OUTPUT_BYTES: usize = 512 * 1024;

static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

struct McpSession {
    snapshot: String,
    disk_path: PathBuf,
    ram_size: usize,
    vcpu_count: u32,
}

#[derive(Default)]
struct SessionManager {
    sessions: HashMap<String, McpSession>,
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        for (_, session) in self.sessions.drain() {
            let _ = fs::remove_file(&session.disk_path);
        }
    }
}

fn clone_or_copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let src_c = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source path contains NUL"))?;
    let dst_c = CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination path contains NUL")
    })?;
    if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    fs::copy(src, dst)?;
    Ok(())
}

/// Runs a JSON-RPC 2.0 Model Context Protocol (MCP) server over stdin/stdout.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let sdk = Cowsh::open()?;
    let mut sessions = SessionManager::default();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&sdk, &mut sessions, trimmed) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn handle_line(sdk: &Cowsh, sessions: &mut SessionManager, line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return Some(
                json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("parse error: {err}")
                    }
                })
                .to_string(),
            );
        }
    };

    let id = req.get("id").cloned();
    let method = match req.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return id.map(|id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32600, "message": "missing method" }
                })
                .to_string()
            });
        }
    };

    // JSON-RPC notifications have no `id` and must not receive a response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "cowsh",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": "cowsh runs isolated ARM64 Linux microVMs on macOS with Copy-on-Write snapshots. Use cowsh_exec for one-shot ephemeral commands (network is off by default; pass net or net_allow only when needed, and mount host directories with :ro when read-only). Use cowsh_session_start/exec/diff/close for multi-step stateful work on disk-backed snapshots. Use cowsh_matrix to test one command concurrently across multiple Linux distros."
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": tool_definitions()
            }
        }),
        "tools/call" => match handle_tool_call(sdk, sessions, &params) {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": code,
                    "message": message
                }
            }),
        },
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("method not found: {other}")
            }
        }),
    };

    Some(response.to_string())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "cowsh_exec",
            "description": "Execute a shell command inside a fresh, hardware-isolated Copy-on-Write ARM64 Linux microVM. Automatically uses the warm VM pool if running for ~2 ms execution.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute inside the Linux microVM."
                    },
                    "snapshot": {
                        "type": "string",
                        "description": "Frozen snapshot name to thaw from (defaults to the active default snapshot)."
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Execution timeout in seconds (default: 30, max: 300)."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Enable user-space NAT networking (default: false)."
                    },
                    "net_allow": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional egress allowlist rules (domains, wildcards like *.github.com, IPs, or CIDRs; blocks private LAN/metadata and implies net=true)."
                    },
                    "stdin": {
                        "type": "string",
                        "description": "Optional UTF-8 stdin payload passed to the command."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional KEY=VALUE environment variables exported in the guest."
                    }
                },
                "required": ["command"]
            }
        },
        {
            "name": "cowsh_list_snapshots",
            "description": "List all available frozen cowsh snapshots with their RAM size, disk size, and VMM version.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "cowsh_pool_status",
            "description": "Inspect the warm VM pool status (ready/warming/busy workers, hit counters, and memory footprint) for a snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot": {
                        "type": "string",
                        "description": "Snapshot name to inspect (defaults to the active default snapshot)."
                    }
                }
            }
        },
        {
            "name": "cowsh_matrix",
            "description": "Run a shell command in parallel across multiple frozen snapshots/distros and return per-target status, exit codes, timing, and stdout/stderr.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "List of snapshot/distro names to run the command against."
                    },
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute inside each target microVM."
                    },
                    "jobs": {
                        "type": "integer",
                        "description": "Max concurrent microVMs (default: auto)."
                    },
                    "fail_fast": {
                        "type": "boolean",
                        "description": "Cancel remaining targets on first failure (default: false)."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Enable user-space NAT networking (default: false)."
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Per-target timeout in seconds (default: 30, max: 300)."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional KEY=VALUE environment variables exported in each guest."
                    }
                },
                "required": ["targets", "command"]
            }
        },
        {
            "name": "cowsh_session_start",
            "description": "Start a stateful multi-step microVM session backed by a Copy-on-Write APFS clone of a disk-backed snapshot's base.ext4. File writes persist across cowsh_session_exec calls until closed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot": {
                        "type": "string",
                        "description": "Disk-backed snapshot name to clone (defaults to the active default snapshot)."
                    }
                }
            }
        },
        {
            "name": "cowsh_session_exec",
            "description": "Run a shell command against an active stateful session's persistent ext4 disk.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID returned by cowsh_session_start."
                    },
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute inside the session microVM."
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Execution timeout in seconds (default: 30, max: 300)."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Enable user-space NAT networking (default: false)."
                    },
                    "net_allow": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional egress allowlist rules (domains, IPs, or CIDRs; blocks private LAN/metadata and implies net=true)."
                    },
                    "stdin": {
                        "type": "string",
                        "description": "Optional UTF-8 stdin payload passed to the command."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional KEY=VALUE environment variables exported in the guest."
                    }
                },
                "required": ["session_id", "command"]
            }
        },
        {
            "name": "cowsh_session_diff",
            "description": "Inspect filesystem changes (added, modified, deleted files, and optional unified patches) made in an active stateful session relative to its base snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID returned by cowsh_session_start."
                    },
                    "patch": {
                        "type": "boolean",
                        "description": "Include unified text diffs for modified UTF-8 files (default: false)."
                    }
                },
                "required": ["session_id"]
            }
        },
        {
            "name": "cowsh_session_close",
            "description": "Close an active stateful session and discard its cloned disk, or atomically commit changes back into the base snapshot when commit=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Session ID returned by cowsh_session_start."
                    },
                    "commit": {
                        "type": "boolean",
                        "description": "Commit the session disk back into its base snapshot before closing (default: false)."
                    }
                },
                "required": ["session_id"]
            }
        }
    ])
}

fn handle_tool_call(
    sdk: &Cowsh,
    sessions: &mut SessionManager,
    params: &Value,
) -> Result<Value, (i32, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "missing tool name".to_owned()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    match name {
        "cowsh_exec" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `command`".to_owned()))?;
            let snapshot = args
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| sdk.store().active_default_snapshot());
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS)
                .clamp(0.1, 300.0);
            let net = args.get("net").and_then(Value::as_bool).unwrap_or(false);
            let net_allow = parse_string_array_arg(args.get("net_allow"), "net_allow")?;
            let stdin = args
                .get("stdin")
                .and_then(Value::as_str)
                .map(|s| s.as_bytes().to_vec());
            let workdir = parse_workdir_arg(args.get("workdir"))?;
            let env = parse_env_arg(args.get("env"))?;
            let effective_command = apply_workdir(command, workdir);

            let opts = ExecOptions {
                stdin,
                keep_disk: false,
                use_pool: true,
                net: net || !net_allow.is_empty(),
                net_allow,
                publish: Vec::new(),
                mount: None,
                timeout: Some(Duration::from_secs_f64(timeout_secs)),
                env,
                rows: 24,
                cols: 80,
            };

            match sdk.exec(&snapshot, &effective_command, &opts) {
                Ok(out) => {
                    let stdout_text = truncate_lossy(&out.stdout, MAX_MCP_OUTPUT_BYTES);
                    let stderr_text = truncate_lossy(&out.stderr, MAX_MCP_OUTPUT_BYTES);
                    let payload = json!({
                        "exit_code": out.exit_code,
                        "used_pool": out.used_pool,
                        "stdout": stdout_text,
                        "stderr": stderr_text,
                    });
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                        }],
                        "isError": out.exit_code != 0
                    }))
                }
                Err(err) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("cowsh_exec failed: {err}")
                    }],
                    "isError": true
                })),
            }
        }
        "cowsh_list_snapshots" => match sdk.list_snapshots() {
            Ok(snaps) => {
                let items: Vec<Value> = snaps
                    .into_iter()
                    .map(|(name, m)| {
                        json!({
                            "name": name,
                            "ram_mib": m.ram_size / (1024 * 1024),
                            "disk_mib": m.disk_size.map(|b| b / (1024 * 1024)),
                            "vcpu_count": m.vcpu_count,
                            "vmm_version": m.vmm_version,
                            "created_at_unix": m.created_at_unix,
                        })
                    })
                    .collect();
                Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&items).unwrap_or_default()
                    }],
                    "isError": false
                }))
            }
            Err(err) => Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("failed to list snapshots: {err}")
                }],
                "isError": true
            })),
        },
        "cowsh_pool_status" => {
            let snapshot = args
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| sdk.store().active_default_snapshot());
            match sdk.pool_status(&snapshot) {
                Ok(Some(status)) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&status.raw_json).unwrap_or_default()
                    }],
                    "isError": false
                })),
                Ok(None) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&json!({
                            "running": false,
                            "snapshot": snapshot
                        })).unwrap_or_default()
                    }],
                    "isError": false
                })),
                Err(err) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("failed to query pool status: {err}")
                    }],
                    "isError": true
                })),
            }
        }
        "cowsh_matrix" => {
            let targets = args
                .get("targets")
                .and_then(Value::as_array)
                .ok_or_else(|| (-32602, "missing required array `targets`".to_owned()))?
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_owned).ok_or_else(|| {
                        (
                            -32602,
                            "each target in `targets` must be a string".to_owned(),
                        )
                    })
                })
                .collect::<Result<Vec<String>, _>>()?;
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `command`".to_owned()))?;
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS)
                .clamp(0.1, 300.0);
            let mut cfg = MatrixConfig::new(targets, command);
            cfg.jobs = args
                .get("jobs")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(0);
            cfg.fail_fast = args
                .get("fail_fast")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            cfg.net = args.get("net").and_then(Value::as_bool).unwrap_or(false);
            cfg.timeout = Some(Duration::from_secs_f64(timeout_secs));
            cfg.workdir = args
                .get("workdir")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(env_arr) = args.get("env").and_then(Value::as_array) {
                cfg.env = env_arr
                    .iter()
                    .map(|v| {
                        v.as_str().map(str::to_owned).ok_or_else(|| {
                            (-32602, "each entry in `env` must be a string".to_owned())
                        })
                    })
                    .collect::<Result<Vec<String>, _>>()?;
            }

            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(err) => {
                    return Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": format!("failed to resolve current executable: {err}")
                        }],
                        "isError": true
                    }));
                }
            };

            match sdk.matrix(&exe, &cfg) {
                Ok(mut report) => {
                    for item in &mut report.results {
                        if item.stdout.len() > MAX_MCP_OUTPUT_BYTES {
                            item.stdout =
                                truncate_lossy(item.stdout.as_bytes(), MAX_MCP_OUTPUT_BYTES);
                        }
                        if item.stderr.len() > MAX_MCP_OUTPUT_BYTES {
                            item.stderr =
                                truncate_lossy(item.stderr.as_bytes(), MAX_MCP_OUTPUT_BYTES);
                        }
                    }
                    let is_err = report.exit_code() != 0;
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&report).unwrap_or_default()
                        }],
                        "isError": is_err
                    }))
                }
                Err(err) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("cowsh_matrix failed: {err}")
                    }],
                    "isError": true
                })),
            }
        }
        "cowsh_session_start" => {
            let snapshot = args
                .get("snapshot")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| sdk.store().active_default_snapshot());
            let snap_dir = match sdk.store().snapshot(&snapshot) {
                Ok(dir) => dir,
                Err(err) => {
                    return Ok(json!({
                        "content": [{ "type": "text", "text": format!("invalid snapshot `{snapshot}`: {err}") }],
                        "isError": true
                    }));
                }
            };
            let manifest = match sdk.inspect_snapshot(&snapshot) {
                Ok(m) => m,
                Err(err) => {
                    return Ok(json!({
                        "content": [{ "type": "text", "text": format!("failed to inspect snapshot `{snapshot}`: {err}") }],
                        "isError": true
                    }));
                }
            };
            let base_ext4 = snap_dir.join("base.ext4");
            if !base_ext4.is_file() {
                return Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("snapshot `{snapshot}` does not have a base.ext4 disk; use a distro or disk-backed snapshot for stateful sessions")
                    }],
                    "isError": true
                }));
            }
            if let Err(err) = fs::create_dir_all(sdk.store().tmp_dir()) {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("failed to prepare session dir: {err}") }],
                    "isError": true
                }));
            }
            let seq = NEXT_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let session_id = format!(
                "sess-{}-{seq}-{:x}",
                std::process::id(),
                nanos & 0xffff_ffff
            );
            let disk_path = sdk.store().tmp_dir().join(format!("mcp-{session_id}.ext4"));
            if let Err(err) = clone_or_copy_file(&base_ext4, &disk_path) {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("failed to clone snapshot disk: {err}") }],
                    "isError": true
                }));
            }
            let payload = json!({
                "session_id": session_id,
                "snapshot": snapshot,
                "ram_mib": manifest.ram_size / (1024 * 1024),
                "vcpu_count": manifest.vcpu_count,
                "disk_path": disk_path.display().to_string(),
            });
            sessions.sessions.insert(
                session_id,
                McpSession {
                    snapshot,
                    disk_path,
                    ram_size: manifest.ram_size as usize,
                    vcpu_count: manifest.vcpu_count,
                },
            );
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                }],
                "isError": false
            }))
        }
        "cowsh_session_exec" => {
            let session_id = args
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `session_id`".to_owned()))?;
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `command`".to_owned()))?;
            let Some(session) = sessions.sessions.get(session_id) else {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("unknown session `{session_id}`") }],
                    "isError": true
                }));
            };
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_MCP_TIMEOUT_SECS)
                .clamp(0.1, 300.0);
            let net = args.get("net").and_then(Value::as_bool).unwrap_or(false);
            let net_allow = parse_string_array_arg(args.get("net_allow"), "net_allow")?;
            let stdin = args
                .get("stdin")
                .and_then(Value::as_str)
                .map(|s| s.as_bytes().to_vec());
            let workdir = parse_workdir_arg(args.get("workdir"))?;
            let env = parse_env_arg(args.get("env"))?;
            let effective_command = apply_workdir(command, workdir);

            let opts = ColdOptions {
                disk: Some(session.disk_path.clone()),
                ram_size: session.ram_size,
                vcpu_count: session.vcpu_count,
                net: net || !net_allow.is_empty(),
                net_allow,
                stdin,
                timeout: Some(Duration::from_secs_f64(timeout_secs)),
                env,
                ..ColdOptions::default()
            };
            match sdk.cold_exec(&effective_command, &opts) {
                Ok(out) => {
                    let stdout_text = truncate_lossy(&out.stdout, MAX_MCP_OUTPUT_BYTES);
                    let stderr_text = truncate_lossy(&out.stderr, MAX_MCP_OUTPUT_BYTES);
                    let payload = json!({
                        "session_id": session_id,
                        "exit_code": out.exit_code,
                        "stdout": stdout_text,
                        "stderr": stderr_text,
                    });
                    Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                        }],
                        "isError": out.exit_code != 0
                    }))
                }
                Err(err) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("cowsh_session_exec failed: {err}")
                    }],
                    "isError": true
                })),
            }
        }
        "cowsh_session_diff" => {
            let session_id = args
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `session_id`".to_owned()))?;
            let patch = args.get("patch").and_then(Value::as_bool).unwrap_or(false);
            let Some(session) = sessions.sessions.get(session_id) else {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("unknown session `{session_id}`") }],
                    "isError": true
                }));
            };
            match sdk.diff_disk(&session.snapshot, &session.disk_path, patch) {
                Ok(report) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&report).unwrap_or_default()
                    }],
                    "isError": false
                })),
                Err(err) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("cowsh_session_diff failed: {err}")
                    }],
                    "isError": true
                })),
            }
        }
        "cowsh_session_close" => {
            let session_id = args
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `session_id`".to_owned()))?;
            let commit = args.get("commit").and_then(Value::as_bool).unwrap_or(false);
            let Some(session) = sessions.sessions.remove(session_id) else {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("unknown session `{session_id}`") }],
                    "isError": true
                }));
            };
            if commit {
                match sdk.commit_disk(&session.snapshot, &session.disk_path, false, None, None) {
                    Ok(manifest) => {
                        let payload = json!({
                            "session_id": session_id,
                            "closed": true,
                            "committed": true,
                            "snapshot": session.snapshot,
                            "disk_sha256": manifest.disk_sha256,
                        });
                        Ok(json!({
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                            }],
                            "isError": false
                        }))
                    }
                    Err(err) => {
                        let _ = fs::remove_file(&session.disk_path);
                        Ok(json!({
                            "content": [{
                                "type": "text",
                                "text": format!("cowsh_session_close commit failed: {err}")
                            }],
                            "isError": true
                        }))
                    }
                }
            } else {
                let _ = fs::remove_file(&session.disk_path);
                let payload = json!({
                    "session_id": session_id,
                    "closed": true,
                    "committed": false,
                });
                Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string_pretty(&payload).unwrap_or_default()
                    }],
                    "isError": false
                }))
            }
        }
        other => Err((-32602, format!("unknown tool: {other}"))),
    }
}

fn parse_workdir_arg(value: Option<&Value>) -> Result<Option<&str>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let dir = v
                .as_str()
                .ok_or_else(|| (-32602, "`workdir` must be a string".to_owned()))?;
            if !dir.starts_with('/') || dir.contains('\0') {
                return Err((
                    -32602,
                    "`workdir` must be an absolute path without NUL bytes".to_owned(),
                ));
            }
            Ok(Some(dir))
        }
    }
}

fn parse_string_array_arg(
    value: Option<&Value>,
    field_name: &str,
) -> Result<Vec<String>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().ok_or_else(|| {
                    (
                        -32602,
                        format!("each entry in `{field_name}` must be a string"),
                    )
                })?;
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
            }
            Ok(out)
        }
        _ => Err((
            -32602,
            format!("`{field_name}` must be an array of strings"),
        )),
    }
}

fn parse_env_arg(value: Option<&Value>) -> Result<Option<Vec<String>>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut env = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| (-32602, "each entry in `env` must be a string".to_owned()))?;
                if !s.contains('=') || s.starts_with('=') || s.contains('\0') {
                    return Err((
                        -32602,
                        "each entry in `env` must be a valid KEY=VALUE string".to_owned(),
                    ));
                }
                env.push(s.to_owned());
            }
            Ok(Some(env))
        }
        Some(Value::Object(map)) => {
            let mut env = Vec::with_capacity(map.len());
            for (k, v) in map {
                if k.is_empty() || k.contains('=') || k.contains('\0') {
                    return Err((-32602, format!("invalid env key `{k}`")));
                }
                let val = v
                    .as_str()
                    .ok_or_else(|| (-32602, format!("env value for `{k}` must be a string")))?;
                if val.contains('\0') {
                    return Err((-32602, format!("env value for `{k}` contains NUL byte")));
                }
                env.push(format!("{k}={val}"));
            }
            Ok(Some(env))
        }
        _ => Err((
            -32602,
            "`env` must be an array of KEY=VALUE strings or an object".to_owned(),
        )),
    }
}

fn apply_workdir(command: &str, workdir: Option<&str>) -> String {
    match workdir {
        Some(dir) => {
            let escaped = dir.replace('\'', "'\\''");
            format!("cd '{escaped}' && {command}")
        }
        None => command.to_owned(),
    }
}

fn truncate_lossy(bytes: &[u8], limit: usize) -> String {
    if bytes.len() <= limit {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let mut s = String::from_utf8_lossy(&bytes[..limit]).into_owned();
        s.push_str(&format!("\n... [truncated {} bytes]", bytes.len() - limit));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_ping_and_tools_list_roundtrip() {
        let sdk = Cowsh::with_home(std::env::temp_dir().join("cowsh-mcp-unit-test"));
        let mut sessions = SessionManager::default();

        let init_reply = handle_line(
            &sdk,
            &mut sessions,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .unwrap();
        let init_json: Value = serde_json::from_str(&init_reply).unwrap();
        assert_eq!(init_json["id"], 1);
        assert_eq!(init_json["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init_json["result"]["serverInfo"]["name"], "cowsh");

        assert!(
            handle_line(
                &sdk,
                &mut sessions,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            )
            .is_none()
        );

        let ping_reply = handle_line(
            &sdk,
            &mut sessions,
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        )
        .unwrap();
        let ping_json: Value = serde_json::from_str(&ping_reply).unwrap();
        assert_eq!(ping_json["id"], 2);
        assert!(ping_json["result"].is_object());

        let list_reply = handle_line(
            &sdk,
            &mut sessions,
            r#"{"jsonrpc":"2.0","id":"req-3","method":"tools/list"}"#,
        )
        .unwrap();
        let list_json: Value = serde_json::from_str(&list_reply).unwrap();
        let tools = list_json["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 8);
        assert_eq!(tools[0]["name"], "cowsh_exec");
        assert_eq!(tools[1]["name"], "cowsh_list_snapshots");
        assert_eq!(tools[2]["name"], "cowsh_pool_status");
        assert_eq!(tools[3]["name"], "cowsh_matrix");
        assert_eq!(tools[4]["name"], "cowsh_session_start");
        assert_eq!(tools[5]["name"], "cowsh_session_exec");
        assert_eq!(tools[6]["name"], "cowsh_session_diff");
        assert_eq!(tools[7]["name"], "cowsh_session_close");

        let unknown = handle_line(
            &sdk,
            &mut sessions,
            r#"{"jsonrpc":"2.0","id":4,"method":"unknown/method"}"#,
        )
        .unwrap();
        let unknown_json: Value = serde_json::from_str(&unknown).unwrap();
        assert_eq!(unknown_json["error"]["code"], -32601);
    }

    #[test]
    fn mcp_pool_status_uses_configured_active_default_snapshot() {
        let home = std::env::temp_dir().join(format!("cowsh-mcp-def-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let sdk = Cowsh::with_home(&home);
        let mut sessions = SessionManager::default();
        std::fs::create_dir_all(sdk.store().snapshot("ubuntu").unwrap()).unwrap();
        sdk.store().set_default_snapshot("ubuntu").unwrap();

        let reply = handle_line(
            &sdk,
            &mut sessions,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"cowsh_pool_status","arguments":{}}}"#,
        )
        .unwrap();
        let json: Value = serde_json::from_str(&reply).unwrap();
        let text = json["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["snapshot"], "ubuntu");
        assert_eq!(payload["running"], false);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn mcp_exec_schema_and_arg_helpers_support_workdir_env_and_net_allow() {
        let defs = tool_definitions();
        let exec_props = &defs[0]["inputSchema"]["properties"];
        assert_eq!(exec_props["workdir"]["type"], "string");
        assert_eq!(exec_props["env"]["type"], "array");
        assert_eq!(exec_props["net_allow"]["type"], "array");

        assert_eq!(
            apply_workdir("pwd", Some("/app/it's here")),
            "cd '/app/it'\\''s here' && pwd"
        );
        assert_eq!(apply_workdir("pwd", None), "pwd");

        let arr = json!(["FOO=bar", "BAZ=1=2"]);
        assert_eq!(
            parse_env_arg(Some(&arr)).unwrap(),
            Some(vec!["FOO=bar".to_owned(), "BAZ=1=2".to_owned()])
        );
        let obj = json!({"A": "1"});
        assert_eq!(
            parse_env_arg(Some(&obj)).unwrap(),
            Some(vec!["A=1".to_owned()])
        );
        assert!(parse_env_arg(Some(&json!(["NO_EQUALS"]))).is_err());

        let allow = json!(["pypi.org", "*.github.com"]);
        assert_eq!(
            parse_string_array_arg(Some(&allow), "net_allow").unwrap(),
            vec!["pypi.org".to_owned(), "*.github.com".to_owned()]
        );
    }
}
