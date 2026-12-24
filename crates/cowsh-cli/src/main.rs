mod args;
mod mcp;
mod self_manage;
mod skill;
mod tty;

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use args::{Action, PkgManager, VolumeMount};
use cowsh_sdk::store::{self, Store};
use cowsh_sdk::{
    Cowsh, Ext4DiffChange, Ext4EntryKind, SnapshotCompatStatus, apply_ext4_diff_to_host,
    create_ext4_from_dir, diff_ext4, extract_ext4_to_dir, fetch, inspect_snapshot_compat, oci,
    pool, resize_ext4_image,
};
use cowsh_vmm::{
    FreezeDisk, FreezeOptions, NetPolicy, RunIo, WarmFreezeSetup, boot_and_freeze_with_options,
    ext4::create_ext4_image,
    freeze_from_snapshot, make_wake_packet, make_wake_packet_with_flags, make_wake_packet_with_net,
    protocol::WakeMode,
    snapshot::{self, IfExists, SnapshotGicCompat},
};

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            if is_missing_hypervisor_entitlement(&*error)
                && std::env::var_os("COWSH_RESIGNED").is_none()
            {
                try_self_sign_and_reexec();
            }
            eprintln!("cowsh: {error}");
            ExitCode::from(1)
        }
    }
}

fn is_missing_hypervisor_entitlement(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = cur {
        if let Some(hv) = err.downcast_ref::<cowsh_hv::HvError>() {
            return hv.is_denied();
        }
        if let Some(io_err) = err.downcast_ref::<io::Error>()
            && let Some(inner) = io_err.get_ref()
            && let Some(hv) = inner.downcast_ref::<cowsh_hv::HvError>()
        {
            return hv.is_denied();
        }
        cur = err.source();
    }
    false
}

fn is_unsigned_or_adhoc(exe: &Path) -> bool {
    let Ok(out) = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(exe)
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if text.contains("TeamIdentifier=") && !text.contains("TeamIdentifier=not set") {
        return false;
    }
    text.contains("code object is not signed at all") || text.contains("Signature=adhoc")
}

