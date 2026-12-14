mod args;
mod fetch;
mod pool;
mod self_manage;
mod store;
mod tty;

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use args::Action;
use cowsh_vmm::{
    FreezeDisk, FreezeOptions, RunIo, boot_and_freeze_with_options,
    ext4::create_ext4_image,
    layout::DEFAULT_RAM_SIZE,
    make_wake_packet,
    protocol::WakeMode,
    snapshot::{self, IfExists, SNAPSHOT_FORMAT_VERSION, SnapshotGicCompat, SnapshotManifest},
};
use store::Store;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("cowsh: {error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<u8, Box<dyn std::error::Error>> {
    let process_start = Instant::now();
    let action = args::parse(std::env::args().skip(1)).map_err(invalid_input)?;
    match action {
        Action::Help => {
            println!("{}", args::help());
            Ok(0)
        }
        Action::Version => {
            println!("cowsh {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Action::Doctor => {
            doctor()?;
            Ok(0)
        }
        Action::Update {
            version,
            force,
            refresh,
        } => {
            let store = Store::open()?;
            self_manage::update(&store, &version, force, refresh)?;
            Ok(0)
        }
        Action::Uninstall {
            yes,
            keep_data,
            data_only,
        } => {
            let store = Store::open()?;
            self_manage::uninstall(&store, yes, keep_data, data_only)?;
            Ok(0)
        }
        Action::PoolStart {
            snapshot,
            size,
            foreground,
        } => {
            pool_start(&snapshot, size, foreground)?;
            Ok(0)
        }
        Action::PoolStatus { snapshot, json } => {
            pool_status(&snapshot, json)?;
            Ok(0)
        }
        Action::PoolStop { snapshot } => {
            pool_stop(&snapshot)?;
            Ok(0)
        }
        Action::PoolExec {
            snapshot,
            command,
            batch,
            no_fallback,
            timeout_secs,
            trace_startup,
        } => pool_exec(
            &snapshot,
            command,
            batch,
            no_fallback,
            timeout_secs,
            trace_startup,
            process_start,
        ),
        Action::PoolWorker { snapshot } => {
            pool::run_worker_from_inherited_fd(&snapshot)?;
            Ok(0)
        }
        Action::PoolCoordinator {
            snapshot,
            size,
            ready_fd,
        } => {
            pool::run_coordinator(&snapshot, size, ready_fd)?;
            Ok(0)
        }
        Action::Freeze {
            name,
            kernel,
            initrd,
            disk,
            disk_size_mb,
            memory_mb,
            force,
        } => {
            freeze(&name, kernel, initrd, disk, disk_size_mb, memory_mb, force)?;
            Ok(0)
        }
        Action::DiskCreate { path, size_mb } => {
            let bytes = size_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| invalid_input("disk size overflow"))?;
            create_ext4_image(&path, bytes)?;
            println!(
                "Created sparse ext4 disk {} ({size_mb} MiB)",
                path.display()
            );
            Ok(0)
        }
        Action::SnapshotList => {
            snapshot_list()?;
            Ok(0)
        }
        Action::SnapshotRemove { name } => {
            snapshot_remove(&name)?;
            Ok(0)
        }
        Action::SnapshotInspect { name } => {
            snapshot_inspect(&name)?;
            Ok(0)
        }
        Action::SnapshotVerify { name } => {
            snapshot_verify(&name)?;
            Ok(0)
        }
        Action::Run {
            snapshot: name,
            command,
            cold,
            disk,
            keep_disk,
            memory_mb,
            timeout_secs,
            trace_startup,
        } => run_guest(
            &name,
            command,
            cold,
            disk,
            keep_disk,
            memory_mb,
            timeout_secs,
            trace_startup,
            process_start,
        ),
        Action::Bench {
            iterations,
            pool,
            pool_matrix,
            raw_csv,
        } => {
            if pool_matrix {
                bench_pool_matrix(iterations)?;
            } else {
                bench(iterations, pool, raw_csv.as_deref())?;
            }
            Ok(0)
        }
    }
}

fn ram_bytes_from_mb(memory_mb: usize) -> io::Result<usize> {
    let ram_size = memory_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| invalid_input("--memory size overflow"))?;
    if !ram_size.is_multiple_of(cowsh_vmm::layout::HOST_PAGE_SIZE) {
        return Err(invalid_input("--memory must be aligned to 16 KB"));
    }
    Ok(ram_size)
}

fn resolve_base_images(store: &Store) -> io::Result<(PathBuf, PathBuf)> {
    let kernel = find_kernel(store);
    let initrd = find_initrd(store);
    if kernel.is_file() && initrd.is_file() {
        Ok((kernel, initrd))
    } else {
        fetch::ensure_base_images(store)
    }
}

