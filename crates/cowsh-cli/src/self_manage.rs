use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use cowsh_sdk::fetch::{self, StagingCleanup, inspect_tar_archive, verify_sha256_file};
use cowsh_sdk::is_plain_default_snapshot_dir;
use cowsh_sdk::store::Store;
use cowsh_sdk::{app, ide, pool};

const MAX_RELEASE_DOWNLOAD_BYTES: u64 = 134_217_728;
const MAX_SHA_FILE_BYTES: u64 = 4096;
const MAX_PROBE_BYTES: u64 = 1_048_576;
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const RELEASE_REPO_URL: &str = "https://github.com/suhaibbinyounis/cowsh/releases";
pub(crate) const ENTITLEMENTS_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.hypervisor</key>
    <true/>
</dict>
</plist>
"#;

pub fn update(
    store: &Store,
    version: &str,
    force: bool,
    refresh: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !cfg!(target_os = "macos") || !cfg!(target_arch = "aarch64") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cowsh self-update supports macOS on Apple Silicon (arm64) only",
        )
        .into());
    }
    validate_release_tag(version)?;

    let raw_exe = std::env::current_exe()?;
    let target_exe = raw_exe.canonicalize().unwrap_or_else(|_| raw_exe.clone());
    if classify_binary_origin(&raw_exe, &target_exe, cargo_bin_dir().as_deref())
        == BinaryOrigin::HomebrewCellar
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cowsh is installed via Homebrew; update it with `brew upgrade cowsh`",
        )
        .into());
    }

    let custom_base = std::env::var("COWSH_RELEASE_URL")
        .ok()
        .map(|s| s.trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty());

    let resolved_tag = if custom_base.is_none() && version == "latest" {
        eprintln!("Checking latest cowsh release...");
        probe_latest_release_tag(RELEASE_REPO_URL)?
    } else {
        None
    };

    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let target_version = resolved_tag.as_deref().unwrap_or(version);
    if !force
        && custom_base.is_none()
        && target_version != "latest"
        && target_version == current_tag
    {
        println!("cowsh {current_tag} is already up to date.");
        post_update_refresh(store, &target_exe, refresh)?;
        return Ok(());
    }

    let (asset_url, sha_url, display_target) = resolve_asset_urls(
        custom_base.as_deref().unwrap_or(RELEASE_REPO_URL),
        custom_base.is_some(),
        target_version,
    );
    let allow_local_custom = custom_base.is_some();

    let work_dir = create_private_temp_dir("cowsh-update")?;
    let _cleanup = StagingCleanup(work_dir.clone());

    let archive = work_dir.join("cowsh-darwin-arm64.tar.gz");
    let sha_file = work_dir.join("cowsh-darwin-arm64.tar.gz.sha256");

    eprintln!("Downloading cowsh ({display_target}) from {asset_url}...");
    download_file(&asset_url, &archive, true, allow_local_custom)?;
    eprintln!("Downloading SHA-256 checksum...");
    download_file(&sha_url, &sha_file, false, allow_local_custom)?;

    eprintln!("Verifying SHA-256 checksum and archive contents...");
    let sha_contents = read_bounded_string(&sha_file, MAX_SHA_FILE_BYTES)?;
    let expected_sha = parse_release_sha256(&sha_contents)?;
    verify_sha256_file(&archive, &expected_sha)?;
    verify_optional_signature(&asset_url, &archive, &work_dir, allow_local_custom)?;
    inspect_tar_archive(&archive, &[".", "cowsh", "entitlements.plist"], &["cowsh"])?;

    eprintln!("Extracting and signing cowsh binary...");
    let extract_dir = work_dir.join("extract");
    DirBuilder::new()
        .recursive(false)
        .mode(0o700)
        .create(&extract_dir)?;
    let tar_status = Command::new("/usr/bin/tar")
        .args(["--no-same-owner", "--no-same-permissions", "-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&extract_dir)
        .status()?;
    if !tar_status.success() {
        return Err(io::Error::other(format!(
            "tar failed extracting release archive ({tar_status})"
        ))
        .into());
    }

    let staged_bin = extract_dir.join("cowsh");
    let bin_meta = fs::symlink_metadata(&staged_bin)?;
    if !bin_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extracted cowsh binary is missing or is a symlink",
        )
        .into());
    }

    let entitlements_path = resolve_staged_entitlements(&extract_dir, &work_dir)?;
    fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755))?;
    strip_quarantine_best_effort(&staged_bin);
    sign_and_verify(&staged_bin, &entitlements_path, false)?;

    eprintln!("Installing cowsh to {}...", target_exe.display());
    let stopped = pool::stop_all_running(store)?;
    if !stopped.is_empty() {
        eprintln!("Stopped worker pool(s): {}", stopped.join(", "));
    }
    install_binary_atomically(&staged_bin, &entitlements_path, &target_exe)?;
    println!("Updated cowsh at {}", target_exe.display());

    post_update_refresh(store, &target_exe, refresh)?;
    Ok(())
}

const RUNTIME_TEMP_PREFIXES: &[&str] = &[
    "cowsh-oci-",
    "cowsh-update-",
    "cowsh-resize-stage-",
    "cowsh-disk-",
    "cowsh-cowfile-copy-",
    "cowsh-entitlements-",
];

const HOMEBREW_TAP: &str = "suhaibbinyounis/tap";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryOrigin {
    HomebrewCellar,
    CargoBin,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryTarget {
    path: PathBuf,
    canon: PathBuf,
    delete_canon: bool,
    aliases: Vec<PathBuf>,
    origin: BinaryOrigin,
}

fn include_default_apps_dir(store: &Store) -> bool {
    if std::env::var_os("COWSH_APPS_DIR").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    let default_root = PathBuf::from(home).join(".cowsh");
    if store.root() == default_root {
        return true;
    }
    matches!(
        (fs::canonicalize(store.root()), fs::canonicalize(&default_root)),
        (Ok(a), Ok(b)) if a == b
    )
}

fn user_ssh_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| PathBuf::from(home).join(".ssh/config"))
}