/// Automatically applies the ad-hoc macOS `com.apple.security.hypervisor` entitlement
/// when running an unsigned binary (for example, right after `cargo install cowsh`),
/// then seamlessly re-execs the original command. Zero overhead on already-signed runs.
fn try_self_sign_and_reexec() {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;

        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        if !is_unsigned_or_adhoc(&exe) {
            return;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("cowsh-entitlements-{}-{nanos}", std::process::id()));
        if DirBuilder::new()
            .recursive(false)
            .mode(0o700)
            .create(&dir)
            .is_err()
        {
            return;
        }
        let plist = dir.join("entitlements.plist");
        let write_ok = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&plist)
            .and_then(|mut f| f.write_all(self_manage::ENTITLEMENTS_PLIST.as_bytes()))
            .is_ok();
        if !write_ok {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--entitlements"])
            .arg(&plist)
            .arg(&exe)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&dir);
        if !matches!(status, Ok(s) if s.success()) {
            return;
        }
        eprintln!(
            "cowsh: applied macOS Hypervisor entitlement to {}; continuing...",
            exe.display()
        );
        let mut cmd = Command::new(&exe);
        cmd.env("COWSH_RESIGNED", "1")
            .args(std::env::args_os().skip(1));
        let _ = cmd.exec();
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
        Action::Mcp => {
            mcp::run_stdio()?;
            Ok(0)
        }
        Action::SkillHelp => {
            println!("{}", skill::skill_help());
            Ok(0)
        }
        Action::SkillInstall {
            agents,
            global,
            project_dir,
            dry_run,
            force,
            json,
        } => {
            let code = skill::install(
                &agents,
                global,
                project_dir.as_deref(),
                dry_run,
                force,
                json,
            )?;
            Ok(code)
        }
        Action::SkillUpdate {
            agents,
            global,
            all_scopes,
            project_dir,
            dry_run,
            force,
            json,
        } => {
            let code = skill::update(
                &agents,
                global,
                all_scopes,
                project_dir.as_deref(),
                dry_run,
                force,
                json,
            )?;
            Ok(code)
        }
        Action::SkillList {
            global,
            all_scopes,
            project_dir,
            json,
        } => {
            skill::list(global, all_scopes, project_dir.as_deref(), json)?;
            Ok(0)
        }
        Action::SkillRemove {
            agents,
            global,
            project_dir,
            dry_run,
            force,
            json,
        } => {
            let code = skill::remove(
                &agents,
                global,
                project_dir.as_deref(),
                dry_run,
                force,
                json,
            )?;
            Ok(code)
        }
        Action::SkillPrint { reference, all } => {
            let target = if all {
                skill::SkillPrintTarget::All
            } else if reference {
                skill::SkillPrintTarget::Reference
            } else {
                skill::SkillPrintTarget::Skill
            };
            skill::print(target);
            Ok(0)
        }
        Action::CacheInfo => {
            cache_info()?;
            Ok(0)
        }
        Action::CachePrune => {
            cache_prune()?;
            Ok(0)
        }
        Action::ShimAdd {
            command,
            alias,
            snapshot,
            guest_dir,
            net,
            read_only,
        } => {
            shim_add(command, alias, snapshot, guest_dir, net, read_only)?;
            Ok(0)
        }
        Action::ShimList => {
            shim_list()?;
            Ok(0)
        }
        Action::ShimRemove { alias } => {
            shim_remove(&alias)?;
            Ok(0)
        }
        Action::ShimPath => {
            shim_path()?;
            Ok(0)
        }
        Action::ShimExec { alias, args } => shim_exec(&alias, &args, process_start),
        Action::IdeUp {
            host_path,
            name,
            snapshot,
            port,
            guest_dir,
            read_only,
            foreground,
            open,
        } => ide_up(
            host_path,
            name,
            snapshot,
            port,
            guest_dir,
            read_only,
            foreground,
            open,
            process_start,
        ),
        Action::IdeList => {
            ide_list()?;
            Ok(0)
        }
        Action::IdeDown { name, all } => {
            ide_down(name.as_deref(), all)?;
            Ok(0)
        }
        Action::IdeSshConfig { install } => {
            ide_ssh_config(install)?;
            Ok(0)
        }
        Action::AppSync {
            snapshot,
            dir,
            only,
            include_terminal,
            prune,
            persist,
            mount_home,
            guest_home,
        } => {
            app_sync(
                snapshot,
                dir,
                only,
                include_terminal,
                prune,
                persist,
                mount_home,
                guest_home,
            )?;
            Ok(0)
        }
        Action::AppAdd {
            command,
            name,
            slug,
            snapshot,
            dir,
            terminal,
            gui,
            net,
            persist,
            mount_home,
            guest_home,
        } => {
            app_add(
                command, name, slug, snapshot, dir, terminal, gui, net, persist, mount_home,
                guest_home,
            )?;
            Ok(0)
        }
        Action::AppList => {
            app_list()?;
            Ok(0)
        }
        Action::AppLaunch {
            slug,
            args,
            backend,
            no_sandbox,
            software_gl,
            verbose,
        } => app_launch(
            &slug,
            &args,
            cowsh_sdk::AppLaunchOptions {
                backend,
                no_sandbox,
                software_gl,
                verbose,
            },
            process_start,
        ),
        Action::AppDoctor { slug } => {
            app_doctor(&slug)?;
            Ok(0)
        }
        Action::AppLogs { slug, lines, clear } => {
            app_logs(&slug, lines, clear)?;
            Ok(0)
        }
        Action::AppRepair { slug, all } => app_repair(slug.as_deref(), all, process_start),
        Action::AppReset { slug } => {
            app_reset(&slug)?;
            Ok(0)
        }
        Action::AppRemove { slug, all } => {
            app_remove(slug.as_deref(), all)?;
            Ok(0)
        }
        Action::PkgInstall {
            manager,
            packages,
            snapshot,
            dir,
            persist,
            mount_home,
            guest_home,
            include_terminal,
            no_bundle,
        } => pkg_install(
            manager,
            packages,
            snapshot,
            dir,
            persist,
            mount_home,
            guest_home,
            include_terminal,
            no_bundle,
            process_start,
        ),
        Action::PkgRemove {
            manager,
            packages,
            snapshot,
        } => pkg_remove(manager, packages, snapshot, process_start),
        Action::PkgSearch {
            manager,
            query,
            snapshot,
        } => pkg_search(manager, query, snapshot, process_start),
        Action::DistroList => {
            distro_list()?;
            Ok(0)
        }
        Action::DistroCreate {
            distro,
            name,
            memory_mb,
            disk_size_mb,
            cpus,
            force,
        } => {
            distro_create(
                &distro,
                name.as_deref(),
                memory_mb,
                disk_size_mb,
                cpus,
                force,
            )?;
            Ok(0)
        }
        Action::DistroRemove { name } => {
            snapshot_remove(&name)?;
            println!("Removed distro snapshot `{name}`");
            Ok(0)
        }
        Action::Matrix {
            targets,
            command,
            jobs,
            fail_fast,
            auto_create,
            net,
            timeout_secs,
            copy,
            excludes,
            workdir,
            env,
            verbose,
            json,
        } => matrix_command(
            targets,
            command,
            jobs,
            fail_fast,
            auto_create,
            net,
            timeout_secs,
            copy,
            excludes,
            workdir,
            env,
            verbose,
            json,
        ),
        Action::Build {
            file,
            context,
            tag,
            build_args,
            memory_mb,
            cpus,
            disk_size_mb,
            net,
            no_cache,
            force,
            timeout_secs,
        } => {
            build_command(
                file,
                context,
                tag,
                build_args,
                memory_mb,
                cpus,
                disk_size_mb,
                net,
                no_cache,
                force,
                timeout_secs,
            )?;
            Ok(0)
        }
        Action::SnapshotDefault { name, reset } => {
            snapshot_default(name.as_deref(), reset)?;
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
            pool_start(snapshot.as_deref(), size, foreground)?;
            Ok(0)
        }
        Action::PoolStatus { snapshot, json } => {
            pool_status(snapshot.as_deref(), json)?;
            Ok(0)
        }
        Action::PoolStop { snapshot } => {
            pool_stop(snapshot.as_deref())?;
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
            snapshot.as_deref(),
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
            image,
            memory_mb,
            cpus,
            force,
            from_running,
            from_snapshot,
            command,
            net,
            net_allow,
            publish,
            timeout_secs,
        } => {
            freeze(
                &name,
                kernel,
                initrd,
                disk,
                disk_size_mb,
                image,
                memory_mb,
                cpus,
                force,
                from_running,
                from_snapshot,
                command,
                net,
                net_allow,
                publish,
                timeout_secs,
            )?;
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
        Action::DiskImport {
            src_dir,
            dest_path,
            size_mb,
        } => {
            let size_bytes = size_mb
                .map(|mb| {
                    mb.checked_mul(1024 * 1024)
                        .ok_or_else(|| invalid_input("disk size overflow"))
                })
                .transpose()?;
            let final_bytes = create_ext4_from_dir(&dest_path, &src_dir, size_bytes)?;
            println!(
                "Imported {} into sparse ext4 disk {} ({} MiB)",
                src_dir.display(),
                dest_path.display(),
                final_bytes / (1024 * 1024)
            );
            Ok(0)
        }
        Action::DiskResize { path, size_mb } => {
            let bytes = size_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| invalid_input("disk size overflow"))?;
            resize_ext4_image(&path, bytes)?;
            println!("Resized ext4 disk {} to {size_mb} MiB", path.display());
            Ok(0)
        }
        Action::DiskDiscard { path } => {
            let sdk = Cowsh::open()?;
            sdk.discard_disk(&path)?;
            println!("Discarded disk clone {}", path.display());
            Ok(0)
        }
        Action::Diff {
            base,
            clone,
            patch,
            stat,
            json,
            commit,
            discard,
            keep_clone,
        } => {
            diff_command(
                &base, &clone, patch, stat, json, commit, discard, keep_clone,
            )?;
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
        Action::SnapshotCommit {
            name,
            clone,
            keep_clone,
        } => {
            snapshot_commit(&name, &clone, keep_clone)?;
            Ok(0)
        }
        Action::Run {
            snapshot: name,
            command,
            cold,
            auto_create,
            disk,
            volume,
            mount,
            keep_disk,
            persist,
            memory_mb,
            cpus,
            net,
            gui,
            net_allow,
            publish,
            timeout_secs,
            trace_startup,
        } => run_guest(
            name.as_deref(),
            command,
            cold,
            auto_create,
            disk,
            volume,
            mount,
            keep_disk,
            persist,
            memory_mb,
            cpus.unwrap_or(1),
            net,
            gui,
            net_allow,
            publish,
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

fn normalize_exit_code(code: i32) -> u8 {
    if code < 0 {
        if (-127..=-2).contains(&code) {
            (128 + (-code)) as u8
        } else {
            1
        }
    } else {
        code.min(255) as u8
    }
}

fn normalize_guest_path(raw: &str) -> io::Result<String> {
    if raw.is_empty() || !raw.starts_with('/') || raw.contains('\0') {
        return Err(invalid_input(format!(
            "guest path `{raw}` must be an absolute Linux path"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        Ok("/".to_owned())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

fn validate_volume_guest_path(raw: &str) -> io::Result<String> {
    let norm = normalize_guest_path(raw)?;
    const FORBIDDEN: &[&str] = &["/", "/proc", "/sys", "/dev", "/etc", "/bin", "/usr", "/lib"];
    if FORBIDDEN
        .iter()
        .any(|p| norm == *p || (*p != "/" && norm.starts_with(&format!("{p}/"))))
    {
        return Err(invalid_input(format!(
            "refusing to mount volume onto critical guest system path `{norm}`"
        )));
    }
    Ok(norm)
}

fn resolve_base_images(store: &Store) -> io::Result<(PathBuf, PathBuf)> {
    let env_kernel = std::env::var_os("COWSH_KERNEL").filter(|v| !v.is_empty());
    let env_initrd = std::env::var_os("COWSH_INITRD").filter(|v| !v.is_empty());
    let kernel = find_kernel(store);
    let initrd = find_initrd(store);
    if env_kernel.is_some() && !kernel.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("COWSH_KERNEL not found at `{}`", kernel.display()),
        ));
    }
    if env_initrd.is_some() && !initrd.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("COWSH_INITRD not found at `{}`", initrd.display()),
        ));
    }
    let using_store_kernel = env_kernel.is_none() && kernel == store.kernel_default();
    let using_store_initrd = env_initrd.is_none() && initrd == store.initrd_default();
    if using_store_kernel && using_store_initrd {
        return fetch::ensure_base_images(store);
    }
    if kernel.is_file() && initrd.is_file() {
        Ok((kernel, initrd))
    } else {
        let (default_k, default_i) = fetch::ensure_base_images(store)?;
        Ok((
            if kernel.is_file() { kernel } else { default_k },
            if initrd.is_file() { initrd } else { default_i },
        ))
    }
}

struct TerminalSession {
    raw_guard: Option<tty::RawTerminalGuard>,
    sig_forwarder: tty::GuestSignalForwarder,
    rows: u16,
    cols: u16,
}

impl TerminalSession {
    fn start(interactive: bool) -> io::Result<Self> {
        let raw_guard = if interactive && io::stdin().is_terminal() {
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
        Ok(Self {
            raw_guard,
            sig_forwarder,
            rows,
            cols,
        })
    }

    fn signal_fd(&self) -> std::os::fd::RawFd {
        self.sig_forwarder.signal_fd()
    }

    fn resize_fd(&self) -> Option<std::os::fd::RawFd> {
        self.sig_forwarder.resize_fd()
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(ref mut guard) = self.raw_guard {
            guard.restore()?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn freeze(
    name: &str,
    kernel: Option<PathBuf>,
    initrd: Option<PathBuf>,
    disk: Option<PathBuf>,
    disk_size_mb: Option<u64>,
    image: Option<String>,
    memory_mb: usize,
    cpus: u32,
    force: bool,
    from_running: bool,
    from_snapshot: Option<String>,
    command: Option<String>,
    net: bool,
    net_allow: Vec<String>,
    publish: Vec<(u16, u16)>,
    timeout_secs: Option<f64>,
) -> io::Result<()> {
    let store = Store::open()?;
    store.ensure()?;
    let if_exists = if force {
        IfExists::Replace
    } else if std::env::var_os("COWSH_BOOTSTRAP").is_some() {
        IfExists::KeepExisting
    } else {
        IfExists::Error
    };
    let dir = store.snapshot(name)?;
    let quiet_stdout =
        std::env::var_os("COWSH_BOOTSTRAP").is_some() || from_running || from_snapshot.is_some();
    let start = Instant::now();

    let warm_mode = from_running || from_snapshot.is_some();
    let net_policy = NetPolicy::from_allowlist(&net_allow)?;
    let net_active = net || !publish.is_empty() || !net_allow.is_empty();
    let timeout = timeout_secs.map(Duration::from_secs_f64);
    let interactive = command.is_none();
    let mut term: Option<TerminalSession> = None;

    let mut _oci_tmp_guard = TempFilesGuard::default();
    let result = if let Some(ref base_name) = from_snapshot {
        ensure_snapshot(base_name, &store).map_err(|e| io::Error::other(e.to_string()))?;
        let base_dir = store.snapshot(base_name)?;
        let t = TerminalSession::start(interactive)?;
        let mode = if interactive {
            WakeMode::WarmSetupInteractive
        } else {
            WakeMode::WarmSetupExec
        };
        let wake = make_wake_packet_with_net(
            mode,
            net_active,
            command.unwrap_or_default(),
            t.rows,
            t.cols,
        )?;
        let setup = WarmFreezeSetup {
            wake,
            io: RunIo {
                stdout: Box::new(io::stdout()),
                stderr: Box::new(io::stderr()),
                enable_stdin: true,
                stdin_fd: None,
                cancel_fds: Vec::new(),
                signal_fd: Some(t.signal_fd()),
                resize_fd: t.resize_fd(),
                cold_disk: None,
                shared_dir: None,
                disk_tmp_dir: None,
                keep_disk: false,
                timeout,
                trace_startup: None,
                gui_bridge: None,
            },
            publish,
            net_policy,
        };
        term = Some(t);
        eprintln!("Warming snapshot `{name}` from `{base_name}`...");
        freeze_from_snapshot(&base_dir, &dir, setup, if_exists)
    } else {
        let freeze_disk = if let Some(ref img_ref) = image {
            fs::create_dir_all(store.tmp_dir())?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let oci_disk = store
                .tmp_dir()
                .join(format!("oci-{}-{nanos}.ext4", std::process::id()));
            _oci_tmp_guard.push(oci_disk.clone());
            let size_bytes = disk_size_mb
                .map(|mb| {
                    mb.checked_mul(1024 * 1024)
                        .ok_or_else(|| invalid_input("disk size overflow"))
                })
                .transpose()?;
            let (parsed, final_bytes) =
                oci::import_oci_image_to_ext4(img_ref, &oci_disk, size_bytes, &mut io::stderr())?;
            eprintln!(
                "Imported OCI image {} ({} MiB ext4)",
                parsed.display_ref(),
                final_bytes / (1024 * 1024)
            );
            FreezeDisk::File(oci_disk)
        } else {
            match (disk, disk_size_mb) {
                (Some(path), None) => FreezeDisk::File(path),
                (None, Some(mb)) => FreezeDisk::CreateMb(mb),
                (None, None) => FreezeDisk::None,
                (Some(_), Some(_)) => {
                    return Err(invalid_input("cannot specify both --disk and --disk-size"));
                }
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
        let kernel_bytes = fs::read(&kernel)?;
        let initrd_bytes = fs::read(&initrd)?;
        let warm_setup = if warm_mode {
            let t = TerminalSession::start(interactive)?;
            let mode = if interactive {
                WakeMode::WarmSetupInteractive
            } else {
                WakeMode::WarmSetupExec
            };
            let wake = make_wake_packet_with_net(
                mode,
                net_active,
                command.unwrap_or_default(),
                t.rows,
                t.cols,
            )?;
            let setup = WarmFreezeSetup {
                wake,
                io: RunIo {
                    stdout: Box::new(io::stdout()),
                    stderr: Box::new(io::stderr()),
                    enable_stdin: true,
                    stdin_fd: None,
                    cancel_fds: Vec::new(),
                    signal_fd: Some(t.signal_fd()),
                    resize_fd: t.resize_fd(),
                    cold_disk: None,
                    shared_dir: None,
                    disk_tmp_dir: None,
                    keep_disk: false,
                    timeout,
                    trace_startup: None,
                    gui_bridge: None,
                },
                publish,
                net_policy,
            };
            term = Some(t);
            Some(setup)
        } else {
            None
        };
        if quiet_stdout {
            eprintln!("Booting ARM64 Linux to freeze snapshot `{name}`...");
        } else {
            println!("Booting ARM64 Linux to freeze snapshot `{name}`...");
        }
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
                vcpu_count: cpus,
                if_exists,
                warm_setup,
            },
        )
    };

    if let Some(ref mut t) = term {
        let _ = t.restore();
        drop(term);
    }
    result?;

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

#[derive(Default)]
struct TempFilesGuard {
    paths: Vec<PathBuf>,
}

impl TempFilesGuard {
    fn push(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
}

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

fn clone_or_copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let src_c = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| invalid_input("source path contains NUL"))?;
    let dst_c = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| invalid_input("destination path contains NUL"))?;
    if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn shell_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[allow(clippy::too_many_arguments)]
fn run_guest(
    name: Option<&str>,
    command: Option<String>,
    cold: bool,
    auto_create: bool,
    disk: Option<PathBuf>,
    volume: Option<VolumeMount>,
    mount: Option<VolumeMount>,
    keep_disk: bool,
    persist: bool,
    memory_mb: usize,
    cpus: u32,
    net: bool,
    gui: bool,
    net_allow: Vec<String>,
    publish: Vec<(u16, u16)>,
    timeout_secs: Option<f64>,
    trace_startup: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let trace_start = (trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some())
        .then_some(process_start);
    let store = Store::open()?;
    let resolved_name = match name {
        Some(n) => n.to_owned(),
        None => store.active_default_snapshot(),
    };
    let name = resolved_name.as_str();
    let mut _vol_guard = TempFilesGuard::default();
    let mut vol_sync: Option<(PathBuf, PathBuf, PathBuf)> = None;
    let mut effective_cold = cold;
    let mut effective_disk = disk;
    let mut effective_command = command;

    if let Some(ref vol) = volume {
        let meta = fs::metadata(&vol.host_path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("volume host path `{}`: {err}", vol.host_path.display()),
            )
        })?;
        if !meta.is_dir() {
            return Err(invalid_input(format!(
                "volume host path `{}` is not a directory",
                vol.host_path.display()
            ))
            .into());
        }
        fs::create_dir_all(store.tmp_dir())?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base_img = store
            .tmp_dir()
            .join(format!("vol-base-{}-{nanos}.ext4", std::process::id()));
        _vol_guard.push(base_img.clone());
        create_ext4_from_dir(&base_img, &vol.host_path, None)?;
        let work_img = if vol.read_only {
            base_img.clone()
        } else {
            let work = store
                .tmp_dir()
                .join(format!("vol-work-{}-{nanos}.ext4", std::process::id()));
            _vol_guard.push(work.clone());
            clone_or_copy_file(&base_img, &work)?;
            vol_sync = Some((base_img, work.clone(), vol.host_path.clone()));
            work
        };
        effective_cold = true;
        effective_disk = Some(work_img);
        let norm_guest = validate_volume_guest_path(&vol.guest_path)?;
        if norm_guest != "/workspace" && norm_guest != "/mnt" {
            let quoted = shell_single_quote(&norm_guest);
            let link_cmd = format!(
                "mkdir -p \"$(dirname {quoted})\" && if [ -L {quoted} ]; then rm -f {quoted}; elif [ -d {quoted} ]; then rmdir {quoted}; elif [ -e {quoted} ]; then printf '%s\\n' 'cowsh: volume guest path already exists' >&2; exit 1; fi && ln -s /mnt {quoted}"
            );
            if let Some(cmd) = effective_command {
                effective_command = Some(format!("{link_cmd} && {cmd}"));
            }
        }
    }

    let mount_shared_dir = if let Some(ref m) = mount {
        Some(cowsh_sdk::validate_host_mount(&cowsh_sdk::HostMount {
            host_path: m.host_path.clone(),
            guest_path: m.guest_path.clone(),
            read_only: m.read_only,
        })?)
    } else {
        None
    };

    let preserve_disk = keep_disk || persist;
    let pool_eligible = !effective_cold
        && !preserve_disk
        && !gui
        && publish.is_empty()
        && net_allow.is_empty()
        && mount_shared_dir.is_none()
        && std::env::var_os("COWSH_NO_POOL").is_none();
    if !effective_cold && !pool_eligible {
        if auto_create
            && name != "default"
            && !store.snapshot(name)?.join("manifest.json").is_file()
            && oci::lookup_distro_preset(name).is_some()
        {
            eprintln!("Auto-creating missing distro snapshot `{name}`...");
            let status = Command::new(std::env::current_exe()?)
                .env("COWSH_HOME", store.root())
                .env("COWSH_BOOTSTRAP", "1")
                .args(["distro", "create", name])
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "failed to auto-create distro snapshot `{name}` ({status})"
                ))
                .into());
            }
        }
        ensure_snapshot(name, &store)?;
    }
    let interactive = effective_command.is_none();
    if interactive && let Some(ref m) = mount {
        let ro_opt = if m.read_only { "-o ro " } else { "" };
        eprintln!(
            "cowsh: virtio-fs attached (tag \"host\"); inside the shell run: mkdir -p {g} && mount -t virtiofs {ro_opt}host {g}",
            g = m.guest_path
        );
    }
    let cold_artifacts = if effective_cold {
        let (kernel, initrd) = resolve_base_images(&store)?;
        let ram_size = ram_bytes_from_mb(memory_mb)?;
        let kernel_bytes = fs::read(kernel)?;
        let initrd_bytes = fs::read(initrd)?;
        Some((kernel_bytes, initrd_bytes, ram_size))
    } else {
        None
    };
    let mut term = TerminalSession::start(interactive)?;
    let mut rows = term.rows;
    let mut cols = term.cols;
    let mode = if interactive {
        WakeMode::Interactive
    } else {
        WakeMode::Exec
    };
    let net_policy = NetPolicy::from_allowlist(&net_allow)?;
    let net_active = net || !publish.is_empty() || !net_allow.is_empty();
    let cmd_str = effective_command.unwrap_or_default();
    let timeout = timeout_secs.map(Duration::from_secs_f64);

    let result: io::Result<(i32, Option<PathBuf>)> =
        if let Some((kernel_bytes, initrd_bytes, ram_size)) = cold_artifacts {
            let cold_cmd = if !interactive && let Some(ref m) = mount {
                cowsh_sdk::wrap_virtiofs_mount_command(&m.guest_path, m.read_only, &cmd_str)
            } else {
                cmd_str
            };
            let wake = make_wake_packet_with_flags(mode, net_active, gui, cold_cmd, rows, cols)?;
            let signal_fd = Some(term.signal_fd());
            let resize_fd = term.resize_fd();
            if gui {
                let (gui_host, gui_bridge) = cowsh_sdk::GuiHost::new()?;
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let publish_bg = publish.clone();
                let vmm_handle =
                    thread::Builder::new()
                        .name("cowsh-gui-vmm".into())
                        .spawn(move || {
                            let io_cfg = RunIo {
                                stdout: Box::new(io::stdout()),
                                stderr: Box::new(io::stderr()),
                                enable_stdin: true,
                                stdin_fd: None,
                                cancel_fds: Vec::new(),
                                signal_fd,
                                resize_fd,
                                cold_disk: effective_disk,
                                shared_dir: mount_shared_dir,
                                disk_tmp_dir: None,
                                keep_disk: false,
                                timeout,
                                trace_startup: trace_start,
                                gui_bridge: Some(gui_bridge),
                            };
                            let res = cowsh_vmm::cold_boot_and_run_with_net_policy(
                                &kernel_bytes,
                                Some(&initrd_bytes),
                                ram_size,
                                cpus,
                                wake,
                                io_cfg,
                                &publish_bg,
                                net_policy,
                            )
                            .map(|code| (code, None));
                            let _ = done_tx.send(());
                            res
                        })?;
                let gui_res = gui_host.run_event_loop(done_rx);
                let vmm_res = vmm_handle
                    .join()
                    .map_err(|_| io::Error::other("GUI VMM worker thread panicked"))?;
                combine_gui_vmm_results(gui_res, vmm_res)
            } else {
                let io_cfg = RunIo {
                    stdout: Box::new(io::stdout()),
                    stderr: Box::new(io::stderr()),
                    enable_stdin: true,
                    stdin_fd: None,
                    cancel_fds: Vec::new(),
                    signal_fd,
                    resize_fd,
                    cold_disk: effective_disk,
                    shared_dir: mount_shared_dir,
                    disk_tmp_dir: None,
                    keep_disk: false,
                    timeout,
                    trace_startup: trace_start,
                    gui_bridge: None,
                };
                cowsh_vmm::cold_boot_and_run_with_net_policy(
                    &kernel_bytes,
                    Some(&initrd_bytes),
                    ram_size,
                    cpus,
                    wake,
                    io_cfg,
                    &publish,
                    net_policy,
                )
                .map(|code| (code, None))
            }
        } else {
            let dir = store.snapshot(name)?;
            let runtime = cowsh_sdk::cowfile::read_runtime_config(&dir);
            let mut env = cowsh_vmm::collect_safe_env();
            if let Some(ref rt) = runtime {
                rt.merge_env(&mut env);
            }
            let mut effective_cmd = if !interactive {
                runtime
                    .as_ref()
                    .map_or_else(|| cmd_str.clone(), |rt| rt.wrap_exec_command(&cmd_str))
            } else {
                cmd_str
            };
            if !interactive && let Some(ref m) = mount {
                effective_cmd = cowsh_sdk::wrap_virtiofs_mount_command(
                    &m.guest_path,
                    m.read_only,
                    &effective_cmd,
                );
            }
            let pooled = if pool_eligible {
                match pool::try_exec_with_net(
                    &store,
                    name,
                    mode,
                    &effective_cmd,
                    rows,
                    cols,
                    &env,
                    libc::STDIN_FILENO,
                    libc::STDOUT_FILENO,
                    libc::STDERR_FILENO,
                    true,
                    net,
                    Some(term.signal_fd()),
                    term.resize_fd(),
                    timeout,
                    trace_start.is_some(),
                ) {
                    Ok(outcome) => outcome,
                    Err(err) => {
                        let _ = term.restore();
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
                Ok((outcome.exit_code, None))
            } else {
                if pool_eligible {
                    if auto_create
                        && name != "default"
                        && !dir.join("manifest.json").is_file()
                        && oci::lookup_distro_preset(name).is_some()
                    {
                        let _ = term.restore();
                        drop(term);
                        eprintln!("Auto-creating missing distro snapshot `{name}`...");
                        let status = Command::new(std::env::current_exe()?)
                            .env("COWSH_HOME", store.root())
                            .env("COWSH_BOOTSTRAP", "1")
                            .args(["distro", "create", name])
                            .status()?;
                        if !status.success() {
                            return Err(io::Error::other(format!(
                                "failed to auto-create distro snapshot `{name}` ({status})"
                            ))
                            .into());
                        }
                        term = TerminalSession::start(interactive)?;
                        rows = term.rows;
                        cols = term.cols;
                    }
                    if let Err(err) = ensure_snapshot(name, &store) {
                        let _ = term.restore();
                        return Err(err);
                    }
                }
                let mut wake =
                    make_wake_packet_with_flags(mode, net_active, gui, effective_cmd, rows, cols)?;
                wake.env = env;
                let signal_fd = Some(term.signal_fd());
                let resize_fd = term.resize_fd();
                let tmp_dir = Some(store.root().join("tmp"));
                let run_res = if gui {
                    let (gui_host, gui_bridge) = cowsh_sdk::GuiHost::new()?;
                    let (done_tx, done_rx) = std::sync::mpsc::channel();
                    let publish_bg = publish.clone();
                    let dir_bg = dir.clone();
                    let vmm_handle =
                        thread::Builder::new()
                            .name("cowsh-gui-vmm".into())
                            .spawn(move || {
                                let io_cfg = RunIo {
                                    stdout: Box::new(io::stdout()),
                                    stderr: Box::new(io::stderr()),
                                    enable_stdin: true,
                                    stdin_fd: None,
                                    cancel_fds: Vec::new(),
                                    signal_fd,
                                    resize_fd,
                                    cold_disk: None,
                                    shared_dir: mount_shared_dir,
                                    disk_tmp_dir: tmp_dir,
                                    keep_disk: preserve_disk,
                                    timeout,
                                    trace_startup: trace_start,
                                    gui_bridge: Some(gui_bridge),
                                };
                                let res = cowsh_vmm::thaw_and_run_with_net_policy(
                                    &dir_bg,
                                    wake,
                                    io_cfg,
                                    &publish_bg,
                                    net_policy,
                                );
                                let _ = done_tx.send(());
                                res
                            })?;
                    let gui_res = gui_host.run_event_loop(done_rx);
                    let vmm_res = vmm_handle
                        .join()
                        .map_err(|_| io::Error::other("GUI VMM worker thread panicked"))?;
                    combine_gui_vmm_results(gui_res, vmm_res)
                } else {
                    let io_cfg = RunIo {
                        stdout: Box::new(io::stdout()),
                        stderr: Box::new(io::stderr()),
                        enable_stdin: true,
                        stdin_fd: None,
                        cancel_fds: Vec::new(),
                        signal_fd,
                        resize_fd,
                        cold_disk: None,
                        shared_dir: mount_shared_dir,
                        disk_tmp_dir: tmp_dir,
                        keep_disk: preserve_disk,
                        timeout,
                        trace_startup: trace_start,
                        gui_bridge: None,
                    };
                    cowsh_vmm::thaw_and_run_with_net_policy(
                        &dir, wake, io_cfg, &publish, net_policy,
                    )
                };
                run_res.and_then(|(code, preserved)| {
                    if preserve_disk && preserved.is_none() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("snapshot `{name}` does not contain a base.ext4 disk"),
                        ));
                    }
                    if keep_disk && let Some(ref path) = preserved {
                        eprintln!("Preserved CoW disk clone at {}", path.display());
                    }
                    Ok((code, preserved))
                })
            }
        };
    term.restore()?;
    drop(term);
    let (code, preserved_disk) = result?;
    if let Some((base_img, work_img, host_dir)) = vol_sync {
        let mut report = diff_ext4(&base_img, &work_img, false)?;
        if code != 0 && report.deleted > 0 {
            eprintln!(
                "cowsh: guest exited {code}; skipping {} volume deletion(s) while syncing back to {}",
                report.deleted,
                host_dir.display()
            );
            report
                .entries
                .retain(|e| e.change != Ext4DiffChange::Deleted);
            report.deleted = 0;
        }
        if !report.entries.is_empty() {
            apply_ext4_diff_to_host(&work_img, &report, &host_dir)?;
        }
    }
    if persist && let Some(clone_path) = preserved_disk {
        if code == 0 {
            // Hypervisor.framework permits one active VM per process, so re-freezing the
            // committed disk runs in a fresh cowsh child process.
            let status = Command::new(std::env::current_exe()?)
                .args(["snapshot", "commit", name])
                .arg(&clone_path)
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "failed to persist changes into snapshot `{name}` ({status}); clone kept at {}",
                    clone_path.display()
                ))
                .into());
            }
        } else {
            let _ = fs::remove_file(&clone_path);
            eprintln!("Guest exited {code}; discarded disk changes (snapshot `{name}` unchanged)");
        }
    }
    Ok(normalize_exit_code(code))
}

