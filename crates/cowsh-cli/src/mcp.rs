use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cowsh_sdk::{
    ColdOptions, Cowsh, ExecOptions, HostMount, MatrixConfig, MatrixCopySpec, NetPolicy, ide, pool,
    validate_host_mount,
};
use serde_json::{Value, json};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_MCP_TIMEOUT_SECS: f64 = 30.0;
const MAX_MCP_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_MCP_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MCP_STDIN_BYTES: usize = 4 * 1024 * 1024;
const MAX_MCP_ENV_VARS: usize = 256;
const MAX_MCP_MATRIX_TARGETS: usize = 32;
const MAX_MCP_SESSIONS: usize = 16;

static NEXT_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

struct McpSession {
    snapshot: String,
    disk_path: PathBuf,
    ram_size: usize,
    vcpu_count: u32,
    default_mount: Option<HostMount>,
    default_net: bool,
    default_net_allow: Vec<String>,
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
    if let Err(err) = fs::copy(src, dst) {
        let _ = fs::remove_file(dst);
        return Err(err);
    }
    Ok(())
}

fn cleanup_stale_session_disks(tmp_dir: &Path) {
    let current_uid = unsafe { libc::getuid() };
    let Ok(entries) = fs::read_dir(tmp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("mcp-sess-") else {
            continue;
        };
        let Some(pid_str) = rest.split('-').next() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid == std::process::id() || ide::is_pid_alive(pid) {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_file()
            && meta.uid() == current_uid
        {
            let _ = fs::remove_file(&path);
        }
    }
}

enum LineRead {
    Eof,
    Line(String),
    TooLarge,
}

fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    let n = reader
        .by_ref()
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(LineRead::Eof);
    }
    if buf.len() > max_bytes && !buf.ends_with(b"\n") {
        // Drain the rest of the oversized line so subsequent requests parse cleanly.
        loop {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                reader.consume(pos + 1);
                break;
            }
            let len = chunk.len();
            reader.consume(len);
        }
        return Ok(LineRead::TooLarge);
    }
    if buf.len() > max_bytes {
        return Ok(LineRead::TooLarge);
    }
    let line = String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(LineRead::Line(line))
}

/// Runs a JSON-RPC 2.0 Model Context Protocol (MCP) server over stdin/stdout.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut out = io::BufWriter::new(stdout.lock());
    let sdk = Cowsh::open()?;
    cleanup_stale_session_disks(&sdk.store().tmp_dir());
    let mut sessions = SessionManager::default();

    loop {
        match read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES)? {
            LineRead::Eof => break,
            LineRead::TooLarge => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32600,
                        "message": format!("request line exceeds maximum size of {MAX_MCP_LINE_BYTES} bytes")
                    }
                });
                writeln!(out, "{err}")?;
                out.flush()?;
            }
            LineRead::Line(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(reply) = handle_line(&sdk, &mut sessions, trimmed) {
                    writeln!(out, "{reply}")?;
                    out.flush()?;
                }
            }
        }
    }
    Ok(())
}

fn is_valid_jsonrpc_id(id: &Value) -> bool {
    match id {
        Value::String(_) | Value::Null => true,
        Value::Number(n) => n.is_i64() || n.is_u64() || n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

fn jsonrpc_error(id: Value, code: i32, message: impl Into<String>) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() }
    })
    .to_string()
}