fn is_default_cowsh_home(store: &Store) -> bool {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return false;
    };
    let default_root = PathBuf::from(home).join(".cowsh");
    if store.root() == default_root {
        return true;
    }
    matches!(
        (fs::canonicalize(store.root()), fs::canonicalize(&default_root)),
        (Ok(a), Ok(b)) if a == b
    )
}

fn ssh_include_targets(store: &Store) -> Vec<PathBuf> {
    let raw = ide::ssh_config_path(store);
    let mut targets = vec![raw.clone()];
    if let Ok(canon) = fs::canonicalize(&raw)
        && !targets.contains(&canon)
    {
        targets.push(canon);
    } else if let Ok(canon_root) = fs::canonicalize(store.root()) {
        let alt = canon_root.join("ide/ssh_config");
        if !targets.contains(&alt) {
            targets.push(alt);
        }
    }
    if is_default_cowsh_home(store) {
        let tilde = PathBuf::from("~/.cowsh/ide/ssh_config");
        if !targets.contains(&tilde) {
            targets.push(tilde);
        }
    }
    targets
}

fn path_contains_shims_dir(shims_dir: &Path) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let shims_canon = fs::canonicalize(shims_dir).ok();
    std::env::split_paths(&path_var).any(|p| {
        if p == shims_dir {
            return true;
        }
        if let Some(ref sc) = shims_canon
            && let Ok(pc) = fs::canonicalize(&p)
        {
            return pc == *sc;
        }
        false
    })
}

fn runtime_temp_roots() -> Vec<PathBuf> {
    let primary = std::env::temp_dir();
    let mut roots = vec![primary.clone()];
    let primary_canon = fs::canonicalize(&primary).unwrap_or(primary);
    let slash_tmp = PathBuf::from("/tmp");
    if slash_tmp.is_dir() {
        let slash_canon = fs::canonicalize(&slash_tmp).unwrap_or_else(|_| slash_tmp.clone());
        if slash_canon != primary_canon {
            roots.push(slash_tmp);
        }
    }
    roots
}

fn cargo_bin_dir() -> Option<PathBuf> {
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(cargo_home).join("bin"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".cargo/bin"))
}

fn local_bin_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/bin"))
}

fn classify_binary_origin(path: &Path, canon: &Path, cargo_bin: Option<&Path>) -> BinaryOrigin {
    if canon.to_string_lossy().contains("/Cellar/cowsh/")
        || path.to_string_lossy().contains("/Cellar/cowsh/")
    {
        return BinaryOrigin::HomebrewCellar;
    }
    if let Some(cb) = cargo_bin {
        let cb_canon = fs::canonicalize(cb).unwrap_or_else(|_| cb.to_path_buf());
        if path.parent() == Some(cb)
            || canon.parent() == Some(cb)
            || path.parent() == Some(cb_canon.as_path())
            || canon.parent() == Some(cb_canon.as_path())
        {
            return BinaryOrigin::CargoBin;
        }
    }
    BinaryOrigin::Standalone
}

fn is_executable_or_symlink(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::metadata(path)
            .map(|target| target.is_file() && (target.permissions().mode() & 0o111 != 0))
            .unwrap_or(true),
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

fn discover_cowsh_binaries(exe_path: &Path) -> Vec<BinaryTarget> {
    let cargo_bin = cargo_bin_dir();
    let exe_canon = exe_path.canonicalize().ok();
    let mut candidates = Vec::new();
    let mut push_candidate = |p: PathBuf| {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };

    push_candidate(exe_path.to_path_buf());
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let cand = dir.join("cowsh");
            if is_executable_or_symlink(&cand) {
                push_candidate(cand);
            }
        }
    }
    if let Some(ref cb) = cargo_bin {
        let cand = cb.join("cowsh");
        if is_executable_or_symlink(&cand) {
            push_candidate(cand);
        }
    }
    if let Some(lb) = local_bin_dir() {
        let cand = lb.join("cowsh");
        if is_executable_or_symlink(&cand) {
            push_candidate(cand);
        }
    }

    let mut targets: Vec<BinaryTarget> = Vec::new();
    for path in candidates {
        let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
        let origin = classify_binary_origin(&path, &canon, cargo_bin.as_deref());
        let is_symlink = fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let delete_canon =
            canon != path && (!is_symlink || exe_canon.as_ref().is_some_and(|ec| *ec == canon));
        if let Some(existing) = targets.iter_mut().find(|t| t.canon == canon) {
            if existing.origin != BinaryOrigin::HomebrewCellar
                && origin == BinaryOrigin::HomebrewCellar
            {
                existing.origin = BinaryOrigin::HomebrewCellar;
            }
            if delete_canon {
                existing.delete_canon = true;
            }
            if path != existing.path && !existing.aliases.contains(&path) {
                existing.aliases.push(path);
            }
            continue;
        }
        targets.push(BinaryTarget {
            path,
            canon,
            delete_canon,
            aliases: Vec::new(),
            origin,
        });
    }
    targets
}

const COWSH_HOME_MARKERS: &[&str] = &[
    "snapshots",
    "kernels",
    "run",
    "apps",
    "shims",
    "ide",
    "tmp",
    "oci-cache",
    "default-snapshot",
];