#[allow(clippy::too_many_arguments)]
fn freeze(
    name: &str,
    kernel: Option<PathBuf>,
    initrd: Option<PathBuf>,
    disk: Option<PathBuf>,
    disk_size_mb: Option<u64>,
    memory_mb: usize,
    force: bool,
) -> io::Result<()> {
    let store = Store::open()?;
    store.ensure()?;
    let freeze_disk = match (disk, disk_size_mb) {
        (Some(path), None) => FreezeDisk::File(path),
        (None, Some(mb)) => FreezeDisk::CreateMb(mb),
        (None, None) => FreezeDisk::None,
        (Some(_), Some(_)) => {
            return Err(invalid_input("cannot specify both --disk and --disk-size"));
        }
    };
    let (kernel, initrd) = match (kernel, initrd) {
        (Some(k), Some(i)) => (k, i),
        (k, i) => {
            let (default_k, default_i) = if k.is_none() || i.is_none() {
                resolve_base_images(&store)?
            } else {
                unreachable!()
            };
            (k.unwrap_or(default_k), i.unwrap_or(default_i))
        }
    };
    if !kernel.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Linux ARM64 Image not found at {}; pass --kernel PATH",
                kernel.display()
            ),
        ));
    }
    if !initrd.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "initramfs not found at {}; pass --initrd PATH",
                initrd.display()
            ),
        ));
    }
    let ram_size = ram_bytes_from_mb(memory_mb)?;
    let dir = store.snapshot(name)?;
    let quiet_stdout = std::env::var_os("COWSH_BOOTSTRAP").is_some();
    if quiet_stdout {
        eprintln!("Booting ARM64 Linux to freeze snapshot `{name}`...");
    } else {
        println!("Booting ARM64 Linux to freeze snapshot `{name}`...");
    }
    let start = Instant::now();
    let kernel_bytes = fs::read(&kernel)?;
    let initrd_bytes = fs::read(&initrd)?;
    let if_exists = if force {
        IfExists::Replace
    } else if quiet_stdout {
        IfExists::KeepExisting
    } else {
        IfExists::Error
    };
    boot_and_freeze_with_options(
        &dir,
        &kernel_bytes,
        Some(&initrd_bytes),
        ram_size,
        FreezeOptions {
            stdout: Box::new(io::stdout()),
            kernel_file: Some(kernel),
            initrd_file: Some(initrd),
            disk: freeze_disk,
            if_exists,
        },
    )?;
    if force {
        pool::reload_if_running(&store, name)?;
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    if quiet_stdout {
        eprintln!("Frozen `{name}` in {elapsed_ms:.0} ms at {}", dir.display());
    } else {
        println!("Frozen `{name}` in {elapsed_ms:.0} ms at {}", dir.display());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_guest(
    name: &str,
    command: Option<String>,
    cold: bool,
    disk: Option<PathBuf>,
    keep_disk: bool,
    memory_mb: usize,
    timeout_secs: Option<f64>,
    trace_startup: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let trace_start = (trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some())
        .then_some(process_start);
    let store = Store::open()?;
    if !cold {
        ensure_snapshot(name, &store)?;
    }
    let interactive = command.is_none();
    let mut raw_guard = if interactive && io::stdin().is_terminal() {
        Some(tty::RawTerminalGuard::new(libc::STDIN_FILENO)?)
    } else {
        None
    };
    let tty_fd = if io::stdin().is_terminal() {
        libc::STDIN_FILENO
    } else {
        libc::STDOUT_FILENO
    };
    let sig_forwarder = tty::GuestSignalForwarder::new(
        interactive && (io::stdin().is_terminal() || io::stdout().is_terminal()),
        tty_fd,
    )?;
    let (rows, cols) = {
        let (r, c) = tty::terminal_size(libc::STDIN_FILENO);
        if (r, c) != (24, 80) || io::stdin().is_terminal() {
            (r, c)
        } else {
            tty::terminal_size(libc::STDOUT_FILENO)
        }
    };
    let mode = if interactive {
        WakeMode::Interactive
    } else {
        WakeMode::Exec
    };
    let cmd_str = command.unwrap_or_default();
    let timeout = timeout_secs.map(Duration::from_secs_f64);
    let result = if cold {
        let (kernel, initrd) = resolve_base_images(&store)?;
        let ram_size = ram_bytes_from_mb(memory_mb)?;
        let kernel_bytes = fs::read(kernel)?;
        let initrd_bytes = fs::read(initrd)?;
        let wake = make_wake_packet(mode, cmd_str, rows, cols)?;
        let io_cfg = RunIo {
            stdout: Box::new(io::stdout()),
            stderr: Box::new(io::stderr()),
            enable_stdin: true,
            stdin_fd: None,
            cancel_fds: Vec::new(),
            signal_fd: Some(sig_forwarder.signal_fd()),
            resize_fd: sig_forwarder.resize_fd(),
            cold_disk: disk,
            disk_tmp_dir: None,
            keep_disk: false,
            timeout,
            trace_startup: trace_start,
        };
        cowsh_vmm::cold_boot_and_run_with_io(
            &kernel_bytes,
            Some(&initrd_bytes),
            ram_size,
            wake,
            io_cfg,
        )
    } else {
        let use_pool = !keep_disk && std::env::var_os("COWSH_NO_POOL").is_none();
        let pooled = if use_pool {
            let env = cowsh_vmm::collect_safe_env();
            match pool::try_exec(
                &store,
                name,
                mode,
                &cmd_str,
                rows,
                cols,
                &env,
                libc::STDIN_FILENO,
                libc::STDOUT_FILENO,
                libc::STDERR_FILENO,
                true,
                Some(sig_forwarder.signal_fd()),
                sig_forwarder.resize_fd(),
                timeout,
                trace_start.is_some(),
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    if let Some(guard) = &mut raw_guard {
                        let _ = guard.restore();
                    }
                    return Err(err.into());
                }
            }
        } else {
            None
        };
        if let Some(outcome) = pooled {
            if let Some(report) = outcome.trace_report {
                eprint!("{report}");
            }
            if let Some(t0) = trace_start {
                eprintln!(
                    "  pool_client_e2e:     {:7.3} ms",
                    t0.elapsed().as_secs_f64() * 1000.0
                );
            }
            Ok(outcome.exit_code)
        } else {
            let dir = store.snapshot(name)?;
            let wake = make_wake_packet(mode, cmd_str, rows, cols)?;
            let io_cfg = RunIo {
                stdout: Box::new(io::stdout()),
                stderr: Box::new(io::stderr()),
                enable_stdin: true,
                stdin_fd: None,
                cancel_fds: Vec::new(),
                signal_fd: Some(sig_forwarder.signal_fd()),
                resize_fd: sig_forwarder.resize_fd(),
                cold_disk: None,
                disk_tmp_dir: Some(store.root().join("tmp")),
                keep_disk,
                timeout,
                trace_startup: trace_start,
            };
            cowsh_vmm::thaw_and_run_with_disk_outcome(&dir, wake, io_cfg).and_then(
                |(code, preserved)| {
                    if keep_disk {
                        if let Some(path) = preserved {
                            eprintln!("Preserved CoW disk clone at {}", path.display());
                        } else {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("snapshot `{name}` does not contain a base.ext4 disk"),
                            ));
                        }
                    }
                    Ok(code)
                },
            )
        }
    };
    drop(sig_forwarder);
    if let Some(guard) = &mut raw_guard {
        guard.restore()?;
    }
    Ok(result?.clamp(0, 255) as u8)
}

enum DefaultSnapshotStatus {
    Missing,
    Ready(Box<SnapshotManifest>),
    Incompatible {
        reason: String,
        can_auto_upgrade: bool,
    },
}