fn handle_line(sdk: &Cowsh, sessions: &mut SessionManager, line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32700,
                format!("parse error: {err}"),
            ));
        }
    };

    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "invalid request: expected JSON object (batch arrays are not supported)",
        ));
    };

    let raw_id = obj.get("id");
    let id = match raw_id {
        None => None,
        Some(v) if is_valid_jsonrpc_id(v) => Some(v.clone()),
        Some(_) => {
            return Some(jsonrpc_error(
                Value::Null,
                -32600,
                "invalid request: `id` must be a string, number, or null",
            ));
        }
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "invalid request: `jsonrpc` must be \"2.0\"",
        ));
    }

    let method = match obj.get("method").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m,
        _ => {
            return Some(jsonrpc_error(
                id.unwrap_or(Value::Null),
                -32600,
                "invalid request: missing or invalid `method`",
            ));
        }
    };

    // JSON-RPC notifications have no `id` and must not receive a response.
    // An `id`-bearing request (even starting with `notifications/`) must receive a response.
    let id = id?;
    let params = match obj.get("params") {
        None | Some(Value::Null) => Value::Null,
        Some(v) if v.is_object() => v.clone(),
        Some(_) => {
            return Some(jsonrpc_error(
                id,
                -32602,
                "invalid params: expected JSON object",
            ));
        }
    };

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
                "instructions": "cowsh runs isolated ARM64 Linux microVMs on macOS with Copy-on-Write snapshots. Use cowsh_exec for one-shot ephemeral commands (network is off by default; pass net or net_allow only when needed, and mount host directories via HOST:GUEST:ro when read-only). Use cowsh_session_start/exec/diff/close for multi-step stateful work on disk-backed snapshots (session mount/net/net_allow defaults are inherited by cowsh_session_exec). Use cowsh_matrix to test one command concurrently across multiple Linux distros (supports copy HOST:GUEST and excludes, plus net)."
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

pub(crate) fn tool_definitions() -> Value {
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
                        "description": "Finite positive execution timeout in seconds (default: 30, clamped to 0.1..=300)."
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
                    "mount": {
                        "type": "string",
                        "description": "Optional live VirtIO-fs host directory mount in HOST_DIR:GUEST_PATH[:ro|rw] format (bypasses the warm worker pool)."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "oneOf": [
                            { "type": "array", "items": { "type": "string" } },
                            { "type": "object", "additionalProperties": { "type": "string" } }
                        ],
                        "description": "Optional KEY=VALUE environment variables exported in the guest (array of KEY=VALUE strings or JSON object mapping keys to string values)."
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
                        "minimum": 1,
                        "maximum": 64,
                        "description": "Max concurrent microVMs (1..=64, default: auto)."
                    },
                    "fail_fast": {
                        "type": "boolean",
                        "description": "Cancel remaining targets on first failure (default: false)."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Enable user-space NAT networking (default: false)."
                    },
                    "copy": {
                        "type": "string",
                        "description": "Optional host file or directory copied into each guest in HOST_PATH:GUEST_PATH format."
                    },
                    "excludes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional glob patterns excluded when packing `copy`."
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Per-target finite positive timeout in seconds (default: 30, clamped to 0.1..=300)."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "oneOf": [
                            { "type": "array", "items": { "type": "string" } },
                            { "type": "object", "additionalProperties": { "type": "string" } }
                        ],
                        "description": "Optional KEY=VALUE environment variables exported in each guest (array of KEY=VALUE strings or JSON object)."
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
                    },
                    "mount": {
                        "type": "string",
                        "description": "Optional default VirtIO-fs host directory mount (HOST_DIR:GUEST_PATH[:ro|rw]) inherited by cowsh_session_exec calls."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Optional default NAT networking setting inherited by cowsh_session_exec calls (default: false)."
                    },
                    "net_allow": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional default egress allowlist rules inherited by cowsh_session_exec calls (implies net=true)."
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
                        "description": "Finite positive execution timeout in seconds (default: 30, clamped to 0.1..=300)."
                    },
                    "net": {
                        "type": "boolean",
                        "description": "Optional NAT networking override. Defaults to the session's net setting (false if unset); pass false with net_allow: [] to disable."
                    },
                    "net_allow": {
                        "type": ["array", "null"],
                        "items": { "type": "string" },
                        "description": "Optional egress allowlist override (domains, IPs, or CIDRs; blocks private LAN/metadata and implies net=true). Defaults to the session's net_allow; pass null only when the session started without a non-empty net_allow."
                    },
                    "stdin": {
                        "type": "string",
                        "description": "Optional UTF-8 stdin payload passed to the command."
                    },
                    "mount": {
                        "type": ["string", "null"],
                        "description": "Optional VirtIO-fs mount override (HOST_DIR:GUEST_PATH[:ro|rw]). Defaults to the session's mount; pass null to disable for this call."
                    },
                    "workdir": {
                        "type": "string",
                        "description": "Absolute guest working directory to cd into before running the command."
                    },
                    "env": {
                        "oneOf": [
                            { "type": "array", "items": { "type": "string" } },
                            { "type": "object", "additionalProperties": { "type": "string" } }
                        ],
                        "description": "Optional KEY=VALUE environment variables exported in the guest (array of KEY=VALUE strings or JSON object)."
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

fn env_flag_disabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
}