fn validate_uninstall_data_root(root: &Path) -> io::Result<()> {
    if root.as_os_str().is_empty()
        || root == Path::new(".")
        || root == Path::new("..")
        || root.parent().is_none()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to remove dangerous COWSH_HOME path `{}`",
                root.display()
            ),
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to recursively delete symlinked COWSH_HOME `{}`",
                root.display()
            ),
        ));
    }
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if canon.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to remove filesystem root `{}`", canon.display()),
        ));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home_path = PathBuf::from(home);
        let home_canon = fs::canonicalize(&home_path).unwrap_or(home_path);
        if canon == home_canon {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to remove HOME directory as COWSH_HOME (`{}`)",
                    root.display()
                ),
            ));
        }
    }
    const FORBIDDEN_SYSTEM_ROOTS: &[&str] = &[
        "/usr",
        "/etc",
        "/var",
        "/private/var",
        "/tmp",
        "/private/tmp",
        "/Applications",
        "/System",
        "/Library",
        "/Users",
    ];
    if FORBIDDEN_SYSTEM_ROOTS.iter().any(|s| canon == Path::new(s)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to remove system directory as COWSH_HOME (`{}`)",
                root.display()
            ),
        ));
    }
    if root.exists() {
        let meta = fs::metadata(root)?;
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("COWSH_HOME `{}` is not a directory", root.display()),
            ));
        }
        let is_empty = fs::read_dir(root)?.next().is_none();
        let has_marker = COWSH_HOME_MARKERS.iter().any(|m| root.join(m).exists());
        if !is_empty && !has_marker {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to remove non-empty COWSH_HOME `{}` without any cowsh markers (snapshots/kernels/run/apps/shims/ide)",
                    root.display()
                ),
            ));
        }
    }
    Ok(())
}

pub fn uninstall(
    store: &Store,
    yes: bool,
    keep_data: bool,
    data_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !keep_data {
        validate_uninstall_data_root(store.root())?;
    }
    let exe_path = std::env::current_exe()?;
    let data_exists = store.root().exists();
    let installed_snapshots: Vec<String> = store
        .manifests()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let include_apps_dir = include_default_apps_dir(store);
    let app_bundles = if keep_data {
        Vec::new()
    } else {
        app::collect_uninstall_app_bundles(store, include_apps_dir)
    };
    let active_ide_sessions: Vec<String> = if keep_data {
        Vec::new()
    } else {
        ide::list_sessions(store)
            .unwrap_or_default()
            .into_iter()
            .filter(|s| ide::is_session_running(s.pid))
            .map(|s| s.name)
            .collect()
    };
    let ssh_cfg = user_ssh_config_path();
    let ssh_targets = ssh_include_targets(store);
    let ssh_ref_targets: Vec<&Path> = ssh_targets.iter().map(PathBuf::as_path).collect();
    let has_ssh_include = !keep_data
        && ssh_cfg
            .as_ref()
            .is_some_and(|cfg| ide::has_ssh_config_include(cfg, &ssh_ref_targets));
    let shims_on_path = !keep_data && path_contains_shims_dir(&store.shims_dir());
    let temp_roots = runtime_temp_roots();
    let temp_leftovers: Vec<PathBuf> = if keep_data {
        Vec::new()
    } else {
        temp_roots
            .iter()
            .flat_map(|r| find_runtime_temp_entries(r))
            .collect()
    };
    let binary_targets = if data_only {
        Vec::new()
    } else {
        discover_cowsh_binaries(&exe_path)
    };

    if !yes {
        if !io::stdin().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to uninstall non-interactively without --yes",
            )
            .into());
        }
        eprintln!("This will perform a complete cleanup:");
        eprintln!("  - Stop all running cowsh worker pools");
        if !active_ide_sessions.is_empty() {
            eprintln!(
                "  - Stop active IDE session(s): {}",
                active_ide_sessions.join(", ")
            );
        }
        if !data_only {
            for target in &binary_targets {
                let tag = match target.origin {
                    BinaryOrigin::HomebrewCellar => " (via Homebrew)",
                    BinaryOrigin::CargoBin => " (via Cargo)",
                    BinaryOrigin::Standalone => "",
                };
                eprintln!("  - Delete binary{tag}: {}", target.path.display());
                if target.origin == BinaryOrigin::Standalone {
                    for alias in &target.aliases {
                        eprintln!("  - Delete alias/symlink: {}", alias.display());
                    }
                    if target.delete_canon && target.canon != target.path {
                        eprintln!("  - Delete symlink target: {}", target.canon.display());
                    }
                }
                for staging in collect_binary_staging_files(target) {
                    eprintln!("  - Delete staging file: {}", staging.display());
                }
            }
        }
        if !keep_data {
            let detail = if !data_exists {
                " (not present)".to_owned()
            } else if installed_snapshots.is_empty() {
                " (cached kernels, pool state, shims, IDE keys, and temp disks)".to_owned()
            } else {
                format!(
                    " (all {} snapshot(s)/distro(s): {}; cached kernels, pool state, shims, IDE keys, and temp disks)",
                    installed_snapshots.len(),
                    installed_snapshots.join(", ")
                )
            };
            eprintln!(
                "  - Delete cowsh home directory: {}{detail}",
                store.root().display()
            );
            if !app_bundles.is_empty() {
                eprintln!(
                    "  - Delete {} macOS .app launcher bundle(s): {}",
                    app_bundles.len(),
                    app_bundles
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            if has_ssh_include && let Some(ref cfg) = ssh_cfg {
                eprintln!("  - Remove cowsh SSH Include hook from {}", cfg.display());
            }
            if !temp_leftovers.is_empty() {
                eprintln!(
                    "  - Delete {} leftover runtime temp item(s)",
                    temp_leftovers.len()
                );
            }
        }
        eprint!("Proceed? [y/N] ");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Uninstall canceled.");
            return Ok(());
        }
    }

    let stopped_pools = pool::stop_all_running(store)?;
    if !stopped_pools.is_empty() {
        println!("Stopped worker pool(s): {}", stopped_pools.join(", "));
    }

    if !keep_data {
        let mut removed_any_data = false;

        let stopped_ide = ide::stop_all_sessions(store)?;
        if !stopped_ide.is_empty() {
            println!("Stopped IDE session(s): {}", stopped_ide.join(", "));
            removed_any_data = true;
        }

        let removed_apps = app::remove_all_apps(store, include_apps_dir)?;
        for bundle in &removed_apps {
            println!("Removed app bundle {}", bundle.display());
            removed_any_data = true;
        }

        if let Some(ref cfg) = ssh_cfg
            && ide::uninstall_ssh_config_include(cfg, &ssh_ref_targets)?
        {
            println!("Removed cowsh SSH config Include from {}", cfg.display());
            removed_any_data = true;
        }

        if data_exists {
            remove_dir_all_force(store.root())?;
            println!("Removed {}", store.root().display());
            removed_any_data = true;
        }

        for temp_root in &temp_roots {
            let removed_temps = cleanup_runtime_temp_entries_in(temp_root);
            if removed_temps > 0 {
                println!(
                    "Removed {removed_temps} leftover runtime temp item(s) from {}",
                    temp_root.display()
                );
                removed_any_data = true;
            }
        }

        if data_only && !removed_any_data {
            println!(
                "{} does not exist; nothing to remove.",
                store.root().display()
            );
        }
    }

    if !data_only {
        remove_installed_binaries(&binary_targets)?;
    }

    if shims_on_path {
        eprintln!(
            "Note: {} is still on PATH; remove `eval \"$(cowsh shim path)\"` from your shell rc file (e.g. ~/.zshrc).",
            store.shims_dir().display()
        );
    }

    Ok(())
}