fn combine_gui_vmm_results<T>(gui_res: io::Result<()>, vmm_res: io::Result<T>) -> io::Result<T> {
    match (gui_res, vmm_res) {
        (Ok(()), Ok(v)) => Ok(v),
        (Err(ge), Ok(_)) => Err(ge),
        (Ok(()), Err(ve)) => Err(ve),
        (Err(ge), Err(ve)) => Err(io::Error::other(format!("{ge}; VMM error: {ve}"))),
    }
}

fn ensure_snapshot(name: &str, store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    let dir = store.snapshot(name)?;
    if name != "default" {
        if dir.join("manifest.json").is_file() {
            return Ok(());
        }
        let hint = if oci::lookup_distro_preset(name).is_some() {
            format!(
                "pass `--auto-create` or run `cowsh distro create {name}` (or `cowsh freeze {name}`) first"
            )
        } else {
            format!(
                "run `cowsh freeze {name}` first (or `cowsh distro create <distro>` for a built-in Linux distro)"
            )
        };
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("snapshot `{name}` does not exist; {hint}"),
        )
        .into());
    }

    let force_rebuild = match inspect_snapshot_compat(&dir, None, true) {
        SnapshotCompatStatus::Ready(_) => return Ok(()),
        SnapshotCompatStatus::Missing => false,
        SnapshotCompatStatus::Incompatible {
            reason,
            can_auto_upgrade: true,
        } => {
            eprintln!(
                "Default snapshot `default` needs refresh for cowsh {} ({reason}); rebuilding...",
                env!("CARGO_PKG_VERSION")
            );
            true
        }
        SnapshotCompatStatus::Incompatible {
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
    snapshot: Option<&str>,
    size: usize,
    foreground: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snapshot_owned = match snapshot {
        Some(n) => n.to_owned(),
        None => store.active_default_snapshot(),
    };
    let snapshot = snapshot_owned.as_str();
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

fn pool_status(snapshot: Option<&str>, json_out: bool) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snapshot_owned = match snapshot {
        Some(n) => n.to_owned(),
        None => store.active_default_snapshot(),
    };
    let snapshot = snapshot_owned.as_str();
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
        println!(
            "{}",
            serde_json::json!({
                "running": false,
                "snapshot": snapshot
            })
        );
    } else {
        println!("Pool for `{snapshot}` is not running");
    }
    Ok(())
}