fn check_host_path_allowed_roots(host_path: &Path, field: &str) -> Result<(), (i32, String)> {
    let Some(raw) = std::env::var_os("COWSH_MCP_ALLOWED_ROOTS").filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let canon_host = fs::canonicalize(host_path).map_err(|e| {
        (
            -32602,
            format!("invalid `{field}` host path `{}`: {e}", host_path.display()),
        )
    })?;
    for root in std::env::split_paths(&raw) {
        if let Ok(canon_root) = fs::canonicalize(&root)
            && canon_host.starts_with(&canon_root)
        {
            return Ok(());
        }
    }
    Err((
        -32602,
        format!(
            "`{field}` host path `{}` is outside COWSH_MCP_ALLOWED_ROOTS",
            host_path.display()
        ),
    ))
}

fn check_mount_policy(mount: Option<&HostMount>) -> Result<(), (i32, String)> {
    let Some(m) = mount else {
        return Ok(());
    };
    if env_flag_disabled("COWSH_MCP_ALLOW_MOUNTS") {
        return Err((
            -32602,
            "host mounts are disabled by COWSH_MCP_ALLOW_MOUNTS=0".to_owned(),
        ));
    }
    check_host_path_allowed_roots(&m.host_path, "mount")
}

fn check_copy_policy(copy: Option<&MatrixCopySpec>) -> Result<(), (i32, String)> {
    let Some(c) = copy else {
        return Ok(());
    };
    if env_flag_disabled("COWSH_MCP_ALLOW_MOUNTS") {
        return Err((
            -32602,
            "host copy paths are disabled by COWSH_MCP_ALLOW_MOUNTS=0".to_owned(),
        ));
    }
    check_host_path_allowed_roots(&c.host_path, "copy")
}

fn parse_optional_string<'a>(
    value: Option<&'a Value>,
    field: &str,
) -> Result<Option<&'a str>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err((-32602, format!("`{field}` must be a string"))),
    }
}

fn parse_optional_bool(
    value: Option<&Value>,
    field: &str,
    default: bool,
) -> Result<bool, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err((-32602, format!("`{field}` must be a boolean"))),
    }
}

fn parse_stdin_arg(value: Option<&Value>) -> Result<Option<Vec<u8>>, (i32, String)> {
    let Some(s) = parse_optional_string(value, "stdin")? else {
        return Ok(None);
    };
    if s.len() > MAX_MCP_STDIN_BYTES {
        return Err((
            -32602,
            format!("`stdin` exceeds maximum size of {MAX_MCP_STDIN_BYTES} bytes"),
        ));
    }
    Ok(Some(s.as_bytes().to_vec()))
}

