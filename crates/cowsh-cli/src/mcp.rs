use std::io::{self, BufRead, Write};
use std::time::Duration;

use cowsh_sdk::{Cowsh, ExecOptions, MatrixConfig};
use serde_json::{Value, json};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_MCP_TIMEOUT_SECS: f64 = 30.0;
const MAX_MCP_OUTPUT_BYTES: usize = 512 * 1024;

/// Runs a JSON-RPC 2.0 Model Context Protocol (MCP) server over stdin/stdout.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let sdk = Cowsh::open()?;

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&sdk, trimmed) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

fn handle_line(sdk: &Cowsh, line: &str) -> Option<String> {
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
                }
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
        "tools/call" => match handle_tool_call(sdk, &params) {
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
                    "stdin": {
                        "type": "string",
                        "description": "Optional UTF-8 stdin payload passed to the command."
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
        }
    ])
}

fn handle_tool_call(sdk: &Cowsh, params: &Value) -> Result<Value, (i32, String)> {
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
            let stdin = args
                .get("stdin")
                .and_then(Value::as_str)
                .map(|s| s.as_bytes().to_vec());

            let opts = ExecOptions {
                stdin,
                keep_disk: false,
                use_pool: !net,
                net,
                publish: Vec::new(),
                timeout: Some(Duration::from_secs_f64(timeout_secs)),
                env: None,
                rows: 24,
                cols: 80,
            };

            match sdk.exec(&snapshot, command, &opts) {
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
        other => Err((-32602, format!("unknown tool: {other}"))),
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

        let init_reply = handle_line(
            &sdk,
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
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            )
            .is_none()
        );

        let ping_reply = handle_line(&sdk, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#).unwrap();
        let ping_json: Value = serde_json::from_str(&ping_reply).unwrap();
        assert_eq!(ping_json["id"], 2);
        assert!(ping_json["result"].is_object());

        let list_reply = handle_line(
            &sdk,
            r#"{"jsonrpc":"2.0","id":"req-3","method":"tools/list"}"#,
        )
        .unwrap();
        let list_json: Value = serde_json::from_str(&list_reply).unwrap();
        let tools = list_json["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);
        assert_eq!(tools[0]["name"], "cowsh_exec");
        assert_eq!(tools[1]["name"], "cowsh_list_snapshots");
        assert_eq!(tools[2]["name"], "cowsh_pool_status");
        assert_eq!(tools[3]["name"], "cowsh_matrix");

        let unknown = handle_line(
            &sdk,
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
        std::fs::create_dir_all(sdk.store().snapshot("ubuntu").unwrap()).unwrap();
        sdk.store().set_default_snapshot("ubuntu").unwrap();

        let reply = handle_line(
            &sdk,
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
}
