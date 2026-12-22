---
title: Rust SDK (cowsh-sdk)
subtitle: Embed millisecond Copy-on-Write ARM64 Linux microVMs in Rust applications with Cowsh, PoolClient, Cowfile, MatrixConfig, OCI import, and pure-Rust ext4 diffs.
keywords: [cowsh-sdk, Rust SDK, embed microVM, PoolClient, Cowsh, ExecOptions, FreezeConfig, Cowfile, MatrixConfig, ext4 diff, Hypervisor.framework, Apple Silicon]
related:
  - architecture | Architecture & Internals
  - worker-pool | Worker Pool & Benchmarks
  - storage-and-networking | Disks, Diffs & Networking
---

## Overview

`cowsh-sdk` exposes the full `cowsh` microVM engine as an embeddable Rust crate. You can thaw snapshots in milliseconds, dispatch `1.5 ms` commands over a pre-warmed `CWPL v4` pool, branch snapshots from running VMs, parse and hash `Cowfile` definitions, run cross-distro matrix suites, import ARM64 OCI images, and inspect pure-Rust `ext4` filesystem diffs without shelling out to the CLI.

Add `cowsh-sdk` to your `Cargo.toml`:

```toml
[dependencies]
cowsh-sdk = "0.10"
```

> [!IMPORTANT]
> Any macOS binary that creates or thaws microVMs in-process via `Hypervisor.framework` must carry the `com.apple.security.hypervisor` entitlement. Additionally, Apple's `Hypervisor.framework` enforces a strict **one VM per OS process** limit. For concurrent VMs from a single host process, dispatch through `PoolClient` (which delegates each execution to a separate pre-warmed worker process) or `Cowsh::matrix` (which spawns isolated child processes).

### Entitlements for Embedding Binaries

Create an `entitlements.plist` next to your binary and sign it after building:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.hypervisor</key>
    <true/>