fn inspect_snapshot_compat(
    dir: &std::path::Path,
    expected_gic: Option<&SnapshotGicCompat>,
    allow_auto_upgrade: bool,
) -> DefaultSnapshotStatus {
    let manifest_path = dir.join("manifest.json");
    let meta = match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_file() => meta,
        Ok(_) => {
            return DefaultSnapshotStatus::Incompatible {
                reason: "manifest.json is not a regular file".into(),
                can_auto_upgrade: false,
            };
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return DefaultSnapshotStatus::Missing;
        }
        Err(err) => {
            return DefaultSnapshotStatus::Incompatible {
                reason: format!("failed to inspect manifest.json: {err}"),
                can_auto_upgrade: false,
            };
        }
    };
    if meta.len() > 256 * 1024 {
        return DefaultSnapshotStatus::Incompatible {
            reason: "manifest.json exceeds maximum supported size".into(),
            can_auto_upgrade: false,
        };
    }
    let bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return DefaultSnapshotStatus::Incompatible {
                reason: format!("failed to read manifest.json: {err}"),
                can_auto_upgrade: false,
            };
        }
    };

    match serde_json::from_slice::<SnapshotManifest>(&bytes) {
        Ok(manifest) => {
            if let Err(err) = snapshot::validate_manifest_compat(&manifest, expected_gic) {
                return DefaultSnapshotStatus::Incompatible {
                    reason: err.to_string(),
                    can_auto_upgrade: allow_auto_upgrade
                        && is_plain_default_snapshot_dir(dir, &bytes),
                };
            }
            let has_core_files = dir.join(&manifest.memory_file).is_file()
                && dir.join(&manifest.state_file).is_file()
                && manifest
                    .disk_file
                    .as_ref()
                    .is_none_or(|disk| dir.join(disk).is_file());
            if !has_core_files {
                return DefaultSnapshotStatus::Incompatible {
                    reason: "snapshot is missing base.mem, base.state, or base.ext4".into(),
                    can_auto_upgrade: allow_auto_upgrade
                        && is_plain_default_snapshot_dir(dir, &bytes),
                };
            }
            DefaultSnapshotStatus::Ready(Box::new(manifest))
        }
        Err(err) => {
            let reason = if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(version) = raw.get("format_version").and_then(|v| v.as_u64())
                && version != u64::from(SNAPSHOT_FORMAT_VERSION)
            {
                format!(
                    "unsupported snapshot format version {version} (expected {SNAPSHOT_FORMAT_VERSION})"
                )
            } else {
                format!("invalid manifest: {err}")
            };
            DefaultSnapshotStatus::Incompatible {
                reason,
                can_auto_upgrade: allow_auto_upgrade && is_plain_default_snapshot_dir(dir, &bytes),
            }
        }
    }
}

fn is_plain_default_snapshot_dir(dir: &std::path::Path, manifest_bytes: &[u8]) -> bool {
    if fs::symlink_metadata(dir.join("base.ext4")).is_ok() {
        return false;
    }
    let Ok(raw) = serde_json::from_slice::<serde_json::Value>(manifest_bytes) else {
        return false;
    };
    let Some(obj) = raw.as_object() else {
        return false;
    };
    if obj.get("disk_file").is_some_and(|v| !v.is_null())
        || obj.get("disk_size").is_some_and(|v| !v.is_null())
    {
        return false;
    }
    if obj
        .get("ram_size")
        .and_then(|v| v.as_u64())
        .is_some_and(|ram| ram != DEFAULT_RAM_SIZE as u64)
    {
        return false;
    }
    let standard_kernel = match obj.get("kernel_file") {
        None => true,
        Some(v) if v.is_null() => true,
        Some(v) => v.as_str() == Some("Image"),
    };
    let standard_initrd = match obj.get("initrd_file") {
        None => true,
        Some(v) if v.is_null() => true,
        Some(v) => matches!(v.as_str(), Some("initramfs.cpio.gz" | "initrd.img")),
    };
    standard_kernel && standard_initrd
}

fn ensure_snapshot(name: &str, store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    let dir = store.snapshot(name)?;
    if name != "default" {
        if dir.join("manifest.json").is_file() {
            return Ok(());
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("snapshot `{name}` does not exist; run `cowsh freeze {name}` first"),
        )
        .into());
    }

    let force_rebuild = match inspect_snapshot_compat(&dir, None, true) {
        DefaultSnapshotStatus::Ready(_) => return Ok(()),
        DefaultSnapshotStatus::Missing => false,
        DefaultSnapshotStatus::Incompatible {
            reason,
            can_auto_upgrade: true,
        } => {
            eprintln!(
                "Default snapshot `default` needs refresh for cowsh {} ({reason}); rebuilding...",
                env!("CARGO_PKG_VERSION")
            );
            true
        }
        DefaultSnapshotStatus::Incompatible {
            reason,
            can_auto_upgrade: false,
        } => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "default snapshot is incompatible with cowsh {} ({reason}) and has custom disk, kernel, or memory settings; rebuild it manually with `cowsh freeze default --force ...`",
                    env!("CARGO_PKG_VERSION")
                ),
            )
            .into());
        }
    };

    let (kernel, initrd) = resolve_base_images(store)?;
    // Hypervisor.framework allows one active VM per process. Cold bootstrap therefore
    // runs as its own cowsh process before this process creates the thaw VM.
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.env("COWSH_BOOTSTRAP", "1").arg("freeze").arg("default");
    if force_rebuild {
        cmd.arg("--force");
    }
    let status = cmd
        .arg("--kernel")
        .arg(kernel)
        .arg("--initrd")
        .arg(initrd)
        .status()?;
    if !status.success() {
        return Err(
            io::Error::other(format!("default snapshot bootstrap failed with {status}")).into(),
        );
    }
    Ok(())
}

struct TempPoolGuard<'a> {
    store: &'a Store,
    snapshot: &'a str,
    active: bool,
}

impl Drop for TempPoolGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = pool::stop_if_running(self.store, self.snapshot);
        }
    }
}

fn pool_start(
    snapshot: &str,
    size: usize,
    foreground: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    store.ensure()?;
    ensure_snapshot(snapshot, &store)?;
    if foreground {
        println!("Starting foreground pool for `{snapshot}` ({size} workers)...");
        pool::run_coordinator(snapshot, size, None)?;
        return Ok(());
    }
    let status = pool::start_daemon(&store, snapshot, size)?;
    println!(
        "Pool running for `{}` ({}/{} ready, pid {}, socket {})",
        status.snapshot,
        status.ready,
        status.target_size,
        status.pid,
        status.socket.display()
    );
    Ok(())
}

fn format_mib(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0)
}

fn pool_status(snapshot: &str, json_out: bool) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    if let Some(status) = pool::query_status(&store, snapshot)? {
        if json_out {
            println!("{}", serde_json::to_string_pretty(&status.raw_json)?);
            return Ok(());
        }
        println!(
            "Pool running for `{}` (ready: {}/{}, warming: {}, busy: {}, pid: {}, socket: {})",
            status.snapshot,
            status.ready,
            status.target_size,
            status.warming,
            status.busy,
            status.pid,
            status.socket.display()
        );
        let first_s = status
            .first_ready_ms
            .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} ms"));
        let full_s = status
            .full_ready_ms
            .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} ms"));
        println!("  startup:     first_ready={first_s}, full_ready={full_s}");
        if status.replenish_samples > 0 {
            println!(
                "  replenish:   avg={:.1} ms, last={:.1} ms, max={:.1} ms (n={})",
                status.avg_replenish_ms.unwrap_or(0.0),
                status.last_replenish_ms.unwrap_or(0.0),
                status.max_replenish_ms.unwrap_or(0.0),
                status.replenish_samples
            );
        }
        println!(
            "  counters:    hits={}, busy_rejects={}, stale_rejects={}, worker_failures={}, client_timeouts={}",
            status.hits,
            status.busy_rejects,
            status.stale_rejects,
            status.worker_failures,
            status.client_timeouts
        );
        let total_phys = status.coordinator_phys_bytes + status.workers_phys_bytes;
        let total_rss = status.coordinator_rss_bytes + status.workers_rss_bytes;
        let idle_str = match (
            status.idle_worker_phys_avg_bytes,
            status.idle_worker_rss_avg_bytes,
        ) {
            (Some(p), Some(r)) => {
                format!(
                    "idle worker avg {:.2} MiB phys / {:.2} MiB RSS",
                    format_mib(p),
                    format_mib(r)
                )
            }
            _ => "no idle workers".to_owned(),
        };
        println!(
            "  memory:      coordinator {:.2} MiB phys ({:.2} MiB RSS), {idle_str} (total {:.2} MiB phys / {:.2} MiB RSS)",
            format_mib(status.coordinator_phys_bytes),
            format_mib(status.coordinator_rss_bytes),
            format_mib(total_phys),
            format_mib(total_rss)
        );
    } else if json_out {
        println!("{{\"running\":false,\"snapshot\":\"{snapshot}\"}}");
    } else {
        println!("Pool for `{snapshot}` is not running");
    }
    Ok(())
}