fn parse_jobs_arg(value: Option<&Value>) -> Result<usize, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                (
                    -32602,
                    "`jobs` must be an integer between 1 and 64".to_owned(),
                )
            })?;
            if n == 0 || n > 64 {
                return Err((-32602, "`jobs` must be between 1 and 64".to_owned()));
            }
            Ok(n as usize)
        }
    }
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
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        Some(_) => {
            return Err((-32602, "`arguments` must be a JSON object".to_owned()));
        }
    };

    match name {
        "cowsh_exec" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `command`".to_owned()))?;
            let snapshot = parse_optional_string(args.get("snapshot"), "snapshot")?
                .map(str::to_owned)
                .unwrap_or_else(|| sdk.store().active_default_snapshot());
            let timeout_secs = parse_timeout_arg(args.get("timeout_secs"))?;
            let net = parse_optional_bool(args.get("net"), "net", false)?;
            let net_allow = parse_net_allow_arg(args.get("net_allow"))?;
            let mount = parse_mount_arg(args.get("mount"))?;
            check_mount_policy(mount.as_ref())?;
            let stdin = parse_stdin_arg(args.get("stdin"))?;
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
                mount,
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
            let snapshot = parse_optional_string(args.get("snapshot"), "snapshot")?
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
            if targets.is_empty() || targets.len() > MAX_MCP_MATRIX_TARGETS {
                return Err((
                    -32602,
                    format!(
                        "`targets` must contain between 1 and {MAX_MCP_MATRIX_TARGETS} entries"
                    ),
                ));
            }
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing required string `command`".to_owned()))?;
            let timeout_secs = parse_timeout_arg(args.get("timeout_secs"))?;
            let copy = parse_copy_arg(args.get("copy"))?;
            check_copy_policy(copy.as_ref())?;
            let excludes = parse_string_array_arg(args.get("excludes"), "excludes")?;
            let workdir = parse_workdir_arg(args.get("workdir"))?;
            let env = parse_env_arg(args.get("env"))?;
            let mut cfg = MatrixConfig::new(targets, command);
            cfg.jobs = parse_jobs_arg(args.get("jobs"))?;
            cfg.fail_fast = parse_optional_bool(args.get("fail_fast"), "fail_fast", false)?;
            cfg.net = parse_optional_bool(args.get("net"), "net", false)?;
            cfg.timeout = Some(Duration::from_secs_f64(timeout_secs));
            cfg.copy = copy;
            cfg.excludes = excludes;
            cfg.workdir = workdir.map(str::to_owned);
            if let Some(entries) = env {
                cfg.env = entries;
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
            if sessions.sessions.len() >= MAX_MCP_SESSIONS {
                return Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("maximum concurrent MCP sessions reached ({MAX_MCP_SESSIONS}); close an existing session first")
                    }],
                    "isError": true
                }));
            }
            let default_mount = parse_mount_arg(args.get("mount"))?;
            check_mount_policy(default_mount.as_ref())?;
            if let Some(ref mount) = default_mount
                && let Err(err) = validate_host_mount(mount)
            {
                return Ok(json!({
                    "content": [{ "type": "text", "text": format!("invalid session mount: {err}") }],
                    "isError": true
                }));
            }
            let default_net_allow = parse_net_allow_arg(args.get("net_allow"))?;
            let default_net = parse_optional_bool(args.get("net"), "net", false)?
                || !default_net_allow.is_empty();
            let snapshot = parse_optional_string(args.get("snapshot"), "snapshot")?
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
                        "text": format!("snapshot `{snapshot}` does not have a base.ext4 disk; check `disk_mib != null` in `cowsh_list_snapshots` or create a distro snapshot first with `cowsh distro create <preset>` (e.g. `alpine`, `ubuntu`, `debian`)")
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
                "net": default_net,
                "net_allow": default_net_allow,
                "mount": default_mount.as_ref().map(|m| format!(
                    "{}:{}:{}",
                    m.host_path.display(),
                    m.guest_path,
                    if m.read_only { "ro" } else { "rw" }
                )),
            });
            sessions.sessions.insert(
                session_id,
                McpSession {
                    snapshot,
                    disk_path,
                    ram_size: manifest.ram_size as usize,
                    vcpu_count: manifest.vcpu_count,
                    default_mount,
                    default_net,
                    default_net_allow,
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
            let timeout_secs = parse_timeout_arg(args.get("timeout_secs"))?;
            let net_allow = match args.get("net_allow") {
                None => session.default_net_allow.clone(),
                Some(Value::Null) => {
                    if !session.default_net_allow.is_empty() {
                        return Err((
                            -32602,
                            "cannot clear a session's non-empty `net_allow`".to_owned(),
                        ));
                    }
                    Vec::new()
                }
                Some(v) => {
                    let requested = parse_net_allow_arg(Some(v))?;
                    if !session.default_net_allow.is_empty() {
                        if requested.is_empty() {
                            return Err((
                                -32602,
                                "cannot clear a session's non-empty `net_allow`".to_owned(),
                            ));
                        }
                        for rule in &requested {
                            if !session
                                .default_net_allow
                                .iter()
                                .any(|allowed| allowed.eq_ignore_ascii_case(rule))
                            {
                                return Err((
                                    -32602,
                                    format!(
                                        "cannot widen session `net_allow` with `{rule}` (not in session allowlist)"
                                    ),
                                ));
                            }
                        }
                    }
                    requested
                }
            };
            let net = match args.get("net") {
                None => session.default_net || !net_allow.is_empty(),
                Some(Value::Null) => !net_allow.is_empty(),
                Some(v) => {
                    let enabled = v
                        .as_bool()
                        .ok_or_else(|| (-32602, "`net` must be a boolean".to_owned()))?;
                    enabled || !net_allow.is_empty()
                }
            };
            let mount = match args.get("mount") {
                None => session.default_mount.clone(),
                Some(Value::Null) => None,
                Some(v) => {
                    let requested = parse_mount_arg(Some(v))?;
                    check_mount_policy(requested.as_ref())?;
                    if let (Some(def_m), Some(req_m)) = (&session.default_mount, &requested) {
                        let def_canon = fs::canonicalize(&def_m.host_path).map_err(|e| {
                            (
                                -32602,
                                format!(
                                    "session mount `{}` is invalid: {e}",
                                    def_m.host_path.display()
                                ),
                            )
                        })?;
                        let req_canon = fs::canonicalize(&req_m.host_path).map_err(|e| {
                            (
                                -32602,
                                format!(
                                    "mount host path `{}` is invalid: {e}",
                                    req_m.host_path.display()
                                ),
                            )
                        })?;
                        if req_canon != def_canon {
                            return Err((
                                -32602,
                                "cannot override session mount to a different host path".to_owned(),
                            ));
                        }
                        if def_m.read_only && !req_m.read_only {
                            return Err((
                                -32602,
                                "cannot widen a read-only session mount to read-write".to_owned(),
                            ));
                        }
                    }
                    requested
                }
            };
            let stdin = parse_stdin_arg(args.get("stdin"))?;
            let workdir = parse_workdir_arg(args.get("workdir"))?;
            let env = parse_env_arg(args.get("env"))?;
            let effective_command = apply_workdir(command, workdir);

            let opts = ColdOptions {
                disk: Some(session.disk_path.clone()),
                mount,
                ram_size: session.ram_size,
                vcpu_count: session.vcpu_count,
                net,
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
            let patch = parse_optional_bool(args.get("patch"), "patch", false)?;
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
            let commit = parse_optional_bool(args.get("commit"), "commit", false)?;
            if commit && env_flag_disabled("COWSH_MCP_ALLOW_COMMIT") {
                return Err((
                    -32602,
                    "session commit is disabled by COWSH_MCP_ALLOW_COMMIT=0".to_owned(),
                ));
            }
            if commit {
                let (snapshot, disk_path) = match sessions.sessions.get(session_id) {
                    Some(s) => (s.snapshot.clone(), s.disk_path.clone()),
                    None => {
                        return Ok(json!({
                            "content": [{ "type": "text", "text": format!("unknown session `{session_id}`") }],
                            "isError": true
                        }));
                    }
                };
                match sdk.commit_disk(&snapshot, &disk_path, false, None, None) {
                    Ok(manifest) => {
                        sessions.sessions.remove(session_id);
                        let _ = pool::reload_if_running(sdk.store(), &snapshot);
                        let payload = json!({
                            "session_id": session_id,
                            "closed": true,
                            "committed": true,
                            "snapshot": snapshot,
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
                    Err(err) => Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": format!("cowsh_session_close commit failed (session kept intact): {err}")
                        }],
                        "isError": true
                    })),
                }
            } else {
                let Some(session) = sessions.sessions.remove(session_id) else {
                    return Ok(json!({
                        "content": [{ "type": "text", "text": format!("unknown session `{session_id}`") }],
                        "isError": true
                    }));
                };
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

fn parse_timeout_arg(value: Option<&Value>) -> Result<f64, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(DEFAULT_MCP_TIMEOUT_SECS),
        Some(v) => {
            let secs = v.as_f64().ok_or_else(|| {
                (
                    -32602,
                    "`timeout_secs` must be a positive number".to_owned(),
                )
            })?;
            if !secs.is_finite() || secs <= 0.0 {
                return Err((
                    -32602,
                    "`timeout_secs` must be a finite positive number".to_owned(),
                ));
            }
            Ok(secs.clamp(0.1, 300.0))
        }
    }
}

