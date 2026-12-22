use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeMount {
    pub host_path: PathBuf,
    pub guest_path: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgManager {
    Apt,
    Apk,
    Dnf,
    Flatpak,
}

impl PkgManager {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Apk => "apk",
            Self::Dnf => "dnf",
            Self::Flatpak => "flatpak",
        }
    }

    pub fn default_distro(self) -> &'static str {
        match self {
            Self::Apt | Self::Flatpak => "ubuntu",
            Self::Apk => "alpine",
            Self::Dnf => "fedora",
        }
    }
}

#[derive(Debug)]
pub enum Action {
    Run {
        snapshot: Option<String>,
        command: Option<String>,
        cold: bool,
        auto_create: bool,
        disk: Option<PathBuf>,
        volume: Option<VolumeMount>,
        mount: Option<VolumeMount>,
        keep_disk: bool,
        persist: bool,
        memory_mb: usize,
        cpus: Option<u32>,
        net: bool,
        gui: bool,
        net_allow: Vec<String>,
        publish: Vec<(u16, u16)>,
        timeout_secs: Option<f64>,
        trace_startup: bool,
    },
    DistroList,
    DistroCreate {
        distro: String,
        name: Option<String>,
        memory_mb: Option<usize>,
        disk_size_mb: Option<u64>,
        cpus: u32,
        force: bool,
    },
    DistroRemove {
        name: String,
    },
    SnapshotDefault {
        name: Option<String>,
        reset: bool,
    },
    Freeze {
        name: String,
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
    },
    CacheInfo,
    CachePrune,
    ShimAdd {
        command: String,
        alias: Option<String>,
        snapshot: Option<String>,
        guest_dir: String,
        net: bool,
        read_only: bool,
    },
    ShimList,
    ShimRemove {
        alias: String,
    },
    ShimPath,
    ShimExec {
        alias: String,
        args: Vec<String>,
    },
    IdeUp {
        host_path: PathBuf,
        name: Option<String>,
        snapshot: Option<String>,
        port: Option<u16>,
        guest_dir: String,
        read_only: bool,
        foreground: bool,
        open: Option<String>,
    },
    IdeList,
    IdeDown {
        name: Option<String>,
        all: bool,
    },
    IdeSshConfig {
        install: bool,
    },
    AppSync {
        snapshot: Option<String>,
        dir: Option<PathBuf>,
        only: Vec<String>,
        include_terminal: bool,
        prune: bool,
        persist: bool,
        mount_home: bool,
        guest_home: String,
    },
    AppAdd {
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
    },
    AppList,
    AppLaunch {
        slug: String,
        args: Vec<String>,
        backend: cowsh_sdk::AppBackend,
        no_sandbox: bool,
        software_gl: bool,
        verbose: bool,
    },
    AppDoctor {
        slug: String,
    },
    AppLogs {
        slug: String,
        lines: usize,
        clear: bool,
    },
    AppRepair {
        slug: Option<String>,
        all: bool,
    },
    AppReset {
        slug: String,
    },
    AppRemove {
        slug: Option<String>,
        all: bool,
    },
    PkgInstall {
        manager: PkgManager,
        packages: Vec<String>,
        snapshot: Option<String>,
        dir: Option<PathBuf>,
        persist: bool,
        mount_home: bool,
        guest_home: String,
        include_terminal: bool,
        no_bundle: bool,
    },
    PkgRemove {
        manager: PkgManager,
        packages: Vec<String>,
        snapshot: Option<String>,
    },
    PkgSearch {
        manager: PkgManager,
        query: Vec<String>,
        snapshot: Option<String>,
    },
    DiskCreate {
        path: PathBuf,
        size_mb: u64,
    },
    DiskImport {
        src_dir: PathBuf,
        dest_path: PathBuf,
        size_mb: Option<u64>,
    },
    DiskResize {
        path: PathBuf,
        size_mb: u64,
    },
    DiskDiscard {
        path: PathBuf,
    },
    Mcp,
    SkillHelp,
    SkillInstall {
        agents: Vec<String>,
        global: bool,
        project_dir: Option<PathBuf>,
        dry_run: bool,
        force: bool,
        json: bool,
    },
    SkillUpdate {
        agents: Vec<String>,
        global: bool,
        all_scopes: bool,
        project_dir: Option<PathBuf>,
        dry_run: bool,
        force: bool,
        json: bool,
    },
    SkillList {
        global: bool,
        all_scopes: bool,
        project_dir: Option<PathBuf>,
        json: bool,
    },
    SkillRemove {
        agents: Vec<String>,
        global: bool,
        project_dir: Option<PathBuf>,
        dry_run: bool,
        force: bool,
        json: bool,
    },
    SkillPrint {
        reference: bool,
        all: bool,
    },
    Diff {
        base: String,
        clone: PathBuf,
        patch: bool,
        stat: bool,
        json: bool,
        commit: bool,
        discard: bool,
        keep_clone: bool,
    },
    SnapshotList,
    SnapshotRemove {
        name: String,
    },
    SnapshotInspect {
        name: String,
    },
    SnapshotVerify {
        name: String,
    },
    SnapshotCommit {
        name: String,
        clone: PathBuf,
        keep_clone: bool,
    },
    Doctor,
    PoolStart {
        snapshot: Option<String>,
        size: usize,
        foreground: bool,
    },
    PoolStatus {
        snapshot: Option<String>,
        json: bool,
    },
    PoolStop {
        snapshot: Option<String>,
    },
    PoolExec {
        snapshot: Option<String>,
        command: Option<String>,
        batch: bool,
        no_fallback: bool,
        timeout_secs: Option<f64>,
        trace_startup: bool,
    },
    PoolWorker {
        snapshot: String,
    },
    PoolCoordinator {
        snapshot: String,
        size: usize,
        ready_fd: Option<i32>,
    },
    Bench {
        iterations: usize,
        pool: bool,
        pool_matrix: bool,
        raw_csv: Option<PathBuf>,
    },
    Update {
        version: String,
        force: bool,
        refresh: bool,
    },
    Matrix {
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
        json: bool,
    },
    Build {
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
    },
    Uninstall {
        yes: bool,
        keep_data: bool,
        data_only: bool,
    },
    Help,
    Version,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let first = args.next();
    match first.as_deref() {
        None => Ok(Action::Run {
            snapshot: None,
            command: None,
            cold: false,
            auto_create: false,
            disk: None,
            volume: None,
            mount: None,
            keep_disk: false,
            persist: false,
            memory_mb: 128,
            cpus: None,
            net: false,
            gui: false,
            net_allow: Vec::new(),
            publish: Vec::new(),
            timeout_secs: None,
            trace_startup: false,
        }),
        Some("--help" | "-h" | "help") => Ok(Action::Help),
        Some("--version" | "-V") => Ok(Action::Version),
        Some("doctor") => no_extra(args, Action::Doctor),
        Some("mcp") => no_extra(args, Action::Mcp),
        Some("skill" | "skills") => parse_skill(args),
        Some("cache") => parse_cache(args),
        Some("shim") => parse_shim(args),
        Some("ide") => parse_ide(args),
        Some("app") => parse_app(args),
        Some("apt") => parse_pkg(PkgManager::Apt, args),
        Some("apk") => parse_pkg(PkgManager::Apk, args),
        Some("dnf") => parse_pkg(PkgManager::Dnf, args),
        Some("flatpak") => parse_pkg(PkgManager::Flatpak, args),
        Some("snap") => Err(
            "`snap` requires systemd as PID 1, squashfs, loop devices, and AppArmor, which microVMs do not run. Use `cowsh apt install <pkg>`, `cowsh flatpak install <app>`, or `cowsh apk install <pkg>` instead."
                .into(),
        ),
        Some("distro") => parse_distro(args),
        Some("matrix") => parse_matrix(args),
        Some("build") => parse_build(args),
        Some("update" | "--update") => parse_update(args),
        Some("uninstall" | "--uninstall") => parse_uninstall(args),
        Some("freeze") => parse_freeze(args),
        Some("disk") => parse_disk(args),
        Some("diff") => parse_diff(args),
        Some("snapshot") => parse_snapshot(args),
        Some("pool") => parse_pool(args),
        Some("bench") => parse_bench(args),
        Some("__pool-worker") => parse_pool_worker(args),
        Some("__pool-coordinator") => parse_pool_coordinator(args),
        _ => parse_run(first.into_iter().chain(args)),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = None;
    let mut command = None;
    let mut cold = false;
    let mut auto_create = false;
    let mut disk = None;
    let mut volume = None;
    let mut mount = None;
    let mut keep_disk = false;
    let mut persist = false;
    let mut memory_mb = 128usize;
    let mut memory_seen = false;
    let mut cpus = None;
    let mut net = false;
    let mut gui = false;
    let mut net_allow = Vec::new();
    let mut publish = Vec::new();
    let mut timeout_secs = None;
    let mut trace_startup = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-V" | "--version" => return Ok(Action::Version),
            "-s" | "--snapshot" | "-d" | "--distro" => {
                snapshot = Some(args.next().ok_or("missing value for --snapshot/--distro")?);
            }
            "-c" => command = Some(args.next().ok_or("missing command after -c")?),
            "--disk" => {
                disk = Some(PathBuf::from(args.next().ok_or("missing path for --disk")?));
            }
            "-v" | "--volume" => {
                let spec = args.next().ok_or("missing HOST:GUEST[:ro] for --volume")?;
                if volume.is_some() {
                    return Err("only one `-v`/`--volume` mount is currently supported".into());
                }
                volume = Some(parse_mount_spec(&spec, "--volume")?);
            }
            "--mount" => {
                let spec = args.next().ok_or("missing HOST:GUEST[:ro] for --mount")?;
                if mount.is_some() {
                    return Err("only one `--mount` directory is currently supported".into());
                }
                mount = Some(parse_mount_spec(&spec, "--mount")?);
            }
            "--keep-disk" => keep_disk = true,
            "--persist" => persist = true,
            "-m" | "--memory" => {
                memory_mb = parse_memory_mb(args.next().ok_or("missing value for --memory")?)?;
                memory_seen = true;
            }
            "--cpus" => {
                cpus = Some(parse_cpus(args.next().ok_or("missing value for --cpus")?)?);
            }
            "--net" => net = true,
            "--gui" => {
                gui = true;
                net = true;
            }
            "--net-allow" => {
                let raw = args.next().ok_or("missing rule for --net-allow")?;
                parse_net_allow_list(&raw, &mut net_allow)?;
                if !net_allow.is_empty() {
                    net = true;
                }
            }
            "-p" | "--publish" => {
                let spec = args.next().ok_or("missing HOST:GUEST for --publish")?;
                publish.push(parse_port_forward(&spec)?);
                net = true;
            }
            "-T" | "--timeout" => {
                timeout_secs = Some(parse_timeout_secs(
                    args.next().ok_or("missing value for --timeout")?,
                )?);
            }
            "--trace-startup" => trace_startup = true,
            "--" => {
                if args.next().is_some() {
                    return Err("use `-c` to pass a command string".into());
                }
            }
            "--cold" => cold = true,
            "--auto-create" => auto_create = true,
            "--update" => {
                return Err(
                    "pass `cowsh update` or `cowsh --update` as the primary command".into(),
                );
            }
            "--uninstall" => {
                return Err(
                    "pass `cowsh uninstall` or `cowsh --uninstall` as the primary command".into(),
                );
            }
            other => return Err(format!("unknown option `{other}`; try `cowsh --help`")),
        }
    }
    if volume.is_some() && disk.is_some() {
        return Err("`--volume` and `--disk` cannot be used together".into());
    }
    if volume.is_some() && mount.is_some() {
        return Err("`--volume` and `--mount` cannot be used together".into());
    }
    if snapshot.is_some() && (cold || volume.is_some()) {
        return Err(
            "`--snapshot`/`--distro` cannot be combined with `--cold` or `--volume`".into(),
        );
    }
    if volume.is_some() && (keep_disk || persist) {
        return Err("`--volume` syncs changes back to the host directory and cannot be combined with `--keep-disk` or `--persist`".into());
    }
    if persist && keep_disk {
        return Err("`--persist` and `--keep-disk` cannot be used together".into());
    }
    if persist && cold {
        return Err("`--persist` applies to thawed disk-backed snapshots, not `--cold`".into());
    }
    if auto_create && cold {
        return Err("`--auto-create` applies to distro snapshots, not `--cold`".into());
    }
    if disk.is_some() && !cold {
        return Err(
            "`--disk` requires `--cold`, or bake the disk into a snapshot via `cowsh freeze <name> --disk PATH`"
                .into(),
        );
    }
    if memory_seen && !cold && volume.is_none() {
        return Err(
            "`--memory` requires `--cold` (or `-v`), or freeze a snapshot with `cowsh freeze <name> --memory MB`"
                .into(),
        );
    }
    if cpus.is_some() && !cold && volume.is_none() {
        return Err(
            "`--cpus` requires `--cold` (or `-v`), or freeze a multi-vCPU snapshot via `cowsh freeze <name> --cpus N`"
                .into(),
        );
    }
    if cold && keep_disk {
        return Err("`--keep-disk` applies to thawed Copy-on-Write snapshots, not `--cold`".into());
    }
    Ok(Action::Run {
        snapshot,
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
    })
}