fn pool_exec(
    snapshot: &str,
    command: Option<String>,
    batch: bool,
    no_fallback: bool,
    timeout_secs: Option<f64>,
    trace_startup: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    if !batch {
        ensure_snapshot(snapshot, &store)?;
        let cmd_str = command.unwrap_or_default();
        let timeout = timeout_secs.map(Duration::from_secs_f64);
        let env = cowsh_vmm::collect_safe_env();
        let trace_enabled = trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some();
        let sig_forwarder = tty::GuestSignalForwarder::new(false, libc::STDIN_FILENO)?;
        if let Some(outcome) = pool::try_exec(
            &store,
            snapshot,
            WakeMode::Exec,
            &cmd_str,
            24,
            80,
            &env,
            libc::STDIN_FILENO,
            libc::STDOUT_FILENO,
            libc::STDERR_FILENO,
            true,
            Some(sig_forwarder.signal_fd()),
            None,
            timeout,
            trace_enabled,
        )? {
            if let Some(report) = outcome.trace_report {
                eprint!("{report}");
            }
            if trace_enabled {
                eprintln!(
                    "  pool_client_e2e:     {:7.3} ms",
                    process_start.elapsed().as_secs_f64() * 1000.0
                );
            }
            return Ok(outcome.exit_code.clamp(0, 255) as u8);
        }
        if no_fallback {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("pool for `{snapshot}` is unavailable or busy (--no-fallback set)"),
            )
            .into());
        }
        return run_guest(
            snapshot,
            Some(cmd_str),
            false,
            None,
            false,
            128,
            timeout_secs,
            trace_startup,
            process_start,
        );
    }

    ensure_snapshot(snapshot, &store)?;
    let snap_dir = store.snapshot(snapshot)?;
    let timeout = timeout_secs.map(Duration::from_secs_f64);
    let env = cowsh_vmm::collect_safe_env();
    let trace_enabled = trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some();
    let client = match pool::PoolClient::connect(&store, snapshot, "") {
        Ok(c) => Some(c),
        Err(_) if !no_fallback => None,
        Err(err) => return Err(err.into()),
    };

    let stdin = io::stdin();
    let mut overall_code = 0i32;
    for line in stdin.lock().lines() {
        let cmd = line?;
        if cmd.trim().is_empty() {
            continue;
        }
        let cmd_start = Instant::now();
        let code = if let Some(ref client) = client {
            match client.exec_command(
                &cmd,
                &env,
                None,
                libc::STDOUT_FILENO,
                libc::STDERR_FILENO,
                false,
                timeout,
                trace_enabled,
            )? {
                Some(outcome) => {
                    if let Some(report) = outcome.trace_report {
                        eprint!("{report}");
                    }
                    if trace_enabled {
                        eprintln!(
                            "  batch_cmd_e2e:       {:7.3} ms",
                            cmd_start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    outcome.exit_code
                }
                None if no_fallback => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!("pool for `{snapshot}` is unavailable or busy (--no-fallback set)"),
                    )
                    .into());
                }
                None => {
                    let wake = make_wake_packet(WakeMode::Exec, cmd, 24, 80)?;
                    cowsh_vmm::thaw_and_run_with_io(
                        &snap_dir,
                        wake,
                        RunIo {
                            stdout: Box::new(io::stdout()),
                            stderr: Box::new(io::stderr()),
                            enable_stdin: false,
                            timeout,
                            trace_startup: trace_enabled.then_some(cmd_start),
                            ..RunIo::default()
                        },
                    )?
                }
            }
        } else {
            let wake = make_wake_packet(WakeMode::Exec, cmd, 24, 80)?;
            cowsh_vmm::thaw_and_run_with_io(
                &snap_dir,
                wake,
                RunIo {
                    stdout: Box::new(io::stdout()),
                    stderr: Box::new(io::stderr()),
                    enable_stdin: false,
                    timeout,
                    trace_startup: trace_enabled.then_some(cmd_start),
                    ..RunIo::default()
                },
            )?
        };
        if code != 0 {
            overall_code = code;
        }
    }
    Ok(overall_code.clamp(0, 255) as u8)
}

fn pool_stop(snapshot: &str) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    if pool::stop_if_running(&store, snapshot)? {
        println!("Stopped pool for `{snapshot}`");
    } else {
        println!("Pool for `{snapshot}` is not running");
    }
    Ok(())
}