fn parse_mount_arg(value: Option<&Value>) -> Result<Option<HostMount>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| {
                (
                    -32602,
                    "`mount` must be a string in HOST_DIR:GUEST_PATH[:ro|rw] format".to_owned(),
                )
            })?;
            let parts: Vec<&str> = raw.split(':').collect();
            if !(2..=3).contains(&parts.len()) {
                return Err((
                    -32602,
                    format!("invalid `mount` spec `{raw}`; expected HOST_DIR:GUEST_PATH[:ro|rw]"),
                ));
            }
            let host = parts[0];
            let guest = parts[1];
            if host.is_empty() || host.contains('\0') {
                return Err((-32602, format!("invalid host path in `mount`: `{raw}`")));
            }
            if !guest.starts_with('/') || guest.contains('\0') {
                return Err((
                    -32602,
                    format!("guest mount path `{guest}` must be an absolute Linux path"),
                ));
            }
            let read_only = match parts.get(2).map(|m| m.trim()) {
                None | Some("rw") => false,
                Some("ro") => true,
                Some(mode) => {
                    return Err((
                        -32602,
                        format!("invalid mount mode `{mode}`; expected `ro` or `rw`"),
                    ));
                }
            };
            Ok(Some(HostMount {
                host_path: PathBuf::from(host),
                guest_path: guest.to_owned(),
                read_only,
            }))
        }
    }
}