</dict>
</plist>
```

```bash
cargo build --release
codesign --entitlements entitlements.plist --force -s - target/release/your-app
```

If your application only talks to an already-running worker pool through `PoolClient::connect`, it communicates over a Unix domain socket and does not invoke `Hypervisor.framework` directly.

## Opening the Store & Running Commands

`Cowsh` is the primary high-level entry point. `Cowsh::open()` resolves `$COWSH_HOME` (falling back to `~/.cowsh`), while `Cowsh::with_home(path)` targets an isolated store directory for tests or multi-tenant services.

```rust
use std::time::Duration;
use cowsh_sdk::{Cowsh, ExecOptions};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;

    let mut opts = ExecOptions::new();
    opts.timeout = Some(Duration::from_secs(10));
    opts.env = Some(vec!["CI=1".into(), "LANG=C.UTF-8".into()]);
    opts.stdin = Some(b"hello from host\n".to_vec());

    let out = sdk.exec("alpine", "cat && uname -sr", &opts)?;
    println!("exit={} pooled={}", out.exit_code, out.used_pool);
    print!("{}", String::from_utf8_lossy(&out.stdout));
    Ok(())
}
```

### Automatic Pool Dispatch & Fallback

`Cowsh::exec` uses the warm worker pool automatically whenever `opts.use_pool` is `true`, `opts.keep_disk` is `false`, `opts.publish` is empty, `opts.net_allow` is empty, and `opts.mount` is `None` (including when `opts.net` is `true`). If no pool is running or all workers are busy, it transparently falls back to an in-process daemonless CoW thaw (`6.9 ms` median on M4).

### `ExecOptions` & `ExecOutput`

| Struct / Field | Type | Default / Behavior |
| --- | --- | --- |
| `ExecOptions::stdin` | `Option<Vec<u8>>` | `None` (bytes piped into guest command stdin) |
| `ExecOptions::keep_disk` | `bool` | `false` (when `true`, retains the APFS CoW disk clone on exit) |
| `ExecOptions::use_pool` | `bool` | `true` in `ExecOptions::new()` (set `false` to force direct thaw) |
| `ExecOptions::net` | `bool` | `false` (enable user-space TCP/UDP/DNS NAT) |
| `ExecOptions::net_allow` | `Vec<String>` | `[]` (egress allowlist rules: domains, wildcards, IPs, or CIDRs; blocks LAN/metadata and implies `net = true`) |
| `ExecOptions::publish` | `Vec<(u16, u16)>` | `[]` (`(host_port, guest_port)` localhost bindings) |
| `ExecOptions::mount` | `Option<HostMount>` | `None` (live zero-copy `virtio-fs` host directory mount; also available on `ColdOptions::mount`) |
| `ExecOptions::timeout` | `Option<Duration>` | `None` (kills guest cleanly if exceeded) |
| `ExecOptions::env` | `Option<Vec<String>>` | `None` (`KEY=VALUE` entries exported in guest) |
| `ExecOptions::rows` / `cols` | `u16` / `u16` | `24` / `80` (PTY window size) |
| `ExecOutput::exit_code` | `i32` | Guest command exit status |
| `ExecOutput::stdout` / `stderr` | `Vec<u8>` | Captured guest output buffers |
| `ExecOutput::preserved_disk` | `Option<PathBuf>` | Path to retained APFS clone when `keep_disk = true` |
| `ExecOutput::used_pool` | `bool` | `true` if served by a pre-warmed pool worker |

For a cold boot without a snapshot, call `sdk.cold_exec(command, &ColdOptions::default())`.

## Sub-3 ms Execution with `PoolClient`

For high-throughput workloads such as fuzzers, grading engines, or agent tool loops, connect directly to the `CWPL v4` pool socket via `cowsh_sdk::pool::PoolClient`. On Apple M4, `PoolClient::exec_once` achieves **1.5 ms median** latency (`35.4x` faster than cold boot).

```rust
use cowsh_sdk::pool::PoolClient;
use cowsh_sdk::Cowsh;

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;

    // Ensure a 4-worker pool is running for the "default" snapshot
    let status = sdk.start_pool("default", 4)?;
    println!("pool ready={}/{} first_ready={}ms", status.ready, status.target_size, status.first_ready_ms);

    // Pre-encode a single CWPL v4 command frame for repeated dispatch
    let client = PoolClient::connect(sdk.store(), "default", "true")?;
    for _ in 0..10 {
        match client.exec_once()? {
            Some(code) => assert_eq!(code, 0),
            None => eprintln!("pool busy or stale; retry or fall back"),
        }
    }

    sdk.stop_pool("default")?;
    Ok(())
}
```

### Pool Lifecycle & Telemetry

- `sdk.start_pool(snapshot, size)` starts a background coordinator with `1..=64` pre-warmed workers (`DEFAULT_POOL_SIZE = 4`) and waits until workers are ready.
- `sdk.pool_status(snapshot)` returns `Ok(Option<PoolStatus>)` with `ready`, `warming`, `busy`, `hits`, `busy_rejects`, `stale_rejects`, `worker_failures`, `client_timeouts`, `first_ready_ms`, `full_ready_ms`, `avg_replenish_ms`, `coordinator_phys_bytes`, and `workers_phys_bytes`.
- `sdk.stop_pool(snapshot)` and `sdk.stop_all_pools()` shut down coordinators and reap standby workers cleanly.
- `PoolClient::exec_command(...)` allows passing arbitrary file descriptors (`stdin_fd`, `stdout_fd`, `stderr_fd`), per-call environment variables, timeout, and startup tracing on a live connection.

## Snapshots & Warm Runtime Branching

Create, inspect, verify, and branch snapshots programmatically with `FreezeConfig`:

```rust
use std::time::Duration;
use cowsh_sdk::{Cowsh, FreezeConfig};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;

    // Warm-branch from an existing "alpine" snapshot with a setup script
    let mut cfg = FreezeConfig::default();
    cfg.from_snapshot = Some("alpine".into());
    cfg.setup_command = Some("apk add --no-cache python3 git".into());
    cfg.net = true;
    cfg.force = true;
    cfg.timeout = Some(Duration::from_secs(120));

    let (manifest, stdout, _stderr) = sdk.freeze_with_output("alpine-py", &cfg)?;
    println!("froze alpine-py ({} MiB RAM)", manifest.ram_size / (1024 * 1024));
    print!("{}", String::from_utf8_lossy(&stdout));

    // Verify integrity of base.mem, base.state, and manifest.json
    sdk.verify_snapshot("alpine-py")?;
    Ok(())
}
```

Available snapshot methods on `Cowsh`:

| Method | Description |
| --- | --- |
| `freeze(name, &FreezeConfig)` | Cold-freeze or warm-branch a snapshot (`from_snapshot` or `from_running`) |
| `freeze_with_output(name, &FreezeConfig)` | Same as `freeze`, also returning setup command `(manifest, stdout, stderr)` |
| `list_snapshots()` | Returns `Vec<(String, SnapshotManifest)>` for all snapshots in the store |
| `inspect_snapshot(name)` | Loads `manifest.json` metadata (RAM, vCPUs, disk size, VMM version, creation time) |
| `verify_snapshot(name)` | Validates `COWSHST7` header, memory file size, and disk integrity |
| `remove_snapshot(name)` | Removes a snapshot directory cleanly |

## Disks, Pure-Rust `ext4` Diffs & Commits

Keep a session's APFS disk clone, inspect every added, modified, or deleted file in pure Rust (no root, no loopback mount, no `e2fsprogs`), and either commit it atomically into the snapshot or apply the diff directly to a host directory:

```rust
use cowsh_sdk::{apply_ext4_diff_to_host, Cowsh, ExecOptions};
use std::path::Path;

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;

    let mut opts = ExecOptions::new();
    opts.keep_disk = true;
    opts.use_pool = false;

    let out = sdk.exec("alpine", "echo 'built=ok' > /tmp/result.txt", &opts)?;
    let clone_path = out.preserved_disk.expect("clone preserved");

    // Inspect exact filesystem changes against the base snapshot
    let diff = sdk.diff_disk("alpine", &clone_path, false)?;
    for entry in &diff.entries {
        println!("{:?} {:?} {}", entry.change, entry.kind, entry.path);
    }

    // Option A: Commit mutated disk back into snapshot (auto re-freezes for cache coherence)
    sdk.commit_disk("alpine", &clone_path, false, None, None)?;

    // Option B: Discard without touching the snapshot
    // sdk.discard_disk(&clone_path)?;

    // Or apply a diff directly onto a host directory:
    // apply_ext4_diff_to_host(&diff, Path::new("./out"))?;
    Ok(())
}
```

`cowsh-sdk` also re-exports low-level `ext4` helpers directly from `cowsh-vmm`:

- `create_ext4_from_dir`: Pack a host directory into a sparse `ext4` image in pure Rust.
- `diff_ext4`: Compute an `Ext4DiffReport` (`Ext4DiffEntry`, `Ext4DiffChange`, `Ext4EntryKind`) between two `ext4` images.
- `apply_ext4_diff_to_host`: Replay an `Ext4DiffReport` onto a host directory.
- `extract_ext4_to_dir`: Extract files from an `ext4` image to a host directory.
- `resize_ext4_image` & `validate_ext4_image`: Grow sparse `ext4` images and verify superblock metadata (`Ext4SuperSummary`).

## Programmatic `Cowfile` & `MatrixConfig`

### Parsing & Hashing a `Cowfile`

```rust
use std::path::Path;
use cowsh_sdk::cowfile::{find_cowfile, resolve_base, Cowfile};
use cowsh_sdk::Cowsh;

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;
    let ctx = Path::new(".");
    let path = find_cowfile(ctx).expect("Cowfile or Dockerfile found");

    let build_args = vec![("PYTHON_VER".into(), "3.12".into())];
    let cf = Cowfile::from_file(&path, &build_args)?;

    // Deterministic SHA-256 over instructions + all COPY contents, modes, and symlinks
    let hash = cf.compute_build_hash(ctx)?;
    let base = resolve_base(sdk.store(), &cf.from)?;
    let (setup_script, tar_stdin) = cf.compile_warm_setup(ctx)?;

    println!("from={} hash={} base={:?} script_bytes={} tar_stdin={}",
        cf.from, &hash[..12], base, setup_script.len(), tar_stdin.is_some());
    Ok(())
}
```

### Running Parallel Cross-Distro Matrix Suites

```rust
use std::path::PathBuf;
use std::time::Duration;
use cowsh_sdk::{Cowsh, MatrixConfig, MatrixCopySpec};