fn validate_release_tag(version: &str) -> io::Result<()> {
    if version == "latest" {
        return Ok(());
    }
    if version.is_empty()
        || version.len() > 64
        || version.starts_with('-')
        || version.starts_with('.')
        || version.contains("..")
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid release version `{version}`"),
        ));
    }
    Ok(())
}

fn resolve_asset_urls(
    base_url: &str,
    flat_custom_base: bool,
    version: &str,
) -> (String, String, String) {
    let dir_url = if flat_custom_base {
        base_url.to_owned()
    } else if version == "latest" {
        format!("{base_url}/latest/download")
    } else {
        format!("{base_url}/download/{version}")
    };
    (
        format!("{dir_url}/cowsh-darwin-arm64.tar.gz"),
        format!("{dir_url}/cowsh-darwin-arm64.tar.gz.sha256"),
        version.to_owned(),
    )
}

fn build_curl_proto_args(url: &str, allow_local_custom: bool) -> io::Result<Vec<&'static str>> {
    if url.starts_with("https://") {
        return Ok(vec![
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "5",
        ]);
    }
    if allow_local_custom {
        if url.starts_with("file://") {
            return Ok(vec!["--proto", "=file", "--max-redirs", "0"]);
        }
        if url.starts_with("http://127.0.0.1:")
            || url.starts_with("http://127.0.0.1/")
            || url.starts_with("http://localhost:")
            || url.starts_with("http://localhost/")
        {
            return Ok(vec![
                "--proto",
                "=http",
                "--proto-redir",
                "=http",
                "--max-redirs",
                "5",
            ]);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("refusing non-HTTPS release URL `{url}`"),
    ))
}

fn probe_latest_release_tag(base_url: &str) -> io::Result<Option<String>> {
    let latest_url = format!("{base_url}/latest");
    let proto_args = build_curl_proto_args(&latest_url, false)?;
    let out = Command::new("/usr/bin/curl")
        .args([
            "-fsSLI",
            "--connect-timeout",
            "15",
            "--max-time",
            "30",
            "--max-filesize",
            &MAX_PROBE_BYTES.to_string(),
        ])
        .args(&proto_args)
        .args([
            "-H",
            "Cache-Control: no-cache",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            "--",
        ])
        .arg(&latest_url)
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let effective = String::from_utf8_lossy(&out.stdout);
    let tag = effective
        .trim()
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "latest");
    if let Some(tag) = tag
        && effective.contains("/releases/tag/")
        && validate_release_tag(tag).is_ok()
    {
        return Ok(Some(tag.to_owned()));
    }
    Ok(None)
}

fn create_private_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        match DirBuilder::new().recursive(false).mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("failed to create unique private temp dir for `{prefix}`"),
    ))
}

fn read_bounded_string(path: &Path, max_bytes: u64) -> io::Result<String> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    let mut buf = String::new();
    File::open(path)?
        .take(max_bytes + 1)
        .read_to_string(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    Ok(buf)
}

fn download_file(
    url: &str,
    dest: &Path,
    show_progress: bool,
    allow_local_custom: bool,
) -> io::Result<()> {
    let proto_args = build_curl_proto_args(url, allow_local_custom)?;
    let mut cmd = Command::new("/usr/bin/curl");
    if show_progress {
        cmd.arg("-fL");
    } else {
        cmd.arg("-fsSL");
    }
    let max_size_str = MAX_RELEASE_DOWNLOAD_BYTES.to_string();
    let status = cmd
        .args([
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--max-filesize",
            &max_size_str,
        ])
        .args(&proto_args)
        .args(["-H", "Cache-Control: no-cache", "-o"])
        .arg(dest)
        .arg("--")
        .arg(url)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "curl failed downloading {url} ({status})"
        )));
    }
    Ok(())
}

fn verify_optional_signature(
    asset_url: &str,
    archive: &Path,
    work_dir: &Path,
    allow_local_custom: bool,
) -> io::Result<()> {
    let Some(pubkey) = std::env::var_os("COWSH_UPDATE_PUBKEY").filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let pubkey_path = PathBuf::from(pubkey);
    let pk_meta = fs::symlink_metadata(&pubkey_path)?;
    if !pk_meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "COWSH_UPDATE_PUBKEY `{}` is not a regular file",
                pubkey_path.display()
            ),
        ));
    }
    let sig_url = format!("{asset_url}.sig");
    let sig_file = work_dir.join("cowsh-darwin-arm64.tar.gz.sig");
    eprintln!("Downloading detached release signature...");
    download_file(&sig_url, &sig_file, false, allow_local_custom)?;
    eprintln!("Verifying detached signature with COWSH_UPDATE_PUBKEY...");
    let status = Command::new("/usr/bin/openssl")
        .args(["dgst", "-sha256", "-verify"])
        .arg(&pubkey_path)
        .arg("-signature")
        .arg(&sig_file)
        .arg(archive)
        .status()?;
    if !status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("detached signature verification failed ({status})"),
        ));
    }
    Ok(())
}

