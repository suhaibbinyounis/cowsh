pub mod app;
pub mod cowfile;
pub mod fetch;
pub mod gui;
pub mod ide;
pub mod matrix;
pub mod oci;
pub mod pool;
pub mod shim;
pub mod store;

pub use app::{AppBackend, AppLaunchOptions, AppSpec, DEFAULT_APP_GUEST_HOME, DesktopEntry};
pub use cowfile::{BuildStep, Cowfile, CowfileRuntime, CowfileStage, ResolvedBase};
pub use gui::GuiHost;
pub use ide::{DEFAULT_IDE_GUEST_DIR, DEFAULT_IDE_GUEST_PORT, IdeSession};
pub use matrix::{MatrixConfig, MatrixCopySpec, MatrixReport, MatrixStatus, MatrixTargetResult};
pub use shim::{DEFAULT_SHIM_GUEST_DIR, ShimSpec};
pub use store::OciCacheStats;

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub use cowsh_vmm;
pub use cowsh_vmm::ext4::create_ext4_from_dir;
pub use cowsh_vmm::ext4_diff::{
    Ext4DiffChange, Ext4DiffEntry, Ext4DiffReport, Ext4EntryKind, Ext4SuperSummary,
    apply_ext4_diff_to_host, diff_ext4, extract_ext4_to_dir, resize_ext4_image,
    validate_ext4_image,
};
pub use cowsh_vmm::protocol::{WakeMode, WakePacket};
pub use cowsh_vmm::snapshot::{SNAPSHOT_FORMAT_VERSION, SnapshotGicCompat, SnapshotManifest};
pub use cowsh_vmm::{
    FreezeDisk, FreezeOptions, NetAllowRule, NetPolicy, RunIo, SharedDir, WarmFreezeSetup,
};

use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::snapshot::{self, IfExists};
use cowsh_vmm::{
    boot_and_freeze_with_options, cold_boot_and_run_with_net_policy, collect_safe_env,
    freeze_from_snapshot, make_wake_packet_with_net, thaw_and_run_with_net_policy,
};
use pool::{
    PoolStatus, query_status, start_daemon, stop_all_running, stop_if_running, try_exec_with_net,
};
use store::Store;

/// Compatibility status of an on-disk snapshot directory relative to the current VMM.
pub enum SnapshotCompatStatus {
    Missing,
    Ready(Box<SnapshotManifest>),
    Incompatible {
        reason: String,
        can_auto_upgrade: bool,
    },
}

/// Inspects a snapshot directory without reading `base.mem`, returning whether it is ready,
/// missing, or incompatible (and whether it is a plain auto-created default safe to rebuild).
pub fn inspect_snapshot_compat(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
    allow_auto_upgrade: bool,
) -> SnapshotCompatStatus {
    let manifest_path = dir.join("manifest.json");
    let meta = match fs::symlink_metadata(&manifest_path) {
        Ok(meta) if meta.file_type().is_file() => meta,
        Ok(_) => {
            return SnapshotCompatStatus::Incompatible {
                reason: "manifest.json is not a regular file".into(),
                can_auto_upgrade: false,
            };
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return SnapshotCompatStatus::Missing;
        }
        Err(err) => {
            return SnapshotCompatStatus::Incompatible {
                reason: format!("failed to inspect manifest.json: {err}"),
                can_auto_upgrade: false,
            };
        }
    };
    if meta.len() > 256 * 1024 {
        return SnapshotCompatStatus::Incompatible {
            reason: "manifest.json exceeds maximum supported size".into(),
            can_auto_upgrade: false,
        };
    }
    let bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return SnapshotCompatStatus::Incompatible {
                reason: format!("failed to read manifest.json: {err}"),
                can_auto_upgrade: false,
            };
        }
    };

    match serde_json::from_slice::<SnapshotManifest>(&bytes) {
        Ok(manifest) => {
            if let Err(err) = snapshot::validate_manifest_compat(&manifest, expected_gic) {
                return SnapshotCompatStatus::Incompatible {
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
                return SnapshotCompatStatus::Incompatible {
                    reason: "snapshot is missing base.mem, base.state, or base.ext4".into(),
                    can_auto_upgrade: allow_auto_upgrade
                        && is_plain_default_snapshot_dir(dir, &bytes),
                };
            }
            SnapshotCompatStatus::Ready(Box::new(manifest))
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
            SnapshotCompatStatus::Incompatible {
                reason,
                can_auto_upgrade: allow_auto_upgrade && is_plain_default_snapshot_dir(dir, &bytes),
            }
        }
    }
}