fn parse_net_allow_list(raw: &str, out: &mut Vec<String>) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("`--net-allow` value cannot be empty".into());
    }
    let mut added = 0usize;
    for part in raw.split(',') {
        let t = part.trim();
        if t.is_empty() {
            return Err(format!(
                "empty entry in `--net-allow {raw}`; remove empty comma-separated items"
            ));
        }
        out.push(t.to_owned());
        added += 1;
    }
    if added == 0 {
        return Err("`--net-allow` requires at least one rule".into());
    }
    Ok(())
}

fn is_valid_posix_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_mount_spec(raw: &str, flag: &str) -> Result<VolumeMount, String> {
    let parts: Vec<&str> = raw.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return Err(format!(
            "invalid mount spec `{raw}` for `{flag}`; expected HOST_DIR:GUEST_PATH[:ro|rw]"
        ));
    }
    let host = parts[0];
    let guest = parts[1];
    if host.is_empty() || host.contains('\0') {
        return Err(format!("invalid host path in `{flag} {raw}`"));
    }
    if !guest.starts_with('/') || guest.contains('\0') {
        return Err(format!(
            "guest mount path `{guest}` in `{flag} {raw}` must be an absolute Linux path"
        ));
    }
    let read_only = match parts.get(2).map(|m| m.trim()) {
        None | Some("rw") => false,
        Some("ro") => true,
        Some(mode) => {
            return Err(format!(
                "invalid mount mode `{mode}` in `{flag} {raw}`; expected `ro` or `rw`"
            ));
        }
    };
    Ok(VolumeMount {
        host_path: PathBuf::from(host),
        guest_path: guest.to_owned(),
        read_only,
    })
}

fn parse_port_forward(raw: &str) -> Result<(u16, u16), String> {
    let parse_port = |s: &str| -> Result<u16, String> {
        let p: u16 = s
            .parse()
            .map_err(|_| format!("invalid port number `{s}` in `--publish {raw}`"))?;
        if p == 0 {
            return Err(format!("port 0 is not allowed in `--publish {raw}`"));
        }
        Ok(p)
    };
    if let Some((host, guest)) = raw.split_once(':') {
        Ok((parse_port(host)?, parse_port(guest)?))
    } else {
        let p = parse_port(raw)?;
        Ok((p, p))
    }
}

fn parse_cpus(raw: String) -> Result<u32, String> {
    let n: u32 = raw
        .parse()
        .map_err(|_| "--cpus must be a positive integer (1..=8)")?;
    if n == 0 || n > 8 {
        return Err("--cpus must be between 1 and 8".into());
    }
    Ok(n)
}

fn parse_freeze(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut name = "default".to_owned();
    let mut kernel = None;
    let mut initrd = None;
    let mut disk = None;
    let mut disk_size_mb = None;
    let mut image = None;
    let mut memory_mb = 128usize;
    let mut memory_seen = false;
    let mut cpus: Option<u32> = None;
    let mut force = false;
    let mut from_running = false;
    let mut from_snapshot = None;
    let mut command = None;
    let mut net = false;
    let mut net_allow = Vec::new();
    let mut publish = Vec::new();
    let mut timeout_secs = None;
    let mut name_seen = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-f" | "--force" => force = true,
            "--from-running" => from_running = true,
            "--from-snapshot" | "-s" | "--snapshot" => {
                from_snapshot = Some(
                    args.next()
                        .ok_or("missing snapshot name for --from-snapshot")?,
                );
            }
            "-c" => command = Some(args.next().ok_or("missing command after -c")?),
            "--net" => net = true,
            "--net-allow" => {
                let raw = args.next().ok_or("missing rule for --net-allow")?;
                parse_net_allow_list(&raw, &mut net_allow)?;
                if !net_allow.is_empty() {
                    net = true;
                }
            }
            "-p" | "--publish" => {
                let spec = args.next().ok_or("missing HOST:GUEST for --publish")?;
                publish.push(parse_port_forward(&spec)?);
                net = true;
            }
            "-T" | "--timeout" => {
                timeout_secs = Some(parse_timeout_secs(
                    args.next().ok_or("missing value for --timeout")?,
                )?);
            }
            "-k" | "--kernel" => {
                kernel = Some(PathBuf::from(
                    args.next().ok_or("missing path for --kernel")?,
                ))
            }
            "--initrd" => {
                initrd = Some(PathBuf::from(
                    args.next().ok_or("missing path for --initrd")?,
                ))
            }
            "--disk" => disk = Some(PathBuf::from(args.next().ok_or("missing path for --disk")?)),
            "--disk-size" => {
                disk_size_mb = Some(parse_disk_size_mb(
                    args.next().ok_or("missing value for --disk-size")?,
                )?);
            }
            "--image" => {
                image = Some(
                    args.next()
                        .ok_or("missing OCI image reference for --image")?,
                );
            }
            "-m" | "--memory" => {
                memory_mb = parse_memory_mb(args.next().ok_or("missing value for --memory")?)?;
                memory_seen = true;
            }
            "--cpus" => {
                cpus = Some(parse_cpus(args.next().ok_or("missing value for --cpus")?)?);
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown freeze option `{value}`"));
            }
            value if !name_seen => {
                name = value.to_owned();
                name_seen = true;
            }
            value => return Err(format!("unexpected argument `{value}`")),
        }
    }
    if disk.is_some() && disk_size_mb.is_some() {
        return Err("`--disk` and `--disk-size` cannot be used together".into());
    }
    if image.is_some() && disk.is_some() {
        return Err("`--image` and `--disk` cannot be used together".into());
    }
    if from_snapshot.is_some()
        && (kernel.is_some()
            || initrd.is_some()
            || disk.is_some()
            || disk_size_mb.is_some()
            || image.is_some()
            || memory_seen
            || cpus.is_some())
    {
        return Err(
            "`--from-snapshot` cannot be combined with `--kernel`, `--initrd`, `--disk`, `--disk-size`, `--image`, `--memory`, or `--cpus`"
                .into(),
        );
    }
    if command.is_some() && !from_running && from_snapshot.is_none() {
        return Err("`-c` on `freeze` requires `--from-running` or `--from-snapshot`".into());
    }
    if timeout_secs.is_some() && !from_running && from_snapshot.is_none() {
        return Err(
            "`--timeout` on `freeze` requires `--from-running` or `--from-snapshot`".into(),
        );
    }
    if (net || !net_allow.is_empty()) && !from_running && from_snapshot.is_none() {
        return Err(
            "`--net` / `--net-allow` / `--publish` on `freeze` requires `--from-running` or `--from-snapshot`"
                .into(),
        );
    }
    Ok(Action::Freeze {
        name,
        kernel,
        initrd,
        disk,
        disk_size_mb,
        image,
        memory_mb,
        cpus: cpus.unwrap_or(1),
        force,
        from_running,
        from_snapshot,
        command,
        net,
        net_allow,
        publish,
        timeout_secs,
    })
}

fn parse_cache(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("info" | "status") => no_extra(args, Action::CacheInfo),
        Some("prune" | "clean") => no_extra(args, Action::CachePrune),
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown cache command `{cmd}`")),
        None => Err("expected `info` or `prune` after `cache`".into()),
    }
}

fn parse_shim(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("add") => {
            let mut command: Option<String> = None;
            let mut alias: Option<String> = None;
            let mut snapshot: Option<String> = None;
            let mut guest_dir = cowsh_sdk::DEFAULT_SHIM_GUEST_DIR.to_owned();
            let mut net = false;
            let mut read_only = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--as" => {
                        alias = Some(args.next().ok_or("missing value for --as")?);
                    }
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--guest-dir" => {
                        guest_dir = args.next().ok_or("missing path for --guest-dir")?;
                    }
                    "--net" => net = true,
                    "--ro" | "--read-only" => read_only = true,
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `shim add`"));
                    }
                    _ => {
                        if command.is_some() {
                            return Err(format!(
                                "unexpected extra argument `{arg}` for `shim add`"
                            ));
                        }
                        command = Some(arg);
                    }
                }
            }
            let command = command.ok_or("missing guest command for `cowsh shim add`")?;
            Ok(Action::ShimAdd {
                command,
                alias,
                snapshot,
                guest_dir,
                net,
                read_only,
            })
        }
        Some("list" | "ls") => no_extra(args, Action::ShimList),
        Some("rm" | "remove") => {
            let alias = args.next().ok_or("missing alias for `cowsh shim rm`")?;
            if alias == "-h" || alias == "--help" {
                return Ok(Action::Help);
            }
            no_extra(args, Action::ShimRemove { alias })
        }
        Some("path") => no_extra(args, Action::ShimPath),
        Some("exec") => {
            let alias = args.next().ok_or("missing alias for `cowsh shim exec`")?;
            if alias == "-h" || alias == "--help" {
                return Ok(Action::Help);
            }
            let mut passthrough = Vec::new();
            if let Some(first) = args.next() {
                if first != "--" {
                    passthrough.push(first);
                }
                passthrough.extend(args);
            }
            Ok(Action::ShimExec {
                alias,
                args: passthrough,
            })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown shim command `{cmd}`")),
        None => Err("expected `add`, `list`, `rm`, `path`, or `exec` after `shim`".into()),
    }
}

fn parse_ide(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("up" | "start") => {
            let mut host_path: Option<PathBuf> = None;
            let mut name: Option<String> = None;
            let mut snapshot: Option<String> = None;
            let mut port: Option<u16> = None;
            let mut guest_dir = cowsh_sdk::DEFAULT_IDE_GUEST_DIR.to_owned();
            let mut read_only = false;
            let mut foreground = false;
            let mut open: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--name" => {
                        name = Some(args.next().ok_or("missing value for --name")?);
                    }
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--port" => {
                        let raw = args.next().ok_or("missing port number for --port")?;
                        let p: u16 = raw
                            .parse()
                            .map_err(|_| format!("invalid port `{raw}` for --port"))?;
                        if p == 0 {
                            return Err("--port must be 1..=65535".into());
                        }
                        port = Some(p);
                    }
                    "--guest-dir" => {
                        guest_dir = args.next().ok_or("missing path for --guest-dir")?;
                    }
                    "--ro" | "--read-only" => read_only = true,
                    "--foreground" => foreground = true,
                    "--open" => {
                        let editor = args.next().ok_or("missing editor for --open")?;
                        match editor.as_str() {
                            "vscode" | "code" | "cursor" | "zed" => open = Some(editor),
                            _ => {
                                return Err(format!(
                                    "unsupported --open editor `{editor}`; expected `vscode`, `cursor`, or `zed`"
                                ));
                            }
                        }
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `ide up`"));
                    }
                    _ => {
                        if host_path.is_some() {
                            return Err(format!("unexpected extra argument `{arg}` for `ide up`"));
                        }
                        host_path = Some(PathBuf::from(arg));
                    }
                }
            }
            Ok(Action::IdeUp {
                host_path: host_path.unwrap_or_else(|| PathBuf::from(".")),
                name,
                snapshot,
                port,
                guest_dir,
                read_only,
                foreground,
                open,
            })
        }
        Some("list" | "ls" | "status") => no_extra(args, Action::IdeList),
        Some("down" | "stop") => {
            let mut name: Option<String> = None;
            let mut all = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--all" => all = true,
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `ide down`"));
                    }
                    _ => {
                        if name.is_some() {
                            return Err(format!(
                                "unexpected extra argument `{arg}` for `ide down`"
                            ));
                        }
                        name = Some(arg);
                    }
                }
            }
            if all && name.is_some() {
                return Err("`ide down --all` cannot be combined with a session name".into());
            }
            if !all && name.is_none() {
                return Err("specify a session name or `--all` after `ide down`".into());
            }
            Ok(Action::IdeDown { name, all })
        }
        Some("ssh-config") => {
            let mut install = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--install" => install = true,
                    _ => return Err(format!("unknown option `{arg}` for `ide ssh-config`")),
                }
            }
            Ok(Action::IdeSshConfig { install })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown ide command `{cmd}`")),
        None => Err("expected `up`, `list`, `down`, or `ssh-config` after `ide`".into()),
    }
}