fn parse_release_sha256(contents: &str) -> io::Result<String> {
    let line = contents
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty .sha256 file"))?;
    let mut parts = line.split_whitespace();
    let digest = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing SHA-256 digest"))?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed SHA-256 checksum in release .sha256 file",
        ));
    }
    if let Some(file) = parts.next() {
        let name = file.trim_start_matches('*');
        if name != "cowsh-darwin-arm64.tar.gz" && name != "./cowsh-darwin-arm64.tar.gz" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected filename in .sha256 file: `{file}`"),
            ));
        }
    }
    if parts.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected trailing tokens in .sha256 file",
        ));
    }
    Ok(digest.to_owned())
}

fn resolve_staged_entitlements(extract_dir: &Path, work_dir: &Path) -> io::Result<PathBuf> {
    let bundled = extract_dir.join("entitlements.plist");
    if let Ok(meta) = fs::symlink_metadata(&bundled)
        && !meta.file_type().is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extracted entitlements.plist is not a regular file",
        ));
    }
    // Never trust arbitrary entitlements shipped inside the downloaded tarball;
    // always sign with the compiled-in minimal hypervisor entitlement plist.
    let trusted = work_dir.join("entitlements.plist");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&trusted)?;
    file.write_all(ENTITLEMENTS_PLIST.as_bytes())?;
    file.sync_all()?;
    Ok(trusted)
}

fn strip_quarantine_best_effort(path: &Path) {
    let _ = Command::new("/usr/bin/xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(path)
        .output();
}

fn sign_and_verify(bin_path: &Path, entitlements_path: &Path, use_sudo: bool) -> io::Result<()> {
    let mut cmd = if use_sudo {
        let mut c = Command::new("/usr/bin/sudo");
        c.arg("/usr/bin/codesign");
        c
    } else {
        Command::new("/usr/bin/codesign")
    };
    let sign_status = cmd
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(entitlements_path)
        .arg(bin_path)
        .status()?;
    if !sign_status.success() {
        return Err(io::Error::other(format!(
            "codesign failed for {} ({sign_status})",
            bin_path.display()
        )));
    }
    verify_binary_signature(bin_path)
}

fn verify_binary_signature(bin_path: &Path) -> io::Result<()> {
    let verify_status = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(bin_path)
        .status()?;
    if !verify_status.success() {
        return Err(io::Error::other(format!(
            "codesign verification failed for {} ({verify_status})",
            bin_path.display()
        )));
    }
    let ent_out = Command::new("/usr/bin/codesign")
        .args(["-d", "--entitlements", ":-"])
        .arg(bin_path)
        .output()?;
    if !ent_out.status.success()
        || !String::from_utf8_lossy(&ent_out.stdout).contains("com.apple.security.hypervisor")
    {
        return Err(io::Error::other(format!(
            "signed binary {} is missing com.apple.security.hypervisor entitlement",
            bin_path.display()
        )));
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn unique_update_tmp_path(parent: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".cowsh.update.{}.{nanos}.{seq}",
        std::process::id()
    ))
}

fn install_binary_atomically(
    staged_bin: &Path,
    entitlements_path: &Path,
    target_exe: &Path,
) -> io::Result<()> {
    let parent = target_exe.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("executable path has no parent: {}", target_exe.display()),
        )
    })?;

    for _ in 0..16 {
        let tmp_dest = unique_update_tmp_path(parent);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o755)
            .open(&tmp_dest)
        {
            Ok(mut out) => {
                let res = (|| -> io::Result<()> {
                    let mut src = File::open(staged_bin)?;
                    io::copy(&mut src, &mut out)?;
                    out.sync_all()?;
                    drop(out);
                    fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755))?;
                    sign_and_verify(&tmp_dest, entitlements_path, false)?;
                    fs::rename(&tmp_dest, target_exe)?;
                    let _ = sync_dir(parent);
                    Ok(())
                })();
                if res.is_err() {
                    let _ = fs::remove_file(&tmp_dest);
                }
                return res;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                let sudo_tmp = unique_update_tmp_path(parent);
                eprintln!(
                    "Installing updated binary to {} (requires sudo)...",
                    target_exe.display()
                );
                let install_status = Command::new("/usr/bin/sudo")
                    .args(["/usr/bin/install", "-m", "755"])
                    .arg(staged_bin)
                    .arg(&sudo_tmp)
                    .status()?;
                if !install_status.success() {
                    return Err(io::Error::other(format!(
                        "sudo install failed ({install_status})"
                    )));
                }
                if let Err(err) = sign_and_verify(&sudo_tmp, entitlements_path, true) {
                    let _ = Command::new("/usr/bin/sudo")
                        .args(["/bin/rm", "-f"])
                        .arg(&sudo_tmp)
                        .status();
                    return Err(err);
                }
                let mv_status = Command::new("/usr/bin/sudo")
                    .args(["/bin/mv", "-f"])
                    .arg(&sudo_tmp)
                    .arg(target_exe)
                    .status()?;
                if !mv_status.success() {
                    let _ = Command::new("/usr/bin/sudo")
                        .args(["/bin/rm", "-f"])
                        .arg(&sudo_tmp)
                        .status();
                    return Err(io::Error::other(format!("sudo mv failed ({mv_status})")));
                }
                let _ = sync_dir(parent);
                return verify_binary_signature(target_exe);
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("failed to allocate staging file in {}", parent.display()),
    ))
}

