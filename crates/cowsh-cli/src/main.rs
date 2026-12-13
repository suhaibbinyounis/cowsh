mod args;
mod fetch;
mod store;
mod tty;

use std::fs;
use std::io;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use args::Action;
use cowsh_vmm::{
    FreezeOptions, RunIo, boot_and_freeze_with_options, make_wake_packet,
    protocol::WakeMode,
    snapshot::{self, IfExists, SnapshotGicCompat},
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
        Action::Freeze {
            name,
            kernel,
            initrd,
            memory_mb,
            force,
        } => {
            freeze(&name, kernel, initrd, memory_mb, force)?;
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
            memory_mb,
            timeout_secs,
            trace_startup,
        } => run_guest(
            &name,
            command,
            cold,
            memory_mb,
            timeout_secs,
            trace_startup,
            process_start,
        ),
        Action::Bench { iterations } => {
            bench(iterations)?;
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

fn freeze(
    name: &str,
    kernel: Option<PathBuf>,
    initrd: Option<PathBuf>,
    memory_mb: usize,
    force: bool,
) -> io::Result<()> {
    let store = Store::open()?;
    store.ensure()?;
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
            if_exists,
        },
    )?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    if quiet_stdout {
        eprintln!("Frozen `{name}` in {elapsed_ms:.0} ms at {}", dir.display());
    } else {
        println!("Frozen `{name}` in {elapsed_ms:.0} ms at {}", dir.display());
    }
    Ok(())
}

fn run_guest(
    name: &str,
    command: Option<String>,
    cold: bool,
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
    let wake = make_wake_packet(mode, command.unwrap_or_default(), rows, cols)?;
    let io_cfg = RunIo {
        stdout: Box::new(io::stdout()),
        enable_stdin: true,
        timeout: timeout_secs.map(Duration::from_secs_f64),
        trace_startup: trace_start,
    };
    let result = if cold {
        let (kernel, initrd) = resolve_base_images(&store)?;
        let ram_size = ram_bytes_from_mb(memory_mb)?;
        let kernel_bytes = fs::read(kernel)?;
        let initrd_bytes = fs::read(initrd)?;
        cowsh_vmm::cold_boot_and_run_with_io(
            &kernel_bytes,
            Some(&initrd_bytes),
            ram_size,
            wake,
            io_cfg,
        )
    } else {
        let dir = store.snapshot(name)?;
        cowsh_vmm::thaw_and_run_with_io(&dir, wake, io_cfg)
    };
    if let Some(guard) = &mut raw_guard {
        guard.restore()?;
    }
    Ok(result?.clamp(0, 255) as u8)
}

fn ensure_snapshot(name: &str, store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    let dir = store.snapshot(name)?;
    if dir.join("manifest.json").is_file() {
        return Ok(());
    }
    if name != "default" {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("snapshot `{name}` does not exist; run `cowsh freeze {name} --kernel PATH --initrd PATH` first"),
        ).into());
    }
    let (kernel, initrd) = resolve_base_images(store)?;
    // Hypervisor.framework allows one active VM per process. Cold bootstrap therefore
    // runs as its own cowsh process before this process creates the thaw VM.
    let status = Command::new(std::env::current_exe()?)
        .env("COWSH_BOOTSTRAP", "1")
        .arg("freeze")
        .arg("default")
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

fn bench(iterations: usize) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let (kernel, initrd) = resolve_base_images(&store)?;
    let default_snapshot = store.snapshot("default")?;
    if !default_snapshot.join("manifest.json").is_file() {
        freeze("default", Some(kernel), Some(initrd), 128, false)?;
    }
    let executable = std::env::current_exe()?;
    let mut cold_ms = Vec::with_capacity(iterations);
    let mut thaw_ms = Vec::with_capacity(iterations);
    for (label, timings, args) in [
        ("cold", &mut cold_ms, vec!["--cold", "-c", "true"]),
        ("thaw", &mut thaw_ms, vec!["-s", "default", "-c", "true"]),
    ] {
        for iteration in 1..=iterations {
            let start = Instant::now();
            let status = Command::new(&executable)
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
            timings.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    print_benchmark("Cold boot", &mut cold_ms);
    print_benchmark("CoW thaw", &mut thaw_ms);
    println!(
        "Median speedup: {:.1}x",
        median(&cold_ms) / median(&thaw_ms)
    );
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
    println!("NAME\tRAM\tVMM\tCREATED (UNIX)");
    for (name, manifest) in snapshots {
        println!(
            "{name}\t{} MiB\t{}\t{}",
            manifest.ram_size / (1024 * 1024),
            manifest.vmm_version,
            manifest.created_at_unix
        );
    }
    Ok(())
}

fn snapshot_remove(name: &str) -> io::Result<()> {
    let store = Store::open()?;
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
        println!(
            "base kernel/initramfs: not cached yet (will auto-download on first run, or run `guest/rootfs/fetch-alpine-base.sh && make image`)"
        );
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