fn host_command_value(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn write_benchmark_metadata(
    raw_csv: &std::path::Path,
    default_snapshot: &std::path::Path,
    iterations: usize,
    sample_count: usize,
    pool_size: Option<usize>,
    guest_kernel: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(default_snapshot.join("manifest.json"))?)?;
    let guest_ram_bytes = manifest["ram_size"].as_u64();
    let metadata = serde_json::json!({
        "generated_at_utc": host_command_value("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]),
        "cowsh_version": env!("CARGO_PKG_VERSION"),
        "host": {
            "machine_model": host_command_value("sysctl", &["-n", "machdep.cpu.brand_string"]),
            "os_version": host_command_value("sw_vers", &["-productVersion"]),
            "os_build": host_command_value("sw_vers", &["-buildVersion"]),
            "kernel_version": host_command_value("uname", &["-r"]),
        },
        "guest": {
            "kernel_version": guest_kernel,
            "ram_bytes": guest_ram_bytes,
            "ram_mib": guest_ram_bytes.map(|bytes| bytes / (1024 * 1024)),
        },
        "pool_size": pool_size,
        "iterations_per_mode": iterations,
        "sample_count": sample_count,
        "sample_count_by_mode": {
            "cold": iterations,
            "thaw": iterations,
            "pool_cli": if pool_size.is_some() { iterations } else { 0 },
            "pool_direct": if pool_size.is_some() { iterations } else { 0 },
        },
        "raw_samples": raw_csv.file_name().map(|name| name.to_string_lossy()),
    });
    let metadata_path = raw_csv.with_extension("metadata.json");
    fs::write(metadata_path, serde_json::to_vec_pretty(&metadata)?)?;
    Ok(())
}

fn bench(
    iterations: usize,
    include_pool: bool,
    raw_csv: Option<&std::path::Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let _ = resolve_base_images(&store)?;
    ensure_snapshot("default", &store)?;
    let default_snapshot = store.snapshot("default")?;
    let executable = std::env::current_exe()?;
    let mut cold_ms = Vec::with_capacity(iterations);
    let mut thaw_ms = Vec::with_capacity(iterations);
    let mut guest_kernel = None;
    let mut raw_writer = raw_csv
        .map(|path| -> io::Result<_> {
            let mut writer = io::BufWriter::new(fs::File::create(path)?);
            writeln!(writer, "phase,iteration,order,mode,duration_ms,pool_hit")?;
            writer.flush()?;
            Ok(writer)
        })
        .transpose()?;
    for iteration in 1..=iterations {
        let modes = if iteration.is_multiple_of(2) {
            ["thaw", "cold"]
        } else {
            ["cold", "thaw"]
        };
        for (order, label) in modes.into_iter().enumerate() {
            let args = if label == "cold" {
                vec!["--cold", "-c", "true"]
            } else {
                vec!["-s", "default", "-c", "true"]
            };
            let start = Instant::now();
            let status = Command::new(&executable)
                .env("COWSH_NO_POOL", "1")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "{label} benchmark iteration {iteration} failed with {status}"
                ))
                .into());
            }
            let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
            if label == "cold" {
                cold_ms.push(duration_ms);
            } else {
                thaw_ms.push(duration_ms);
            }
            if let Some(writer) = raw_writer.as_mut() {
                writeln!(
                    writer,
                    "paired,{iteration},{},{label},{duration_ms:.6},",
                    order + 1
                )?;
                writer.flush()?;
            }
        }
    }
    if raw_writer.is_some() {
        let output = Command::new(&executable)
            .env("COWSH_NO_POOL", "1")
            .args(["-s", "default", "-c", "uname -r"])
            .output()?;
        if output.status.success() {
            guest_kernel = Some(String::from_utf8_lossy(&output.stdout).trim().to_owned());
        }
    }
    print_benchmark("Cold boot", &mut cold_ms);
    print_benchmark("CoW thaw", &mut thaw_ms);
    println!(
        "Median speedup (CoW thaw vs cold): {:.1}x",
        median(&cold_ms) / median(&thaw_ms)
    );

    let mut benchmark_pool_size = None;
    if include_pool {
        let already_running = pool::query_status(&store, "default")?.is_some();
        let mut _pool_guard = TempPoolGuard {
            store: &store,
            snapshot: "default",
            active: false,
        };
        if !already_running {
            let pool_size = std::env::var("COWSH_POOL_SIZE")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&n| (1..=pool::MAX_POOL_SIZE).contains(&n))
                .unwrap_or(pool::DEFAULT_POOL_SIZE);
            pool::start_daemon(&store, "default", pool_size)?;
            _pool_guard.active = true;
        }
        let initial_status = pool::query_status_light(&store, "default")?;
        benchmark_pool_size = initial_status.as_ref().map(|status| status.target_size);

        let mut pool_cli_ms = Vec::with_capacity(iterations);
        let mut prev_hits = initial_status.map(|status| status.hits).unwrap_or(0);
        for iteration in 1..=iterations {
            let start = Instant::now();
            let status = Command::new(&executable)
                .args(["-s", "default", "-c", "true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "pool CLI benchmark iteration {iteration} failed with {status}"
                ))
                .into());
            }
            let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
            pool_cli_ms.push(duration_ms);
            if let Some(writer) = raw_writer.as_mut() {
                let hits_after = pool::query_status_light(&store, "default")?
                    .map(|status| status.hits)
                    .unwrap_or(prev_hits);
                let pool_hit = hits_after > prev_hits;
                prev_hits = hits_after;
                writeln!(
                    writer,
                    "pool,{iteration},1,pool_cli,{duration_ms:.6},{pool_hit}"
                )?;
                writer.flush()?;
            }
        }

        let client = pool::PoolClient::connect(&store, "default", "true")?;
        let mut pool_direct_ms = Vec::with_capacity(iterations);
        let mut direct_hits = 0usize;
        for iteration in 1..=iterations {
            let start = Instant::now();
            let (code, pool_hit) = match client.exec_once()? {
                Some(code) => {
                    direct_hits += 1;
                    (code, true)
                }
                None => {
                    let wake = make_wake_packet(WakeMode::Exec, "true".to_owned(), 24, 80)?;
                    let io_cfg = RunIo {
                        stdout: Box::new(io::sink()),
                        stderr: Box::new(io::sink()),
                        enable_stdin: false,
                        ..RunIo::default()
                    };
                    (
                        cowsh_vmm::thaw_and_run_with_io(&default_snapshot, wake, io_cfg)?,
                        false,
                    )
                }
            };
            if code != 0 {
                return Err(io::Error::other(format!(
                    "pool direct benchmark iteration {iteration} exited {code}"
                ))
                .into());
            }
            let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
            pool_direct_ms.push(duration_ms);
            if let Some(writer) = raw_writer.as_mut() {
                writeln!(
                    writer,
                    "pool,{iteration},2,pool_direct,{duration_ms:.6},{pool_hit}"
                )?;
                writer.flush()?;
            }
        }

        print_benchmark("Pool (CLI)", &mut pool_cli_ms);
        print_benchmark("Pool (direct socket)", &mut pool_direct_ms);
        println!(
            "Direct pool hits: {direct_hits}/{iterations}; median speedup vs cold: CLI {:.1}x, direct {:.1}x",
            median(&cold_ms) / median(&pool_cli_ms),
            median(&cold_ms) / median(&pool_direct_ms),
        );
    }
    if let (Some(raw_csv), Some(writer)) = (raw_csv, raw_writer.as_mut()) {
        writer.flush()?;
        write_benchmark_metadata(
            raw_csv,
            &default_snapshot,
            iterations,
            iterations * (2 + if include_pool { 2 } else { 0 }),
            benchmark_pool_size,
            guest_kernel,
        )?;
        println!(
            "Raw samples: {}; run metadata: {}",
            raw_csv.display(),
            raw_csv.with_extension("metadata.json").display()
        );
    }
    Ok(())
}