fn post_update_refresh(
    store: &Store,
    exe: &Path,
    refresh: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if refresh {
        let kernel_dir = store.kernel_dir();
        let backup_dir = if kernel_dir.exists() {
            let parent = kernel_dir.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "kernel dir has no parent")
            })?;
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let backup = parent.join(format!(
                ".linux-arm64.bak-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::rename(&kernel_dir, &backup)?;
            Some(backup)
        } else {
            None
        };
        match fetch::ensure_base_images(store) {
            Ok(_) => {
                if let Some(backup) = backup_dir {
                    let _ = fs::remove_dir_all(&backup);
                }
                eprintln!("Refreshed cached base bundle at {}", kernel_dir.display());
            }
            Err(err) => {
                if let Some(backup) = backup_dir {
                    let _ = fs::remove_dir_all(&kernel_dir);
                    let _ = fs::rename(&backup, &kernel_dir);
                }
                return Err(err.into());
            }
        }
        let default_dir = store.snapshot("default")?;
        let manifest_path = default_dir.join("manifest.json");
        if manifest_path.is_file() {
            let bytes = fs::read(&manifest_path)?;
            if is_plain_default_snapshot_dir(&default_dir, &bytes) {
                let status = Command::new(exe)
                    .args(["freeze", "default", "--force"])
                    .status()?;
                if !status.success() {
                    return Err(io::Error::other(format!(
                        "failed refreshing `default` snapshot ({status})"
                    ))
                    .into());
                }
            } else {
                eprintln!(
                    "Default snapshot has custom disk, kernel, or memory settings; re-freeze manually if needed."
                );
            }
        }
    }

    let doctor_out = Command::new(exe).arg("doctor").output()?;
    if !doctor_out.status.success() {
        eprint!("{}", String::from_utf8_lossy(&doctor_out.stderr));
        return Err(io::Error::other(format!(
            "`{} doctor` failed ({})",
            exe.display(),
            doctor_out.status
        ))
        .into());
    }
    let doctor_stdout = String::from_utf8_lossy(&doctor_out.stdout);
    if !refresh
        && (doctor_stdout.contains("default snapshot: outdated")
            || doctor_stdout.contains("base kernel/initramfs: outdated"))
    {
        let default_dir = store.snapshot("default")?;
        if let Ok(bytes) = fs::read(default_dir.join("manifest.json"))
            && is_plain_default_snapshot_dir(&default_dir, &bytes)
        {
            eprintln!("Refreshing outdated `default` snapshot...");
            let status = Command::new(exe)
                .args(["freeze", "default", "--force"])
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "failed refreshing `default` snapshot ({status})"
                ))
                .into());
            }
            let status2 = Command::new(exe).arg("doctor").status()?;
            if !status2.success() {
                return Err(io::Error::other(format!(
                    "`{} doctor` failed ({status2})",
                    exe.display()
                ))
                .into());
            }
            return Ok(());
        }
    }
    print!("{doctor_stdout}");
    Ok(())
}

fn find_executable_in_candidates(name: &str, fallbacks: &[&str]) -> Option<PathBuf> {
    let is_exec = |p: &Path| {
        fs::metadata(p)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let cand = dir.join(name);
            if is_exec(&cand) {
                return Some(cand);
            }
        }
    }
    for fb in fallbacks {
        let p = Path::new(fb);
        if is_exec(p) {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn try_uninstall_homebrew() -> bool {
    let Some(brew) =
        find_executable_in_candidates("brew", &["/opt/homebrew/bin/brew", "/usr/local/bin/brew"])
    else {
        return false;
    };
    let Ok(out) = Command::new(&brew)
        .args(["uninstall", "--formula", "cowsh"])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    println!("Uninstalled Homebrew formula `cowsh`");

    // Clean up suhaibbinyounis/tap only when no other formulae from it remain installed.
    let taps_out = Command::new(&brew).arg("tap").stdin(Stdio::null()).output();
    let has_tap = matches!(
        taps_out,
        Ok(ref o) if o.status.success()
            && String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.trim() == HOMEBREW_TAP)
    );
    if has_tap {
        let list_out = Command::new(&brew)
            .args(["list", "--full-name"])
            .stdin(Stdio::null())
            .output();
        if let Ok(o) = list_out
            && o.status.success()
        {
            let prefix = format!("{HOMEBREW_TAP}/");
            let remaining: Vec<String> = String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| l.starts_with(&prefix))
                .map(str::to_owned)
                .collect();
            if remaining.is_empty() {
                if let Ok(untap) = Command::new(&brew)
                    .args(["untap", HOMEBREW_TAP])
                    .stdin(Stdio::null())
                    .output()
                    && untap.status.success()
                {
                    println!("Untapped Homebrew tap `{HOMEBREW_TAP}`");
                }
            } else {
                eprintln!(
                    "Note: kept Homebrew tap `{HOMEBREW_TAP}` (still used by: {})",
                    remaining.join(", ")
                );
            }
        }
    }
    true
}

fn try_uninstall_cargo(target_path: &Path, target_canon: &Path) -> bool {
    let env_root = std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|root| {
            let bin = root.join("bin");
            let bin_canon = fs::canonicalize(&bin).unwrap_or_else(|_| bin.clone());
            target_canon.parent() == Some(bin.as_path())
                || target_canon.parent() == Some(bin_canon.as_path())
                || target_path.parent() == Some(bin.as_path())
                || target_path.parent() == Some(bin_canon.as_path())
        });
    let Some(cargo_root) = env_root
        .or_else(|| {
            target_canon
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .or_else(|| {
            target_path
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
    else {
        return false;
    };
    let cargo_bin = cargo_root.join("bin/cargo");
    let cargo = if cargo_bin.is_file() {
        Some(cargo_bin)
    } else {
        find_executable_in_candidates("cargo", &[])
    };
    let Some(cargo) = cargo else {
        return false;
    };
    let Ok(out) = Command::new(&cargo)
        .arg("uninstall")
        .arg("--root")
        .arg(&cargo_root)
        .arg("cowsh")
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if out.status.success() {
        println!("Uninstalled Cargo binary {}", target_path.display());
        true
    } else {
        false
    }
}

fn collect_binary_staging_files(target: &BinaryTarget) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = Vec::new();
    if let Some(parent) = target.path.parent() {
        dirs.push(parent);
    }
    if target.delete_canon
        && target.canon != target.path
        && let Some(parent) = target.canon.parent()
        && !dirs.contains(&parent)
    {
        dirs.push(parent);
    }
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(s) = fname.to_str() else {
                continue;
            };
            if s.starts_with(".cowsh.update.") || s.starts_with(".cowsh.tmp.") {
                let p = entry.path();
                if !found.contains(&p) {
                    found.push(p);
                }
            }
        }
    }
    found
}