fn pool_exec(
    snapshot: Option<&str>,
    command: Option<String>,
    batch: bool,
    no_fallback: bool,
    timeout_secs: Option<f64>,
    trace_startup: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snapshot_owned = match snapshot {
        Some(n) => n.to_owned(),
        None => store.active_default_snapshot(),
    };
    let snapshot = snapshot_owned.as_str();
    if !batch {
        let snap_dir = store.snapshot(snapshot)?;
        let runtime = cowsh_sdk::cowfile::read_runtime_config(&snap_dir);
        let cmd_str = command.unwrap_or_default();
        let effective_cmd = runtime
            .as_ref()
            .map_or_else(|| cmd_str.clone(), |rt| rt.wrap_exec_command(&cmd_str));
        let timeout = timeout_secs.map(Duration::from_secs_f64);
        let mut env = cowsh_vmm::collect_safe_env();
        if let Some(ref rt) = runtime {
            rt.merge_env(&mut env);
        }
        let trace_enabled = trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some();
        let sig_forwarder = tty::GuestSignalForwarder::new(false, libc::STDIN_FILENO)?;
        let pooled = pool::try_exec(
            &store,
            snapshot,
            WakeMode::Exec,
            &effective_cmd,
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
        )?;
        drop(sig_forwarder);
        if let Some(outcome) = pooled {
            if let Some(report) = outcome.trace_report {
                eprint!("{report}");
            }
            if trace_enabled {
                eprintln!(
                    "  pool_client_e2e:     {:7.3} ms",
                    process_start.elapsed().as_secs_f64() * 1000.0
                );
            }
            return Ok(normalize_exit_code(outcome.exit_code));
        }
        ensure_snapshot(snapshot, &store)?;
        if no_fallback {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("pool for `{snapshot}` is unavailable or busy (--no-fallback set)"),
            )
            .into());
        }
        return run_guest(
            Some(snapshot),
            Some(cmd_str),
            false,
            false,
            None,
            None,
            None,
            false,
            false,
            128,
            1,
            false,
            false,
            Vec::new(),
            Vec::new(),
            timeout_secs,
            trace_startup,
            process_start,
        );
    }

    ensure_snapshot(snapshot, &store)?;
    let snap_dir = store.snapshot(snapshot)?;
    let runtime = cowsh_sdk::cowfile::read_runtime_config(&snap_dir);
    let timeout = timeout_secs.map(Duration::from_secs_f64);
    let mut env = cowsh_vmm::collect_safe_env();
    if let Some(ref rt) = runtime {
        rt.merge_env(&mut env);
    }
    let trace_enabled = trace_startup || std::env::var_os("COWSH_TRACE_STARTUP").is_some();
    let pool_available = pool::query_status_light(&store, snapshot)?.is_some();
    if !pool_available && no_fallback {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("pool for `{snapshot}` is unavailable (--no-fallback set)"),
        )
        .into());
    }
    let null_file = fs::File::open("/dev/null")?;
    let sig_forwarder = tty::GuestSignalForwarder::new(false, libc::STDIN_FILENO)?;
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut overall_code = 0i32;
    const MAX_BATCH_LINE_BYTES: usize = 1024 * 1024;
    loop {
        let mut buf = Vec::new();
        let n = reader
            .by_ref()
            .take((MAX_BATCH_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if buf.len() > MAX_BATCH_LINE_BYTES {
            return Err(invalid_input(format!(
                "batch command line exceeds maximum length of {MAX_BATCH_LINE_BYTES} bytes"
            ))
            .into());
        }
        let cmd = String::from_utf8(buf).map_err(|e| invalid_input(e.to_string()))?;
        let cmd = cmd.trim_end_matches(&['\r', '\n'][..]).to_owned();
        if cmd.trim().is_empty() {
            continue;
        }
        let effective_cmd = runtime
            .as_ref()
            .map_or_else(|| cmd.clone(), |rt| rt.wrap_exec_command(&cmd));
        let cmd_start = Instant::now();
        let code = if pool_available {
            match pool::try_exec(
                &store,
                snapshot,
                WakeMode::Exec,
                &effective_cmd,
                24,
                80,
                &env,
                null_file.as_raw_fd(),
                libc::STDOUT_FILENO,
                libc::STDERR_FILENO,
                false,
                Some(sig_forwarder.signal_fd()),
                None,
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
                    let mut wake = make_wake_packet(WakeMode::Exec, effective_cmd, 24, 80)?;
                    wake.env = env.clone();
                    cowsh_vmm::thaw_and_run_with_io(
                        &snap_dir,
                        wake,
                        RunIo {
                            stdout: Box::new(io::stdout()),
                            stderr: Box::new(io::stderr()),
                            enable_stdin: false,
                            signal_fd: Some(sig_forwarder.signal_fd()),
                            timeout,
                            trace_startup: trace_enabled.then_some(cmd_start),
                            ..RunIo::default()
                        },
                    )?
                }
            }
        } else {
            let mut wake = make_wake_packet(WakeMode::Exec, effective_cmd, 24, 80)?;
            wake.env = env.clone();
            cowsh_vmm::thaw_and_run_with_io(
                &snap_dir,
                wake,
                RunIo {
                    stdout: Box::new(io::stdout()),
                    stderr: Box::new(io::stderr()),
                    enable_stdin: false,
                    signal_fd: Some(sig_forwarder.signal_fd()),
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
    Ok(normalize_exit_code(overall_code))
}

fn pool_stop(snapshot: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snapshot_owned = match snapshot {
        Some(n) => n.to_owned(),
        None => store.active_default_snapshot(),
    };
    let snapshot = snapshot_owned.as_str();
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

fn metadata_path_for(raw_csv: &Path) -> Option<PathBuf> {
    if raw_csv == Path::new("/dev/null") {
        return None;
    }
    if let Ok(meta) = fs::metadata(raw_csv)
        && !meta.is_file()
    {
        return None;
    }
    raw_csv
        .file_name()
        .map(|_| raw_csv.with_extension("metadata.json"))
}

fn safe_ratio(num: f64, den: f64) -> f64 {
    if den > 0.0 && den.is_finite() {
        num / den
    } else {
        0.0
    }
}

fn write_benchmark_metadata(
    raw_csv: &std::path::Path,
    default_snapshot: &std::path::Path,
    iterations: usize,
    sample_count: usize,
    pool_size: Option<usize>,
    guest_kernel: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(metadata_path) = metadata_path_for(raw_csv) else {
        return Ok(());
    };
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
    fs::write(metadata_path, serde_json::to_vec_pretty(&metadata)?)?;
    Ok(())
}

fn bench(
    iterations: usize,
    include_pool: bool,
    raw_csv: Option<&std::path::Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    if iterations == 0 || iterations > 100_000 {
        return Err(invalid_input("benchmark iterations must be between 1 and 100000").into());
    }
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
        safe_ratio(median(&cold_ms), median(&thaw_ms))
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
            let pool_size = match std::env::var("COWSH_POOL_SIZE") {
                Ok(v) if !v.trim().is_empty() => v
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| (1..=pool::MAX_POOL_SIZE).contains(&n))
                    .ok_or_else(|| {
                        invalid_input(format!(
                            "invalid COWSH_POOL_SIZE `{v}`; expected 1..={}",
                            pool::MAX_POOL_SIZE
                        ))
                    })?,
                _ => pool::DEFAULT_POOL_SIZE,
            };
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
            safe_ratio(median(&cold_ms), median(&pool_cli_ms)),
            safe_ratio(median(&cold_ms), median(&pool_direct_ms)),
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
        if let Some(meta_path) = metadata_path_for(raw_csv) {
            println!(
                "Raw samples: {}; run metadata: {}",
                raw_csv.display(),
                meta_path.display()
            );
        } else {
            println!("Raw samples: {}", raw_csv.display());
        }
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
    if iterations == 0 || iterations > 100_000 {
        return Err(invalid_input("benchmark iterations must be between 1 and 100000").into());
    }
    let store = Store::open()?;
    if pool::query_status(&store, "default")?.is_some() {
        return Err(invalid_input(
            "pool for `default` is already running; stop it first or use a temporary COWSH_HOME for `--pool-matrix`",
        )
        .into());
    }
    ensure_snapshot("default", &store)?;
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
            let avg_replenish_ms = if replenish_samples > 0 {
                Some(replenish_total_ms / replenish_samples as f64)
            } else {
                None
            };
            matrix_rows.push(PoolMatrixResult {
                size: pool_size,
                concurrency: conc,
                total: total_reqs,
                hits: hit_count,
                fallbacks: fallback_count,
                busy_rejects: after.busy_rejects.saturating_sub(before.busy_rejects),
                worker_failures: after.worker_failures.saturating_sub(before.worker_failures),
                combined_ops_sec: safe_ratio(total_reqs as f64, wall_secs),
                pool_ops_sec: safe_ratio(hit_count as f64, wall_secs),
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
        let hit_pct = safe_ratio((row.hits as f64) * 100.0, row.total as f64);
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

fn snapshot_default(name: Option<&str>, reset: bool) -> io::Result<()> {
    let store = Store::open()?;
    if reset || name == Some("default") {
        store.clear_default_snapshot()?;
        println!("Default snapshot reset to `default`");
        return Ok(());
    }
    if let Some(name) = name {
        let dir = store.snapshot(name)?;
        if !dir.join("manifest.json").is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "snapshot `{name}` does not exist; create it with `cowsh distro create {name}` or `cowsh freeze {name}` first"
                ),
            ));
        }
        store.set_default_snapshot(name)?;
        println!("Default snapshot set to `{name}`");
        println!(
            "Run `cowsh` or `cowsh -c \"...\"` directly without `-d`. Reset anytime with `cowsh distro use default`."
        );
        return Ok(());
    }
    println!("{}", store.active_default_snapshot());
    Ok(())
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
    if let Some(custom) = store.configured_default_snapshot() {
        println!();
        println!("Active default: {custom}");
    }
    Ok(())
}

fn snapshot_remove(name: &str) -> io::Result<()> {
    let store = Store::open()?;
    let _ = pool::cleanup_pool_artifacts(&store, name);
    let dir = store.snapshot(name)?;
    // `remove_snapshot_dir` acquires the exclusive snapshot lock and sweeps stale
    // transaction dirs (staging/trash/tmp) while holding that lock.
    snapshot::remove_snapshot_dir(&dir)?;
    if store.configured_default_snapshot().as_deref() == Some(name) {
        let _ = store.clear_default_snapshot();
        eprintln!("Reset default snapshot to `default`");
    }
    Ok(())
}

fn distro_list() -> io::Result<()> {
    let store = Store::open()?;
    let active_default = store.active_default_snapshot();
    let installed: std::collections::HashSet<String> = store
        .manifests()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    println!("DISTRO\tIMAGE\tRAM\tDISK\tINSTALLED\tDESCRIPTION");
    for preset in oci::DISTRO_PRESETS {
        let status = if installed.contains(preset.name) {
            if preset.name == active_default {
                "yes (default)"
            } else {
                "yes"
            }
        } else {
            "no"
        };
        println!(
            "{}\t{}\t{} MiB\t{} MiB\t{}\t{}",
            preset.name,
            preset.image,
            preset.default_ram_mb,
            preset.default_disk_mb,
            status,
            preset.description
        );
    }
    println!();
    println!("Create one with:  cowsh distro create <distro> [name]");
    println!(
        "Run it with:      cowsh -d <name>  (add --net for packages, --persist to save changes)"
    );
    println!("Set default with: cowsh distro use <name>  (reset with `cowsh distro use default`)");
    Ok(())
}

fn distro_create(
    distro: &str,
    custom_name: Option<&str>,
    memory_mb: Option<usize>,
    disk_size_mb: Option<u64>,
    cpus: u32,
    force: bool,
) -> io::Result<()> {
    let (image_ref, default_name, default_ram, default_disk) = match oci::lookup_distro_preset(
        distro,
    ) {
        Some(preset) => (
            preset.image.to_owned(),
            preset.name.to_owned(),
            preset.default_ram_mb,
            preset.default_disk_mb,
        ),
        None if distro.contains(':') || distro.contains('/') => {
            let parsed = oci::parse_image_ref(distro)?;
            let repo_leaf = parsed
                .repository
                .rsplit('/')
                .next()
                .unwrap_or("distro")
                .to_owned();
            (distro.to_owned(), repo_leaf, 512, 4096)
        }
        None => {
            let supported: Vec<&str> = oci::DISTRO_PRESETS.iter().map(|p| p.name).collect();
            return Err(invalid_input(format!(
                "unknown distro `{distro}`; choose one of [{}] or pass an OCI image reference like `ubuntu:24.04`",
                supported.join(", ")
            )));
        }
    };
    let snap_name = custom_name.unwrap_or(&default_name);
    let ram_mb = memory_mb.unwrap_or(default_ram);
    let disk_mb = disk_size_mb.unwrap_or(default_disk);
    let quiet_stdout = std::env::var_os("COWSH_BOOTSTRAP").is_some();
    if quiet_stdout {
        eprintln!(
            "Creating distro snapshot `{snap_name}` from `{image_ref}` ({ram_mb} MiB RAM, {disk_mb} MiB sparse ext4, {cpus} vCPU)..."
        );
    } else {
        println!(
            "Creating distro snapshot `{snap_name}` from `{image_ref}` ({ram_mb} MiB RAM, {disk_mb} MiB sparse ext4, {cpus} vCPU)..."
        );
    }
    freeze(
        snap_name,
        None,
        None,
        None,
        Some(disk_mb),
        Some(image_ref),
        ram_mb,
        cpus,
        force,
        false,
        None,
        None,
        false,
        Vec::new(),
        Vec::new(),
        None,
    )?;
    if quiet_stdout {
        eprintln!(
            "Ready! Launch with: cowsh -d {snap_name}  (or set as default: cowsh distro use {snap_name})"
        );
    } else {
        println!(
            "Ready! Launch with: cowsh -d {snap_name}  (or set as default: cowsh distro use {snap_name})"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn matrix_command(
    targets: Vec<String>,
    command: String,
    jobs: usize,
    fail_fast: bool,
    auto_create: bool,
    net: bool,
    timeout_secs: Option<f64>,
    copy: Option<cowsh_sdk::MatrixCopySpec>,
    excludes: Vec<String>,
    workdir: Option<String>,
    env: Vec<String>,
    verbose: bool,
    json_out: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    store.ensure()?;
    let targets = if targets.is_empty() {
        if let Some(cf_path) = cowsh_sdk::cowfile::find_cowfile(Path::new(".")) {
            let cf = cowsh_sdk::Cowfile::from_file(&cf_path, &[])?;
            if cf.matrix.is_empty() {
                return Err(invalid_input(
                    "no targets specified and Cowfile has no `MATRIX` directive; pass `-d alpine,ubuntu`",
                )
                .into());
            }
            cf.matrix
        } else {
            return Err(invalid_input(
                "`cowsh matrix` requires targets via `-d`/`--distro`, `-s`/`--snapshot`, or a `MATRIX` directive in ./Cowfile",
            )
            .into());
        }
    } else {
        targets
    };
    let targets = cowsh_sdk::matrix::validate_targets(&targets)?;
    let executable = std::env::current_exe()?;

    let missing = cowsh_sdk::matrix::find_missing_snapshots(&store, &targets)?;
    if !missing.is_empty() {
        let mut still_missing = Vec::new();
        for target in &missing {
            if target == "default" {
                ensure_snapshot("default", &store)?;
            } else if auto_create && oci::lookup_distro_preset(target).is_some() {
                eprintln!("Auto-creating missing distro snapshot `{target}`...");
                let status = Command::new(&executable)
                    .env("COWSH_HOME", store.root())
                    .env("COWSH_BOOTSTRAP", "1")
                    .args(["distro", "create", target])
                    .status()?;
                if !status.success() {
                    return Err(io::Error::other(format!(
                        "failed to auto-create distro snapshot `{target}` ({status})"
                    ))
                    .into());
                }
            } else {
                still_missing.push(target.clone());
            }
        }
        if !still_missing.is_empty() {
            let has_preset = still_missing
                .iter()
                .any(|t| oci::lookup_distro_preset(t).is_some());
            let hint = if has_preset {
                "pass `--auto-create` or run `cowsh distro create <name>` first"
            } else {
                "create them first with `cowsh freeze <name>` or `cowsh distro create <distro>`"
            };
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "missing matrix snapshot(s): {}; {hint}",
                    still_missing.join(", ")
                ),
            )
            .into());
        }
    }

    let cfg = cowsh_sdk::MatrixConfig {
        targets,
        command,
        jobs,
        fail_fast,
        net,
        timeout: timeout_secs.map(Duration::from_secs_f64),
        copy,
        excludes,
        workdir,
        env,
    };

    let report = cowsh_sdk::matrix::run_matrix(&store, &executable, &cfg)?;

    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(normalize_exit_code(report.exit_code()));
    }

    let target_w = report
        .results
        .iter()
        .map(|r| r.target.len())
        .max()
        .unwrap_or(6)
        .max(6);
    println!(
        "{:<target_w$}  {:<9}  {:>4}  {:>10}",
        "TARGET", "STATUS", "EXIT", "TIME"
    );
    for r in &report.results {
        let exit_str = r
            .exit_code
            .map_or_else(|| "-".to_owned(), |c| c.to_string());
        println!(
            "{:<target_w$}  {:<9}  {:>4}  {:>7.1} ms",
            r.target,
            r.status.as_label(),
            exit_str,
            r.duration_ms
        );
    }
    println!();
    if report.cancelled > 0 {
        println!(
            "{}/{} passed, {} failed, {} cancelled ({:.1} ms total)",
            report.passed, report.total, report.failed, report.cancelled, report.duration_ms
        );
    } else {
        println!(
            "{}/{} passed, {} failed ({:.1} ms total)",
            report.passed, report.total, report.failed, report.duration_ms
        );
    }

    for r in &report.results {
        let show_logs = verbose || r.status != cowsh_sdk::MatrixStatus::Passed;
        if !show_logs {
            continue;
        }
        if r.stdout.is_empty() && r.stderr.is_empty() && r.error.is_none() {
            continue;
        }
        let exit_str = r
            .exit_code
            .map_or_else(|| "-".to_owned(), |c| c.to_string());
        println!(
            "\n=== {} ({}, exit {}) ===",
            r.target,
            r.status.as_label(),
            exit_str
        );
        if let Some(ref err) = r.error {
            eprintln!("error: {err}");
        }
        if !r.stdout.is_empty() {
            print!("{}", r.stdout);
            if !r.stdout.ends_with('\n') {
                println!();
            }
        }
        if !r.stderr.is_empty() {
            eprint!("{}", r.stderr);
            if !r.stderr.ends_with('\n') {
                eprintln!();
            }
        }
    }

    Ok(normalize_exit_code(report.exit_code()))
}

fn validate_cowfile_bounds(cowfile: &cowsh_sdk::Cowfile) -> io::Result<()> {
    if let Some(m) = cowfile.memory_mb {
        if m == 0 || m > 16 * 1024 {
            return Err(invalid_input(format!(
                "Cowfile MEMORY `{m}` MiB must be between 1 and 16384"
            )));
        }
        let _ = ram_bytes_from_mb(m)?;
    }
    if let Some(c) = cowfile.cpus
        && (c == 0 || c > 8)
    {
        return Err(invalid_input(format!(
            "Cowfile CPUS `{c}` must be between 1 and 8"
        )));
    }
    if let Some(d) = cowfile.disk_size_mb
        && (d == 0 || d > 64 * 1024)
    {
        return Err(invalid_input(format!(
            "Cowfile DISK `{d}` MiB must be between 1 and 65536"
        )));
    }
    Ok(())
}

static NEXT_BUILD_STAGE_SEQ: AtomicUsize = AtomicUsize::new(1);

#[allow(clippy::too_many_arguments)]
fn build_command(
    file: Option<PathBuf>,
    context: PathBuf,
    tag: Option<String>,
    build_args: Vec<(String, String)>,
    memory_mb: Option<usize>,
    cpus: Option<u32>,
    disk_size_mb: Option<u64>,
    net: Option<bool>,
    no_cache: bool,
    force: bool,
    timeout_secs: Option<f64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    if !context.is_dir() {
        return Err(invalid_input(format!(
            "build context `{}` is not a directory",
            context.display()
        ))
        .into());
    }
    let cowfile_path = match file {
        Some(p) => p,
        None => cowsh_sdk::cowfile::find_cowfile(&context).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no Cowfile or Dockerfile found in `{}`; pass `-f PATH`",
                    context.display()
                ),
            )
        })?,
    };
    let cowfile = cowsh_sdk::Cowfile::from_file(&cowfile_path, &build_args)?;
    validate_cowfile_bounds(&cowfile)?;
    let target_name = cowfile.resolve_target_name(tag.as_deref(), &context)?;
    let build_hash = cowfile.compute_build_hash(&context)?;
    let short_hash = &build_hash[..build_hash.len().min(12)];
    let expected_runtime = cowfile.runtime_config();

    let store = Store::open()?;
    store.ensure()?;
    let snap_dir = store.snapshot(&target_name)?;

    if !no_cache
        && !force
        && snap_dir.join("manifest.json").is_file()
        && cowsh_sdk::cowfile::read_cached_build_hash(&snap_dir).as_deref()
            == Some(build_hash.as_str())
        && cowsh_sdk::cowfile::read_runtime_config(&snap_dir).unwrap_or_default()
            == expected_runtime
        && matches!(
            inspect_snapshot_compat(&snap_dir, None, false),
            SnapshotCompatStatus::Ready(_)
        )
    {
        println!("Cached snapshot `{target_name}` is up to date ({short_hash})");
        return Ok(());
    }

    let timeout = timeout_secs.map(Duration::from_secs_f64);
    let sdk = Cowsh::with_home(store.root());
    let mut _oci_tmp_guard = TempFilesGuard::default();
    let mut _stage_dirs_guard = TempDirsGuard::default();
    let mut stage_roots: HashMap<String, PathBuf> = HashMap::new();
    let stage_count = cowfile.stages.len();

    for (stage_idx, stage) in cowfile.stages.iter().enumerate() {
        let is_final = stage_idx + 1 == stage_count;
        let stage_target = if is_final {
            target_name.clone()
        } else {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let seq = NEXT_BUILD_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            format!(
                "cowsh-stage-{}-{nanos}-{seq}-{stage_idx}",
                std::process::id()
            )
        };
        let stage_snap_dir = store.snapshot(&stage_target)?;
        if !is_final {
            _stage_dirs_guard.push(stage_snap_dir.clone());
        }
        let stage_label = stage
            .alias
            .as_deref()
            .map(|a| format!("stage `{a}`"))
            .unwrap_or_else(|| format!("stage {stage_idx}"));
        let effective_net = net.unwrap_or_else(|| stage.effective_net(cowfile.net));
        let base = cowsh_sdk::cowfile::resolve_base(&store, &stage.from)?;

        let (stdout, stderr) = match base {
            cowsh_sdk::ResolvedBase::Snapshot(base_snap) => {
                if base_snap == "default" {
                    ensure_snapshot("default", &store)?;
                }
                let (script, stdin_tar) = cowsh_sdk::cowfile::compile_stage_warm_setup(
                    &stage.steps,
                    &context,
                    &stage_roots,
                )?;
                if cowfile.is_multi_stage() && !is_final {
                    println!(
                        "Building {stage_label} from snapshot `{base_snap}` ({})...",
                        cowfile_path.display()
                    );
                } else {
                    println!(
                        "Building snapshot `{target_name}` from snapshot `{base_snap}` ({})...",
                        cowfile_path.display()
                    );
                }
                let cfg = cowsh_sdk::FreezeConfig {
                    from_snapshot: Some(base_snap),
                    setup_command: Some(script),
                    setup_stdin: stdin_tar,
                    net: effective_net,
                    force: true,
                    timeout,
                    ..cowsh_sdk::FreezeConfig::default()
                };
                let (_manifest, out, err) = sdk.freeze_with_output(&stage_target, &cfg)?;
                (out, err)
            }
            cowsh_sdk::ResolvedBase::OciImage {
                image_ref,
                default_ram_mb,
                default_disk_mb,
            } => {
                let ram_mb = memory_mb.or(cowfile.memory_mb).unwrap_or(default_ram_mb);
                let disk_mb = disk_size_mb
                    .or(cowfile.disk_size_mb)
                    .unwrap_or(default_disk_mb);
                let vcpu_count = cpus.or(cowfile.cpus).unwrap_or(1);
                let ram_size = ram_bytes_from_mb(ram_mb)?;
                let disk_bytes = disk_mb
                    .checked_mul(1024 * 1024)
                    .ok_or_else(|| invalid_input("disk size overflow"))?;

                if cowfile.is_multi_stage() && !is_final {
                    println!(
                        "Building {stage_label} from `{image_ref}` ({ram_mb} MiB RAM, {disk_mb} MiB sparse ext4, {vcpu_count} vCPU)..."
                    );
                } else {
                    println!(
                        "Building snapshot `{target_name}` from `{image_ref}` ({ram_mb} MiB RAM, {disk_mb} MiB sparse ext4, {vcpu_count} vCPU)..."
                    );
                }
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let oci_disk = store.tmp_dir().join(format!(
                    "cowfile-oci-{}-{stage_idx}-{nanos}.ext4",
                    std::process::id()
                ));
                _oci_tmp_guard.push(oci_disk.clone());
                oci::import_oci_image_to_ext4(
                    &image_ref,
                    &oci_disk,
                    Some(disk_bytes),
                    &mut io::stderr(),
                )?;

                let (kernel, initrd) = resolve_base_images(&store)?;
                let (from_running, setup_command, setup_stdin) = if stage.needs_warm_setup() {
                    let (script, tar) = cowsh_sdk::cowfile::compile_stage_warm_setup(
                        &stage.steps,
                        &context,
                        &stage_roots,
                    )?;
                    (true, Some(script), tar)
                } else {
                    (false, None, None)
                };

                let cfg = cowsh_sdk::FreezeConfig {
                    kernel: Some(kernel),
                    initrd: Some(initrd),
                    disk: FreezeDisk::File(oci_disk),
                    ram_size,
                    vcpu_count,
                    force: true,
                    from_running,
                    from_snapshot: None,
                    setup_command,
                    setup_stdin,
                    net: effective_net,
                    net_allow: Vec::new(),
                    publish: Vec::new(),
                    timeout,
                };
                let (_manifest, out, err) = sdk.freeze_with_output(&stage_target, &cfg)?;
                (out, err)
            }
        };

        if !stdout.is_empty() {
            io::stdout().write_all(&stdout)?;
            if !stdout.ends_with(b"\n") {
                println!();
            }
        }
        if !stderr.is_empty() {
            io::stderr().write_all(&stderr)?;
            if !stderr.ends_with(b"\n") {
                eprintln!();
            }
        }

        if !is_final {
            let stage_ext4 = stage_snap_dir.join("base.ext4");
            if !stage_ext4.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("intermediate build {stage_label} did not produce a base.ext4 disk"),
                )
                .into());
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let extract_dir = store.tmp_dir().join(format!(
                "cowfile-stage-root-{}-{stage_idx}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&extract_dir)?;
            _stage_dirs_guard.push(extract_dir.clone());
            extract_ext4_to_dir(&stage_ext4, &extract_dir)?;
            stage_roots.insert(stage_idx.to_string(), extract_dir.clone());
            if let Some(ref alias) = stage.alias {
                stage_roots.insert(alias.clone(), extract_dir);
            }
        }
    }

    cowsh_sdk::cowfile::write_cached_build_hash(&snap_dir, &build_hash)?;
    cowsh_sdk::cowfile::write_runtime_config(&snap_dir, &expected_runtime)?;
    let _ = pool::reload_if_running(&store, &target_name);
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    println!("Built snapshot `{target_name}` in {elapsed_ms:.0} ms (hash {short_hash})");
    Ok(())
}