fn wait_for_pool_idle(store: &Store, snapshot: &str, target_size: usize) {
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut backoff = Duration::from_micros(500);
    let max_backoff = Duration::from_millis(2);
    loop {
        if let Ok(Some(st)) = pool::query_status_light(store, snapshot)
            && st.ready >= target_size
            && st.warming == 0
            && st.busy == 0
        {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep(backoff.min(deadline.saturating_duration_since(now)));
        backoff = (backoff * 2).min(max_backoff);
    }
}

struct PoolMatrixResult {
    size: usize,
    concurrency: usize,
    total: usize,
    hits: usize,
    fallbacks: usize,
    busy_rejects: u64,
    worker_failures: u64,
    combined_ops_sec: f64,
    pool_ops_sec: f64,
    combined_p50: f64,
    combined_p95: f64,
    combined_p99: f64,
    pool_p50: Option<f64>,
    pool_p95: Option<f64>,
    fallback_p50: Option<f64>,
    fallback_p95: Option<f64>,
    min_ready: usize,
    avg_replenish_ms: Option<f64>,
    max_replenish_ms: Option<f64>,
}

fn optional_percentile(values: &[f64], pct: usize) -> Option<f64> {
    (!values.is_empty()).then(|| percentile(values, pct))
}

fn bench_pool_matrix(iterations: usize) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    if pool::query_status(&store, "default")?.is_some() {
        return Err(invalid_input(
            "pool for `default` is already running; stop it first or use a temporary COWSH_HOME for `--pool-matrix`",
        )
        .into());
    }
    let (kernel, initrd) = resolve_base_images(&store)?;
    let default_snapshot = store.snapshot("default")?;
    if !default_snapshot.join("manifest.json").is_file() {
        freeze(
            "default",
            Some(kernel),
            Some(initrd),
            None,
            None,
            128,
            false,
        )?;
    }
    let executable = std::env::current_exe()?;

    println!("=== Pool Economics & Startup/Memory Footprint ===");
    println!(
        "{:<6} {:>10} {:>10} {:>12} {:>12} {:>12}",
        "Size", "FirstReady", "FullReady", "IdlePhys/w", "IdleRSS/w", "TotalPhys"
    );

    let mut matrix_rows = Vec::new();
    for &pool_size in &[1usize, 2, 4, 8] {
        let mut guard = TempPoolGuard {
            store: &store,
            snapshot: "default",
            active: true,
        };
        let st = pool::start_daemon(&store, "default", pool_size)?;
        let total_phys = st.coordinator_phys_bytes + st.workers_phys_bytes;
        println!(
            "{:<6} {:>8.1}ms {:>8.1}ms {:>9.2}MiB {:>9.2}MiB {:>9.2}MiB",
            pool_size,
            st.first_ready_ms.unwrap_or(0.0),
            st.full_ready_ms.unwrap_or(0.0),
            format_mib(st.idle_worker_phys_avg_bytes.unwrap_or(0)),
            format_mib(st.idle_worker_rss_avg_bytes.unwrap_or(0)),
            format_mib(total_phys),
        );

        for &conc in &[1usize, 2, 4, 8, 16] {
            wait_for_pool_idle(&store, "default", pool_size);
            let total_reqs = iterations.max(conc * 4);
            let counter = Arc::new(AtomicUsize::new(0));
            let hits = Arc::new(AtomicUsize::new(0));
            let fallbacks = Arc::new(AtomicUsize::new(0));
            let barrier = Arc::new(Barrier::new(conc + 1));
            let all_latencies = Arc::new(Mutex::new(Vec::with_capacity(total_reqs)));
            let pool_latencies = Arc::new(Mutex::new(Vec::with_capacity(total_reqs)));
            let fallback_latencies = Arc::new(Mutex::new(Vec::with_capacity(total_reqs)));
            let before = pool::query_status_with_reset(&store, "default", true)?
                .ok_or_else(|| io::Error::other("pool disappeared before benchmark window"))?;

            let mut clients = Vec::with_capacity(conc);
            for _ in 0..conc {
                clients.push(pool::PoolClient::connect(&store, "default", "true")?);
            }

            let mut handles = Vec::with_capacity(conc);
            for client in clients {
                let counter = Arc::clone(&counter);
                let hits = Arc::clone(&hits);
                let fallbacks = Arc::clone(&fallbacks);
                let barrier = Arc::clone(&barrier);
                let all_latencies = Arc::clone(&all_latencies);
                let pool_latencies = Arc::clone(&pool_latencies);
                let fallback_latencies = Arc::clone(&fallback_latencies);
                let exe = executable.clone();
                handles.push(thread::spawn(move || -> io::Result<()> {
                    let mut local_lat = Vec::new();
                    let mut local_pool_lat = Vec::new();
                    let mut local_fallback_lat = Vec::new();
                    barrier.wait();
                    while counter.fetch_add(1, Ordering::Relaxed) < total_reqs {
                        let t0 = Instant::now();
                        let elapsed_ms = match client.exec_once()? {
                            Some(code) => {
                                if code != 0 {
                                    return Err(io::Error::other(format!(
                                        "pooled guest exited {code}"
                                    )));
                                }
                                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                hits.fetch_add(1, Ordering::Relaxed);
                                local_pool_lat.push(elapsed_ms);
                                elapsed_ms
                            }
                            None => {
                                let status = Command::new(&exe)
                                    .env("COWSH_NO_POOL", "1")
                                    .args(["-s", "default", "-c", "true"])
                                    .stdin(Stdio::null())
                                    .stdout(Stdio::null())
                                    .status()?;
                                if !status.success() {
                                    return Err(io::Error::other(format!(
                                        "fallback guest failed with {status}"
                                    )));
                                }
                                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                fallbacks.fetch_add(1, Ordering::Relaxed);
                                local_fallback_lat.push(elapsed_ms);
                                elapsed_ms
                            }
                        };
                        local_lat.push(elapsed_ms);
                    }
                    all_latencies.lock().unwrap().extend_from_slice(&local_lat);
                    pool_latencies
                        .lock()
                        .unwrap()
                        .extend_from_slice(&local_pool_lat);
                    fallback_latencies
                        .lock()
                        .unwrap()
                        .extend_from_slice(&local_fallback_lat);
                    Ok(())
                }));
            }

            barrier.wait();
            let wall_start = Instant::now();
            for h in handles {
                h.join()
                    .map_err(|_| io::Error::other("bench thread panicked"))??;
            }
            let wall_secs = wall_start.elapsed().as_secs_f64();

            wait_for_pool_idle(&store, "default", pool_size);
            let after = pool::query_status_with_reset(&store, "default", false)?
                .ok_or_else(|| io::Error::other("pool disappeared during benchmark window"))?;
            let mut vals = std::mem::take(&mut *all_latencies.lock().unwrap());
            vals.sort_by(f64::total_cmp);
            let hit_count = hits.load(Ordering::Relaxed);
            let fallback_count = fallbacks.load(Ordering::Relaxed);
            let mut pool_vals = std::mem::take(&mut *pool_latencies.lock().unwrap());
            let mut fallback_vals = std::mem::take(&mut *fallback_latencies.lock().unwrap());
            pool_vals.sort_by(f64::total_cmp);
            fallback_vals.sort_by(f64::total_cmp);
            let replenish_samples = after
                .replenish_samples
                .saturating_sub(before.replenish_samples);
            let replenish_total_ms =
                after.replenish_total_ms.max(before.replenish_total_ms) - before.replenish_total_ms;
            let avg_replenish_ms =
                (replenish_samples > 0).then(|| replenish_total_ms / replenish_samples as f64);
            matrix_rows.push(PoolMatrixResult {
                size: pool_size,
                concurrency: conc,
                total: total_reqs,
                hits: hit_count,
                fallbacks: fallback_count,
                busy_rejects: after.busy_rejects.saturating_sub(before.busy_rejects),
                worker_failures: after.worker_failures.saturating_sub(before.worker_failures),
                combined_ops_sec: total_reqs as f64 / wall_secs,
                pool_ops_sec: hit_count as f64 / wall_secs,
                combined_p50: median_sorted(&vals),
                combined_p95: percentile(&vals, 95),
                combined_p99: percentile(&vals, 99),
                pool_p50: optional_percentile(&pool_vals, 50),
                pool_p95: optional_percentile(&pool_vals, 95),
                fallback_p50: optional_percentile(&fallback_vals, 50),
                fallback_p95: optional_percentile(&fallback_vals, 95),
                min_ready: after.window_min_ready,
                avg_replenish_ms,
                max_replenish_ms: (after.window_max_replenish_ms > 0.0)
                    .then_some(after.window_max_replenish_ms),
            });
        }
        guard.active = false;
        pool::stop_if_running(&store, "default")?;
    }

    println!("\n=== Concurrency & Throughput Matrix (direct socket w/ fallback on BUSY) ===");
    println!(
        "{:<5} {:<5} {:<5} {:>10} {:>10} {:>8} {:>8} {:>8} {:>11} {:>11}",
        "Size",
        "Conc",
        "N",
        "Hits",
        "Ops/sec",
        "p50(ms)",
        "p95(ms)",
        "p99(ms)",
        "AvgRepl(ms)",
        "MaxRepl(ms)"
    );
    for row in &matrix_rows {
        let hit_pct = (row.hits as f64) * 100.0 / (row.total as f64);
        println!(
            "{:<5} {:<5} {:<5} {:>4}/{:<4}({:>3.0}%) {:>7.1} {:>8.1} {:>8.1} {:>8.1} {:>11.1} {:>11.1}",
            row.size,
            row.concurrency,
            row.total,
            row.hits,
            row.total,
            hit_pct,
            row.combined_ops_sec,
            row.combined_p50,
            row.combined_p95,
            row.combined_p99,
            row.avg_replenish_ms.unwrap_or(0.0),
            row.max_replenish_ms.unwrap_or(0.0),
        );
    }

    println!("\n=== Pool Hits vs Fallbacks (same workload windows) ===");
    println!(
        "{:<5} {:<5} {:>10} {:>9} {:>8} {:>10} {:>9} {:>10} {:>9} {:>9} {:>10} {:>10} {:>9}",
        "Size",
        "Conc",
        "PoolOps/s",
        "Hits",
        "Fallback",
        "BUSY",
        "Pool p50",
        "Pool p95",
        "FB p50",
        "FB p95",
        "MinReady",
        "ReplMax",
        "Failures"
    );
    for row in &matrix_rows {
        println!(
            "{:<5} {:<5} {:>10.1} {:>9} {:>8} {:>10} {:>9} {:>9} {:>9} {:>9} {:>10} {:>10.1} {:>9}",
            row.size,
            row.concurrency,
            row.pool_ops_sec,
            row.hits,
            row.fallbacks,
            row.busy_rejects,
            row.pool_p50
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}")),
            row.pool_p95
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}")),
            row.fallback_p50
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}")),
            row.fallback_p95
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}")),
            row.min_ready,
            row.max_replenish_ms.unwrap_or(0.0),
            row.worker_failures,
        );
    }
    Ok(())
}