fn parse_copy_arg(value: Option<&Value>) -> Result<Option<MatrixCopySpec>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| {
                (
                    -32602,
                    "`copy` must be a string in HOST_PATH:GUEST_PATH format".to_owned(),
                )
            })?;
            let Some((host, guest)) = raw.split_once(':') else {
                return Err((
                    -32602,
                    format!("invalid `copy` spec `{raw}`; expected HOST_PATH:GUEST_PATH"),
                ));
            };
            if host.is_empty() || host.contains('\0') {
                return Err((-32602, format!("invalid host path in `copy`: `{raw}`")));
            }
            if !guest.starts_with('/') || guest.contains('\0') {
                return Err((
                    -32602,
                    format!("guest copy path `{guest}` must be an absolute Linux path"),
                ));
            }
            Ok(Some(MatrixCopySpec {
                host_path: PathBuf::from(host),
                guest_path: guest.to_owned(),
            }))
        }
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

fn parse_net_allow_arg(value: Option<&Value>) -> Result<Vec<String>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let s = item.as_str().ok_or_else(|| {
                    (
                        -32602,
                        "each entry in `net_allow` must be a string".to_owned(),
                    )
                })?;
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err((
                        -32602,
                        "entries in `net_allow` cannot be empty or whitespace".to_owned(),
                    ));
                }
                out.push(trimmed.to_owned());
            }
            if !out.is_empty() {
                NetPolicy::from_allowlist(&out)
                    .map_err(|e| (-32602, format!("invalid `net_allow`: {e}")))?;
            }
            Ok(out)
        }
        _ => Err((-32602, "`net_allow` must be an array of strings".to_owned())),
    }
}