fn remove_installed_binaries(targets: &[BinaryTarget]) -> io::Result<()> {
    let mut brew_handled = false;
    let mut cargo_handled = false;

    for target in targets {
        if let Some(parent) = target.path.parent() {
            let _ = cleanup_binary_staging_files(parent);
        }
        if target.delete_canon
            && target.canon != target.path
            && let Some(parent) = target.canon.parent()
        {
            let _ = cleanup_binary_staging_files(parent);
        }

        let mut handled_by_pkg_mgr = false;
        match target.origin {
            BinaryOrigin::HomebrewCellar => {
                if !brew_handled {
                    brew_handled = true;
                    if try_uninstall_homebrew() {
                        handled_by_pkg_mgr = true;
                    } else {
                        eprintln!(
                            "Note: could not run `brew uninstall --formula cowsh`; removing binary directly."
                        );
                    }
                }
            }
            BinaryOrigin::CargoBin => {
                if !cargo_handled {
                    cargo_handled = true;
                    if try_uninstall_cargo(&target.path, &target.canon)
                        && !is_executable_or_symlink(&target.path)
                    {
                        handled_by_pkg_mgr = true;
                    }
                }
            }
            BinaryOrigin::Standalone => {}
        }

        if !handled_by_pkg_mgr {
            if is_executable_or_symlink(&target.path) {
                remove_binary(&target.path)?;
                println!("Removed {}", target.path.display());
            }
            for alias in &target.aliases {
                if is_executable_or_symlink(alias) {
                    remove_binary(alias)?;
                    println!("Removed {}", alias.display());
                }
            }
            if target.delete_canon
                && target.canon != target.path
                && is_executable_or_symlink(&target.canon)
            {
                remove_binary(&target.canon)?;
                println!("Removed {}", target.canon.display());
            }
        }
    }

    Ok(())
}

fn remove_binary(exe_path: &Path) -> io::Result<()> {
    match fs::remove_file(exe_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("Removing {} (requires sudo)...", exe_path.display());
            let status = Command::new("/usr/bin/sudo")
                .args(["/bin/rm", "-f"])
                .arg(exe_path)
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "sudo rm failed for {} ({status})",
                    exe_path.display()
                )));
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn make_writable_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_writable_recursive(&entry.path());
            }
        }
    } else {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

fn remove_dir_all_force(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            make_writable_recursive(path);
            fs::remove_dir_all(path)
        }
        Err(err) => Err(err),
    }
}

fn is_runtime_temp_name(name: &str) -> bool {
    RUNTIME_TEMP_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn find_runtime_temp_entries(temp_root: &Path) -> Vec<PathBuf> {
    let current_uid = unsafe { libc::getuid() };
    let Ok(entries) = fs::read_dir(temp_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let fname = entry.file_name();
            let s = fname.to_str()?;
            if !is_runtime_temp_name(s) {
                return None;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            (meta.uid() == current_uid).then_some(path)
        })
        .collect()
}

fn cleanup_runtime_temp_entries_in(temp_root: &Path) -> usize {
    let current_uid = unsafe { libc::getuid() };
    let mut removed = 0usize;
    for path in find_runtime_temp_entries(temp_root) {
        let ok = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.uid() != current_uid => false,
            Ok(meta) if meta.file_type().is_dir() => remove_dir_all_force(&path).is_ok(),
            Ok(_) => fs::remove_file(&path).is_ok(),
            Err(_) => false,
        };
        if ok {
            removed += 1;
        }
    }
    removed
}