/// Returns `true` when `dir` holds a plain diskless 128 MiB snapshot built from standard images.
pub fn is_plain_default_snapshot_dir(dir: &Path, manifest_bytes: &[u8]) -> bool {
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

/// Live host directory mount exposed to the guest over VirtIO-fs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMount {
    pub host_path: PathBuf,
    pub guest_path: String,
    pub read_only: bool,
}

impl HostMount {
    /// Creates a live read-write VirtIO-fs mount from `host_path` to `guest_path`.
    pub fn new(host_path: impl Into<PathBuf>, guest_path: impl Into<String>) -> Self {
        Self {
            host_path: host_path.into(),
            guest_path: guest_path.into(),
            read_only: false,
        }
    }

    /// Creates a live read-only VirtIO-fs mount from `host_path` to `guest_path`.
    pub fn read_only(host_path: impl Into<PathBuf>, guest_path: impl Into<String>) -> Self {
        Self {
            host_path: host_path.into(),
            guest_path: guest_path.into(),
            read_only: true,
        }
    }
}

pub(crate) fn shell_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Validates a `HostMount` and converts it into a `SharedDir` backed by tag `"host"`.
pub fn validate_host_mount(mount: &HostMount) -> io::Result<SharedDir> {
    if !mount.guest_path.starts_with('/') || mount.guest_path.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "guest mount path `{}` must be an absolute Linux path",
                mount.guest_path
            ),
        ));
    }
    let meta = fs::metadata(&mount.host_path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("mount host path `{}`: {err}", mount.host_path.display()),
        )
    })?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "mount host path `{}` is not a directory",
                mount.host_path.display()
            ),
        ));
    }
    Ok(SharedDir {
        host_path: mount.host_path.clone(),
        tag: "host".to_owned(),
        read_only: mount.read_only,
    })
}

/// Wraps a guest shell command to mount VirtIO-fs tag `"host"` at `guest_path`,
/// run `command` preserving its exit code, and unmount cleanly on exit.
pub fn wrap_virtiofs_mount_command(guest_path: &str, read_only: bool, command: &str) -> String {
    let quoted = shell_single_quote(guest_path);
    let ro_opt = if read_only { "-o ro " } else { "" };
    format!(
        "mkdir -p {quoted} && mount -t virtiofs {ro_opt}host {quoted} || exit $?; ( {command} ); __cowsh_rc=$?; umount {quoted} 2>/dev/null || true; exit $__cowsh_rc"
    )
}

#[derive(Debug, Clone, Default)]
pub struct ExecOptions {
    pub stdin: Option<Vec<u8>>,
    pub keep_disk: bool,
    pub use_pool: bool,
    pub net: bool,
    pub net_allow: Vec<String>,
    pub publish: Vec<(u16, u16)>,
    pub mount: Option<HostMount>,
    pub timeout: Option<Duration>,
    pub env: Option<Vec<String>>,
    pub rows: u16,
    pub cols: u16,
}