fn is_valid_posix_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_env_arg(value: Option<&Value>) -> Result<Option<Vec<String>>, (i32, String)> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Ok(None);
            }
            if items.len() > MAX_MCP_ENV_VARS {
                return Err((
                    -32602,
                    format!("`env` cannot exceed {MAX_MCP_ENV_VARS} entries"),
                ));
            }
            let mut env = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| (-32602, "each entry in `env` must be a string".to_owned()))?;
                let Some((k, v)) = s.split_once('=') else {
                    return Err((
                        -32602,
                        "each entry in `env` must be a valid KEY=VALUE string".to_owned(),
                    ));
                };
                if !is_valid_posix_env_key(k) || v.contains('\0') {
                    return Err((
                        -32602,
                        format!("invalid env entry `{s}`; expected POSIX KEY=VALUE"),
                    ));
                }
                env.push(s.to_owned());
            }
            Ok(Some(env))
        }
        Some(Value::Object(map)) => {
            if map.is_empty() {
                return Ok(None);
            }
            if map.len() > MAX_MCP_ENV_VARS {
                return Err((
                    -32602,
                    format!("`env` cannot exceed {MAX_MCP_ENV_VARS} entries"),
                ));
            }
            let mut env = Vec::with_capacity(map.len());
            for (k, v) in map {
                if !is_valid_posix_env_key(k) {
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
            format!("cd '{escaped}' && ( \n{command}\n )")
        }
        None => command.to_owned(),
    }
}