#[derive(Default)]
struct TempDirsGuard {
    paths: Vec<PathBuf>,
}

impl TempDirsGuard {
    fn push(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
}

impl Drop for TempDirsGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn cache_info() -> io::Result<()> {
    let sdk = Cowsh::open()?;
    let stats = sdk.cache_info()?;
    println!("OCI layer cache: {}", stats.path.display());
    println!("  blobs: {}", stats.blob_count);
    println!(
        "  size:  {:.2} MiB ({} bytes)",
        format_mib(stats.total_bytes),
        stats.total_bytes
    );
    Ok(())
}

fn cache_prune() -> io::Result<()> {
    let sdk = Cowsh::open()?;
    let stats = sdk.cache_prune()?;
    println!(
        "Pruned {} cached OCI layer blob(s), reclaimed {:.2} MiB",
        stats.blob_count,
        format_mib(stats.total_bytes)
    );
    Ok(())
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

#[allow(clippy::too_many_arguments)]
fn diff_command(
    base: &str,
    clone: &std::path::Path,
    patch: bool,
    stat: bool,
    json_out: bool,
    commit: bool,
    discard: bool,
    keep_clone: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let sdk = Cowsh::with_home(store.root());
    let report = sdk.diff_disk(base, clone, patch && !stat)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        if !stat {
            for entry in &report.entries {
                let code = match entry.change {
                    Ext4DiffChange::Added => 'A',
                    Ext4DiffChange::Modified => 'M',
                    Ext4DiffChange::Deleted => 'D',
                };
                let kind = match entry.kind {
                    Ext4EntryKind::File => "file",
                    Ext4EntryKind::Directory => "dir",
                    Ext4EntryKind::Symlink => "symlink",
                    Ext4EntryKind::Other => "other",
                };
                println!("{code} [{kind}] {}", entry.path);
                if let Some(ref p) = entry.patch {
                    print!("{p}");
                }
            }
        }
        println!(
            "{} added, {} modified, {} deleted",
            report.added, report.modified, report.deleted
        );
    }
    if commit {
        if store::validate_name(base).is_err() || !store.snapshot(base)?.join("base.ext4").is_file()
        {
            return Err(invalid_input(format!(
                "`--commit` requires `<BASE>` to be a snapshot name with a base.ext4 disk (got `{base}`)"
            ))
            .into());
        }
        snapshot_commit(base, clone, keep_clone)?;
    } else if discard {
        sdk.discard_disk(clone)?;
        println!("Discarded disk clone {}", clone.display());
    }
    Ok(())
}

fn snapshot_commit(
    name: &str,
    clone: &std::path::Path,
    keep_clone: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let (kernel, initrd) = resolve_base_images(&store)?;
    let sdk = Cowsh::with_home(store.root());
    let manifest = sdk.commit_disk(name, clone, keep_clone, Some(&kernel), Some(&initrd))?;
    let _ = pool::reload_if_running(&store, name);
    println!(
        "Committed {} into snapshot `{name}` (base.ext4 SHA-256: {})",
        clone.display(),
        manifest.disk_sha256.as_deref().unwrap_or("-")
    );
    Ok(())
}

fn check_store_health(root: &Path) -> Result<(u64, String), Box<dyn std::error::Error>> {
    let mut probe_dir = root;
    while !probe_dir.exists() {
        let Some(parent) = probe_dir.parent() else {
            return Err(invalid_input(format!(
                "cowsh home `{}` has no existing ancestor directory",
                root.display()
            ))
            .into());
        };
        probe_dir = parent;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe = probe_dir.join(format!(
        ".cowsh-doctor-write-{}-{nanos}",
        std::process::id()
    ));
    let f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&probe)
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cowsh home `{}` is not writable: {e}", probe_dir.display()),
            )
        })?;
    drop(f);
    let _ = fs::remove_file(&probe);

    let c_path = CString::new(probe_dir.as_os_str().as_bytes())
        .map_err(|_| invalid_input("cowsh home path contains NUL"))?;
    let mut vfs: libc::statvfs = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
    let free_bytes = if unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } == 0 {
        u64::from(vfs.f_bavail).saturating_mul(vfs.f_frsize)
    } else {
        return Err(io::Error::last_os_error().into());
    };
    let mut sfs: libc::statfs = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
    let fs_name = if unsafe { libc::statfs(c_path.as_ptr(), &mut sfs) } == 0 {
        unsafe { std::ffi::CStr::from_ptr(sfs.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        "unknown".to_owned()
    };
    Ok((free_bytes, fs_name))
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
    let mut fatal_errors: Vec<String> = Vec::new();
    println!("macOS {version} on Apple Silicon");
    println!("Hypervisor.framework entitlement: available");

    let env_kernel = std::env::var_os("COWSH_KERNEL").filter(|v| !v.is_empty());
    let env_initrd = std::env::var_os("COWSH_INITRD").filter(|v| !v.is_empty());
    let kernel = find_kernel(&store);
    let initrd = find_initrd(&store);
    if env_kernel.is_some() && !kernel.is_file() {
        let msg = format!("custom COWSH_KERNEL missing at {}", kernel.display());
        println!("base kernel/initramfs: ERROR ({msg})");
        fatal_errors.push(msg);
    } else if env_initrd.is_some() && !initrd.is_file() {
        let msg = format!("custom COWSH_INITRD missing at {}", initrd.display());
        println!("base kernel/initramfs: ERROR ({msg})");
        fatal_errors.push(msg);
    } else if kernel.is_file() && initrd.is_file() {
        let using_store_default = env_kernel.is_none()
            && env_initrd.is_none()
            && kernel == store.kernel_default()
            && initrd == store.initrd_default();
        if using_store_default && !fetch::is_cached_base_up_to_date(&store) {
            println!(
                "base kernel/initramfs: outdated ({}, {}; will auto-update on next freeze/cold boot)",
                kernel.display(),
                initrd.display()
            );
        } else {
            println!(
                "base kernel/initramfs: available ({}, {})",
                kernel.display(),
                initrd.display()
            );
        }
    } else {
        println!("base kernel/initramfs: not cached yet (will auto-download on first run)");
    }

    let default_dir = store.snapshot("default")?;
    let expected_gic = cowsh_hv::Gic::parameters()
        .ok()
        .map(|p| SnapshotGicCompat::from(&p));
    match inspect_snapshot_compat(&default_dir, expected_gic.as_ref(), true) {
        SnapshotCompatStatus::Missing => {
            println!("default snapshot: not created yet (will auto-freeze on first run)");
        }
        SnapshotCompatStatus::Ready(manifest) => {
            println!(
                "default snapshot: ready (format v{}, cowsh {})",
                manifest.format_version, manifest.vmm_version
            );
        }
        SnapshotCompatStatus::Incompatible {
            reason,
            can_auto_upgrade: true,
        } => {
            println!(
                "default snapshot: outdated ({reason}; will auto-rebuild on next `cowsh` run, or run `cowsh freeze default --force`)"
            );
        }
        SnapshotCompatStatus::Incompatible {
            reason,
            can_auto_upgrade: false,
        } => {
            let msg = format!(
                "default snapshot incompatible ({reason}; rebuild with `cowsh freeze default --force`)"
            );
            println!("default snapshot: ERROR ({msg})");
            fatal_errors.push(msg);
        }
    }
    if let Some(custom) = store.configured_default_snapshot() {
        let custom_dir = store.snapshot(&custom)?;
        match inspect_snapshot_compat(&custom_dir, expected_gic.as_ref(), false) {
            SnapshotCompatStatus::Ready(manifest) => {
                println!(
                    "active default snapshot: {custom} (ready, format v{}, cowsh {})",
                    manifest.format_version, manifest.vmm_version
                );
            }
            SnapshotCompatStatus::Missing => {
                let msg = format!("active default snapshot `{custom}` is missing");
                println!("active default snapshot: ERROR ({msg})");
                fatal_errors.push(msg);
            }
            SnapshotCompatStatus::Incompatible { reason, .. } => {
                let msg = format!("active default snapshot `{custom}` is incompatible ({reason})");
                println!("active default snapshot: ERROR ({msg})");
                fatal_errors.push(msg);
            }
        }
    }
    match check_store_health(store.root()) {
        Ok((free_bytes, fs_name)) => {
            let free_mib = format_mib(free_bytes);
            if !fs_name.eq_ignore_ascii_case("apfs") {
                println!(
                    "cowsh home: {} (writable, {free_mib:.0} MiB free, filesystem: {fs_name} — APFS recommended for CoW clonefile)",
                    store.root().display()
                );
            } else {
                println!(
                    "cowsh home: {} (writable, {free_mib:.0} MiB free, {fs_name})",
                    store.root().display()
                );
            }
            if free_bytes < 256 * 1024 * 1024 {
                let msg = format!(
                    "low free disk space under {} ({free_mib:.0} MiB free; recommend >= 256 MiB)",
                    store.root().display()
                );
                println!("disk space: WARNING ({msg})");
                fatal_errors.push(msg);
            }
        }
        Err(err) => {
            println!("cowsh home: {} (ERROR: {err})", store.root().display());
            fatal_errors.push(err.to_string());
        }
    }
    if !fatal_errors.is_empty() {
        return Err(io::Error::other(fatal_errors.join("; ")).into());
    }
    Ok(())
}

fn find_kernel(store: &Store) -> PathBuf {
    #[cfg(debug_assertions)]
    {
        candidate_path(
            "COWSH_KERNEL",
            [
                store.kernel_default(),
                PathBuf::from("build/Image"),
                repo_root().join("build/Image"),
            ],
        )
    }
    #[cfg(not(debug_assertions))]
    {
        candidate_path("COWSH_KERNEL", [store.kernel_default()])
    }
}

fn find_initrd(store: &Store) -> PathBuf {
    #[cfg(debug_assertions)]
    {
        candidate_path(
            "COWSH_INITRD",
            [
                store.initrd_default(),
                PathBuf::from("build/initramfs.cpio.gz"),
                repo_root().join("build/initramfs.cpio.gz"),
            ],
        )
    }
    #[cfg(not(debug_assertions))]
    {
        candidate_path("COWSH_INITRD", [store.initrd_default()])
    }
}

fn candidate_path<const N: usize>(env_key: &str, candidates: [PathBuf; N]) -> PathBuf {
    if let Some(path) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
        return PathBuf::from(path);
    }
    candidates
        .iter()
        .find(|path| path.is_file())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone())
}