impl ExecOptions {
    pub fn new() -> Self {
        Self {
            stdin: None,
            keep_disk: false,
            use_pool: true,
            net: false,
            net_allow: Vec::new(),
            publish: Vec::new(),
            mount: None,
            timeout: None,
            env: None,
            rows: 24,
            cols: 80,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ColdOptions {
    pub kernel: Option<PathBuf>,
    pub initrd: Option<PathBuf>,
    pub disk: Option<PathBuf>,
    pub mount: Option<HostMount>,
    pub ram_size: usize,
    pub vcpu_count: u32,
    pub net: bool,
    pub net_allow: Vec<String>,
    pub publish: Vec<(u16, u16)>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Option<Duration>,
    pub env: Option<Vec<String>>,
    pub rows: u16,
    pub cols: u16,
}

impl Default for ColdOptions {
    fn default() -> Self {
        Self {
            kernel: None,
            initrd: None,
            disk: None,
            mount: None,
            ram_size: DEFAULT_RAM_SIZE,
            vcpu_count: 1,
            net: false,
            net_allow: Vec::new(),
            publish: Vec::new(),
            stdin: None,
            timeout: None,
            env: None,
            rows: 24,
            cols: 80,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FreezeConfig {
    pub kernel: Option<PathBuf>,
    pub initrd: Option<PathBuf>,
    pub disk: FreezeDisk,
    pub ram_size: usize,
    pub vcpu_count: u32,
    pub force: bool,
    pub from_running: bool,
    pub from_snapshot: Option<String>,
    pub setup_command: Option<String>,
    pub setup_stdin: Option<Vec<u8>>,
    pub net: bool,
    pub net_allow: Vec<String>,
    pub publish: Vec<(u16, u16)>,
    pub timeout: Option<Duration>,
}

impl Default for FreezeConfig {
    fn default() -> Self {
        Self {
            kernel: None,
            initrd: None,
            disk: FreezeDisk::None,
            ram_size: DEFAULT_RAM_SIZE,
            vcpu_count: 1,
            force: false,
            from_running: false,
            from_snapshot: None,
            setup_command: None,
            setup_stdin: None,
            net: false,
            net_allow: Vec::new(),
            publish: Vec::new(),
            timeout: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub preserved_disk: Option<PathBuf>,
    pub used_pool: bool,
}

#[derive(Clone)]
struct SharedBufferWriter(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| io::Error::other("output buffer lock poisoned"))?;
        guard.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// High-level embedding client for `cowsh` microVMs, snapshots, and worker pools.
pub struct Cowsh {
    store: Store,
}

impl Cowsh {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            store: Store::open()?,
        })
    }

    pub fn with_home(root: impl Into<PathBuf>) -> Self {
        Self {
            store: Store::with_root(root),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Executes `command` inside a fresh VM thawed from `snapshot`.
    pub fn exec(
        &self,
        snapshot: &str,
        command: &str,
        opts: &ExecOptions,
    ) -> io::Result<ExecOutput> {
        let rows = if opts.rows == 0 { 24 } else { opts.rows };
        let cols = if opts.cols == 0 { 80 } else { opts.cols };
        let dir = self.store.snapshot(snapshot)?;
        let runtime = cowfile::read_runtime_config(&dir);
        let env = if let Some(ref caller_env) = opts.env {
            let mut merged = Vec::new();
            if let Some(ref rt) = runtime {
                rt.merge_env(&mut merged);
            }
            for entry in caller_env {
                if let Some((k, _)) = entry.split_once('=') {
                    let prefix = format!("{k}=");
                    if let Some(slot) = merged.iter_mut().find(|e| e.starts_with(&prefix)) {
                        *slot = entry.clone();
                        continue;
                    }
                }
                merged.push(entry.clone());
            }
            merged
        } else {
            let mut merged = collect_safe_env();
            if let Some(ref rt) = runtime {
                rt.merge_env(&mut merged);
            }
            merged
        };
        let mut effective_cmd = runtime
            .as_ref()
            .map_or_else(|| command.to_owned(), |rt| rt.wrap_exec_command(command));
        let shared_dir = if let Some(ref mount) = opts.mount {
            let shared = validate_host_mount(mount)?;
            effective_cmd =
                wrap_virtiofs_mount_command(&mount.guest_path, mount.read_only, &effective_cmd);
            Some(shared)
        } else {
            None
        };
        let net_policy = NetPolicy::from_allowlist(&opts.net_allow)?;
        let net_active = opts.net || !opts.publish.is_empty() || !opts.net_allow.is_empty();

        if opts.use_pool
            && !opts.keep_disk
            && opts.publish.is_empty()
            && opts.net_allow.is_empty()
            && shared_dir.is_none()
            && let Some(outcome) = try_exec_captured(
                &self.store,
                snapshot,
                &effective_cmd,
                rows,
                cols,
                &env,
                opts.stdin.as_deref(),
                opts.net,
                opts.timeout,
            )?
        {
            return Ok(outcome);
        }

        let mut wake =
            make_wake_packet_with_net(WakeMode::Exec, net_active, effective_cmd, rows, cols)?;
        wake.env = env;

        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stdout_writer = Box::new(SharedBufferWriter(Arc::clone(&stdout_buf)));
        let stderr_writer = Box::new(SharedBufferWriter(Arc::clone(&stderr_buf)));

        let (exit_code, preserved_disk) =
            with_optional_stdin_fd(opts.stdin.as_deref(), |stdin_fd| {
                let io_cfg = RunIo {
                    stdout: stdout_writer,
                    stderr: stderr_writer,
                    enable_stdin: stdin_fd.is_some(),
                    stdin_fd,
                    cancel_fds: Vec::new(),
                    signal_fd: None,
                    resize_fd: None,
                    cold_disk: None,
                    shared_dir,
                    disk_tmp_dir: Some(self.store.tmp_dir()),
                    keep_disk: opts.keep_disk,
                    timeout: opts.timeout,
                    trace_startup: None,
                    gui_bridge: None,
                };
                thaw_and_run_with_net_policy(&dir, wake, io_cfg, &opts.publish, net_policy)
            })?;

        let stdout = stdout_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        let stderr = stderr_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        Ok(ExecOutput {
            exit_code,
            stdout,
            stderr,
            preserved_disk,
            used_pool: false,
        })
    }

    /// Cold-boots ARM64 Linux and executes `command` without saving a snapshot.
    pub fn cold_exec(&self, command: &str, opts: &ColdOptions) -> io::Result<ExecOutput> {
        let (default_k, default_i) = if opts.kernel.is_none() || opts.initrd.is_none() {
            fetch::ensure_base_images(&self.store)?
        } else {
            (PathBuf::new(), PathBuf::new())
        };
        let kernel_path = opts.kernel.as_ref().unwrap_or(&default_k);
        let initrd_path = opts.initrd.as_ref().unwrap_or(&default_i);
        let kernel_bytes = fs::read(kernel_path)?;
        let initrd_bytes = fs::read(initrd_path)?;

        let rows = if opts.rows == 0 { 24 } else { opts.rows };
        let cols = if opts.cols == 0 { 80 } else { opts.cols };
        let (effective_cmd, shared_dir) = if let Some(ref mount) = opts.mount {
            let shared = validate_host_mount(mount)?;
            let wrapped = wrap_virtiofs_mount_command(&mount.guest_path, mount.read_only, command);
            (wrapped, Some(shared))
        } else {
            (command.to_owned(), None)
        };
        let net_policy = NetPolicy::from_allowlist(&opts.net_allow)?;
        let net_active = opts.net || !opts.publish.is_empty() || !opts.net_allow.is_empty();
        let mut wake =
            make_wake_packet_with_net(WakeMode::Exec, net_active, effective_cmd, rows, cols)?;
        wake.env = opts.env.clone().unwrap_or_else(collect_safe_env);

        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let stdout_writer = Box::new(SharedBufferWriter(Arc::clone(&stdout_buf)));
        let stderr_writer = Box::new(SharedBufferWriter(Arc::clone(&stderr_buf)));

        let exit_code = with_optional_stdin_fd(opts.stdin.as_deref(), |stdin_fd| {
            let io_cfg = RunIo {
                stdout: stdout_writer,
                stderr: stderr_writer,
                enable_stdin: stdin_fd.is_some(),
                stdin_fd,
                cancel_fds: Vec::new(),
                signal_fd: None,
                resize_fd: None,
                cold_disk: opts.disk.clone(),
                shared_dir,
                disk_tmp_dir: None,
                keep_disk: false,
                timeout: opts.timeout,
                trace_startup: None,
                gui_bridge: None,
            };
            cold_boot_and_run_with_net_policy(
                &kernel_bytes,
                Some(&initrd_bytes),
                opts.ram_size,
                opts.vcpu_count,
                wake,
                io_cfg,
                &opts.publish,
                net_policy,
            )
        })?;

        let stdout = stdout_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        let stderr = stderr_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        Ok(ExecOutput {
            exit_code,
            stdout,
            stderr,
            preserved_disk: None,
            used_pool: false,
        })
    }

    pub fn freeze(&self, name: &str, opts: &FreezeConfig) -> io::Result<SnapshotManifest> {
        self.freeze_with_output(name, opts)
            .map(|(manifest, _, _)| manifest)
    }

    pub fn freeze_with_output(
        &self,
        name: &str,
        opts: &FreezeConfig,
    ) -> io::Result<(SnapshotManifest, Vec<u8>, Vec<u8>)> {
        self.store.ensure()?;
        let if_exists = if opts.force {
            IfExists::Replace
        } else {
            IfExists::Error
        };
        let target_dir = self.store.snapshot(name)?;
        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let use_warm = opts.from_running || opts.from_snapshot.is_some();
        let net_policy = NetPolicy::from_allowlist(&opts.net_allow)?;
        let net_active = opts.net || !opts.publish.is_empty() || !opts.net_allow.is_empty();

        let manifest = if let Some(ref base_name) = opts.from_snapshot {
            if opts.kernel.is_some()
                || opts.initrd.is_some()
                || !matches!(opts.disk, FreezeDisk::None)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "`from_snapshot` cannot be combined with custom kernel, initrd, or disk",
                ));
            }
            let base_dir = self.store.snapshot(base_name)?;
            let cmd = opts.setup_command.as_deref().unwrap_or("");
            let wake = make_wake_packet_with_net(
                WakeMode::WarmSetupExec,
                net_active,
                cmd.to_owned(),
                24,
                80,
            )?;
            with_optional_stdin_fd(opts.setup_stdin.as_deref(), |stdin_fd| {
                let warm_setup = WarmFreezeSetup {
                    wake,
                    io: RunIo {
                        stdout: Box::new(SharedBufferWriter(Arc::clone(&stdout_buf))),
                        stderr: Box::new(SharedBufferWriter(Arc::clone(&stderr_buf))),
                        enable_stdin: stdin_fd.is_some(),
                        stdin_fd,
                        cancel_fds: Vec::new(),
                        signal_fd: None,
                        resize_fd: None,
                        cold_disk: None,
                        shared_dir: None,
                        disk_tmp_dir: None,
                        keep_disk: false,
                        timeout: opts.timeout,
                        trace_startup: None,
                        gui_bridge: None,
                    },
                    publish: opts.publish.clone(),
                    net_policy: net_policy.clone(),
                };
                freeze_from_snapshot(&base_dir, &target_dir, warm_setup, if_exists)
            })?
        } else {
            if opts.setup_command.is_some() && !use_warm {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "`setup_command` requires `from_running` or `from_snapshot`",
                ));
            }
            let (default_k, default_i) = if opts.kernel.is_none() || opts.initrd.is_none() {
                fetch::ensure_base_images(&self.store)?
            } else {
                (PathBuf::new(), PathBuf::new())
            };
            let kernel_path = opts.kernel.clone().unwrap_or(default_k);
            let initrd_path = opts.initrd.clone().unwrap_or(default_i);
            let kernel_bytes = fs::read(&kernel_path)?;
            let initrd_bytes = fs::read(&initrd_path)?;
            with_optional_stdin_fd(opts.setup_stdin.as_deref(), |stdin_fd| {
                let warm_setup = if opts.from_running {
                    let cmd = opts.setup_command.as_deref().unwrap_or("");
                    let wake = make_wake_packet_with_net(
                        WakeMode::WarmSetupExec,
                        net_active,
                        cmd.to_owned(),
                        24,
                        80,
                    )?;
                    Some(WarmFreezeSetup {
                        wake,
                        io: RunIo {
                            stdout: Box::new(SharedBufferWriter(Arc::clone(&stdout_buf))),
                            stderr: Box::new(SharedBufferWriter(Arc::clone(&stderr_buf))),
                            enable_stdin: stdin_fd.is_some(),
                            stdin_fd,
                            cancel_fds: Vec::new(),
                            signal_fd: None,
                            resize_fd: None,
                            cold_disk: None,
                            shared_dir: None,
                            disk_tmp_dir: None,
                            keep_disk: false,
                            timeout: opts.timeout,
                            trace_startup: None,
                            gui_bridge: None,
                        },
                        publish: opts.publish.clone(),
                        net_policy: net_policy.clone(),
                    })
                } else {
                    None
                };
                boot_and_freeze_with_options(
                    &target_dir,
                    &kernel_bytes,
                    Some(&initrd_bytes),
                    opts.ram_size,
                    FreezeOptions {
                        stdout: Box::new(io::sink()),
                        kernel_file: Some(kernel_path),
                        initrd_file: Some(initrd_path),
                        disk: opts.disk.clone(),
                        vcpu_count: opts.vcpu_count,
                        if_exists,
                        warm_setup,
                    },
                )
            })?
        };
        if opts.force {
            let _ = pool::reload_if_running(&self.store, name);
        }
        let stdout = stdout_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        let stderr = stderr_buf
            .lock()
            .map_err(|_| io::Error::other("lock"))?
            .clone();
        Ok((manifest, stdout, stderr))
    }

    pub fn list_snapshots(&self) -> io::Result<Vec<(String, SnapshotManifest)>> {
        self.store.manifests()
    }

    pub fn inspect_snapshot(&self, name: &str) -> io::Result<SnapshotManifest> {
        let dir = self.store.snapshot(name)?;
        let gic = cowsh_hv::Gic::parameters()
            .ok()
            .map(|p| SnapshotGicCompat::from(&p));
        let (manifest, _) = snapshot::read_snapshot_with_gic(&dir, gic.as_ref())?;
        Ok(manifest)
    }

    pub fn verify_snapshot(&self, name: &str) -> io::Result<SnapshotManifest> {
        let dir = self.store.snapshot(name)?;
        let gic = cowsh_hv::Gic::parameters()
            .ok()
            .map(|p| SnapshotGicCompat::from(&p));
        snapshot::verify_snapshot(&dir, gic.as_ref())
    }

    pub fn remove_snapshot(&self, name: &str) -> io::Result<()> {
        let _ = stop_if_running(&self.store, name);
        let dir = self.store.snapshot(name)?;
        snapshot::remove_snapshot_dir(&dir)
    }

    pub fn start_pool(&self, snapshot: &str, size: usize) -> io::Result<PoolStatus> {
        start_daemon(&self.store, snapshot, size)
    }

    pub fn pool_status(&self, snapshot: &str) -> io::Result<Option<PoolStatus>> {
        query_status(&self.store, snapshot)
    }

    pub fn stop_pool(&self, snapshot: &str) -> io::Result<bool> {
        stop_if_running(&self.store, snapshot)
    }

    pub fn stop_all_pools(&self) -> io::Result<Vec<String>> {
        stop_all_running(&self.store)
    }

    /// Resolves `base` as either a snapshot name containing `base.ext4` or an explicit ext4 path,
    /// and computes the pure-Rust filesystem diff against `clone_path`.
    pub fn diff_disk(
        &self,
        base: &str,
        clone_path: &Path,
        include_patch: bool,
    ) -> io::Result<Ext4DiffReport> {
        let base_path = self.resolve_base_disk_path(base)?;
        diff_ext4(&base_path, clone_path, include_patch)
    }

    /// Resolves whether `base` points to an existing snapshot's `base.ext4` or a filesystem path.
    pub fn resolve_base_disk_path(&self, base: &str) -> io::Result<PathBuf> {
        if store::validate_name(base).is_ok()
            && let Ok(dir) = self.store.snapshot(base)
        {
            let snap_disk = dir.join("base.ext4");
            if snap_disk.is_file() {
                return Ok(snap_disk);
            }
            if dir.join("manifest.json").is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("snapshot `{base}` does not have a base.ext4 disk"),
                ));
            }
        }
        let path = PathBuf::from(base);
        if path.exists() || fs::symlink_metadata(&path).is_ok() {
            Ok(path)
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("base snapshot or disk `{base}` not found"),
            ))
        }
    }

    /// Atomically commits `clone_path` into snapshot `snapshot_name` by re-freezing cleanly so
    /// guest RAM (`base.mem`) and disk (`base.ext4`) remain cache-consistent. Removes `clone_path`
    /// if it lives inside `$COWSH_HOME/tmp` unless `keep_clone` is true.
    pub fn commit_disk(
        &self,
        snapshot_name: &str,
        clone_path: &Path,
        keep_clone: bool,
        kernel_override: Option<&Path>,
        initrd_override: Option<&Path>,
    ) -> io::Result<SnapshotManifest> {
        let _ = validate_ext4_image(clone_path)?;
        let prev = self.inspect_snapshot(snapshot_name)?;
        if prev.disk_file.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("snapshot `{snapshot_name}` has no base.ext4 disk to commit into"),
            ));
        }
        let cfg = FreezeConfig {
            kernel: kernel_override.map(Path::to_path_buf),
            initrd: initrd_override.map(Path::to_path_buf),
            disk: FreezeDisk::File(clone_path.to_path_buf()),
            ram_size: prev.ram_size as usize,
            vcpu_count: prev.vcpu_count,
            force: true,
            ..FreezeConfig::default()
        };
        let manifest = self.freeze(snapshot_name, &cfg)?;
        if !keep_clone && is_inside_dir(clone_path, &self.store.tmp_dir()) {
            let _ = fs::remove_file(clone_path);
        }
        Ok(manifest)
    }

    /// Safely deletes an unmounted ext4 clone image (rejecting symlinks and non-ext4 files).
    pub fn discard_disk(&self, clone_path: &Path) -> io::Result<()> {
        let _ = validate_ext4_image(clone_path)?;
        fs::remove_file(clone_path)
    }

    /// Runs a command in parallel across multiple frozen snapshots or distros.
    pub fn matrix(&self, executable: &Path, config: &MatrixConfig) -> io::Result<MatrixReport> {
        matrix::run_matrix(&self.store, executable, config)
    }

    /// Returns statistics for the content-addressed OCI layer cache.
    pub fn cache_info(&self) -> io::Result<OciCacheStats> {
        self.store.oci_cache_stats()
    }

    /// Removes all cached OCI layer blobs and returns the reclaimed statistics.
    pub fn cache_prune(&self) -> io::Result<OciCacheStats> {
        self.store.prune_oci_cache()
    }
}