fn print_benchmark(label: &str, values: &mut [f64]) {
    values.sort_by(f64::total_cmp);
    println!(
        "{label}: median {:.1} ms, p95 {:.1} ms, p99 {:.1} ms (min {:.1} ms, max {:.1} ms, n={})",
        median_sorted(values),
        percentile(values, 95),
        percentile(values, 99),
        values[0],
        values[values.len() - 1],
        values.len()
    );
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    median_sorted(&sorted)
}

fn median_sorted(values: &[f64]) -> f64 {
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

fn percentile(values: &[f64], pct: usize) -> f64 {
    values[((values.len() * pct).div_ceil(100)).saturating_sub(1)]
}

fn snapshot_list() -> io::Result<()> {
    let store = Store::open()?;
    let snapshots = store.manifests()?;
    if snapshots.is_empty() {
        println!("No snapshots found under {}", store.snapshots().display());
        return Ok(());
    }
    println!("NAME\tRAM\tDISK\tVMM\tCREATED (UNIX)");
    for (name, manifest) in snapshots {
        let disk_str = manifest
            .disk_size
            .map_or_else(|| "-".to_owned(), |b| format!("{} MiB", b / (1024 * 1024)));
        println!(
            "{name}\t{} MiB\t{disk_str}\t{}\t{}",
            manifest.ram_size / (1024 * 1024),
            manifest.vmm_version,
            manifest.created_at_unix
        );
    }
    Ok(())
}

fn snapshot_remove(name: &str) -> io::Result<()> {
    let store = Store::open()?;
    let _ = pool::stop_if_running(&store, name);
    let dir = store.snapshot(name)?;
    snapshot::remove_snapshot_dir(&dir)
}

fn snapshot_inspect(name: &str) -> io::Result<()> {
    let store = Store::open()?;
    let dir = store.snapshot(name)?;
    let gic = cowsh_hv::Gic::parameters()
        .ok()
        .map(|p| SnapshotGicCompat::from(&p));
    let (manifest, _) = snapshot::read_snapshot_with_gic(&dir, gic.as_ref())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?
    );
    Ok(())
}