#[cfg(debug_assertions)]
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn shim_add(
    command: String,
    alias: Option<String>,
    snapshot: Option<String>,
    guest_dir: String,
    net: bool,
    read_only: bool,
) -> io::Result<()> {
    let store = Store::open()?;
    let alias = match alias {
        Some(a) => a,
        None => cowsh_sdk::shim::default_alias_for_command(&command)?,
    };
    let cowsh_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cowsh"));
    let spec = cowsh_sdk::ShimSpec {
        command,
        snapshot,
        guest_dir,
        net,
        read_only,
    };
    let path = cowsh_sdk::shim::add_shim(&store, &alias, spec.clone(), &cowsh_bin)?;
    let snap_label = spec.snapshot.as_deref().unwrap_or("(default)");
    println!(
        "Created shim `{alias}` -> `{}` (snapshot: {snap_label}, mount: {}, {})",
        spec.command,
        spec.guest_dir,
        if spec.read_only { "ro" } else { "rw" }
    );
    println!("  script: {}", path.display());
    if !shims_dir_on_path(&store.shims_dir()) {
        println!("  hint:   add shims to PATH with: eval \"$(cowsh shim path)\"");
    }
    Ok(())
}

fn shim_list() -> io::Result<()> {
    let store = Store::open()?;
    let shims = cowsh_sdk::shim::list_shims(&store)?;
    if shims.is_empty() {
        println!("No shims registered in {}", store.shims_dir().display());
        println!("Create one with: cowsh shim add gcc -d debian");
        return Ok(());
    }
    println!(
        "{:<16} {:<20} {:<14} {:<6} {:<5} GUEST DIR",
        "ALIAS", "COMMAND", "SNAPSHOT", "MODE", "NET"
    );
    for (alias, spec) in shims {
        println!(
            "{:<16} {:<20} {:<14} {:<6} {:<5} {}",
            alias,
            spec.command,
            spec.snapshot.as_deref().unwrap_or("(default)"),
            if spec.read_only { "ro" } else { "rw" },
            if spec.net { "yes" } else { "no" },
            spec.guest_dir
        );
    }
    if !shims_dir_on_path(&store.shims_dir()) {
        println!(
            "\nNote: {} is not on PATH. Run: eval \"$(cowsh shim path)\"",
            store.shims_dir().display()
        );
    }
    Ok(())
}

fn shim_remove(alias: &str) -> io::Result<()> {
    let store = Store::open()?;
    if cowsh_sdk::shim::remove_shim(&store, alias)? {
        println!("Removed shim `{alias}`");
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("shim `{alias}` is not registered"),
        ))
    }
}

fn shim_path() -> io::Result<()> {
    let store = Store::open()?;
    let dir = store.shims_dir();
    let quoted = shell_single_quote(&dir.to_string_lossy());
    println!("export PATH={quoted}:\"$PATH\"");
    Ok(())
}

fn shim_exec(
    alias: &str,
    args: &[String],
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let spec = cowsh_sdk::shim::get_shim(&store, alias)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("shim `{alias}` is not registered; see `cowsh shim list`"),
        )
    })?;
    let cwd = std::env::current_dir()?;
    let guest_cmd = cowsh_sdk::shim::build_shim_guest_command(&spec, args, &cwd);
    run_guest(
        spec.snapshot.as_deref(),
        Some(guest_cmd),
        false,
        false,
        None,
        None,
        Some(VolumeMount {
            host_path: cwd,
            guest_path: spec.guest_dir,
            read_only: spec.read_only,
        }),
        false,
        false,
        128,
        1,
        spec.net,
        false,
        Vec::new(),
        Vec::new(),
        None,
        false,
        process_start,
    )
}

fn shims_dir_on_path(shims_dir: &Path) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|p| p == shims_dir)
}

struct ChildKillGuard {
    child: Option<std::process::Child>,
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn probe_ssh_banner(addr: std::net::SocketAddr) -> bool {
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100))
    else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
    let mut buf = [0u8; 64];
    matches!(stream.read(&mut buf), Ok(n) if n >= 4 && buf[..n].starts_with(b"SSH-"))
}

fn is_ide_session_pid(pid: u32, session_name: &str) -> bool {
    if !cowsh_sdk::ide::is_session_running(pid) {
        return false;
    }
    let Ok(out) = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    let cmdline = String::from_utf8_lossy(&out.stdout);
    let tokens: Vec<&str> = cmdline.split_whitespace().collect();
    let has_name = tokens
        .windows(2)
        .any(|w| w[0] == "--name" && w[1] == session_name)
        || tokens
            .iter()
            .any(|t| t.strip_prefix("--name=") == Some(session_name));
    tokens.contains(&"ide") && tokens.contains(&"--foreground") && has_name
}

#[allow(clippy::too_many_arguments)]
fn ide_up(
    host_path: PathBuf,
    name: Option<String>,
    snapshot: Option<String>,
    port: Option<u16>,
    guest_dir: String,
    read_only: bool,
    foreground: bool,
    open: Option<String>,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let canon_host = fs::canonicalize(&host_path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("IDE host path `{}`: {err}", host_path.display()),
        )
    })?;
    if !canon_host.is_dir() {
        return Err(invalid_input(format!(
            "IDE host path `{}` is not a directory",
            canon_host.display()
        ))
        .into());
    }
    if !guest_dir.starts_with('/') || guest_dir.contains('\0') {
        return Err(invalid_input(format!(
            "IDE guest directory `{guest_dir}` must be an absolute Linux path"
        ))
        .into());
    }
    let session_name = match name {
        Some(n) => {
            cowsh_sdk::store::validate_name(&n)?;
            n
        }
        None => cowsh_sdk::ide::derive_session_name(&canon_host)?,
    };
    let snap_name = snapshot.unwrap_or_else(|| store.active_default_snapshot());
    ensure_snapshot(&snap_name, &store)?;

    let sdir = cowsh_sdk::ide::session_dir(&store, &session_name)?;
    let (key_path, pubkey) = cowsh_sdk::ide::ensure_ssh_keypair(&sdir)?;

    if foreground {
        let host_port = port.ok_or_else(|| invalid_input("--foreground requires --port"))?;
        let guest_cmd = cowsh_sdk::ide::build_sshd_guest_command(
            &pubkey,
            cowsh_sdk::DEFAULT_IDE_GUEST_PORT,
            &guest_dir,
        );
        return run_guest(
            Some(&snap_name),
            Some(guest_cmd),
            false,
            false,
            None,
            None,
            Some(VolumeMount {
                host_path: canon_host,
                guest_path: guest_dir,
                read_only,
            }),
            false,
            false,
            128,
            1,
            true,
            false,
            Vec::new(),
            vec![(host_port, cowsh_sdk::DEFAULT_IDE_GUEST_PORT)],
            None,
            false,
            process_start,
        );
    }

    if let Some(existing) = cowsh_sdk::ide::load_session(&store, &session_name)?
        && cowsh_sdk::ide::is_session_running(existing.pid)
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "IDE session `{session_name}` is already running (PID {}, host {}, port {}); stop it with `cowsh ide down {session_name}`",
                existing.pid, existing.host_alias, existing.host_port
            ),
        )
        .into());
    }

    let host_port = match port {
        Some(p) => p,
        None => cowsh_sdk::ide::pick_free_local_port()?,
    };
    let log_path = sdir.join("vm.log");
    let log_file = fs::File::create(&log_path)?;
    let log_err = log_file.try_clone()?;

    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.arg("ide")
        .arg("up")
        .arg(&canon_host)
        .args(["--name", &session_name, "-s", &snap_name])
        .args(["--port", &host_port.to_string(), "--guest-dir", &guest_dir])
        .arg("--foreground");
    if read_only {
        cmd.arg("--ro");
    }
    cmd.env("COWSH_NO_POOL", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    let child = cmd.spawn()?;
    let pid = child.id();
    let mut guard = ChildKillGuard { child: Some(child) };

    let host_alias = cowsh_sdk::ide::ssh_host_alias(&session_name);
    let session = cowsh_sdk::IdeSession {
        name: session_name.clone(),
        host_alias: host_alias.clone(),
        snapshot: snap_name,
        host_path: canon_host.clone(),
        guest_dir: guest_dir.clone(),
        read_only,
        host_port,
        guest_port: cowsh_sdk::DEFAULT_IDE_GUEST_PORT,
        pid,
        key_path,
        log_path: log_path.clone(),
    };
    if let Err(err) = cowsh_sdk::ide::save_session(&store, &session) {
        return Err(err.into());
    }

    // Wait up to 8s for sshd/dropbear to accept connections and present an SSH banner.
    let deadline = Instant::now() + Duration::from_secs(8);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], host_port));
    let mut ready = false;
    while Instant::now() < deadline {
        if let Some(child_ref) = guard.child.as_mut()
            && let Some(status) = child_ref.try_wait()?
        {
            guard.child.take();
            let _ = cowsh_sdk::ide::remove_session(&store, &session_name);
            let log_tail = fs::read_to_string(&log_path).unwrap_or_default();
            return Err(io::Error::other(format!(
                "IDE session `{session_name}` exited early ({status}). Log:\n{}",
                log_tail.trim()
            ))
            .into());
        }
        if probe_ssh_banner(addr) {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !ready {
        drop(guard);
        let _ = cowsh_sdk::ide::remove_session(&store, &session_name);
        let log_tail = fs::read_to_string(&log_path).unwrap_or_default();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "timed out waiting for SSH on 127.0.0.1:{host_port}. Log:\n{}",
                log_tail.trim()
            ),
        )
        .into());
    }
    // Session is healthy and ready; disarm the kill-on-drop guard.
    guard.child.take();

    let cfg_path = cowsh_sdk::ide::ssh_config_path(&store);
    println!("IDE session `{session_name}` is ready (PID {pid})");
    println!("  SSH host: {host_alias} (127.0.0.1:{host_port})");
    println!(
        "  Mount:    {} -> {} ({})",
        canon_host.display(),
        guest_dir,
        if read_only { "ro" } else { "rw" }
    );
    println!("  VS Code:  code --remote ssh-remote+{host_alias} {guest_dir}");
    println!("  Cursor:   cursor --remote ssh-remote+{host_alias} {guest_dir}");
    println!("  Zed:      zed ssh://{host_alias}{guest_dir}");
    println!("  SSH:      ssh -F {} {host_alias}", cfg_path.display());
    println!("  Setup:    cowsh ide ssh-config --install (one-time ~/.ssh/config Include)");

    if let Some(editor) = open {
        let status = match editor.as_str() {
            "vscode" | "code" => Command::new("code")
                .args([
                    "--remote",
                    &format!("ssh-remote+{host_alias}"),
                    "--",
                    &guest_dir,
                ])
                .status(),
            "cursor" => Command::new("cursor")
                .args([
                    "--remote",
                    &format!("ssh-remote+{host_alias}"),
                    "--",
                    &guest_dir,
                ])
                .status(),
            "zed" => Command::new("zed")
                .arg(format!("ssh://{host_alias}{guest_dir}"))
                .status(),
            _ => Ok(std::process::ExitStatus::default()),
        };
        if let Err(err) = status {
            eprintln!("cowsh ide: could not launch `{editor}`: {err}");
        }
    }
    Ok(0)
}

fn ide_list() -> io::Result<()> {
    let store = Store::open()?;
    let sessions = cowsh_sdk::ide::list_sessions(&store)?;
    if sessions.is_empty() {
        println!("No IDE sessions recorded.");
        println!("Start one with: cowsh ide up . -d debian");
        return Ok(());
    }
    println!(
        "{:<16} {:<9} {:<20} {:<7} {:<12} MOUNT",
        "NAME", "STATUS", "SSH HOST", "PORT", "SNAPSHOT"
    );
    for s in sessions {
        let status = if cowsh_sdk::ide::is_session_running(s.pid) {
            "running"
        } else {
            "stopped"
        };
        println!(
            "{:<16} {:<9} {:<20} {:<7} {:<12} {} -> {}",
            s.name,
            status,
            s.host_alias,
            s.host_port,
            s.snapshot,
            s.host_path.display(),
            s.guest_dir
        );
    }
    Ok(())
}

fn ide_down(name: Option<&str>, all: bool) -> io::Result<()> {
    let store = Store::open()?;
    if all {
        let sessions = cowsh_sdk::ide::list_sessions(&store)?;
        if sessions.is_empty() {
            println!("No IDE sessions to stop.");
            return Ok(());
        }
        for s in sessions {
            if is_ide_session_pid(s.pid, &s.name) {
                cowsh_sdk::ide::terminate_pid(s.pid);
            }
            let _ = cowsh_sdk::ide::remove_session(&store, &s.name);
            println!("Stopped IDE session `{}`", s.name);
        }
        return Ok(());
    }
    let target = name.ok_or_else(|| invalid_input("missing IDE session name"))?;
    let Some(s) = cowsh_sdk::ide::load_session(&store, target)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("IDE session `{target}` not found"),
        ));
    };
    if is_ide_session_pid(s.pid, &s.name) {
        cowsh_sdk::ide::terminate_pid(s.pid);
    }
    cowsh_sdk::ide::remove_session(&store, target)?;
    println!("Stopped IDE session `{target}`");
    Ok(())
}

fn ide_ssh_config(install: bool) -> io::Result<()> {
    let store = Store::open()?;
    let cfg_path = cowsh_sdk::ide::write_ssh_config(&store)?;
    if install {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "HOME is not set; cannot locate ~/.ssh/config",
            )
        })?;
        let user_cfg = PathBuf::from(home).join(".ssh/config");
        let changed = cowsh_sdk::ide::install_ssh_config_include(&user_cfg, &cfg_path)?;
        if changed {
            println!(
                "Added `Include \"{}\"` to {}",
                cfg_path.display(),
                user_cfg.display()
            );
        } else {
            println!(
                "{} already includes {}",
                user_cfg.display(),
                cfg_path.display()
            );
        }
    } else {
        let content = fs::read_to_string(&cfg_path)?;
        print!("{content}");
        println!("\n# To enable automatically in VS Code / Cursor / Zed / ssh:");
        println!("#   cowsh ide ssh-config --install");
    }
    Ok(())
}

fn extract_guest_icon_png(sdk: &Cowsh, snap_name: &str, icon: Option<&str>) -> Option<Vec<u8>> {
    let icon_name = icon?.trim();
    if icon_name.is_empty() {
        return None;
    }
    let cmd = cowsh_sdk::app::build_icon_extract_command(icon_name);
    let out = sdk
        .exec(snap_name, &cmd, &cowsh_sdk::ExecOptions::default())
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    cowsh_sdk::app::parse_icon_extract_output(&stdout)
}