fn is_inside_dir(candidate: &Path, parent_dir: &Path) -> bool {
    let Ok(cand_parent) = candidate.parent().map(fs::canonicalize).transpose() else {
        return false;
    };
    let Ok(root) = fs::canonicalize(parent_dir) else {
        return false;
    };
    cand_parent.is_some_and(|p| p == root)
}

fn with_optional_stdin_fd<T>(
    stdin_bytes: Option<&[u8]>,
    f: impl FnOnce(Option<RawFd>) -> io::Result<T>,
) -> io::Result<T> {
    if let Some(bytes) = stdin_bytes {
        let (stdin_rd, stdin_wr) = cloexec_pipe()?;
        let mut wr_file = unsafe { File::from_raw_fd(stdin_wr.as_raw_fd()) };
        std::mem::forget(stdin_wr);
        let owned = bytes.to_vec();
        thread::scope(|s| -> io::Result<T> {
            let writer = s.spawn(move || {
                let _ = wr_file.write_all(&owned);
                drop(wr_file);
            });
            let res = f(Some(stdin_rd.as_raw_fd()));
            drop(stdin_rd);
            let _ = writer.join();
            res
        })
    } else {
        f(None)
    }
}

fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(err);
        }
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

#[allow(clippy::too_many_arguments)]
fn try_exec_captured(
    store: &Store,
    snapshot: &str,
    command: &str,
    rows: u16,
    cols: u16,
    env: &[String],
    stdin: Option<&[u8]>,
    net: bool,
    timeout: Option<Duration>,
) -> io::Result<Option<ExecOutput>> {
    if !store.pool_socket(snapshot)?.exists() {
        return Ok(None);
    }
    let (out_rd, out_wr) = cloexec_pipe()?;
    let (err_rd, err_wr) = cloexec_pipe()?;
    let (in_rd, in_wr) = if stdin.is_some() {
        let (r, w) = cloexec_pipe()?;
        (Some(r), Some(w))
    } else {
        (None, None)
    };
    let dev_null = if in_rd.is_none() {
        Some(File::open("/dev/null")?)
    } else {
        None
    };

    let stdin_fd = in_rd
        .as_ref()
        .map(AsRawFd::as_raw_fd)
        .unwrap_or_else(|| dev_null.as_ref().unwrap().as_raw_fd());

    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();

    let outcome = thread::scope(|s| -> io::Result<Option<pool::ExecOutcome>> {
        let in_handle = in_wr.map(|wr| {
            let data = stdin.unwrap_or(&[]).to_vec();
            s.spawn(move || {
                let mut f = unsafe { File::from_raw_fd(wr.as_raw_fd()) };
                std::mem::forget(wr);
                let _ = f.write_all(&data);
                drop(f);
            })
        });
        let out_handle = s.spawn(move || -> io::Result<Vec<u8>> {
            let mut f = unsafe { File::from_raw_fd(out_rd.as_raw_fd()) };
            std::mem::forget(out_rd);
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            Ok(buf)
        });
        let err_handle = s.spawn(move || -> io::Result<Vec<u8>> {
            let mut f = unsafe { File::from_raw_fd(err_rd.as_raw_fd()) };
            std::mem::forget(err_rd);
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            Ok(buf)
        });

        let res = try_exec_with_net(
            store,
            snapshot,
            WakeMode::Exec,
            command,
            rows,
            cols,
            env,
            stdin_fd,
            out_wr.as_raw_fd(),
            err_wr.as_raw_fd(),
            in_rd.is_some(),
            net,
            None,
            None,
            timeout,
            false,
        );
        drop(out_wr);
        drop(err_wr);
        drop(in_rd);
        if let Some(h) = in_handle {
            let _ = h.join();
        }
        stdout_bytes = out_handle
            .join()
            .map_err(|_| io::Error::other("stdout reader panicked"))??;
        stderr_bytes = err_handle
            .join()
            .map_err(|_| io::Error::other("stderr reader panicked"))??;
        res
    })?;

    Ok(outcome.map(|o| ExecOutput {
        exit_code: o.exit_code,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        preserved_disk: None,
        used_pool: true,
    }))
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
            "cowsh-sdk-test-{label}-{}-{nanos}",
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
            SnapshotCompatStatus::Incompatible {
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
            SnapshotCompatStatus::Incompatible {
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
            SnapshotCompatStatus::Incompatible {
                can_auto_upgrade, ..
            } => assert!(!can_auto_upgrade),
            _ => panic!("expected incompatible non-auto-upgradeable custom RAM snapshot"),
        }
        let _ = fs::remove_dir_all(&dir_ram);
    }

    #[test]
    fn host_mount_validation_and_command_wrapping() {
        let dir = temp_snapshot_dir("host-mount");
        let rw = HostMount::new(&dir, "/work");
        let shared = validate_host_mount(&rw).unwrap();
        assert_eq!(shared.tag, "host");
        assert!(!shared.read_only);

        let wrapped = wrap_virtiofs_mount_command("/work", false, "ls -la");
        assert!(wrapped.contains("mount -t virtiofs host '/work'"));
        assert!(wrapped.contains("( ls -la )"));
        assert!(wrapped.contains("umount '/work'"));

        let wrapped_ro = wrap_virtiofs_mount_command("/mnt/my dir", true, "cat /mnt/my\\ dir/a");
        assert!(wrapped_ro.contains("mount -t virtiofs -o ro host '/mnt/my dir'"));

        let bad_guest = HostMount::new(&dir, "relative/path");
        assert!(validate_host_mount(&bad_guest).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