fn main() -> std::io::Result<()> {
    let sdk = Cowsh::open()?;

    let mut cfg = MatrixConfig::new(
        vec!["alpine".into(), "debian".into(), "ubuntu".into()],
        "uname -sr && ls -la /workspace",
    );
    cfg.jobs = 3;
    cfg.fail_fast = true;
    cfg.timeout = Some(Duration::from_secs(60));
    cfg.workdir = Some("/workspace".into());
    cfg.copy = Some(MatrixCopySpec {
        host_path: PathBuf::from("."),
        guest_path: "/workspace".into(),
    });
    cfg.excludes = vec!["target".into(), ".git".into()];

    let cowsh_bin = PathBuf::from("/Users/you/.cargo/bin/cowsh");
    let report = sdk.matrix(&cowsh_bin, &cfg)?;
    println!("passed={}/{} duration={}ms", report.passed, report.total, report.duration_ms);
    for r in &report.results {
        println!("  {} -> {:?} (exit={:?}, {}ms)", r.target, r.status, r.exit_code, r.duration_ms);
    }
    Ok(())
}
```

## OCI Image Import, Layer Cache & Distro Presets

`cowsh_sdk::oci` implements a native ARM64 OCI registry client (Docker Hub, GHCR, and private registries via `~/.docker/config.json`) with verified persistent layer caching under `$COWSH_HOME/cache/oci/sha256/`, concurrent downloads, and symlink-escaping whiteout rejection:

- `lookup_distro_preset(name)` resolves all 12 built-in presets (`alpine`, `ubuntu`, `debian`, `fedora`, `kali`, `void`, `rocky`, `alma`, `opensuse`, `centos`, `amazon`, `oracle`) to their canonical image reference, default RAM, and default disk size.
- `parse_image_ref(raw)` normalizes short names like `python:3.12-alpine` into registry, repository, and tag/digest components.
- `import_oci_image_to_ext4(...)` pulls the `linux/arm64` manifest, verifies every layer digest with `verify_blob_digest`, applies OCI whiteouts safely, and writes a ready-to-boot sparse `ext4` rootfs.
- `sdk.cache_info()` and `sdk.cache_prune()` inspect and reclaim cached OCI layer blobs (`OciCacheStats`).

## Desktop Apps & Native GUI Host (`cowsh_sdk::gui`, `cowsh_sdk::app`)

`cowsh_sdk::gui` and `cowsh_sdk::app` provide the built-in macOS window host (`GuiHost`) and native macOS `.app` launcher generator used by `cowsh --gui` and `cowsh app`:

- `GuiHost::new()` returns a `(GuiHost, GuiVmmBridge)` pair without touching AppKit; calling `GuiHost::run_event_loop(vmm_done)` on the macOS main thread creates native `NSWindow`s, blits guest Wayland BGRA8888 frames via CoreGraphics/CoreAnimation, forwards mouse/keyboard/scroll/resize/close events over `virtio-vsock`, and syncs UTF-8 text with `NSPasteboard`.
- `parse_desktop_scan_output(...)` parses FreeDesktop `.desktop` entries exported from a snapshot, stripping `%f`/`%F`/`%u`/`%U` field codes and skipping `NoDisplay=true`/`Hidden=true` entries.
- `install_app`, `remove_app`, `list_apps`, `get_app`, and `build_app_guest_command` manage Spotlight-indexable `.app` bundles under `/Applications` when writable (falling back to `~/Applications/cowsh Apps/`, or `COWSH_APPS_DIR`) and `$COWSH_HOME/apps/apps.json`.

## Python & TypeScript SDKs

Thin zero-dependency clients are also included in the repository under `sdks/`:

- **Python (`sdks/python/`)**: `Cowsh` high-level client plus a direct `CWPL v4` Unix-socket `PoolClient` (using `SCM_RIGHTS` FD passing) for ~2 ms pooled execution.
- **TypeScript (`sdks/typescript/`)**: Typed Node 18+ `Cowsh` client supporting `exec`, `matrix`, `build`, `poolStatus`/`Start`/`Stop`, and `cacheInfo`/`Prune`.