fn snapshot_verify(name: &str) -> io::Result<()> {
    let store = Store::open()?;
    let dir = store.snapshot(name)?;
    let gic = cowsh_hv::Gic::parameters()
        .ok()
        .map(|p| SnapshotGicCompat::from(&p));
    let manifest = snapshot::verify_snapshot(&dir, gic.as_ref())?;
    println!("Snapshot `{name}` verified:");
    println!(
        "  format: v{} (vmm {}, device layout v{}, GICv{}, {} MiB RAM)",
        manifest.format_version,
        manifest.vmm_version,
        manifest.device_layout_version,
        manifest.gic_version,
        manifest.ram_size / (1024 * 1024)
    );
    println!("  base.mem SHA-256:   {}", manifest.memory_sha256);
    println!("  base.state SHA-256: {}", manifest.state_sha256);
    if let (Some(disk_sha), Some(disk_size)) = (&manifest.disk_sha256, manifest.disk_size) {
        println!(
            "  base.ext4 SHA-256:  {disk_sha} ({} MiB)",
            disk_size / (1024 * 1024)
        );
    }
    if let Some(ref k) = manifest.kernel_sha256 {
        println!("  kernel SHA-256:     {k}");
    }
    if let Some(ref i) = manifest.initramfs_sha256 {
        println!("  initramfs SHA-256:  {i}");
    }
    Ok(())
}

fn doctor() -> Result<(), Box<dyn std::error::Error>> {
    if !cfg!(target_os = "macos") {
        return Err(invalid_input("cowsh requires macOS on Apple Silicon").into());
    }
    if !cfg!(target_arch = "aarch64") {
        return Err(invalid_input("cowsh requires an Apple Silicon (arm64) host").into());
    }
    let version = Command::new("sw_vers").arg("-productVersion").output()?;
    if !version.status.success() {
        return Err(io::Error::other("sw_vers -productVersion failed").into());
    }
    let version = String::from_utf8_lossy(&version.stdout).trim().to_owned();
    let major: u32 = version
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    if major < 15 {
        return Err(
            invalid_input(format!("macOS 15 or newer is required (found {version})")).into(),
        );
    }
    cowsh_hv::probe_hypervisor()?;
    let store = Store::open()?;
    println!("macOS {version} on Apple Silicon");
    println!("Hypervisor.framework entitlement: available");
    let kernel = find_kernel(&store);
    let initrd = find_initrd(&store);
    if kernel.is_file() && initrd.is_file() {
        println!(
            "base kernel/initramfs: available ({}, {})",
            kernel.display(),
            initrd.display()
        );
    } else {
        println!("base kernel/initramfs: not cached yet (will auto-download on first run)");
    }
    let default_dir = store.snapshot("default")?;
    let expected_gic = cowsh_hv::Gic::parameters()
        .ok()
        .map(|p| SnapshotGicCompat::from(&p));
    match inspect_snapshot_compat(&default_dir, expected_gic.as_ref(), true) {
        DefaultSnapshotStatus::Missing => {
            println!("default snapshot: not created yet (will auto-freeze on first run)");
        }
        DefaultSnapshotStatus::Ready(manifest) => {
            println!(
                "default snapshot: ready (format v{}, cowsh {})",
                manifest.format_version, manifest.vmm_version
            );
        }
        DefaultSnapshotStatus::Incompatible {
            reason,
            can_auto_upgrade: true,
        } => {
            println!(
                "default snapshot: outdated ({reason}; will auto-rebuild on next `cowsh` run, or run `cowsh freeze default --force`)"
            );
        }
        DefaultSnapshotStatus::Incompatible {
            reason,
            can_auto_upgrade: false,
        } => {
            println!(
                "default snapshot: incompatible ({reason}; rebuild with `cowsh freeze default --force`)"
            );
        }
    }
    println!("cowsh home: {}", store.root().display());
    Ok(())
}

fn find_kernel(store: &Store) -> PathBuf {
    candidate_path(
        "COWSH_KERNEL",
        [
            store.kernel_default(),
            PathBuf::from("build/Image"),
            repo_root().join("build/Image"),
        ],
    )
}

fn find_initrd(store: &Store) -> PathBuf {
    candidate_path(
        "COWSH_INITRD",
        [
            store.initrd_default(),
            PathBuf::from("build/initramfs.cpio.gz"),
            repo_root().join("build/initramfs.cpio.gz"),
        ],
    )
}

fn candidate_path<const N: usize>(env_key: &str, candidates: [PathBuf; N]) -> PathBuf {
    if let Some(path) = std::env::var_os(env_key) {
        return PathBuf::from(path);
    }
    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone())
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn invalid_input(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_snapshot_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cowsh-cli-main-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn old_v2_plain_default_snapshot_allows_auto_upgrade() {
        let dir = temp_snapshot_dir("v2-plain");
        let v2_manifest = serde_json::json!({
            "format_version": 2,
            "architecture": "aarch64-apple-darwin",
            "ram_size": DEFAULT_RAM_SIZE,
            "created_at_unix": 1797169537,
            "memory_file": "base.mem",
            "state_file": "base.state",
            "kernel_file": null,
            "initrd_file": null
        });
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&v2_manifest).unwrap(),
        )
        .unwrap();

        match inspect_snapshot_compat(&dir, None, true) {
            DefaultSnapshotStatus::Incompatible {
                reason,
                can_auto_upgrade,
            } => {
                assert!(reason.contains("version 2"));
                assert!(can_auto_upgrade);
            }
            _ => panic!("expected incompatible auto-upgradeable v2 snapshot"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn outdated_default_snapshot_with_disk_or_custom_ram_does_not_auto_upgrade() {
        let dir_disk = temp_snapshot_dir("v2-disk");
        let v2_manifest = serde_json::json!({
            "format_version": 2,
            "ram_size": DEFAULT_RAM_SIZE,
            "kernel_file": null,
            "initrd_file": null
        });
        fs::write(
            dir_disk.join("manifest.json"),
            serde_json::to_vec(&v2_manifest).unwrap(),
        )
        .unwrap();
        fs::write(dir_disk.join("base.ext4"), b"disk").unwrap();
        match inspect_snapshot_compat(&dir_disk, None, true) {
            DefaultSnapshotStatus::Incompatible {
                can_auto_upgrade, ..
            } => assert!(!can_auto_upgrade),
            _ => panic!("expected incompatible non-auto-upgradeable disk snapshot"),
        }
        let _ = fs::remove_dir_all(&dir_disk);

        let dir_ram = temp_snapshot_dir("v2-ram");
        let v2_ram = serde_json::json!({
            "format_version": 2,
            "ram_size": 256 * 1024 * 1024u64,
            "kernel_file": null,
            "initrd_file": null
        });
        fs::write(
            dir_ram.join("manifest.json"),
            serde_json::to_vec(&v2_ram).unwrap(),
        )
        .unwrap();
        match inspect_snapshot_compat(&dir_ram, None, true) {
            DefaultSnapshotStatus::Incompatible {
                can_auto_upgrade, ..
            } => assert!(!can_auto_upgrade),
            _ => panic!("expected incompatible non-auto-upgradeable custom RAM snapshot"),
        }
        let _ = fs::remove_dir_all(&dir_ram);
    }
}