fn cleanup_binary_staging_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(s) = fname.to_str() else {
            continue;
        };
        if s.starts_with(".cowsh.update.") || s.starts_with(".cowsh.tmp.") {
            let p = entry.path();
            if remove_binary(&p).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn force_removes_readonly_trees_and_cleans_runtime_temp_and_staging() {
        let root = create_private_temp_dir("cowsh-uninstall-unit").unwrap();
        let ro_dir = root.join("home/snapshots/ubuntu/ro");
        fs::create_dir_all(&ro_dir).unwrap();
        let ro_file = ro_dir.join("locked.conf");
        fs::write(&ro_file, b"readonly").unwrap();
        fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

        remove_dir_all_force(&root.join("home")).unwrap();
        assert!(!root.join("home").exists());

        // Runtime temp cleanup removes only cowsh runtime prefixes.
        let tmp_sim = root.join("tmp");
        fs::create_dir_all(tmp_sim.join("cowsh-oci-123")).unwrap();
        fs::create_dir_all(tmp_sim.join("cowsh-update-456")).unwrap();
        fs::create_dir_all(tmp_sim.join("cowsh-resize-stage-789")).unwrap();
        fs::write(tmp_sim.join("cowsh-disk-1.ext4"), b"x").unwrap();
        fs::create_dir_all(tmp_sim.join("cowsh-cowfile-copy-321")).unwrap();
        fs::write(tmp_sim.join("cowsh-entitlements-654.plist"), b"plist").unwrap();
        fs::create_dir_all(tmp_sim.join("unrelated-dir")).unwrap();
        assert_eq!(cleanup_runtime_temp_entries_in(&tmp_sim), 6);
        assert!(tmp_sim.join("unrelated-dir").exists());

        // Binary classification distinguishes Homebrew Cellar, Cargo bin, and standalone paths.
        let cargo_bin = root.join("cargo/bin");
        assert_eq!(
            classify_binary_origin(
                Path::new("/opt/homebrew/bin/cowsh"),
                Path::new("/opt/homebrew/Cellar/cowsh/0.5.0/bin/cowsh"),
                Some(&cargo_bin)
            ),
            BinaryOrigin::HomebrewCellar
        );
        assert_eq!(
            classify_binary_origin(
                &cargo_bin.join("cowsh"),
                &cargo_bin.join("cowsh"),
                Some(&cargo_bin)
            ),
            BinaryOrigin::CargoBin
        );
        assert_eq!(
            classify_binary_origin(
                Path::new("/usr/local/bin/cowsh"),
                Path::new("/usr/local/bin/cowsh"),
                Some(&cargo_bin)
            ),
            BinaryOrigin::Standalone
        );

        // Binary staging cleanup removes .cowsh.update.* and .cowsh.tmp.* only.
        let bin_sim = root.join("bin");
        fs::create_dir_all(&bin_sim).unwrap();
        fs::write(bin_sim.join(".cowsh.update.111"), b"a").unwrap();
        fs::write(bin_sim.join(".cowsh.tmp.222"), b"b").unwrap();
        fs::write(bin_sim.join("keep-tool"), b"c").unwrap();
        assert_eq!(cleanup_binary_staging_files(&bin_sim), 2);
        assert!(bin_sim.join("keep-tool").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validates_release_tags_and_asset_urls() {
        assert!(validate_release_tag("latest").is_ok());
        assert!(validate_release_tag("v0.2.0").is_ok());
        assert!(validate_release_tag("v0.2.1-rc.1").is_ok());
        assert!(validate_release_tag("").is_err());
        assert!(validate_release_tag("..").is_err());
        assert!(validate_release_tag("../v0.2.0").is_err());
        assert!(validate_release_tag("-rf").is_err());
        assert!(validate_release_tag("v0.2.0/evil").is_err());

        let (asset, sha, label) = resolve_asset_urls(RELEASE_REPO_URL, false, "latest");
        assert_eq!(
            asset,
            "https://github.com/suhaibbinyounis/cowsh/releases/latest/download/cowsh-darwin-arm64.tar.gz"
        );
        assert_eq!(
            sha,
            "https://github.com/suhaibbinyounis/cowsh/releases/latest/download/cowsh-darwin-arm64.tar.gz.sha256"
        );
        assert_eq!(label, "latest");

        let (asset2, sha2, _) = resolve_asset_urls("file:///tmp/release", true, "v0.2.0");
        assert_eq!(asset2, "file:///tmp/release/cowsh-darwin-arm64.tar.gz");
        assert_eq!(sha2, "file:///tmp/release/cowsh-darwin-arm64.tar.gz.sha256");
    }

    #[test]
    fn parses_valid_release_sha256_and_rejects_malformed() {
        let digest = "0f1e2e4dd9b77e75d439963f11e713028ad0d46f4a59ce1888ce1bd6b8a7d661";
        assert_eq!(
            parse_release_sha256(&format!("{digest}  cowsh-darwin-arm64.tar.gz\n")).unwrap(),
            digest
        );
        assert_eq!(parse_release_sha256(digest).unwrap(), digest);
        assert!(parse_release_sha256("").is_err());
        assert!(parse_release_sha256("deadbeef  cowsh-darwin-arm64.tar.gz").is_err());
        assert!(parse_release_sha256(&format!("{digest}  other.tar.gz")).is_err());
    }

    #[test]
    fn enforces_https_entitlements_and_safe_uninstall_roots() {
        assert!(build_curl_proto_args("https://example.com/a.tgz", false).is_ok());
        assert!(build_curl_proto_args("http://example.com/a.tgz", false).is_err());
        assert!(build_curl_proto_args("http://example.com/a.tgz", true).is_err());
        assert!(build_curl_proto_args("file:///tmp/release/a.tgz", false).is_err());
        assert!(build_curl_proto_args("file:///tmp/release/a.tgz", true).is_ok());
        assert!(build_curl_proto_args("http://127.0.0.1:8080/a.tgz", true).is_ok());

        assert!(validate_uninstall_data_root(Path::new("/")).is_err());
        assert!(validate_uninstall_data_root(Path::new(".")).is_err());
        assert!(validate_uninstall_data_root(Path::new("/tmp")).is_err());

        let root = create_private_temp_dir("cowsh-sm-hardening").unwrap();
        let non_exec = root.join("cowsh");
        fs::write(&non_exec, b"not exec").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable_or_symlink(&non_exec));
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable_or_symlink(&non_exec));

        let fake_unrelated = root.join("unrelated");
        fs::create_dir_all(&fake_unrelated).unwrap();
        fs::write(fake_unrelated.join("keep.txt"), b"keep").unwrap();
        assert!(validate_uninstall_data_root(&fake_unrelated).is_err());

        let fake_cowsh = root.join("cowsh_home");
        fs::create_dir_all(fake_cowsh.join("snapshots")).unwrap();
        assert!(validate_uninstall_data_root(&fake_cowsh).is_ok());

        let extract = root.join("extract");
        let work = root.join("work");
        fs::create_dir_all(&extract).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(
            extract.join("entitlements.plist"),
            "<plist><dict><key>com.apple.security.cs.disable-library-validation</key><true/></dict></plist>",
        )
        .unwrap();
        let trusted = resolve_staged_entitlements(&extract, &work).unwrap();
        assert_eq!(fs::read_to_string(trusted).unwrap(), ENTITLEMENTS_PLIST);

        let _ = fs::remove_dir_all(&root);
    }
}