fn ensure_disk_snapshot_compat(
    store: &Store,
    snap_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let snap_dir = store.snapshot(snap_name)?;
    let expected_gic = cowsh_hv::Gic::parameters()
        .ok()
        .map(|p| SnapshotGicCompat::from(&p));
    match inspect_snapshot_compat(&snap_dir, expected_gic.as_ref(), false) {
        SnapshotCompatStatus::Ready(_) | SnapshotCompatStatus::Missing => Ok(()),
        SnapshotCompatStatus::Incompatible { reason, .. } => {
            let base_ext4 = snap_dir.join("base.ext4");
            if !base_ext4.is_file() {
                return Ok(());
            }
            let (ram_mb, cpus) = fs::read(snap_dir.join("manifest.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .map(|raw| {
                    let ram_mb = raw
                        .get("ram_size")
                        .and_then(|v| v.as_u64())
                        .map(|bytes| (bytes / (1024 * 1024)).clamp(128, 16 * 1024))
                        .unwrap_or(4096);
                    let cpus = raw
                        .get("vcpu_count")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.clamp(1, 8))
                        .unwrap_or(4);
                    (ram_mb, cpus)
                })
                .unwrap_or((4096, 4));
            eprintln!(
                "Snapshot `{snap_name}` needs refresh for cowsh {} ({reason}); re-freezing with existing disk...",
                env!("CARGO_PKG_VERSION")
            );
            let status = Command::new(std::env::current_exe()?)
                .arg("freeze")
                .arg(snap_name)
                .arg("--disk")
                .arg(&base_ext4)
                .arg("--memory")
                .arg(ram_mb.to_string())
                .arg("--cpus")
                .arg(cpus.to_string())
                .arg("--force")
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "failed to refresh snapshot `{snap_name}` ({status}); rebuild manually with `cowsh freeze {snap_name} --disk {} --force`",
                    base_ext4.display()
                ))
                .into());
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn app_sync(
    snapshot: Option<String>,
    dir: Option<PathBuf>,
    only: Vec<String>,
    include_terminal: bool,
    prune: bool,
    persist: bool,
    mount_home: bool,
    guest_home: String,
) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snap_name = snapshot.unwrap_or_else(|| store.active_default_snapshot());
    if snap_name.chars().any(char::is_control) {
        return Err(invalid_input("app snapshot name cannot contain control characters").into());
    }
    store::validate_name(&snap_name)?;
    ensure_snapshot(&snap_name, &store)?;
    ensure_disk_snapshot_compat(&store, &snap_name)?;
    let apps_dir = match dir {
        Some(d) => d,
        None => cowsh_sdk::app::default_apps_bundle_dir()?,
    };
    let sdk = Cowsh::with_home(store.root());
    let out = sdk.exec(
        &snap_name,
        cowsh_sdk::app::build_desktop_scan_command(),
        &cowsh_sdk::ExecOptions::default(),
    )?;
    if out.exit_code != 0 {
        return Err(io::Error::other(format!(
            "failed scanning desktop entries in snapshot `{snap_name}` (exit {}): {}",
            out.exit_code,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
        .into());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let entries = cowsh_sdk::app::parse_desktop_scan_output(&stdout);
    let only_lower: Vec<String> = only.iter().map(|s| s.to_ascii_lowercase()).collect();
    let cowsh_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cowsh"));

    let mut synced = 0usize;
    let mut synced_slugs = std::collections::HashSet::new();
    for entry in entries {
        if entry.terminal && !include_terminal {
            continue;
        }
        if !only_lower.is_empty()
            && !only_lower
                .iter()
                .any(|f| entry.slug.eq_ignore_ascii_case(f) || entry.name.eq_ignore_ascii_case(f))
        {
            continue;
        }
        let icon_png = extract_guest_icon_png(&sdk, &snap_name, entry.icon.as_deref());
        let bundle_name = cowsh_sdk::app::sanitize_bundle_name(&entry.name);
        let bundle_path = apps_dir.join(format!("{bundle_name}.app"));
        let spec = cowsh_sdk::AppSpec {
            slug: entry.slug.clone(),
            name: entry.name,
            comment: entry.comment,
            snapshot: snap_name.clone(),
            exec: entry.exec,
            workdir: entry.workdir,
            terminal: entry.terminal,
            gui: !entry.terminal,
            net: true,
            persist,
            mount_home,
            guest_home: guest_home.clone(),
            bundle_path,
            desktop_id: Some(entry.desktop_id),
            categories: entry.categories,
        };
        let installed =
            cowsh_sdk::app::install_app_with_icon(&store, spec, &cowsh_bin, icon_png.as_deref())?;
        let state = if installed.persist {
            "persist"
        } else {
            "ephemeral"
        };
        println!(
            "  + {} ({}, {state}) -> {}",
            installed.name,
            installed.slug,
            installed.bundle_path.display()
        );
        synced_slugs.insert(installed.slug);
        synced += 1;
    }

    let mut pruned = 0usize;
    if prune {
        for app in cowsh_sdk::app::list_apps(&store)? {
            if app.snapshot == snap_name
                && app.desktop_id.is_some()
                && !synced_slugs.contains(&app.slug)
                && cowsh_sdk::app::remove_app(&store, &app.slug)?
            {
                println!("  - removed stale app `{}`", app.slug);
                pruned += 1;
            }
        }
    }

    if synced == 0 {
        println!("No matching .desktop applications found in snapshot `{snap_name}`.");
        println!(
            "Add a command manually with: cowsh app add <COMMAND> --name <NAME> -d {snap_name}"
        );
    } else if pruned > 0 {
        println!(
            "Synced {synced} app(s) from `{snap_name}` (pruned {pruned}) into {}",
            apps_dir.display()
        );
    } else {
        println!(
            "Synced {synced} app(s) from `{snap_name}` into {}",
            apps_dir.display()
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn app_add(
    command: String,
    name: Option<String>,
    slug: Option<String>,
    snapshot: Option<String>,
    dir: Option<PathBuf>,
    terminal: bool,
    gui: bool,
    net: bool,
    persist: bool,
    mount_home: bool,
    guest_home: String,
) -> io::Result<()> {
    let store = Store::open()?;
    let snap_name = snapshot.unwrap_or_else(|| store.active_default_snapshot());
    if snap_name.chars().any(char::is_control) {
        return Err(invalid_input(
            "app snapshot name cannot contain control characters",
        ));
    }
    store::validate_name(&snap_name)?;
    if let Some(ref n) = name
        && n.chars().any(char::is_control)
    {
        return Err(invalid_input(
            "app `--name` cannot contain control characters",
        ));
    }
    let slug = match slug {
        Some(s) => {
            cowsh_sdk::app::validate_app_slug(&s)?;
            s
        }
        None => {
            let first_tok = command.split_whitespace().next().unwrap_or("app");
            let base = Path::new(first_tok)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(first_tok);
            cowsh_sdk::app::sanitize_app_slug(base)
        }
    };
    let display_name = name.unwrap_or_else(|| slug.clone());
    let apps_dir = match dir {
        Some(d) => d,
        None => cowsh_sdk::app::default_apps_bundle_dir()?,
    };
    let bundle_name = cowsh_sdk::app::sanitize_bundle_name(&display_name);
    let bundle_path = apps_dir.join(format!("{bundle_name}.app"));
    let cowsh_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cowsh"));
    let spec = cowsh_sdk::AppSpec {
        slug: slug.clone(),
        name: display_name,
        comment: None,
        snapshot: snap_name,
        exec: command,
        workdir: None,
        terminal,
        gui,
        net,
        persist,
        mount_home,
        guest_home,
        bundle_path,
        desktop_id: None,
        categories: Vec::new(),
    };
    let installed = cowsh_sdk::app::install_app(&store, spec, &cowsh_bin)?;
    let mode = if installed.terminal {
        "terminal"
    } else if installed.gui {
        "gui"
    } else {
        "headless"
    };
    let state = if installed.persist {
        "persist"
    } else {
        "ephemeral"
    };
    println!(
        "Created app `{}` ({}, snapshot: {}, mode: {}, state: {})",
        installed.slug, installed.name, installed.snapshot, mode, state
    );
    println!("  bundle: {}", installed.bundle_path.display());
    Ok(())
}

fn app_list() -> io::Result<()> {
    let store = Store::open()?;
    let apps = cowsh_sdk::app::list_apps(&store)?;
    if apps.is_empty() {
        println!("No Linux apps registered.");
        println!("Install one with:       cowsh apt install firefox  (or apk / dnf / flatpak)");
        println!("Sync desktop apps with: cowsh app sync <snapshot>");
        println!("Or add one manually:    cowsh app add xclock --name XClock -d debian");
        return Ok(());
    }
    println!(
        "{:<18} {:<22} {:<12} {:<9} {:<10} BUNDLE",
        "SLUG", "NAME", "SNAPSHOT", "MODE", "STATE"
    );
    for app in apps {
        let mode = if app.terminal {
            "terminal"
        } else if app.gui {
            "gui"
        } else {
            "headless"
        };
        let state = if app.persist { "persist" } else { "ephemeral" };
        println!(
            "{:<18} {:<22} {:<12} {:<9} {:<10} {}",
            app.slug,
            app.name,
            app.snapshot,
            mode,
            state,
            app.bundle_path.display()
        );
    }
    Ok(())
}

fn app_launch(
    slug: &str,
    args: &[String],
    opts: cowsh_sdk::AppLaunchOptions,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let spec = cowsh_sdk::app::resolve_app(&store, slug)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{slug}` is not registered; see `cowsh app list`"),
        )
    })?;
    ensure_disk_snapshot_compat(&store, &spec.snapshot)?;
    let host_home = if spec.mount_home {
        std::env::var_os("HOME").map(PathBuf::from)
    } else {
        None
    };
    let plan = cowsh_sdk::app::build_app_launch_plan_with_options(
        &store,
        &spec,
        host_home.as_deref(),
        args,
        &opts,
    )?;
    let mount = plan.mount.map(|m| VolumeMount {
        host_path: m.host_path,
        guest_path: m.guest_path,
        read_only: m.read_only,
    });
    let code = run_guest(
        Some(&spec.snapshot),
        Some(plan.command),
        false,
        false,
        None,
        None,
        mount,
        false,
        false,
        128,
        1,
        spec.net,
        spec.gui,
        Vec::new(),
        Vec::new(),
        None,
        false,
        process_start,
    )?;
    if code != 0 && spec.gui {
        eprintln!("\ncowsh: `{}` exited with status {code}.", spec.slug);
        if let Ok(Some(log_tail)) = cowsh_sdk::app::read_app_log(&store, &spec.slug, 40) {
            for hint in cowsh_sdk::app::analyze_app_failure_hints(&log_tail, &spec.slug) {
                eprintln!("  hint: {hint}");
            }
        }
        eprintln!("  diagnose: cowsh app doctor {}", spec.slug);
        eprintln!("  repair:   cowsh app repair {}", spec.slug);
        eprintln!("  try X11:  cowsh app launch {} --x11", spec.slug);
        eprintln!("  logs:     cowsh app logs {}", spec.slug);
    }
    Ok(code)
}

fn app_doctor(slug: &str) -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let spec = cowsh_sdk::app::resolve_app(&store, slug)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{slug}` is not registered; see `cowsh app list`"),
        )
    })?;
    ensure_disk_snapshot_compat(&store, &spec.snapshot)?;
    println!("App: {} ({})", spec.name, spec.slug);
    println!("Snapshot: {}", spec.snapshot);
    println!("Bundle: {}", spec.bundle_path.display());
    println!(
        "Mode: {}, state: {}",
        if spec.terminal {
            "terminal"
        } else if spec.gui {
            "gui"
        } else {
            "headless"
        },
        if spec.persist {
            "persistent"
        } else {
            "ephemeral"
        }
    );
    if let Some(ref wd) = spec.workdir {
        println!("Workdir: {wd}");
    }
    let sdk = Cowsh::with_home(store.root());
    let out = sdk.exec(
        &spec.snapshot,
        &cowsh_sdk::app::build_app_doctor_command(&spec),
        &cowsh_sdk::ExecOptions::default(),
    )?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if let Some(log_tail) = cowsh_sdk::app::read_app_log(&store, &spec.slug, 30)? {
        let hints = cowsh_sdk::app::analyze_app_failure_hints(&log_tail, &spec.slug);
        if !hints.is_empty() {
            println!("=== Hints from launch.log ===");
            for hint in hints {
                println!("  - {hint}");
            }
        }
    }
    println!("\nNext steps:");
    println!(
        "  cowsh app repair {}            (install missing GUI runtime deps)",
        spec.slug
    );
    println!(
        "  cowsh app launch {} --x11 -v   (test Xwayland fallback with verbose output)",
        spec.slug
    );
    println!(
        "  cowsh app logs {}              (inspect recent launch.log)",
        spec.slug
    );
    Ok(())
}

fn app_logs(slug: &str, lines: usize, clear: bool) -> io::Result<()> {
    let store = Store::open()?;
    let spec = cowsh_sdk::app::resolve_app(&store, slug)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{slug}` is not registered; see `cowsh app list`"),
        )
    })?;
    if clear {
        let removed = cowsh_sdk::app::clear_app_log(&store, &spec.slug)?;
        if removed {
            println!("Cleared launch log for `{}`", spec.slug);
        } else {
            println!("No launch log existed for `{}`", spec.slug);
        }
        return Ok(());
    }
    match cowsh_sdk::app::read_app_log(&store, &spec.slug, lines)? {
        Some(content) if !content.trim().is_empty() => {
            let path = cowsh_sdk::app::app_log_path(&store, &spec.slug)?;
            println!("=== {} (last {lines} lines) ===", path.display());
            println!("{content}");
        }
        _ => {
            println!(
                "No launch log recorded for `{}` yet. Launch from Spotlight/Applications or run `cowsh app launch {} -v`.",
                spec.slug, spec.slug
            );
        }
    }
    Ok(())
}

fn app_repair(
    slug: Option<&str>,
    all: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let mut snapshots: Vec<String> = Vec::new();
    if all {
        for app in cowsh_sdk::app::list_apps(&store)? {
            if !snapshots.contains(&app.snapshot) {
                snapshots.push(app.snapshot);
            }
        }
        if snapshots.is_empty() {
            println!("No registered apps to repair.");
            return Ok(0);
        }
    } else if let Some(slug) = slug {
        let spec = cowsh_sdk::app::resolve_app(&store, slug)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("app `{slug}` is not registered; see `cowsh app list`"),
            )
        })?;
        snapshots.push(spec.snapshot);
    }

    let repair_cmd = cowsh_sdk::app::build_gui_runtime_repair_command().to_owned();
    for snap in &snapshots {
        ensure_disk_snapshot_compat(&store, snap)?;
        println!(
            "Repairing GUI runtime dependencies (Xwayland, D-Bus, Mesa software GL, fonts, machine-id) in snapshot `{snap}`..."
        );
        let code = run_guest(
            Some(snap),
            Some(repair_cmd.clone()),
            false,
            false,
            None,
            None,
            None,
            false,
            true,
            128,
            1,
            true,
            false,
            Vec::new(),
            Vec::new(),
            None,
            false,
            process_start,
        )?;
        if code != 0 {
            return Ok(code);
        }
    }

    // Refresh existing macOS .app launcher scripts so they pick up the latest crash alert & logging.
    let cowsh_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cowsh"));
    for app in cowsh_sdk::app::list_apps(&store)? {
        if snapshots.contains(&app.snapshot) {
            let _ = cowsh_sdk::app::install_app(&store, app, &cowsh_bin);
        }
    }
    println!("GUI runtime repair complete.");
    Ok(0)
}

fn app_reset(slug: &str) -> io::Result<()> {
    let store = Store::open()?;
    let spec = cowsh_sdk::app::resolve_app(&store, slug)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{slug}` is not registered; see `cowsh app list`"),
        )
    })?;
    let cleared = cowsh_sdk::app::reset_app_state(&store, &spec.slug)?;
    if cleared {
        println!(
            "Reset saved state for app `{}` (next launch starts fresh)",
            spec.slug
        );
    } else {
        println!("App `{}` had no saved state to clear.", spec.slug);
    }
    Ok(())
}