fn parse_app(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("sync") => {
            let mut snapshot: Option<String> = None;
            let mut dir: Option<PathBuf> = None;
            let mut only: Vec<String> = Vec::new();
            let mut include_terminal = false;
            let mut prune = false;
            let mut persist_flag = false;
            let mut ephemeral_flag = false;
            let mut mount_home = true;
            let mut guest_home = cowsh_sdk::DEFAULT_APP_GUEST_HOME.to_owned();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--dir" => {
                        dir = Some(PathBuf::from(args.next().ok_or("missing path for --dir")?));
                    }
                    "--only" => {
                        let raw = args
                            .next()
                            .ok_or("missing comma-separated list for --only")?;
                        for part in raw.split(',') {
                            let t = part.trim();
                            if !t.is_empty() {
                                only.push(t.to_owned());
                            }
                        }
                    }
                    "--include-terminal" => include_terminal = true,
                    "--prune" => prune = true,
                    "--persist" => persist_flag = true,
                    "--ephemeral" => ephemeral_flag = true,
                    "--no-home" => mount_home = false,
                    "--guest-home" => {
                        guest_home = args.next().ok_or("missing path for --guest-home")?;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app sync`"));
                    }
                    _ => {
                        if snapshot.is_some() {
                            return Err(format!(
                                "unexpected extra argument `{arg}` for `app sync`"
                            ));
                        }
                        snapshot = Some(arg);
                    }
                }
            }
            if persist_flag && ephemeral_flag {
                return Err("`--persist` and `--ephemeral` cannot be used together".into());
            }
            Ok(Action::AppSync {
                snapshot,
                dir,
                only,
                include_terminal,
                prune,
                persist: !ephemeral_flag,
                mount_home,
                guest_home,
            })
        }
        Some("add") => {
            let mut command: Option<String> = None;
            let mut name: Option<String> = None;
            let mut slug: Option<String> = None;
            let mut snapshot: Option<String> = None;
            let mut dir: Option<PathBuf> = None;
            let mut terminal = false;
            let mut gui = true;
            let mut explicit_gui = false;
            let mut no_gui = false;
            let mut net = true;
            let mut persist_flag = false;
            let mut ephemeral_flag = false;
            let mut mount_home = true;
            let mut guest_home = cowsh_sdk::DEFAULT_APP_GUEST_HOME.to_owned();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--name" => {
                        name = Some(args.next().ok_or("missing value for --name")?);
                    }
                    "--as" | "--slug" => {
                        slug = Some(args.next().ok_or("missing value for --as")?);
                    }
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--dir" => {
                        dir = Some(PathBuf::from(args.next().ok_or("missing path for --dir")?));
                    }
                    "--terminal" => {
                        terminal = true;
                        gui = false;
                    }
                    "--gui" => {
                        explicit_gui = true;
                        gui = true;
                    }
                    "--no-gui" => {
                        no_gui = true;
                        gui = false;
                    }
                    "--no-net" => net = false,
                    "--persist" => persist_flag = true,
                    "--ephemeral" => ephemeral_flag = true,
                    "--no-home" => mount_home = false,
                    "--guest-home" => {
                        guest_home = args.next().ok_or("missing path for --guest-home")?;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app add`"));
                    }
                    _ => {
                        if command.is_some() {
                            return Err(format!("unexpected extra argument `{arg}` for `app add`"));
                        }
                        command = Some(arg);
                    }
                }
            }
            if terminal && explicit_gui {
                return Err("`--terminal` and `--gui` cannot be used together".into());
            }
            if explicit_gui && no_gui {
                return Err("`--gui` and `--no-gui` cannot be used together".into());
            }
            if persist_flag && ephemeral_flag {
                return Err("`--persist` and `--ephemeral` cannot be used together".into());
            }
            let command = command.ok_or("missing guest command for `cowsh app add`")?;
            Ok(Action::AppAdd {
                command,
                name,
                slug,
                snapshot,
                dir,
                terminal,
                gui,
                net,
                persist: !ephemeral_flag,
                mount_home,
                guest_home,
            })
        }
        Some("list" | "ls") => no_extra(args, Action::AppList),
        Some("launch" | "run") => {
            let mut slug: Option<String> = None;
            let mut passthrough = Vec::new();
            let mut backend = cowsh_sdk::AppBackend::Auto;
            let mut x11_flag = false;
            let mut wayland_flag = false;
            let mut no_sandbox = false;
            let mut software_gl = false;
            let mut verbose = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--" => {
                        passthrough.extend(args);
                        break;
                    }
                    "-h" | "--help" if slug.is_none() => return Ok(Action::Help),
                    "--x11" if passthrough.is_empty() => {
                        x11_flag = true;
                        backend = cowsh_sdk::AppBackend::X11;
                    }
                    "--wayland" if passthrough.is_empty() => {
                        wayland_flag = true;
                        backend = cowsh_sdk::AppBackend::Wayland;
                    }
                    "--no-sandbox" if passthrough.is_empty() => no_sandbox = true,
                    "--software-gl" if passthrough.is_empty() => software_gl = true,
                    "-v" | "--verbose" if passthrough.is_empty() => verbose = true,
                    _ if slug.is_none() && arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app launch`"));
                    }
                    _ if slug.is_none() => slug = Some(arg),
                    _ => passthrough.push(arg),
                }
            }
            if x11_flag && wayland_flag {
                return Err("`--x11` and `--wayland` cannot be used together".into());
            }
            let slug = slug.ok_or("missing app slug for `cowsh app launch`")?;
            Ok(Action::AppLaunch {
                slug,
                args: passthrough,
                backend,
                no_sandbox,
                software_gl,
                verbose,
            })
        }
        Some("doctor" | "diagnose" | "check") => {
            let slug = args
                .next()
                .ok_or("missing app slug for `cowsh app doctor`")?;
            if slug == "-h" || slug == "--help" {
                return Ok(Action::Help);
            }
            no_extra(args, Action::AppDoctor { slug })
        }
        Some("logs" | "log") => {
            let mut slug: Option<String> = None;
            let mut lines: usize = 80;
            let mut clear = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-n" | "--lines" => {
                        let raw = args.next().ok_or("missing count for `--lines`")?;
                        lines = raw
                            .parse::<usize>()
                            .ok()
                            .filter(|&n| (1..=MAX_APP_LOG_LINES).contains(&n))
                            .ok_or_else(|| {
                                format!(
                                    "invalid `--lines` value `{raw}`; expected 1..={MAX_APP_LOG_LINES}"
                                )
                            })?;
                    }
                    "--clear" => clear = true,
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app logs`"));
                    }
                    _ => {
                        if slug.is_some() {
                            return Err(format!("unexpected extra argument `{arg}` for `app logs`"));
                        }
                        slug = Some(arg);
                    }
                }
            }
            let slug = slug.ok_or("missing app slug for `cowsh app logs`")?;
            Ok(Action::AppLogs { slug, lines, clear })
        }
        Some("repair" | "fix") => {
            let mut slug: Option<String> = None;
            let mut all = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--all" => all = true,
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app repair`"));
                    }
                    _ => {
                        if slug.is_some() {
                            return Err(format!(
                                "unexpected extra argument `{arg}` for `app repair`"
                            ));
                        }
                        slug = Some(arg);
                    }
                }
            }
            if all && slug.is_some() {
                return Err("`app repair --all` cannot be combined with an app slug".into());
            }
            if !all && slug.is_none() {
                return Err("specify an app slug or `--all` after `app repair`".into());
            }
            Ok(Action::AppRepair { slug, all })
        }
        Some("reset") => {
            let slug = args
                .next()
                .ok_or("missing app slug for `cowsh app reset`")?;
            if slug == "-h" || slug == "--help" {
                return Ok(Action::Help);
            }
            no_extra(args, Action::AppReset { slug })
        }
        Some("rm" | "remove") => {
            let mut slug: Option<String> = None;
            let mut all = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--all" => all = true,
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `app rm`"));
                    }
                    _ => {
                        if slug.is_some() {
                            return Err(format!("unexpected extra argument `{arg}` for `app rm`"));
                        }
                        slug = Some(arg);
                    }
                }
            }
            if all && slug.is_some() {
                return Err("`app rm --all` cannot be combined with an app slug".into());
            }
            if !all && slug.is_none() {
                return Err("specify an app slug or `--all` after `app rm`".into());
            }
            Ok(Action::AppRemove { slug, all })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown app command `{cmd}`")),
        None => Err(
            "expected `sync`, `add`, `list`, `launch`, `doctor`, `logs`, `repair`, `reset`, or `rm` after `app`"
                .into(),
        ),
    }
}

fn push_agent_list(raw: &str, out: &mut Vec<String>) {
    for part in raw.split(',') {
        let t = part.trim();
        if !t.is_empty() {
            out.push(t.to_owned());
        }
    }
}

fn validate_skill_scope(
    global: bool,
    all_scopes: bool,
    project_dir: Option<&PathBuf>,
) -> Result<(), String> {
    if global && all_scopes {
        return Err("cannot combine `--global` with `--all`".into());
    }
    if global && project_dir.is_some() {
        return Err("cannot combine `--global` with `--dir`/`--project`".into());
    }
    Ok(())
}

fn parse_skill(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("install" | "add") => {
            let mut agents: Vec<String> = Vec::new();
            let mut global = false;
            let mut project_dir: Option<PathBuf> = None;
            let mut dry_run = false;
            let mut force = false;
            let mut json = false;
            while let Some(arg) = args.next() {
                if let Some(raw) = arg.strip_prefix("--agent=") {
                    push_agent_list(raw, &mut agents);
                    continue;
                }
                if let Some(raw) = arg
                    .strip_prefix("--dir=")
                    .or_else(|| arg.strip_prefix("--project="))
                {
                    if raw.is_empty() {
                        return Err("missing path for `--dir`/`--project`".into());
                    }
                    project_dir = Some(PathBuf::from(raw));
                    continue;
                }
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::SkillHelp),
                    "-g" | "--global" => global = true,
                    "--dry-run" => dry_run = true,
                    "-f" | "--force" => force = true,
                    "--json" => json = true,
                    "-a" | "--agent" => {
                        let raw = args.next().ok_or("missing value for `--agent`")?;
                        push_agent_list(&raw, &mut agents);
                    }
                    "--dir" | "--project" => {
                        let raw = args.next().ok_or("missing path for `--dir`/`--project`")?;
                        if raw.is_empty() {
                            return Err("missing path for `--dir`/`--project`".into());
                        }
                        project_dir = Some(PathBuf::from(raw));
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `skill install`"));
                    }
                    _ => push_agent_list(&arg, &mut agents),
                }
            }
            validate_skill_scope(global, false, project_dir.as_ref())?;
            Ok(Action::SkillInstall {
                agents,
                global,
                project_dir,
                dry_run,
                force,
                json,
            })
        }
        Some("update" | "upgrade") => {
            let mut agents: Vec<String> = Vec::new();
            let mut global = false;
            let mut all_scopes = false;
            let mut project_dir: Option<PathBuf> = None;
            let mut dry_run = false;
            let mut force = false;
            let mut json = false;
            while let Some(arg) = args.next() {
                if let Some(raw) = arg.strip_prefix("--agent=") {
                    push_agent_list(raw, &mut agents);
                    continue;
                }
                if let Some(raw) = arg
                    .strip_prefix("--dir=")
                    .or_else(|| arg.strip_prefix("--project="))
                {
                    if raw.is_empty() {
                        return Err("missing path for `--dir`/`--project`".into());
                    }
                    project_dir = Some(PathBuf::from(raw));
                    continue;
                }
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::SkillHelp),
                    "-g" | "--global" => global = true,
                    "--all" => all_scopes = true,
                    "--dry-run" => dry_run = true,
                    "-f" | "--force" => force = true,
                    "--json" => json = true,
                    "-a" | "--agent" => {
                        let raw = args.next().ok_or("missing value for `--agent`")?;
                        push_agent_list(&raw, &mut agents);
                    }
                    "--dir" | "--project" => {
                        let raw = args.next().ok_or("missing path for `--dir`/`--project`")?;
                        if raw.is_empty() {
                            return Err("missing path for `--dir`/`--project`".into());
                        }
                        project_dir = Some(PathBuf::from(raw));
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `skill update`"));
                    }
                    _ => push_agent_list(&arg, &mut agents),
                }
            }
            validate_skill_scope(global, all_scopes, project_dir.as_ref())?;
            Ok(Action::SkillUpdate {
                agents,
                global,
                all_scopes,
                project_dir,
                dry_run,
                force,
                json,
            })
        }
        Some("list" | "ls") => {
            let mut global = false;
            let mut all_scopes = false;
            let mut project_dir: Option<PathBuf> = None;
            let mut json = false;
            while let Some(arg) = args.next() {
                if let Some(raw) = arg
                    .strip_prefix("--dir=")
                    .or_else(|| arg.strip_prefix("--project="))
                {
                    if raw.is_empty() {
                        return Err("missing path for `--dir`/`--project`".into());
                    }
                    project_dir = Some(PathBuf::from(raw));
                    continue;
                }
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::SkillHelp),
                    "-g" | "--global" => global = true,
                    "--all" => all_scopes = true,
                    "--json" => json = true,
                    "--dir" | "--project" => {
                        let raw = args.next().ok_or("missing path for `--dir`/`--project`")?;
                        if raw.is_empty() {
                            return Err("missing path for `--dir`/`--project`".into());
                        }
                        project_dir = Some(PathBuf::from(raw));
                    }
                    _ => return Err(format!("unknown option `{arg}` for `skill list`")),
                }
            }
            validate_skill_scope(global, all_scopes, project_dir.as_ref())?;
            Ok(Action::SkillList {
                global,
                all_scopes,
                project_dir,
                json,
            })
        }
        Some("remove" | "rm") => {
            let mut agents: Vec<String> = Vec::new();
            let mut global = false;
            let mut project_dir: Option<PathBuf> = None;
            let mut dry_run = false;
            let mut force = false;
            let mut json = false;
            while let Some(arg) = args.next() {
                if let Some(raw) = arg.strip_prefix("--agent=") {
                    push_agent_list(raw, &mut agents);
                    continue;
                }
                if let Some(raw) = arg
                    .strip_prefix("--dir=")
                    .or_else(|| arg.strip_prefix("--project="))
                {
                    if raw.is_empty() {
                        return Err("missing path for `--dir`/`--project`".into());
                    }
                    project_dir = Some(PathBuf::from(raw));
                    continue;
                }
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::SkillHelp),
                    "-g" | "--global" => global = true,
                    "--dry-run" => dry_run = true,
                    "-f" | "--force" => force = true,
                    "--json" => json = true,
                    "-a" | "--agent" => {
                        let raw = args.next().ok_or("missing value for `--agent`")?;
                        push_agent_list(&raw, &mut agents);
                    }
                    "--dir" | "--project" => {
                        let raw = args.next().ok_or("missing path for `--dir`/`--project`")?;
                        if raw.is_empty() {
                            return Err("missing path for `--dir`/`--project`".into());
                        }
                        project_dir = Some(PathBuf::from(raw));
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `skill remove`"));
                    }
                    _ => push_agent_list(&arg, &mut agents),
                }
            }
            validate_skill_scope(global, false, project_dir.as_ref())?;
            Ok(Action::SkillRemove {
                agents,
                global,
                project_dir,
                dry_run,
                force,
                json,
            })
        }
        Some("print" | "show") => {
            let mut reference = false;
            let mut all = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::SkillHelp),
                    "--ref" | "--reference" => reference = true,
                    "--all" => all = true,
                    other => return Err(format!("unknown option `{other}` for `skill print`")),
                }
            }
            if reference && all {
                return Err("cannot combine `--ref` with `--all`".into());
            }
            Ok(Action::SkillPrint { reference, all })
        }
        Some("-h" | "--help" | "help") => Ok(Action::SkillHelp),
        Some(cmd) => Err(format!("unknown skill command `{cmd}`")),
        None => {
            Err("expected `install`, `update`, `list`, `remove`, or `print` after `skill`".into())
        }
    }
}

fn parse_pkg(
    manager: PkgManager,
    mut args: impl Iterator<Item = String>,
) -> Result<Action, String> {
    let mgr = manager.as_str();
    match args.next().as_deref() {
        Some("install" | "add") => {
            let mut packages = Vec::new();
            let mut snapshot: Option<String> = None;
            let mut dir: Option<PathBuf> = None;
            let mut persist_flag = false;
            let mut ephemeral_flag = false;
            let mut mount_home = true;
            let mut guest_home = cowsh_sdk::DEFAULT_APP_GUEST_HOME.to_owned();
            let mut include_terminal = false;
            let mut no_bundle = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--dir" => {
                        dir = Some(PathBuf::from(args.next().ok_or("missing path for --dir")?));
                    }
                    "--persist" => persist_flag = true,
                    "--ephemeral" => ephemeral_flag = true,
                    "--no-home" => mount_home = false,
                    "--guest-home" => {
                        guest_home = args.next().ok_or("missing path for --guest-home")?;
                    }
                    "--include-terminal" => include_terminal = true,
                    "--no-bundle" => no_bundle = true,
                    "--" => {
                        packages.extend(args);
                        break;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `{mgr} install`"));
                    }
                    _ => packages.push(arg),
                }
            }
            if persist_flag && ephemeral_flag {
                return Err("`--persist` and `--ephemeral` cannot be used together".into());
            }
            if packages.is_empty() {
                return Err(format!(
                    "missing package name for `cowsh {mgr} install <PACKAGE...>`"
                ));
            }
            validate_pkg_tokens(&packages, mgr, "install")?;
            Ok(Action::PkgInstall {
                manager,
                packages,
                snapshot,
                dir,
                persist: !ephemeral_flag,
                mount_home,
                guest_home,
                include_terminal,
                no_bundle,
            })
        }
        Some("remove" | "rm" | "uninstall") => {
            let mut packages = Vec::new();
            let mut snapshot: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--" => {
                        packages.extend(args);
                        break;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `{mgr} remove`"));
                    }
                    _ => packages.push(arg),
                }
            }
            if packages.is_empty() {
                return Err(format!(
                    "missing package name for `cowsh {mgr} remove <PACKAGE...>`"
                ));
            }
            validate_pkg_tokens(&packages, mgr, "remove")?;
            Ok(Action::PkgRemove {
                manager,
                packages,
                snapshot,
            })
        }
        Some("search" | "find") => {
            let mut query = Vec::new();
            let mut snapshot: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "--" => {
                        query.extend(args);
                        break;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unknown option `{arg}` for `{mgr} search`"));
                    }
                    _ => query.push(arg),
                }
            }
            if query.is_empty() {
                return Err(format!(
                    "missing search term for `cowsh {mgr} search <QUERY>`"
                ));
            }
            validate_pkg_tokens(&query, mgr, "search")?;
            Ok(Action::PkgSearch {
                manager,
                query,
                snapshot,
            })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown {mgr} command `{cmd}`")),
        None => Err(format!(
            "expected `install`, `remove`, or `search` after `{mgr}`"
        )),
    }
}

const MAX_DISK_SIZE_MB: u64 = 64 * 1024;
const MAX_APP_LOG_LINES: usize = 10_000;
const MAX_BENCH_ITERS: usize = 100_000;

fn validate_pkg_tokens(tokens: &[String], mgr: &str, sub: &str) -> Result<(), String> {
    for tok in tokens {
        if tok.is_empty() || tok.starts_with('-') || tok.contains('\0') {
            return Err(format!(
                "invalid package/query token `{tok}` for `cowsh {mgr} {sub}` (must not be empty or start with `-`)"
            ));
        }
    }
    Ok(())
}

fn parse_disk_size_mb(raw: String) -> Result<u64, String> {
    let mb: u64 = raw
        .parse()
        .map_err(|_| "--disk-size/--size must be a positive integer in megabytes")?;
    if mb == 0 || mb > MAX_DISK_SIZE_MB {
        return Err(format!(
            "disk size must be between 1 and {MAX_DISK_SIZE_MB} MiB"
        ));
    }
    Ok(mb)
}

fn parse_disk(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("create") => {
            let mut path = None;
            let mut size_mb = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--size" => {
                        size_mb = Some(parse_disk_size_mb(
                            args.next().ok_or("missing value for --size")?,
                        )?);
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown disk create option `{val}`"));
                    }
                    val if path.is_none() => path = Some(PathBuf::from(val)),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::DiskCreate {
                path: path
                    .ok_or("expected destination path in `cowsh disk create PATH --size MB`")?,
                size_mb: size_mb.ok_or("expected `--size MB` in `cowsh disk create`")?,
            })
        }
        Some("import") => {
            let mut src_dir = None;
            let mut dest_path = None;
            let mut size_mb = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--size" => {
                        size_mb = Some(parse_disk_size_mb(
                            args.next().ok_or("missing value for --size")?,
                        )?);
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown disk import option `{val}`"));
                    }
                    val if src_dir.is_none() => src_dir = Some(PathBuf::from(val)),
                    val if dest_path.is_none() => dest_path = Some(PathBuf::from(val)),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::DiskImport {
                src_dir: src_dir.ok_or(
                    "expected source directory in `cowsh disk import SRC_DIR DEST.ext4 [--size MB]`",
                )?,
                dest_path: dest_path.ok_or(
                    "expected destination path in `cowsh disk import SRC_DIR DEST.ext4 [--size MB]`",
                )?,
                size_mb,
            })
        }
        Some("resize") => {
            let mut path = None;
            let mut size_mb = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--size" => {
                        size_mb = Some(parse_disk_size_mb(
                            args.next().ok_or("missing value for --size")?,
                        )?);
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown disk resize option `{val}`"));
                    }
                    val if path.is_none() => path = Some(PathBuf::from(val)),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::DiskResize {
                path: path.ok_or("expected image path in `cowsh disk resize PATH --size MB`")?,
                size_mb: size_mb.ok_or("expected `--size MB` in `cowsh disk resize`")?,
            })
        }
        Some("discard") => {
            let mut path = None;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    val if val.starts_with('-') => {
                        return Err(format!("unknown disk discard option `{val}`"));
                    }
                    val if path.is_none() => path = Some(PathBuf::from(val)),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::DiskDiscard {
                path: path.ok_or("expected clone path in `cowsh disk discard PATH`")?,
            })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown disk command `{cmd}`")),
        None => Err("expected `create`, `import`, `resize`, or `discard` after `disk`".into()),
    }
}

fn parse_diff(args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut base = None;
    let mut clone = None;
    let mut patch = false;
    let mut stat = false;
    let mut json = false;
    let mut commit = false;
    let mut discard = false;
    let mut keep_clone = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-p" | "--patch" => patch = true,
            "--stat" => stat = true,
            "--json" => json = true,
            "--commit" => commit = true,
            "--discard" => discard = true,
            "--keep-clone" => keep_clone = true,
            val if val.starts_with('-') => return Err(format!("unknown diff option `{val}`")),
            val if base.is_none() => base = Some(val.to_owned()),
            val if clone.is_none() => clone = Some(PathBuf::from(val)),
            val => return Err(format!("unexpected argument `{val}`")),
        }
    }
    if commit && discard {
        return Err("`--commit` and `--discard` cannot be used together".into());
    }
    if patch && stat {
        return Err("`--patch` and `--stat` cannot be used together".into());
    }
    if keep_clone && !commit {
        return Err("`--keep-clone` requires `--commit`".into());
    }
    Ok(Action::Diff {
        base: base.ok_or("expected `<BASE>` snapshot or ext4 path in `cowsh diff`")?,
        clone: clone.ok_or("expected `<CLONE>` ext4 path in `cowsh diff`")?,
        patch,
        stat,
        json,
        commit,
        discard,
        keep_clone,
    })
}

const MAX_MEMORY_MB: usize = 16 * 1024;

fn parse_memory_mb(raw: String) -> Result<usize, String> {
    let mb: usize = raw
        .parse()
        .map_err(|_| "--memory must be a positive integer in megabytes")?;
    if mb == 0 || mb > MAX_MEMORY_MB {
        return Err(format!(
            "--memory must be between 1 and {MAX_MEMORY_MB} MiB"
        ));
    }
    Ok(mb)
}

fn parse_timeout_secs(raw: String) -> Result<f64, String> {
    let secs: f64 = raw
        .parse()
        .map_err(|_| "--timeout must be a positive number of seconds")?;
    if !secs.is_finite() || secs <= 0.0 || secs > 86_400.0 {
        return Err("--timeout must be between 0 and 86400 seconds".into());
    }
    Ok(secs)
}

fn parse_snapshot(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("list" | "ls") => no_extra(args, Action::SnapshotList),
        Some("rm" | "remove") => {
            let name = args.next().ok_or("missing snapshot name")?;
            if name == "-h" || name == "--help" {
                return Ok(Action::Help);
            }
            let action = Action::SnapshotRemove { name };
            no_extra(args, action)
        }
        Some("inspect") => {
            let name = args.next().ok_or("missing snapshot name")?;
            if name == "-h" || name == "--help" {
                return Ok(Action::Help);
            }
            let action = Action::SnapshotInspect { name };
            no_extra(args, action)
        }
        Some("verify") => {
            let name = args.next().ok_or("missing snapshot name")?;
            if name == "-h" || name == "--help" {
                return Ok(Action::Help);
            }
            let action = Action::SnapshotVerify { name };
            no_extra(args, action)
        }
        Some("commit") => {
            let mut name = None;
            let mut clone = None;
            let mut keep_clone = false;
            for arg in args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--keep-clone" => keep_clone = true,
                    val if val.starts_with('-') => {
                        return Err(format!("unknown snapshot commit option `{val}`"));
                    }
                    val if name.is_none() => name = Some(val.to_owned()),
                    val if clone.is_none() => clone = Some(PathBuf::from(val)),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::SnapshotCommit {
                name: name.ok_or("expected snapshot name in `cowsh snapshot commit NAME CLONE`")?,
                clone: clone.ok_or("expected clone path in `cowsh snapshot commit NAME CLONE`")?,
                keep_clone,
            })
        }
        Some("default" | "use") => parse_snapshot_default(args, false),
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown snapshot command `{cmd}`")),
        None => Err(
            "expected `list`, `default`, `inspect`, `verify`, `commit`, or `rm` after `snapshot`"
                .into(),
        ),
    }
}

fn parse_snapshot_default(
    args: impl Iterator<Item = String>,
    require_target: bool,
) -> Result<Action, String> {
    let mut name = None;
    let mut reset = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--reset" | "--clear" => reset = true,
            val if val.starts_with('-') => {
                return Err(format!("unknown default snapshot option `{val}`"));
            }
            val if name.is_none() => name = Some(val.to_owned()),
            val => return Err(format!("unexpected argument `{val}`")),
        }
    }
    if reset && name.is_some() {
        return Err("`--reset` cannot be combined with a snapshot name".into());
    }
    if require_target && !reset && name.is_none() {
        return Err(
            "expected snapshot name or `--reset` in `cowsh distro use <NAME|--reset>`".into(),
        );
    }
    Ok(Action::SnapshotDefault { name, reset })
}

fn parse_bench(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut iterations = match std::env::var("COWSH_BENCH_ITERS") {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=MAX_BENCH_ITERS).contains(&n))
            .ok_or_else(|| {
                format!(
                    "invalid COWSH_BENCH_ITERS `{v}`; expected integer in 1..={MAX_BENCH_ITERS}"
                )
            })?,
        _ => 100,
    };
    let mut pool = false;
    let mut pool_matrix = false;
    let mut raw_csv = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--pool" => pool = true,
            "--pool-matrix" => pool_matrix = true,
            "--raw-csv" => {
                raw_csv = Some(PathBuf::from(
                    args.next().ok_or("missing value for --raw-csv")?,
                ));
            }
            "-n" | "--iters" => {
                let raw = args.next().ok_or("missing value for --iters")?;
                iterations = raw
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| (1..=MAX_BENCH_ITERS).contains(&n))
                    .ok_or_else(|| {
                        format!("--iters must be an integer between 1 and {MAX_BENCH_ITERS}")
                    })?;
            }
            other => return Err(format!("unknown bench option `{other}`")),
        }
    }
    if pool_matrix && raw_csv.is_some() {
        return Err("--raw-csv is supported with the standard bench, not --pool-matrix".into());
    }
    Ok(Action::Bench {
        iterations,
        pool,
        pool_matrix,
        raw_csv,
    })
}

fn default_pool_size() -> Result<usize, String> {
    match std::env::var("COWSH_POOL_SIZE") {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=cowsh_sdk::pool::MAX_POOL_SIZE).contains(&n))
            .ok_or_else(|| {
                format!(
                    "invalid COWSH_POOL_SIZE `{v}`; expected integer in 1..={}",
                    cowsh_sdk::pool::MAX_POOL_SIZE
                )
            }),
        _ => Ok(cowsh_sdk::pool::DEFAULT_POOL_SIZE),
    }
}

fn parse_pool_size(raw: String) -> Result<usize, String> {
    let size = raw
        .parse::<usize>()
        .map_err(|_| "--size must be a positive integer")?;
    if size == 0 || size > cowsh_sdk::pool::MAX_POOL_SIZE {
        return Err(format!(
            "--size must be between 1 and {}",
            cowsh_sdk::pool::MAX_POOL_SIZE
        ));
    }
    Ok(size)
}

fn parse_pool(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("start") => {
            let mut snapshot = None;
            let mut size = default_pool_size()?;
            let mut foreground = false;
            let mut name_seen = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                        name_seen = true;
                    }
                    "-n" | "--size" => {
                        size = parse_pool_size(args.next().ok_or("missing value for --size")?)?;
                    }
                    "--foreground" => foreground = true,
                    val if val.starts_with('-') => {
                        return Err(format!("unknown pool start option `{val}`"));
                    }
                    val if !name_seen => {
                        snapshot = Some(val.to_owned());
                        name_seen = true;
                    }
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::PoolStart {
                snapshot,
                size,
                foreground,
            })
        }
        Some("status") => {
            let mut snapshot = None;
            let mut json = false;
            let mut name_seen = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "--json" => json = true,
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                        name_seen = true;
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown pool status option `{val}`"));
                    }
                    val if !name_seen => {
                        snapshot = Some(val.to_owned());
                        name_seen = true;
                    }
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::PoolStatus { snapshot, json })
        }
        Some("stop") => {
            let mut snapshot = None;
            let mut name_seen = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                        name_seen = true;
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown pool stop option `{val}`"));
                    }
                    val if !name_seen => {
                        snapshot = Some(val.to_owned());
                        name_seen = true;
                    }
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::PoolStop { snapshot })
        }
        Some("exec") => {
            let mut snapshot = None;
            let mut command = None;
            let mut batch = false;
            let mut no_fallback = false;
            let mut timeout_secs = None;
            let mut trace_startup = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" | "-d" | "--distro" => {
                        snapshot =
                            Some(args.next().ok_or("missing value for --snapshot/--distro")?);
                    }
                    "-c" => command = Some(args.next().ok_or("missing command after -c")?),
                    "--batch" => batch = true,
                    "--no-fallback" => no_fallback = true,
                    "-T" | "--timeout" => {
                        timeout_secs = Some(parse_timeout_secs(
                            args.next().ok_or("missing value for --timeout")?,
                        )?);
                    }
                    "--trace-startup" => trace_startup = true,
                    other => return Err(format!("unknown pool exec option `{other}`")),
                }
            }
            if batch && command.is_some() {
                return Err(
                    "`cowsh pool exec` accepts either `-c COMMAND` or `--batch`, not both".into(),
                );
            }
            if !batch && command.is_none() {
                return Err("`cowsh pool exec` requires `-c COMMAND` or `--batch`".into());
            }
            Ok(Action::PoolExec {
                snapshot,
                command,
                batch,
                no_fallback,
                timeout_secs,
                trace_startup,
            })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown pool command `{cmd}`")),
        None => Err("expected `start`, `status`, `stop`, or `exec` after `pool`".into()),
    }
}

fn parse_pool_worker(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--snapshot" => {
                snapshot = args.next().ok_or("missing value for --snapshot")?;
            }
            other => return Err(format!("unknown worker option `{other}`")),
        }
    }
    Ok(Action::PoolWorker { snapshot })
}

fn parse_pool_coordinator(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    let mut size = default_pool_size()?;
    let mut ready_fd = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--snapshot" => {
                snapshot = args.next().ok_or("missing value for --snapshot")?;
            }
            "-n" | "--size" => {
                size = parse_pool_size(args.next().ok_or("missing value for --size")?)?;
            }
            "--ready-fd" => {
                let raw = args.next().ok_or("missing value for --ready-fd")?;
                let fd: i32 = raw.parse().map_err(|_| "--ready-fd must be an integer")?;
                if fd < 0 {
                    return Err("--ready-fd must be a non-negative file descriptor".into());
                }
                ready_fd = Some(fd);
            }
            other => return Err(format!("unknown coordinator option `{other}`")),
        }
    }
    Ok(Action::PoolCoordinator {
        snapshot,
        size,
        ready_fd,
    })
}

fn parse_update(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut version = std::env::var("COWSH_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "latest".to_owned());
    let mut force = false;
    let mut refresh = false;
    let mut version_seen = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-f" | "--force" => force = true,
            "--refresh" => refresh = true,
            "--version" => {
                version = args.next().ok_or("missing value for --version")?;
                version_seen = true;
            }
            val if val.starts_with('-') => {
                return Err(format!("unknown update option `{val}`"));
            }
            val if !version_seen => {
                version = val.to_owned();
                version_seen = true;
            }
            val => return Err(format!("unexpected argument `{val}`")),
        }
    }
    Ok(Action::Update {
        version,
        force,
        refresh,
    })
}

fn parse_uninstall(args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut yes = false;
    let mut keep_data = false;
    let mut data_only = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-y" | "--yes" => yes = true,
            "--keep-data" => keep_data = true,
            "--data-only" => data_only = true,
            other => return Err(format!("unknown uninstall option `{other}`")),
        }
    }
    if keep_data && data_only {
        return Err("`--keep-data` and `--data-only` cannot be used together".into());
    }
    Ok(Action::Uninstall {
        yes,
        keep_data,
        data_only,
    })
}

fn no_extra<T>(mut args: impl Iterator<Item = String>, value: T) -> Result<T, String> {
    if let Some(extra) = args.next() {
        Err(format!("unexpected argument `{extra}`"))
    } else {
        Ok(value)
    }
}

fn parse_distro(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("list" | "ls") => no_extra(args, Action::DistroList),
        Some("create" | "add" | "pull") => {
            let mut distro = None;
            let mut name = None;
            let mut memory_mb = None;
            let mut disk_size_mb = None;
            let mut cpus = 1u32;
            let mut force = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-f" | "--force" => force = true,
                    "-m" | "--memory" => {
                        memory_mb = Some(parse_memory_mb(
                            args.next().ok_or("missing value for --memory")?,
                        )?);
                    }
                    "--disk-size" => {
                        disk_size_mb = Some(parse_disk_size_mb(
                            args.next().ok_or("missing value for --disk-size")?,
                        )?);
                    }
                    "--cpus" => {
                        cpus = parse_cpus(args.next().ok_or("missing value for --cpus")?)?;
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown distro create option `{val}`"));
                    }
                    val if distro.is_none() => distro = Some(val.to_owned()),
                    val if name.is_none() => name = Some(val.to_owned()),
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::DistroCreate {
                distro: distro.ok_or(
                    "expected distro name in `cowsh distro create <DISTRO> [NAME]` (run `cowsh distro list` to see all presets)",
                )?,
                name,
                memory_mb,
                disk_size_mb,
                cpus,
                force,
            })
        }
        Some("use") => parse_snapshot_default(args, true),
        Some("default") => parse_snapshot_default(args, false),
        Some("rm" | "remove") => {
            let name = args.next().ok_or("missing distro snapshot name")?;
            if name == "-h" || name == "--help" {
                return Ok(Action::Help);
            }
            no_extra(args, Action::DistroRemove { name })
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown distro command `{cmd}`")),
        None => Err("expected `list`, `create`, `use`, `default`, or `rm` after `distro`".into()),
    }
}

fn parse_matrix(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut targets = Vec::new();
    let mut command = None;
    let mut jobs = 0usize;
    let mut fail_fast = false;
    let mut auto_create = false;
    let mut net = false;
    let mut timeout_secs = None;
    let mut copy = None;
    let mut excludes = Vec::new();
    let mut workdir = None;
    let mut env = Vec::new();
    let mut verbose = false;
    let mut json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-d" | "--distro" | "-s" | "--snapshot" => {
                let raw = args
                    .next()
                    .ok_or("missing comma-separated targets for --distro/--snapshot")?;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        targets.push(trimmed.to_owned());
                    }
                }
            }
            "-c" => {
                if command.is_some() {
                    return Err("`cowsh matrix` accepts only one command".into());
                }
                command = Some(args.next().ok_or("missing command after -c")?);
            }
            "-j" | "--jobs" => {
                let raw = args.next().ok_or("missing value for --jobs")?;
                jobs = raw
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0 && n <= 64)
                    .ok_or("--jobs must be an integer between 1 and 64")?;
            }
            "--copy" => {
                let spec = args.next().ok_or("missing HOST:GUEST for --copy")?;
                if copy.is_some() {
                    return Err("only one `--copy` source is currently supported".into());
                }
                copy = Some(parse_matrix_copy(&spec)?);
            }
            "--exclude" => {
                let pat = args.next().ok_or("missing pattern for --exclude")?;
                excludes.push(pat);
            }
            "-w" | "--workdir" => {
                let wd = args.next().ok_or("missing path for --workdir")?;
                if !wd.starts_with('/') || wd.contains('\0') {
                    return Err(format!("--workdir `{wd}` must be an absolute Linux path"));
                }
                workdir = Some(wd);
            }
            "-e" | "--env" => {
                let kv = args.next().ok_or("missing KEY=VALUE for --env")?;
                let Some((k, v)) = kv.split_once('=') else {
                    return Err(format!("invalid `--env {kv}`; expected KEY=VALUE"));
                };
                if !is_valid_posix_env_key(k) || v.contains('\0') {
                    return Err(format!(
                        "invalid `--env {kv}`; expected valid POSIX KEY=VALUE"
                    ));
                }
                env.push(kv);
            }
            "--net" => net = true,
            "-T" | "--timeout" => {
                timeout_secs = Some(parse_timeout_secs(
                    args.next().ok_or("missing value for --timeout")?,
                )?);
            }
            "--auto-create" => auto_create = true,
            "--fail-fast" => fail_fast = true,
            "-v" | "--verbose" => verbose = true,
            "--json" => json = true,
            "--" => {
                let rest: Vec<String> = args.collect();
                if rest.is_empty() {
                    return Err("missing command after `--` in `cowsh matrix`".into());
                }
                if command.is_some() {
                    return Err(
                        "`cowsh matrix` accepts either `-c COMMAND` or `-- COMMAND`, not both"
                            .into(),
                    );
                }
                let joined = if rest.len() == 1 {
                    rest[0].clone()
                } else {
                    rest.iter()
                        .map(|a| cowsh_sdk::matrix::shell_single_quote(a))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                command = Some(joined);
                break;
            }
            other => return Err(format!("unknown matrix option `{other}`")),
        }
    }

    let command = command.ok_or(
        "`cowsh matrix` requires `-c COMMAND` or `-- COMMAND` (e.g. `cowsh matrix -d alpine,ubuntu -- ./test.sh`)",
    )?;

    Ok(Action::Matrix {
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
    })
}

fn parse_build(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut file = None;
    let mut context = PathBuf::from(".");
    let mut context_seen = false;
    let mut tag = None;
    let mut build_args = Vec::new();
    let mut memory_mb = None;
    let mut cpus = None;
    let mut disk_size_mb = None;
    let mut net = None;
    let mut no_cache = false;
    let mut force = false;
    let mut timeout_secs = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-f" | "--file" => {
                file = Some(PathBuf::from(args.next().ok_or("missing path for --file")?));
            }
            "-t" | "--tag" => {
                tag = Some(args.next().ok_or("missing snapshot name for --tag")?);
            }
            "--build-arg" => {
                let raw = args.next().ok_or("missing KEY=VALUE for --build-arg")?;
                let Some((k, v)) = raw.split_once('=') else {
                    return Err(format!("invalid `--build-arg {raw}`; expected KEY=VALUE"));
                };
                if !is_valid_posix_env_key(k) || v.contains('\0') {
                    return Err(format!(
                        "invalid `--build-arg {raw}`; key must be a valid POSIX identifier"
                    ));
                }
                build_args.push((k.to_owned(), v.to_owned()));
            }
            "-m" | "--memory" => {
                memory_mb = Some(parse_memory_mb(
                    args.next().ok_or("missing value for --memory")?,
                )?);
            }
            "--cpus" => {
                cpus = Some(parse_cpus(args.next().ok_or("missing value for --cpus")?)?);
            }
            "--disk-size" => {
                disk_size_mb = Some(parse_disk_size_mb(
                    args.next().ok_or("missing value for --disk-size")?,
                )?);
            }
            "--net" => net = Some(true),
            "--no-net" => net = Some(false),
            "--no-cache" => no_cache = true,
            "--force" => force = true,
            "-T" | "--timeout" => {
                timeout_secs = Some(parse_timeout_secs(
                    args.next().ok_or("missing value for --timeout")?,
                )?);
            }
            val if val.starts_with('-') => {
                return Err(format!("unknown build option `{val}`"));
            }
            val if !context_seen => {
                context = PathBuf::from(val);
                context_seen = true;
            }
            val => return Err(format!("unexpected argument `{val}`")),
        }
    }

    Ok(Action::Build {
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
    })
}

fn parse_matrix_copy(raw: &str) -> Result<cowsh_sdk::MatrixCopySpec, String> {
    let Some((host, guest)) = raw.split_once(':') else {
        return Err(format!(
            "invalid copy spec `{raw}`; expected HOST_PATH:GUEST_PATH"
        ));
    };
    if host.is_empty() || host.contains('\0') {
        return Err(format!("invalid host path in `--copy {raw}`"));
    }
    if !guest.starts_with('/') || guest.contains('\0') {
        return Err(format!(
            "guest path `{guest}` in `--copy {raw}` must be an absolute Linux path"
        ));
    }
    Ok(cowsh_sdk::MatrixCopySpec {
        host_path: PathBuf::from(host),
        guest_path: guest.to_owned(),
    })
}

pub fn help() -> &'static str {
    r#"cowsh — Copy-on-Write Linux microVM shell for Apple Silicon

USAGE:
    cowsh [OPTIONS] [-d DISTRO] [--auto-create] [-v HOST:GUEST[:ro]] [--persist] [-c COMMAND]
    cowsh build [-f COWFILE] [-t NAME] [--build-arg K=V] [--no-cache] [--force] [-m MB] [--cpus N] [--disk-size MB] [--net | --no-net] [-T SECS] [PATH]
    cowsh matrix [-d|--distro|-s LIST] [--copy HOST:GUEST] [--exclude PAT] [-w DIR] [-e KEY=VAL] [-j N] [--auto-create] [--fail-fast] [--net] [-T SECS] [-v] [--json] (-c CMD | -- CMD...)
    cowsh distro list|create DISTRO [NAME] [--disk-size MB] [-m MB] [--cpus N] [-f|--force]|use NAME|--reset|default [NAME|--reset]|rm NAME
    cowsh freeze [NAME] [--image OCI_REF] [--kernel PATH] [--initrd PATH] [--disk PATH | --disk-size MB] [-m MB] [--cpus N] [--net] [--net-allow RULE] [-p H:G] [-f|--force] [--from-running | --from-snapshot BASE] [-c COMMAND] [-T SECS]
    cowsh disk create PATH --size MB
    cowsh disk import SRC_DIR DEST.ext4 [--size MB]
    cowsh disk resize PATH --size MB
    cowsh disk discard PATH
    cowsh diff BASE CLONE [-p|--patch | --stat] [--json] [--commit | --discard] [--keep-clone]
    cowsh snapshot list|default [NAME|--reset]|inspect NAME|verify NAME|commit NAME CLONE [--keep-clone]|rm NAME
    cowsh cache info|prune
    cowsh shim add COMMAND [--as ALIAS] [-s|-d SNAPSHOT] [--guest-dir PATH] [--net] [--ro]
    cowsh shim list|rm ALIAS|path|exec ALIAS [-- ARGS...]
    cowsh ide up [PATH] [--name NAME] [-s|-d SNAPSHOT] [--port PORT] [--guest-dir PATH] [--ro] [--foreground] [--open vscode|cursor|zed]
    cowsh ide list|down NAME|--all|ssh-config [--install]
    cowsh apt|apk|dnf|flatpak install PACKAGE... [--persist | --ephemeral] [-s|-d SNAPSHOT] [--dir PATH] [--no-home] [--guest-home PATH] [--include-terminal] [--no-bundle]
    cowsh apt|apk|dnf|flatpak remove PACKAGE... [-s|-d SNAPSHOT]
    cowsh apt|apk|dnf|flatpak search QUERY [-s|-d SNAPSHOT]
    cowsh app sync [SNAPSHOT] [--persist | --ephemeral] [--dir PATH] [--only LIST] [--no-home] [--guest-home PATH] [--include-terminal] [--prune]
    cowsh app add COMMAND [--name NAME] [--as SLUG] [-s|-d SNAPSHOT] [--persist | --ephemeral] [--terminal | --gui | --no-gui] [--no-net] [--no-home] [--guest-home PATH] [--dir PATH]
    cowsh app list|launch SLUG [--x11|--wayland] [--no-sandbox] [--software-gl] [-v|--verbose] [-- ARGS...]
    cowsh app doctor SLUG | logs SLUG [-n N] [--clear] | repair SLUG|--all | reset SLUG | rm SLUG|--all
    cowsh pool start|status|stop [NAME] [--size N] [--foreground] [--json]
    cowsh pool exec [-s NAME] [--no-fallback] [-T SECS] [--trace-startup] (-c COMMAND | --batch)
    cowsh mcp
    cowsh skill install|update|list|remove|print [-a|--agent AGENT|all] [-g|--global | --all] [--dir|--project PATH] [--dry-run] [--force] [--json] [--ref|--reference]
    cowsh doctor
    cowsh update [VERSION] [--version TAG] [--refresh] [-f|--force]   (or `cowsh --update`)
    cowsh uninstall [-y|--yes] [--keep-data | --data-only]            (or `cowsh --uninstall`)
    cowsh bench [-n ITERS] [--pool] [--pool-matrix] [--raw-csv PATH]

OPTIONS:
    -s, --snapshot NAME   Snapshot to run (default: active default snapshot, initially `default`)
    -d, --distro NAME     Alias for `-s NAME` (run a frozen Linux distro snapshot)
    --auto-create         Auto-create a missing built-in distro snapshot on first run (e.g. `cowsh -d alpine --auto-create`)
    -c COMMAND            Run a command instead of an interactive shell
    --mount H:G[:ro]      Live-mount host directory H at guest path G over VirtIO-fs (zero-copy, works on thaw & --cold)
    -v, --volume H:G[:ro] Sync host directory H into guest path G via ext4 snapshot (writes sync back on exit unless :ro)
    --persist             Auto-commit disk changes back into the snapshot on clean (exit 0) exit
    --cold                Boot Linux for this run instead of using a snapshot
    --image OCI_REF       Pull a linux/arm64 OCI image (e.g. alpine:3.21) into a sparse ext4 disk on `freeze`
    --from-running        Boot (or attach disk), run interactive/scripted setup, then freeze RAM & disk
    --from-snapshot NAME  Thaw NAME, run setup/daemons, and freeze as a branched snapshot
    --disk PATH           Attach an ext4/ext2 disk image (with `--cold` or `freeze`)
    --disk-size MB        Create a fresh sparse ext4 disk image of MB MiB during `freeze`
    --keep-disk           Preserve the APFS `clonefile(2)` disk clone path on exit
    --exclude PAT         With `matrix`: exclude glob pattern when packing `--copy`
    -p, --patch           With `diff`: include unified text diffs for modified UTF-8 files
    --stat                With `diff`: print summary counts only
    --commit              With `diff`: commit the clone into the base snapshot via re-freeze
    --discard             With `diff`: delete the clone image after inspecting
    --keep-clone          With `snapshot commit` / `diff --commit`: keep `$COWSH_HOME/tmp` clone
    -k, --kernel PATH     ARM64 Linux Image for freeze
    --initrd PATH         Initramfs for freeze
    -m, --memory MB       Guest RAM size in MiB (default: 128; with `--cold`, `-v`, or non-branching `freeze`)
    --cpus N              Number of guest vCPUs (1..=8, default: 1; with `--cold`, `-v`, or non-branching `freeze`)
    --net                 Enable user-space NAT networking (`eth0` at 10.0.2.15, gateway 10.0.2.2)
    --gui                 Open Linux GUI apps in native macOS windows via built-in Wayland compositor (implies `--net`)
    --net-allow RULE      Restrict NAT egress to allowed domains/IPs/CIDRs (blocks LAN/metadata; implies `--net`)
    -p, --publish H:G     Forward host localhost port H to guest port G (implies `--net`)
    -T, --timeout SECS    Abort guest execution if it exceeds SECS seconds
    --trace-startup       Print phase-by-phase restore, exit, IPC hops, and memory fault timings to stderr
    -f, --force           Replace an existing snapshot atomically during freeze
    --no-home             Disable default read-write `$HOME` VirtIO-fs mount for GUI app launchers
    --guest-home PATH     Guest mount path for `$HOME` in GUI app launchers (default: `/host-home`)
    --include-terminal    Include terminal `.desktop` entries during app sync/install
    --size N              Number of pre-warmed workers in `cowsh pool start` (1..=64, default: 4 or COWSH_POOL_SIZE)
    --foreground          Run `cowsh pool start` or `cowsh ide up` in the foreground instead of daemonizing
    --json                Emit machine-readable JSON output
    --batch               Read newline-delimited commands from stdin over one persistent CLI client
    --no-fallback         Fail instead of falling back to direct thaw if the pool is unavailable/busy
    --pool                Include pooled warm execution measurements in `cowsh bench`
    --pool-matrix         Benchmark concurrency (1..16) across pool sizes (1..8) and report economics
    --raw-csv PATH        Write interleaved cold/thaw samples to a CSV file
    --refresh             With `update`: clear cached base kernel/initramfs and rebuild `default`
    --project PATH        Alias for `--dir PATH` in `cowsh skill`
    --reference           Alias for `--ref` in `cowsh skill print`
    -y, --yes             With `uninstall`: skip confirmation prompt
    --keep-data           With `uninstall`: remove binaries only and preserve $COWSH_HOME, app launchers, and SSH hooks
    --data-only           With `uninstall`: remove $COWSH_HOME, app launchers, SSH hooks, and temp files while keeping binaries
    -h, --help            Show this help

ENVIRONMENT:
    COWSH_HOME            Override state directory (default: ~/.cowsh)
    COWSH_KERNEL          Path to custom ARM64 Linux Image
    COWSH_INITRD          Path to custom initramfs cpio.gz
    COWSH_BASE_URL        Override base kernel/initramfs tarball URL
    COWSH_BASE_SHA256     Expected SHA-256 digest for COWSH_BASE_URL
    COWSH_RELEASE_URL     Override release mirror URL for `cowsh update`
    COWSH_UPDATE_PUBKEY   Optional PEM public key path for detached `.sig` verification on `cowsh update`
    COWSH_VERSION         Default target version tag for `cowsh update`
    COWSH_POOL_SIZE       Default worker pool size (1..=64)
    COWSH_NO_POOL         Disable automatic warm pool usage when set
    COWSH_BENCH_ITERS     Default iteration count for `cowsh bench` (1..=100000)
    COWSH_TRACE_STARTUP   Enable startup timing trace output when set
    COWSH_APPS_DIR        Override macOS `.app` launcher output directory
    COWSH_BOOTSTRAP       Internal non-clobbering bootstrap flag for snapshot creation
    COWSH_MCP_ALLOW_MOUNTS   Set to 0 to disable host mounts/copies in `cowsh mcp`
    COWSH_MCP_ALLOWED_ROOTS  Colon-separated host directory roots allowed for `cowsh mcp` mounts/copies
    COWSH_MCP_ALLOW_COMMIT   Set to 0 to disable `commit: true` in `cowsh_session_close`

Snapshots live under $COWSH_HOME or ~/.cowsh."#
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_vec(args: &[&str]) -> Result<Action, String> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parses_freeze_force_verify_and_bench_iters() {
        match parse_vec(&["--net", "-p", "8080:80", "-c", "curl http://10.0.2.2:80"]).unwrap() {
            Action::Run { net, publish, .. } => {
                assert!(net);
                assert_eq!(publish, vec![(8080, 80)]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["-p", "0:80", "-c", "ls"]).is_err());

        match parse_vec(&["freeze", "demo", "--force", "-m", "256", "--cpus", "4"]).unwrap() {
            Action::Freeze {
                name,
                memory_mb,
                cpus,
                force,
                ..
            } => {
                assert_eq!(name, "demo");
                assert_eq!(memory_mb, 256);
                assert_eq!(cpus, 4);
                assert!(force);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["freeze", "bad", "--cpus", "9"]).is_err());
        assert!(parse_vec(&["--cpus", "2", "-c", "nproc"]).is_err());
        assert!(parse_vec(&["--cold", "--cpus", "2", "-c", "nproc"]).is_ok());

        match parse_vec(&["snapshot", "verify", "default"]).unwrap() {
            Action::SnapshotVerify { name } => assert_eq!(name, "default"),
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["bench", "-n", "50", "--pool", "--pool-matrix"]).unwrap() {
            Action::Bench {
                iterations,
                pool,
                pool_matrix,
                raw_csv,
            } => {
                assert_eq!(iterations, 50);
                assert!(pool);
                assert!(pool_matrix);
                assert!(raw_csv.is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["bench", "--raw-csv", "samples.csv"]).unwrap() {
            Action::Bench { raw_csv, .. } => {
                assert_eq!(raw_csv, Some(PathBuf::from("samples.csv")));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["bench", "--pool-matrix", "--raw-csv", "samples.csv"]).is_err());

        match parse_vec(&["pool", "start", "demo", "--size", "6", "--foreground"]).unwrap() {
            Action::PoolStart {
                snapshot,
                size,
                foreground,
            } => {
                assert_eq!(snapshot.as_deref(), Some("demo"));
                assert_eq!(size, 6);
                assert!(foreground);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "status", "-s", "demo", "--json"]).unwrap() {
            Action::PoolStatus { snapshot, json } => {
                assert_eq!(snapshot.as_deref(), Some("demo"));
                assert!(json);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "exec", "-s", "demo", "--no-fallback", "--batch"]).unwrap() {
            Action::PoolExec {
                snapshot,
                batch,
                no_fallback,
                command,
                ..
            } => {
                assert_eq!(snapshot.as_deref(), Some("demo"));
                assert!(batch);
                assert!(no_fallback);
                assert!(command.is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "stop"]).unwrap() {
            Action::PoolStop { snapshot } => assert_eq!(snapshot, None),
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["-T", "2.5", "--trace-startup", "-c", "true"]).unwrap() {
            Action::Run {
                timeout_secs,
                trace_startup,
                ..
            } => {
                assert_eq!(timeout_secs, Some(2.5));
                assert!(trace_startup);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&[
            "freeze",
            "--from-running",
            "pydev",
            "--from-snapshot",
            "base",
            "-c",
            "echo setup",
            "--force",
        ])
        .unwrap()
        {
            Action::Freeze {
                name,
                force,
                from_running,
                from_snapshot,
                command,
                ..
            } => {
                assert_eq!(name, "pydev");
                assert!(force);
                assert!(from_running);
                assert_eq!(from_snapshot.as_deref(), Some("base"));
                assert_eq!(command.as_deref(), Some("echo setup"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["freeze", "bad", "-c", "echo no"]).is_err());
        assert!(
            parse_vec(&[
                "freeze",
                "bad",
                "--from-snapshot",
                "base",
                "--disk-size",
                "64"
            ])
            .is_err()
        );

        match parse_vec(&["freeze", "pydev", "--disk-size", "256"]).unwrap() {
            Action::Freeze {
                name, disk_size_mb, ..
            } => {
                assert_eq!(name, "pydev");
                assert_eq!(disk_size_mb, Some(256));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["freeze", "bad", "--disk", "a.ext4", "--disk-size", "64"]).is_err());

        match parse_vec(&["disk", "create", "/tmp/test.ext4", "--size", "128"]).unwrap() {
            Action::DiskCreate { path, size_mb } => {
                assert_eq!(path, PathBuf::from("/tmp/test.ext4"));
                assert_eq!(size_mb, 128);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["--cold", "--disk", "/tmp/test.ext4", "-c", "ls"]).unwrap() {
            Action::Run { cold, disk, .. } => {
                assert!(cold);
                assert_eq!(disk, Some(PathBuf::from("/tmp/test.ext4")));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["--disk", "/tmp/test.ext4", "-c", "ls"]).is_err());
        assert!(parse_vec(&["--cold", "--keep-disk", "-c", "ls"]).is_err());

        match parse_vec(&["--update"]).unwrap() {
            Action::Update {
                version,
                force,
                refresh,
            } => {
                assert_eq!(version, "latest");
                assert!(!force);
                assert!(!refresh);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["update", "--version", "v0.2.0", "--refresh", "-f"]).unwrap() {
            Action::Update {
                version,
                force,
                refresh,
            } => {
                assert_eq!(version, "v0.2.0");
                assert!(force);
                assert!(refresh);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["--uninstall", "--yes", "--keep-data"]).unwrap() {
            Action::Uninstall {
                yes,
                keep_data,
                data_only,
            } => {
                assert!(yes);
                assert!(keep_data);
                assert!(!data_only);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["uninstall", "-y", "--data-only"]).unwrap() {
            Action::Uninstall {
                yes,
                keep_data,
                data_only,
            } => {
                assert!(yes);
                assert!(!keep_data);
                assert!(data_only);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["uninstall", "--keep-data", "--data-only"]).is_err());
        assert!(parse_vec(&["-s", "default", "--update"]).is_err());

        match parse_vec(&["diff", "blkdev", "/tmp/clone.ext4", "--patch", "--commit"]).unwrap() {
            Action::Diff {
                base,
                clone,
                patch,
                commit,
                ..
            } => {
                assert_eq!(base, "blkdev");
                assert_eq!(clone, PathBuf::from("/tmp/clone.ext4"));
                assert!(patch);
                assert!(commit);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["diff", "a", "b", "--commit", "--discard"]).is_err());

        match parse_vec(&[
            "snapshot",
            "commit",
            "blkdev",
            "/tmp/c.ext4",
            "--keep-clone",
        ])
        .unwrap()
        {
            Action::SnapshotCommit {
                name,
                clone,
                keep_clone,
            } => {
                assert_eq!(name, "blkdev");
                assert_eq!(clone, PathBuf::from("/tmp/c.ext4"));
                assert!(keep_clone);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["disk", "discard", "/tmp/c.ext4"]).unwrap() {
            Action::DiskDiscard { path } => assert_eq!(path, PathBuf::from("/tmp/c.ext4")),
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn parses_volume_oci_disk_import_resize_and_mcp() {
        match parse_vec(&["-v", "/tmp/proj:/workspace", "-c", "ls"]).unwrap() {
            Action::Run { volume, .. } => {
                assert_eq!(
                    volume,
                    Some(VolumeMount {
                        host_path: PathBuf::from("/tmp/proj"),
                        guest_path: "/workspace".into(),
                        read_only: false,
                    })
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["--volume", "/tmp/proj:/app:ro", "-c", "ls"]).unwrap() {
            Action::Run { volume, .. } => {
                assert_eq!(
                    volume,
                    Some(VolumeMount {
                        host_path: PathBuf::from("/tmp/proj"),
                        guest_path: "/app".into(),
                        read_only: true,
                    })
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["-v", "/tmp/proj:relative", "-c", "ls"]).is_err());
        assert!(parse_vec(&["-v", "/tmp/proj:/app:bogus", "-c", "ls"]).is_err());
        assert!(parse_vec(&["-v", "/tmp/a:/a", "-v", "/tmp/b:/b", "-c", "ls"]).is_err());
        assert!(parse_vec(&["-v", "/tmp/a:/a", "--disk", "d.ext4", "--cold"]).is_err());
        match parse_vec(&["--mount", "/tmp/proj:/work:ro", "-c", "ls"]).unwrap() {
            Action::Run { mount, .. } => {
                assert_eq!(
                    mount,
                    Some(VolumeMount {
                        host_path: PathBuf::from("/tmp/proj"),
                        guest_path: "/work".into(),
                        read_only: true,
                    })
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["--mount", "/tmp/a:/a", "--mount", "/tmp/b:/b"]).is_err());

        match parse_vec(&[
            "freeze",
            "alp",
            "--image",
            "alpine:3.20",
            "--disk-size",
            "128",
        ])
        .unwrap()
        {
            Action::Freeze {
                name,
                image,
                disk_size_mb,
                ..
            } => {
                assert_eq!(name, "alp");
                assert_eq!(image.as_deref(), Some("alpine:3.20"));
                assert_eq!(disk_size_mb, Some(128));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(
            parse_vec(&[
                "freeze",
                "bad",
                "--image",
                "alpine:3.20",
                "--disk",
                "d.ext4"
            ])
            .is_err()
        );

        match parse_vec(&[
            "disk",
            "import",
            "/tmp/src",
            "/tmp/out.ext4",
            "--size",
            "64",
        ])
        .unwrap()
        {
            Action::DiskImport {
                src_dir,
                dest_path,
                size_mb,
            } => {
                assert_eq!(src_dir, PathBuf::from("/tmp/src"));
                assert_eq!(dest_path, PathBuf::from("/tmp/out.ext4"));
                assert_eq!(size_mb, Some(64));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["disk", "resize", "/tmp/out.ext4", "--size", "256"]).unwrap() {
            Action::DiskResize { path, size_mb } => {
                assert_eq!(path, PathBuf::from("/tmp/out.ext4"));
                assert_eq!(size_mb, 256);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(matches!(parse_vec(&["mcp"]).unwrap(), Action::Mcp));
        match parse_vec(&[
            "skill",
            "install",
            "-g",
            "-a",
            "claude-code,cursor",
            "--dry-run",
            "--json",
        ])
        .unwrap()
        {
            Action::SkillInstall {
                agents,
                global,
                project_dir,
                dry_run,
                force,
                json,
            } => {
                assert_eq!(agents, vec!["claude-code", "cursor"]);
                assert!(global);
                assert!(project_dir.is_none());
                assert!(dry_run);
                assert!(!force);
                assert!(json);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["skill", "install", "--global", "--dir", "/tmp"]).is_err());
        assert!(parse_vec(&["skill", "list", "--global", "--all"]).is_err());
        assert!(matches!(
            parse_vec(&["skill", "--help"]).unwrap(),
            Action::SkillHelp
        ));
        assert!(matches!(
            parse_vec(&["skill", "update", "--all", "--dry-run"]).unwrap(),
            Action::SkillUpdate {
                all_scopes: true,
                dry_run: true,
                ..
            }
        ));
        assert!(matches!(
            parse_vec(&["skills", "list", "--global", "--json"]).unwrap(),
            Action::SkillList {
                global: true,
                json: true,
                ..
            }
        ));
        assert!(matches!(
            parse_vec(&["skill", "print"]).unwrap(),
            Action::SkillPrint {
                reference: false,
                all: false
            }
        ));
        assert!(matches!(
            parse_vec(&["skill", "print", "--ref"]).unwrap(),
            Action::SkillPrint {
                reference: true,
                all: false
            }
        ));
        assert!(parse_vec(&["skill", "print", "--ref", "--all"]).is_err());

        assert!(matches!(
            parse_vec(&["distro", "list"]).unwrap(),
            Action::DistroList
        ));
        match parse_vec(&[
            "distro",
            "create",
            "ubuntu",
            "devbox",
            "--memory",
            "1024",
            "--disk-size",
            "8192",
            "--cpus",
            "4",
            "--force",
        ])
        .unwrap()
        {
            Action::DistroCreate {
                distro,
                name,
                memory_mb,
                disk_size_mb,
                cpus,
                force,
            } => {
                assert_eq!(distro, "ubuntu");
                assert_eq!(name.as_deref(), Some("devbox"));
                assert_eq!(memory_mb, Some(1024));
                assert_eq!(disk_size_mb, Some(8192));
                assert_eq!(cpus, 4);
                assert!(force);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["distro", "rm", "devbox"]).unwrap() {
            Action::DistroRemove { name } => assert_eq!(name, "devbox"),
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["-d", "ubuntu", "--persist", "--net", "-c", "apt-get update"]).unwrap() {
            Action::Run {
                snapshot,
                persist,
                net,
                ..
            } => {
                assert_eq!(snapshot.as_deref(), Some("ubuntu"));
                assert!(persist);
                assert!(net);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["-c", "uname -a"]).unwrap() {
            Action::Run { snapshot, .. } => assert_eq!(snapshot, None),
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["distro", "use", "ubuntu"]).unwrap() {
            Action::SnapshotDefault { name, reset } => {
                assert_eq!(name.as_deref(), Some("ubuntu"));
                assert!(!reset);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["distro", "use", "--reset"]).unwrap() {
            Action::SnapshotDefault { name, reset } => {
                assert_eq!(name, None);
                assert!(reset);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["snapshot", "default"]).unwrap() {
            Action::SnapshotDefault { name, reset } => {
                assert_eq!(name, None);
                assert!(!reset);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["distro", "use"]).is_err());
        assert!(parse_vec(&["snapshot", "default", "ubuntu", "--reset"]).is_err());
        assert!(parse_vec(&["--persist", "--keep-disk", "-c", "true"]).is_err());
        assert!(parse_vec(&["--persist", "--cold", "-c", "true"]).is_err());
        match parse_vec(&["-d", "alpine", "--auto-create", "-c", "true"]).unwrap() {
            Action::Run {
                snapshot,
                auto_create,
                ..
            } => {
                assert_eq!(snapshot.as_deref(), Some("alpine"));
                assert!(auto_create);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["-d", "alpine", "--auto-create", "--cold", "-c", "true"]).is_err());
    }

    #[test]
    fn parses_matrix_options_and_commands() {
        match parse_vec(&[
            "matrix",
            "-d",
            "alpine,ubuntu",
            "-s",
            "debian",
            "-j",
            "3",
            "--copy",
            ".:/work",
            "--exclude",
            "target",
            "-w",
            "/work",
            "-e",
            "CI=1",
            "--auto-create",
            "--fail-fast",
            "--net",
            "-T",
            "15",
            "--json",
            "--",
            "./test.sh",
            "--flag",
            "hello world",
        ])
        .unwrap()
        {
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
            } => {
                assert_eq!(targets, vec!["alpine", "ubuntu", "debian"]);
                assert_eq!(command, "'./test.sh' '--flag' 'hello world'");
                assert_eq!(jobs, 3);
                assert!(fail_fast);
                assert!(auto_create);
                assert!(net);
                assert_eq!(timeout_secs, Some(15.0));
                assert_eq!(
                    copy,
                    Some(cowsh_sdk::MatrixCopySpec {
                        host_path: PathBuf::from("."),
                        guest_path: "/work".into(),
                    })
                );
                assert_eq!(excludes, vec!["target"]);
                assert_eq!(workdir.as_deref(), Some("/work"));
                assert_eq!(env, vec!["CI=1"]);
                assert!(!verbose);
                assert!(json);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["matrix", "-d", "alpine", "--", "uname -a && id"]).unwrap() {
            Action::Matrix { command, .. } => assert_eq!(command, "uname -a && id"),
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["matrix", "-d", "alpine", "-c", "echo hi"]).unwrap() {
            Action::Matrix { command, .. } => assert_eq!(command, "echo hi"),
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["matrix", "-d", "alpine"]).is_err());
        // Empty targets are allowed at parse time so Cowfile MATRIX fallback can supply them.
        assert!(matches!(
            parse_vec(&["matrix", "--", "true"]).unwrap(),
            Action::Matrix { targets, .. } if targets.is_empty()
        ));
        assert!(parse_vec(&["matrix", "-d", "alpine", "-c", "a", "--", "b"]).is_err());
        assert!(parse_vec(&["matrix", "-d", "alpine", "-w", "rel", "--", "true"]).is_err());
        assert!(parse_vec(&["matrix", "-d", "alpine", "-e", "NOEQUALS", "--", "true"]).is_err());

        match parse_vec(&[
            "build",
            "-f",
            "Dockerfile",
            "-t",
            "myapp",
            "--build-arg",
            "PY=3.12",
            "--no-cache",
            "--force",
            "-m",
            "512",
            "--cpus",
            "2",
            "--disk-size",
            "2048",
            "--no-net",
            "./app",
        ])
        .unwrap()
        {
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
                ..
            } => {
                assert_eq!(file, Some(PathBuf::from("Dockerfile")));
                assert_eq!(context, PathBuf::from("./app"));
                assert_eq!(tag.as_deref(), Some("myapp"));
                assert_eq!(build_args, vec![("PY".into(), "3.12".into())]);
                assert_eq!(memory_mb, Some(512));
                assert_eq!(cpus, Some(2));
                assert_eq!(disk_size_mb, Some(2048));
                assert_eq!(net, Some(false));
                assert!(no_cache);
                assert!(force);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["build", "--build-arg", "NOEQUALS"]).is_err());
    }

    #[test]
    fn parses_net_allow_and_cache_commands() {
        match parse_vec(&[
            "--net-allow",
            "pypi.org,*.github.com",
            "--net-allow",
            "1.1.1.1",
            "-c",
            "curl https://pypi.org",
        ])
        .unwrap()
        {
            Action::Run { net, net_allow, .. } => {
                assert!(net);
                assert_eq!(net_allow, vec!["pypi.org", "*.github.com", "1.1.1.1"]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(matches!(
            parse_vec(&["cache", "info"]).unwrap(),
            Action::CacheInfo
        ));
        assert!(matches!(
            parse_vec(&["cache", "prune"]).unwrap(),
            Action::CachePrune
        ));
        assert!(parse_vec(&["cache"]).is_err());
        assert!(parse_vec(&["cache", "bogus"]).is_err());

        match parse_vec(&[
            "shim",
            "add",
            "gcc",
            "--as",
            "lgcc",
            "-d",
            "debian",
            "--guest-dir",
            "/src",
            "--net",
            "--ro",
        ])
        .unwrap()
        {
            Action::ShimAdd {
                command,
                alias,
                snapshot,
                guest_dir,
                net,
                read_only,
            } => {
                assert_eq!(command, "gcc");
                assert_eq!(alias.as_deref(), Some("lgcc"));
                assert_eq!(snapshot.as_deref(), Some("debian"));
                assert_eq!(guest_dir, "/src");
                assert!(net);
                assert!(read_only);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(matches!(
            parse_vec(&["shim", "list"]).unwrap(),
            Action::ShimList
        ));
        assert!(matches!(
            parse_vec(&["shim", "path"]).unwrap(),
            Action::ShimPath
        ));
        match parse_vec(&["shim", "rm", "lgcc"]).unwrap() {
            Action::ShimRemove { alias } => assert_eq!(alias, "lgcc"),
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["shim", "exec", "lgcc", "--", "-O2", "main.c"]).unwrap() {
            Action::ShimExec { alias, args } => {
                assert_eq!(alias, "lgcc");
                assert_eq!(args, vec!["-O2", "main.c"]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["shim"]).is_err());
        assert!(parse_vec(&["shim", "add"]).is_err());

        match parse_vec(&[
            "ide",
            "up",
            "/tmp/repo",
            "--name",
            "repo",
            "-d",
            "debian",
            "--port",
            "22220",
            "--open",
            "cursor",
        ])
        .unwrap()
        {
            Action::IdeUp {
                host_path,
                name,
                snapshot,
                port,
                guest_dir,
                read_only,
                foreground,
                open,
            } => {
                assert_eq!(host_path, PathBuf::from("/tmp/repo"));
                assert_eq!(name.as_deref(), Some("repo"));
                assert_eq!(snapshot.as_deref(), Some("debian"));
                assert_eq!(port, Some(22220));
                assert_eq!(guest_dir, "/work");
                assert!(!read_only);
                assert!(!foreground);
                assert_eq!(open.as_deref(), Some("cursor"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(matches!(
            parse_vec(&["ide", "list"]).unwrap(),
            Action::IdeList
        ));
        assert!(matches!(
            parse_vec(&["ide", "down", "--all"]).unwrap(),
            Action::IdeDown {
                name: None,
                all: true
            }
        ));
        assert!(matches!(
            parse_vec(&["ide", "ssh-config", "--install"]).unwrap(),
            Action::IdeSshConfig { install: true }
        ));
        assert!(parse_vec(&["ide", "down"]).is_err());
        assert!(parse_vec(&["ide", "up", "--open", "notepad"]).is_err());

        match parse_vec(&["--gui", "-c", "xclock"]).unwrap() {
            Action::Run { gui, net, .. } => {
                assert!(gui);
                assert!(net);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&[
            "app",
            "sync",
            "debian",
            "--only",
            "firefox,gimp",
            "--include-terminal",
            "--prune",
            "--ephemeral",
            "--dir",
            "/tmp/apps",
        ])
        .unwrap()
        {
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
                assert_eq!(snapshot.as_deref(), Some("debian"));
                assert_eq!(dir, Some(PathBuf::from("/tmp/apps")));
                assert_eq!(only, vec!["firefox", "gimp"]);
                assert!(include_terminal);
                assert!(prune);
                assert!(!persist);
                assert!(mount_home);
                assert_eq!(guest_home, "/host-home");
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&[
            "app", "add", "xclock", "--name", "XClock", "--as", "xclock", "-d", "debian",
            "--no-gui", "--no-net",
        ])
        .unwrap()
        {
            Action::AppAdd {
                command,
                name,
                slug,
                snapshot,
                gui,
                net,
                terminal,
                persist,
                ..
            } => {
                assert_eq!(command, "xclock");
                assert_eq!(name.as_deref(), Some("XClock"));
                assert_eq!(slug.as_deref(), Some("xclock"));
                assert_eq!(snapshot.as_deref(), Some("debian"));
                assert!(!gui);
                assert!(!net);
                assert!(!terminal);
                assert!(persist);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["app", "launch", "xclock", "--", "-digital"]).unwrap() {
            Action::AppLaunch {
                slug,
                args,
                backend,
                no_sandbox,
                software_gl,
                verbose,
            } => {
                assert_eq!(slug, "xclock");
                assert_eq!(args, vec!["-digital"]);
                assert_eq!(backend, cowsh_sdk::AppBackend::Auto);
                assert!(!no_sandbox);
                assert!(!software_gl);
                assert!(!verbose);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&[
            "app",
            "launch",
            "chromium",
            "--x11",
            "--no-sandbox",
            "--software-gl",
            "-v",
            "--",
            "https://example.com",
        ])
        .unwrap()
        {
            Action::AppLaunch {
                slug,
                args,
                backend,
                no_sandbox,
                software_gl,
                verbose,
            } => {
                assert_eq!(slug, "chromium");
                assert_eq!(args, vec!["https://example.com"]);
                assert_eq!(backend, cowsh_sdk::AppBackend::X11);
                assert!(no_sandbox);
                assert!(software_gl);
                assert!(verbose);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["app", "launch", "xclock", "--x11", "--wayland"]).is_err());
        match parse_vec(&["app", "doctor", "firefox"]).unwrap() {
            Action::AppDoctor { slug } => assert_eq!(slug, "firefox"),
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["app", "logs", "firefox", "-n", "40"]).unwrap() {
            Action::AppLogs { slug, lines, clear } => {
                assert_eq!(slug, "firefox");
                assert_eq!(lines, 40);
                assert!(!clear);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["app", "logs", "firefox", "--clear"]).unwrap() {
            Action::AppLogs { slug, clear, .. } => {
                assert_eq!(slug, "firefox");
                assert!(clear);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["app", "repair", "--all"]).unwrap() {
            Action::AppRepair {
                slug: None,
                all: true,
            } => {}
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["app", "repair"]).is_err());
        match parse_vec(&["app", "reset", "firefox"]).unwrap() {
            Action::AppReset { slug } => assert_eq!(slug, "firefox"),
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(matches!(
            parse_vec(&["app", "list"]).unwrap(),
            Action::AppList
        ));
        assert!(matches!(
            parse_vec(&["app", "rm", "--all"]).unwrap(),
            Action::AppRemove {
                slug: None,
                all: true
            }
        ));
        assert!(parse_vec(&["app", "rm"]).is_err());
        assert!(parse_vec(&["app", "sync", "--persist", "--ephemeral"]).is_err());

        match parse_vec(&["apt", "install", "firefox", "gimp"]).unwrap() {
            Action::PkgInstall {
                manager,
                packages,
                snapshot,
                persist,
                no_bundle,
                ..
            } => {
                assert_eq!(manager, PkgManager::Apt);
                assert_eq!(packages, vec!["firefox", "gimp"]);
                assert_eq!(snapshot, None);
                assert!(persist);
                assert!(!no_bundle);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&[
            "apk",
            "install",
            "firefox",
            "--ephemeral",
            "-d",
            "alpine",
            "--no-bundle",
        ])
        .unwrap()
        {
            Action::PkgInstall {
                manager,
                packages,
                snapshot,
                persist,
                no_bundle,
                ..
            } => {
                assert_eq!(manager, PkgManager::Apk);
                assert_eq!(packages, vec!["firefox"]);
                assert_eq!(snapshot.as_deref(), Some("alpine"));
                assert!(!persist);
                assert!(no_bundle);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["flatpak", "install", "org.gimp.GIMP"]).unwrap() {
            Action::PkgInstall {
                manager, packages, ..
            } => {
                assert_eq!(manager, PkgManager::Flatpak);
                assert_eq!(packages, vec!["org.gimp.GIMP"]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["dnf", "remove", "inkscape", "-d", "fedora"]).unwrap() {
            Action::PkgRemove {
                manager,
                packages,
                snapshot,
            } => {
                assert_eq!(manager, PkgManager::Dnf);
                assert_eq!(packages, vec!["inkscape"]);
                assert_eq!(snapshot.as_deref(), Some("fedora"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match parse_vec(&["apt", "search", "blender"]).unwrap() {
            Action::PkgSearch {
                manager,
                query,
                snapshot,
            } => {
                assert_eq!(manager, PkgManager::Apt);
                assert_eq!(query, vec!["blender"]);
                assert_eq!(snapshot, None);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(parse_vec(&["apt", "install", "firefox", "--persist", "--ephemeral"]).is_err());
        assert!(parse_vec(&["apt", "install"]).is_err());
        assert!(parse_vec(&["apt", "install", "--", "-evil"]).is_err());
        assert!(parse_vec(&["snap", "install", "firefox"]).is_err());
    }

    #[test]
    fn rejects_invalid_flags_and_edge_cases() {
        assert!(parse_vec(&["--net-allow", "", "-c", "true"]).is_err());
        assert!(parse_vec(&["--net-allow", " , ", "-c", "true"]).is_err());
        assert!(parse_vec(&["--net-allow", "a.com,", "-c", "true"]).is_err());
        assert!(parse_vec(&["freeze", "x", "--net-allow", ""]).is_err());
        assert!(parse_vec(&["-v", "/tmp/a:/a", "--mount", "/tmp/b:/b"]).is_err());
        assert!(parse_vec(&["-s", "ubuntu", "--cold"]).is_err());
        assert!(parse_vec(&["-m", "256", "-c", "true"]).is_err());
        assert!(parse_vec(&["freeze", "b", "--from-snapshot", "a", "-m", "256"]).is_err());
        assert!(parse_vec(&["app", "add", "xclock", "--terminal", "--gui"]).is_err());
        assert!(parse_vec(&["app", "logs", "xclock", "--lines", "0"]).is_err());
        assert!(parse_vec(&["diff", "a", "b", "--patch", "--stat"]).is_err());
        assert!(parse_vec(&["diff", "a", "b", "--keep-clone"]).is_err());
        assert!(parse_vec(&["build", "--build-arg", "=foo"]).is_err());
        assert!(parse_vec(&["skill", "install", "--dir", ""]).is_err());
        assert!(parse_vec(&["matrix", "-d", "alpine", "-e", "1BAD=x", "--", "true"]).is_err());
        assert!(parse_vec(&["__pool-coordinator", "--ready-fd", "-1"]).is_err());
        assert!(matches!(
            parse_vec(&["app", "reset", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["distro", "rm", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["snapshot", "rm", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["snapshot", "inspect", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["snapshot", "verify", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["shim", "rm", "--help"]).unwrap(),
            Action::Help
        ));
        assert!(matches!(
            parse_vec(&["shim", "exec", "--help"]).unwrap(),
            Action::Help
        ));

        // Flags after positional passthrough argument in `app launch` stay passthrough.
        match parse_vec(&["app", "launch", "mytool", "file.txt", "-v"]).unwrap() {
            Action::AppLaunch { args, verbose, .. } => {
                assert!(!verbose);
                assert_eq!(args, vec!["file.txt", "-v"]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