fn truncate_lossy(bytes: &[u8], limit: usize) -> String {
    if bytes.len() <= limit {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let mut end = limit;
        // Back up before a split multi-byte UTF-8 character so truncation aligns on a char boundary.
        while end > 0 && end > limit.saturating_sub(4) && (bytes[end] & 0b1100_0000) == 0b1000_0000
        {
            end -= 1;
        }
        let mut s = String::from_utf8_lossy(&bytes[..end]).into_owned();
        s.push_str(&format!("\n... [truncated {} bytes]", bytes.len() - end));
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
        assert_eq!(exec_props["mount"]["type"], "string");
        assert_eq!(exec_props["workdir"]["type"], "string");
        assert_eq!(exec_props["env"]["oneOf"][0]["type"], "array");
        assert_eq!(exec_props["env"]["oneOf"][1]["type"], "object");
        assert_eq!(exec_props["net_allow"]["type"], "array");

        let matrix_props = &defs[3]["inputSchema"]["properties"];
        assert_eq!(matrix_props["copy"]["type"], "string");
        assert_eq!(matrix_props["excludes"]["type"], "array");
        assert_eq!(matrix_props["env"]["oneOf"][1]["type"], "object");

        let session_start_props = &defs[4]["inputSchema"]["properties"];
        assert_eq!(session_start_props["mount"]["type"], "string");
        assert_eq!(session_start_props["net"]["type"], "boolean");
        assert_eq!(session_start_props["net_allow"]["type"], "array");

        let session_exec_props = &defs[5]["inputSchema"]["properties"];
        assert_eq!(
            session_exec_props["mount"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(session_exec_props["env"]["oneOf"][0]["type"], "array");

        assert_eq!(parse_timeout_arg(None).unwrap(), DEFAULT_MCP_TIMEOUT_SECS);
        assert_eq!(parse_timeout_arg(Some(&json!(0.01))).unwrap(), 0.1);
        assert_eq!(parse_timeout_arg(Some(&json!(999.0))).unwrap(), 300.0);
        assert!(parse_timeout_arg(Some(&json!(0.0))).is_err());
        assert!(parse_timeout_arg(Some(&json!(-5.0))).is_err());
        assert!(parse_timeout_arg(Some(&json!("30"))).is_err());

        let m = parse_mount_arg(Some(&json!("/tmp/src:/work:ro")))
            .unwrap()
            .unwrap();
        assert_eq!(m.host_path, PathBuf::from("/tmp/src"));
        assert_eq!(m.guest_path, "/work");
        assert!(m.read_only);
        assert!(parse_mount_arg(Some(&json!("/tmp/src:relative"))).is_err());
        assert!(parse_mount_arg(Some(&json!("/tmp/src:/work:bogus"))).is_err());

        let c = parse_copy_arg(Some(&json!(".:/work"))).unwrap().unwrap();
        assert_eq!(c.host_path, PathBuf::from("."));
        assert_eq!(c.guest_path, "/work");
        assert!(parse_copy_arg(Some(&json!("."))).is_err());

        assert_eq!(
            apply_workdir("pwd", Some("/app/it's here")),
            "cd '/app/it'\\''s here' && ( \npwd\n )"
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
        assert_eq!(parse_env_arg(Some(&json!([]))).unwrap(), None);
        assert_eq!(parse_env_arg(Some(&json!({}))).unwrap(), None);
        assert!(parse_env_arg(Some(&json!(["NO_EQUALS"]))).is_err());
        assert!(parse_env_arg(Some(&json!(["1BAD=val"]))).is_err());
        assert!(parse_net_allow_arg(Some(&json!([""]))).is_err());
        assert!(parse_net_allow_arg(Some(&json!(["  ", "pypi.org"]))).is_err());

        let allow = json!(["pypi.org", "*.github.com"]);
        assert_eq!(
            parse_net_allow_arg(Some(&allow)).unwrap(),
            vec!["pypi.org".to_owned(), "*.github.com".to_owned()]
        );

        assert_eq!(
            session_exec_props["net_allow"]["type"],
            json!(["array", "null"])
        );
        assert_eq!(matrix_props["jobs"]["minimum"], 1);
        assert_eq!(matrix_props["jobs"]["maximum"], 64);

        let utf8 = "aé".as_bytes(); // [b'a', 0xC3, 0xA9]
        let trunc = truncate_lossy(utf8, 2);
        assert!(trunc.starts_with("a\n... [truncated 2 bytes]"));
    }

    #[test]
    fn mcp_validates_jsonrpc_envelope_and_session_boundaries() {
        let home = std::env::temp_dir().join(format!("cowsh-mcp-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let host_a = home.join("host_a");
        let host_b = home.join("host_b");
        fs::create_dir_all(&host_a).unwrap();
        fs::create_dir_all(&host_b).unwrap();
        let sdk = Cowsh::with_home(&home);
        let mut sessions = SessionManager::default();

        // Batch arrays, empty objects, missing jsonrpc, and invalid ids return -32600.
        for bad in [
            "[]",
            "{}",
            r#"{"id":1,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
        ] {
            let reply: Value =
                serde_json::from_str(&handle_line(&sdk, &mut sessions, bad).unwrap()).unwrap();
            assert_eq!(reply["error"]["code"], -32600, "input={bad}");
        }
        // Notifications with an id must still receive a response.
        let notif_with_id: Value = serde_json::from_str(
            &handle_line(
                &sdk,
                &mut sessions,
                r#"{"jsonrpc":"2.0","id":7,"method":"notifications/initialized"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(notif_with_id["error"]["code"], -32601);

        // Session boundaries block widening :ro -> :rw, switching host path, or clearing/widening net_allow.
        sessions.sessions.insert(
            "s1".to_owned(),
            McpSession {
                snapshot: "ubuntu".to_owned(),
                disk_path: home.join("dummy.ext4"),
                ram_size: 128 * 1024 * 1024,
                vcpu_count: 1,
                default_mount: Some(HostMount::read_only(&host_a, "/work")),
                default_net: true,
                default_net_allow: vec!["pypi.org".to_owned()],
            },
        );
        let mut call = |args: Value| {
            let line = json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "cowsh_session_exec", "arguments": args }
            })
            .to_string();
            serde_json::from_str::<Value>(&handle_line(&sdk, &mut sessions, &line).unwrap())
                .unwrap()
        };
        let widen_ro = call(json!({
            "session_id": "s1",
            "command": "id",
            "mount": format!("{}:/work:rw", host_a.display())
        }));
        assert_eq!(widen_ro["error"]["code"], -32602);
        let switch_host = call(json!({
            "session_id": "s1",
            "command": "id",
            "mount": format!("{}:/work:ro", host_b.display())
        }));
        assert_eq!(switch_host["error"]["code"], -32602);
        let clear_allow = call(json!({
            "session_id": "s1",
            "command": "id",
            "net_allow": null
        }));
        assert_eq!(clear_allow["error"]["code"], -32602);
        let widen_allow = call(json!({
            "session_id": "s1",
            "command": "id",
            "net_allow": ["evil.example"]
        }));
        assert_eq!(widen_allow["error"]["code"], -32602);

        let _ = fs::remove_dir_all(&home);
    }
}