fn app_remove(slug: Option<&str>, all: bool) -> io::Result<()> {
    let store = Store::open()?;
    if all {
        let apps = cowsh_sdk::app::list_apps(&store)?;
        if apps.is_empty() {
            println!("No Linux apps to remove.");
            return Ok(());
        }
        for app in apps {
            let _ = cowsh_sdk::app::remove_app(&store, &app.slug)?;
            println!("Removed app `{}`", app.slug);
        }
        return Ok(());
    }
    let target = slug.ok_or_else(|| invalid_input("missing app slug"))?;
    let Some(spec) = cowsh_sdk::app::resolve_app(&store, target)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{target}` is not registered"),
        ));
    };
    if cowsh_sdk::app::remove_app(&store, &spec.slug)? {
        println!("Removed app `{}`", spec.slug);
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("app `{target}` is not registered"),
        ))
    }
}

fn build_pkg_install_command(manager: PkgManager, packages: &[String]) -> String {
    let quoted: Vec<String> = packages.iter().map(|p| shell_single_quote(p)).collect();
    let pkg_list = quoted.join(" ");
    let machine_id_init = "(if [ ! -s /etc/machine-id ] && [ -r /proc/sys/kernel/random/uuid ]; then tr -d '-' < /proc/sys/kernel/random/uuid > /etc/machine-id 2>/dev/null || true; mkdir -p /var/lib/dbus 2>/dev/null || true; ln -sf /etc/machine-id /var/lib/dbus/machine-id 2>/dev/null || true; fi)";
    match manager {
        PkgManager::Apt => format!(
            "export DEBIAN_FRONTEND=noninteractive && apt-get update && apt-get install -y -- {pkg_list} \
            && {machine_id_init} \
            && (apt-get install -y --no-install-recommends xwayland dbus-x11 ca-certificates fonts-noto-core fonts-noto-color-emoji hicolor-icon-theme xdg-utils libgl1-mesa-dri libegl1 libegl-mesa0 libgles2 librsvg2-bin >/dev/null 2>&1 || true) \
            && (if dpkg-query -W -f='${{Status}}\\n' 'libqt5gui5*' 2>/dev/null | grep -q 'install ok installed'; then apt-get install -y --no-install-recommends qtwayland5 >/dev/null 2>&1 || true; fi) \
            && (if dpkg-query -W -f='${{Status}}\\n' 'libqt6gui6*' 2>/dev/null | grep -q 'install ok installed'; then apt-get install -y --no-install-recommends qt6-wayland >/dev/null 2>&1 || true; fi)"
        ),
        PkgManager::Apk => format!(
            "apk update && apk add --no-cache -- {pkg_list} \
            && {machine_id_init} \
            && (apk add --no-cache xwayland dbus dbus-x11 ca-certificates bash font-noto font-noto-indic font-noto-arabic font-noto-emoji hicolor-icon-theme xdg-utils mesa-dri-gallium mesa-egl mesa-gles rsvg-convert >/dev/null 2>&1 || true) \
            && (if apk info -e qt5-qtbase-x11 >/dev/null 2>&1 || apk info -e qt5-qtbase >/dev/null 2>&1; then apk add --no-cache qt5-qtwayland >/dev/null 2>&1 || true; fi) \
            && (if apk info -e qt6-qtbase-gui >/dev/null 2>&1 || apk info -e qt6-qtbase >/dev/null 2>&1; then apk add --no-cache qt6-qtwayland >/dev/null 2>&1 || true; fi)"
        ),
        PkgManager::Dnf => format!(
            "dnf install -y -- {pkg_list} \
            && {machine_id_init} \
            && (dnf install -y xorg-x11-server-Xwayland dbus-x11 ca-certificates google-noto-sans-fonts google-noto-emoji-color-fonts hicolor-icon-theme xdg-utils mesa-dri-drivers mesa-libEGL mesa-libGLES librsvg2-tools >/dev/null 2>&1 || true) \
            && (if rpm -q qt5-qtbase-gui >/dev/null 2>&1; then dnf install -y qt5-qtwayland >/dev/null 2>&1 || true; fi) \
            && (if rpm -q qt6-qtbase-gui >/dev/null 2>&1; then dnf install -y qt6-qtwayland >/dev/null 2>&1 || true; fi)"
        ),
        PkgManager::Flatpak => format!(
            "if ! command -v flatpak >/dev/null 2>&1; then \
              if command -v apt-get >/dev/null 2>&1; then export DEBIAN_FRONTEND=noninteractive && apt-get update && apt-get install -y flatpak ca-certificates; \
              elif command -v dnf >/dev/null 2>&1; then dnf install -y flatpak ca-certificates; \
              elif command -v apk >/dev/null 2>&1; then apk update && apk add --no-cache flatpak ca-certificates; \
              fi; \
            fi && flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo && flatpak install -y --noninteractive flathub -- {pkg_list}"
        ),
    }
}

fn build_pkg_remove_command(manager: PkgManager, packages: &[String]) -> String {
    let quoted: Vec<String> = packages.iter().map(|p| shell_single_quote(p)).collect();
    let pkg_list = quoted.join(" ");
    match manager {
        PkgManager::Apt => {
            format!("export DEBIAN_FRONTEND=noninteractive && apt-get remove -y -- {pkg_list}")
        }
        PkgManager::Apk => format!("apk del -- {pkg_list}"),
        PkgManager::Dnf => format!("dnf remove -y -- {pkg_list}"),
        PkgManager::Flatpak => format!("flatpak uninstall -y --noninteractive -- {pkg_list}"),
    }
}

fn build_pkg_search_command(manager: PkgManager, query: &[String]) -> String {
    let quoted: Vec<String> = query.iter().map(|q| shell_single_quote(q)).collect();
    let q = quoted.join(" ");
    match manager {
        PkgManager::Apt => format!("apt-cache search -- {q}"),
        PkgManager::Apk => format!("apk search -- {q}"),
        PkgManager::Dnf => format!("dnf search -- {q}"),
        PkgManager::Flatpak => format!("flatpak search -- {q}"),
    }
}

fn desktop_entry_matches_package(entry: &cowsh_sdk::DesktopEntry, packages: &[String]) -> bool {
    packages.iter().any(|pkg| {
        let pkg_lower = pkg.to_ascii_lowercase();
        let short = pkg_lower.rsplit('.').next().unwrap_or(&pkg_lower);
        entry.slug.eq_ignore_ascii_case(&pkg_lower)
            || entry.slug.eq_ignore_ascii_case(short)
            || entry.name.eq_ignore_ascii_case(&pkg_lower)
            || entry.name.eq_ignore_ascii_case(short)
            || entry.desktop_id.to_ascii_lowercase().contains(&pkg_lower)
            || entry.desktop_id.to_ascii_lowercase().contains(short)
    })
}

#[allow(clippy::too_many_arguments)]
fn pkg_install(
    manager: PkgManager,
    packages: Vec<String>,
    snapshot: Option<String>,
    dir: Option<PathBuf>,
    persist: bool,
    mount_home: bool,
    guest_home: String,
    include_terminal: bool,
    no_bundle: bool,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    store.ensure()?;
    let snap_name = snapshot.unwrap_or_else(|| manager.default_distro().to_owned());
    let snap_dir = store.snapshot(&snap_name)?;
    if !snap_dir.join("manifest.json").is_file() {
        let distro = if oci::lookup_distro_preset(&snap_name).is_some() {
            snap_name.as_str()
        } else {
            manager.default_distro()
        };
        let disk_mb = if distro == "alpine" { 8192 } else { 16384 };
        println!(
            "Snapshot `{snap_name}` does not exist yet; auto-creating GUI-ready `{distro}` snapshot (4096 MiB RAM, 4 vCPUs, {disk_mb} MiB sparse ext4)..."
        );
        distro_create(
            distro,
            Some(&snap_name),
            Some(4096),
            Some(disk_mb),
            4,
            false,
        )?;
    } else {
        ensure_disk_snapshot_compat(&store, &snap_name)?;
    }

    let sdk = Cowsh::with_home(store.root());
    let before_slugs: std::collections::HashSet<String> = if no_bundle {
        std::collections::HashSet::new()
    } else {
        let out = sdk.exec(
            &snap_name,
            cowsh_sdk::app::build_desktop_scan_command(),
            &cowsh_sdk::ExecOptions::default(),
        )?;
        if out.exit_code != 0 {
            return Err(io::Error::other(format!(
                "failed scanning desktop entries in snapshot `{snap_name}` (exit {}): {}",
                out.exit_code,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
        cowsh_sdk::app::parse_desktop_scan_output(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .map(|e| e.slug)
            .collect()
    };

    let install_cmd = build_pkg_install_command(manager, &packages);
    println!(
        "Installing {} via {} in snapshot `{snap_name}`...",
        packages.join(", "),
        manager.as_str()
    );
    let code = run_guest(
        Some(&snap_name),
        Some(install_cmd),
        false,
        false,
        None,
        None,
        None,
        false,
        true,
        128,
        1,
        true,
        false,
        Vec::new(),
        Vec::new(),
        None,
        false,
        process_start,
    )?;
    if code != 0 {
        return Ok(code);
    }

    if no_bundle {
        println!(
            "Installed {} in snapshot `{snap_name}` (skipped macOS app bundling).",
            packages.join(", ")
        );
        return Ok(0);
    }

    let apps_dir = match dir {
        Some(d) => d,
        None => cowsh_sdk::app::default_apps_bundle_dir()?,
    };
    let out = sdk.exec(
        &snap_name,
        cowsh_sdk::app::build_desktop_scan_command(),
        &cowsh_sdk::ExecOptions::default(),
    )?;
    if out.exit_code != 0 {
        return Err(io::Error::other(format!(
            "failed scanning desktop entries after install in snapshot `{snap_name}` (exit {}): {}",
            out.exit_code,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
        .into());
    }
    let all_entries =
        cowsh_sdk::app::parse_desktop_scan_output(&String::from_utf8_lossy(&out.stdout));

    let mut target_entries: Vec<cowsh_sdk::DesktopEntry> = all_entries
        .iter()
        .filter(|e| !before_slugs.contains(&e.slug))
        .filter(|e| !e.terminal || include_terminal)
        .cloned()
        .collect();
    if target_entries.is_empty() {
        target_entries = all_entries
            .into_iter()
            .filter(|e| desktop_entry_matches_package(e, &packages))
            .filter(|e| !e.terminal || include_terminal)
            .collect();
    }

    if target_entries.is_empty() {
        println!(
            "Installed {} in snapshot `{snap_name}` (no GUI .desktop entry found).",
            packages.join(", ")
        );
        if let Some(first) = packages.first() {
            println!("  run:  cowsh -d {snap_name} -c \"{first}\"");
            println!("  shim: cowsh shim add {first} -d {snap_name}");
        }
        return Ok(0);
    }

    let cowsh_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("cowsh"));
    let state_label = if persist {
        "persistent (saves state across launches)"
    } else {
        "ephemeral (fresh clean session every launch)"
    };
    let mut installed_apps = Vec::new();
    for entry in target_entries {
        let icon_png = extract_guest_icon_png(&sdk, &snap_name, entry.icon.as_deref());
        let bundle_name = cowsh_sdk::app::sanitize_bundle_name(&entry.name);
        let bundle_path = apps_dir.join(format!("{bundle_name}.app"));
        let spec = cowsh_sdk::AppSpec {
            slug: entry.slug.clone(),
            name: entry.name,
            comment: entry.comment,
            snapshot: snap_name.clone(),
            exec: entry.exec,
            workdir: entry.workdir,
            terminal: entry.terminal,
            gui: !entry.terminal,
            net: true,
            persist,
            mount_home,
            guest_home: guest_home.clone(),
            bundle_path,
            desktop_id: Some(entry.desktop_id),
            categories: entry.categories,
        };
        let installed =
            cowsh_sdk::app::install_app_with_icon(&store, spec, &cowsh_bin, icon_png.as_deref())?;
        installed_apps.push(installed);
    }

    println!(
        "\nReady! Installed {} macOS app launcher(s) ({state_label}):",
        installed_apps.len()
    );
    for app in &installed_apps {
        println!("  + {} -> {}", app.name, app.bundle_path.display());
    }
    if let Some(first) = installed_apps.first() {
        println!("\nLaunch from Spotlight/Applications, or:");
        println!("  open \"{}\"", first.bundle_path.display());
        println!("  cowsh app launch {}", first.slug);
        if persist {
            println!(
                "  cowsh app reset {}   (wipe saved state anytime)",
                first.slug
            );
        }
        println!("\nIf an app fails to open:");
        println!(
            "  cowsh app doctor {}          (check missing libs & GUI runtime)",
            first.slug
        );
        println!(
            "  cowsh app repair {}          (install Xwayland, D-Bus, Mesa GL)",
            first.slug
        );
        println!(
            "  cowsh app launch {} --x11    (force Xwayland fallback)",
            first.slug
        );
    }
    Ok(0)
}

fn pkg_remove(
    manager: PkgManager,
    packages: Vec<String>,
    snapshot: Option<String>,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snap_name = snapshot.unwrap_or_else(|| manager.default_distro().to_owned());
    ensure_snapshot(&snap_name, &store)?;
    ensure_disk_snapshot_compat(&store, &snap_name)?;

    let sdk = Cowsh::with_home(store.root());
    let before_slugs: std::collections::HashSet<String> = {
        let out = sdk.exec(
            &snap_name,
            cowsh_sdk::app::build_desktop_scan_command(),
            &cowsh_sdk::ExecOptions::default(),
        )?;
        if out.exit_code != 0 {
            return Err(io::Error::other(format!(
                "failed scanning desktop entries in snapshot `{snap_name}` (exit {}): {}",
                out.exit_code,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
        cowsh_sdk::app::parse_desktop_scan_output(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .map(|e| e.slug)
            .collect()
    };

    let remove_cmd = build_pkg_remove_command(manager, &packages);
    println!(
        "Removing {} via {} from snapshot `{snap_name}`...",
        packages.join(", "),
        manager.as_str()
    );
    let code = run_guest(
        Some(&snap_name),
        Some(remove_cmd),
        false,
        false,
        None,
        None,
        None,
        false,
        true,
        128,
        1,
        true,
        false,
        Vec::new(),
        Vec::new(),
        None,
        false,
        process_start,
    )?;
    if code != 0 {
        return Ok(code);
    }

    let after_slugs: std::collections::HashSet<String> = {
        let out = sdk.exec(
            &snap_name,
            cowsh_sdk::app::build_desktop_scan_command(),
            &cowsh_sdk::ExecOptions::default(),
        )?;
        if out.exit_code != 0 {
            return Err(io::Error::other(format!(
                "failed scanning desktop entries after remove in snapshot `{snap_name}` (exit {}): {}",
                out.exit_code,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
        cowsh_sdk::app::parse_desktop_scan_output(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .map(|e| e.slug)
            .collect()
    };

    for app in cowsh_sdk::app::list_apps(&store)? {
        if app.snapshot == snap_name
            && app.desktop_id.is_some()
            && before_slugs.contains(&app.slug)
            && !after_slugs.contains(&app.slug)
            && cowsh_sdk::app::remove_app(&store, &app.slug)?
        {
            println!(
                "  - removed app launcher `{}` ({})",
                app.slug,
                app.bundle_path.display()
            );
        }
    }
    Ok(0)
}

fn pkg_search(
    manager: PkgManager,
    query: Vec<String>,
    snapshot: Option<String>,
    process_start: Instant,
) -> Result<u8, Box<dyn std::error::Error>> {
    let store = Store::open()?;
    let snap_name = snapshot.unwrap_or_else(|| manager.default_distro().to_owned());
    ensure_snapshot(&snap_name, &store)?;
    ensure_disk_snapshot_compat(&store, &snap_name)?;
    let cmd = build_pkg_search_command(manager, &query);
    run_guest(
        Some(&snap_name),
        Some(cmd),
        false,
        false,
        None,
        None,
        None,
        false,
        false,
        128,
        1,
        true,
        false,
        Vec::new(),
        Vec::new(),
        None,
        false,
        process_start,
    )
}

fn invalid_input(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}
