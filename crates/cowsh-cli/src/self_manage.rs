use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use cowsh_sdk::fetch::{StagingCleanup, inspect_tar_archive, verify_sha256_file};
use cowsh_sdk::is_plain_default_snapshot_dir;
use cowsh_sdk::pool;
use cowsh_sdk::store::Store;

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
        let exe = std::env::current_exe()?;
        post_update_refresh(store, &exe, refresh)?;
        return Ok(());
    }

    let (asset_url, sha_url, display_target) = resolve_asset_urls(
        custom_base.as_deref().unwrap_or(RELEASE_REPO_URL),
        custom_base.is_some(),
        target_version,
    );

    let work_dir = create_private_temp_dir("cowsh-update")?;
    let _cleanup = StagingCleanup(work_dir.clone());

    let archive = work_dir.join("cowsh-darwin-arm64.tar.gz");
    let sha_file = work_dir.join("cowsh-darwin-arm64.tar.gz.sha256");

    eprintln!("Downloading cowsh ({display_target}) from {asset_url}...");
    download_file(&asset_url, &archive, true)?;
    eprintln!("Downloading SHA-256 checksum...");
    download_file(&sha_url, &sha_file, false)?;

    eprintln!("Verifying SHA-256 checksum and archive contents...");
    let sha_contents = fs::read_to_string(&sha_file)?;
    let expected_sha = parse_release_sha256(&sha_contents)?;
    verify_sha256_file(&archive, &expected_sha)?;
    inspect_tar_archive(&archive, &[".", "cowsh", "entitlements.plist"], &["cowsh"])?;

    eprintln!("Extracting and signing cowsh binary...");
    let extract_dir = work_dir.join("extract");
    fs::create_dir_all(&extract_dir)?;
    let tar_status = Command::new("/usr/bin/tar")
        .arg("-xzf")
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

    let stopped = pool::stop_all_running(store)?;
    if !stopped.is_empty() {
        eprintln!("Stopped worker pool(s): {}", stopped.join(", "));
    }

    let raw_exe = std::env::current_exe()?;
    let target_exe = raw_exe.canonicalize().unwrap_or(raw_exe);
    eprintln!("Installing cowsh to {}...", target_exe.display());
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
];

pub fn uninstall(
    store: &Store,
    yes: bool,
    keep_data: bool,
    data_only: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let exe_path = std::env::current_exe()?;
    let data_exists = store.root().exists();
    let installed_snapshots: Vec<String> = store
        .manifests()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let temp_root = std::env::temp_dir();
    let temp_leftovers = if keep_data {
        Vec::new()
    } else {
        find_runtime_temp_entries(&temp_root)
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
        if !data_only {
            eprintln!(
                "  - Delete binary and staging files: {}",
                exe_path.display()
            );
        }
        if !keep_data {
            let detail = if !data_exists {
                " (not present)".to_owned()
            } else if installed_snapshots.is_empty() {
                " (cached kernels, pool state, and temp disks)".to_owned()
            } else {
                format!(
                    " (all {} snapshot(s)/distro(s): {}; cached kernels, pool state, and temp disks)",
                    installed_snapshots.len(),
                    installed_snapshots.join(", ")
                )
            };
            eprintln!(
                "  - Delete cowsh home directory: {}{detail}",
                store.root().display()
            );
            if !temp_leftovers.is_empty() {
                eprintln!(
                    "  - Delete {} leftover runtime temp item(s) in {}",
                    temp_leftovers.len(),
                    temp_root.display()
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

    let stopped = pool::stop_all_running(store)?;
    if !stopped.is_empty() {
        println!("Stopped worker pool(s): {}", stopped.join(", "));
    }

    if !keep_data {
        let mut removed_any_data = false;
        if data_exists {
            remove_dir_all_force(store.root())?;
            println!("Removed {}", store.root().display());
            removed_any_data = true;
        }
        let removed_temps = cleanup_runtime_temp_entries_in(&temp_root);
        if removed_temps > 0 {
            println!(
                "Removed {removed_temps} leftover runtime temp item(s) from {}",
                temp_root.display()
            );
            removed_any_data = true;
        }
        if data_only && !removed_any_data {
            println!(
                "{} does not exist; nothing to remove.",
                store.root().display()
            );
        }
    }

    if !data_only {
        let removed_canon = exe_path.canonicalize().unwrap_or_else(|_| exe_path.clone());
        if let Some(parent) = exe_path.parent() {
            let _ = cleanup_binary_staging_files(parent);
        }
        remove_binary(&exe_path)?;
        println!("Removed {}", exe_path.display());
        if removed_canon.to_string_lossy().contains("/Cellar/cowsh/") {
            eprintln!(
                "Note: this binary was inside Homebrew's Cellar; run `brew uninstall cowsh` to also clear Homebrew metadata."
            );
        }
        let others = find_other_cowsh_in_path(&removed_canon);
        if !others.is_empty() {
            eprintln!(
                "Note: additional `cowsh` executable(s) remain on PATH: {}",
                others
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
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

fn probe_latest_release_tag(base_url: &str) -> io::Result<Option<String>> {
    let latest_url = format!("{base_url}/latest");
    let out = Command::new("/usr/bin/curl")
        .args([
            "-fsSLI",
            "--connect-timeout",
            "15",
            "-H",
            "Cache-Control: no-cache",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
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
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

fn download_file(url: &str, dest: &Path, show_progress: bool) -> io::Result<()> {
    let mut cmd = Command::new("/usr/bin/curl");
    if show_progress {
        cmd.arg("-fL");
    } else {
        cmd.arg("-fsSL");
    }
    let status = cmd
        .args([
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "-H",
            "Cache-Control: no-cache",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "curl failed downloading {url} ({status})"
        )));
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
    if let Ok(meta) = fs::symlink_metadata(&bundled) {
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "extracted entitlements.plist is not a regular file",
            ));
        }
        let content = fs::read_to_string(&bundled)?;
        if !content.contains("com.apple.security.hypervisor") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "packaged entitlements.plist is missing com.apple.security.hypervisor",
            ));
        }
        return Ok(bundled);
    }
    let fallback = work_dir.join("entitlements.plist");
    fs::write(&fallback, ENTITLEMENTS_PLIST)?;
    Ok(fallback)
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
    let tmp_name = format!(".cowsh.update.{}", std::process::id());
    let tmp_dest = parent.join(&tmp_name);

    match OpenOptions::new()
        .create_new(true)
        .write(true)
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
                Ok(())
            })();
            if res.is_err() {
                let _ = fs::remove_file(&tmp_dest);
            }
            res
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!(
                "Installing updated binary to {} (requires sudo)...",
                target_exe.display()
            );
            let install_status = Command::new("/usr/bin/sudo")
                .args(["/usr/bin/install", "-m", "755"])
                .arg(staged_bin)
                .arg(&tmp_dest)
                .status()?;
            if !install_status.success() {
                return Err(io::Error::other(format!(
                    "sudo install failed ({install_status})"
                )));
            }
            if let Err(err) = sign_and_verify(&tmp_dest, entitlements_path, true) {
                let _ = Command::new("/usr/bin/sudo")
                    .args(["/bin/rm", "-f"])
                    .arg(&tmp_dest)
                    .status();
                return Err(err);
            }
            let mv_status = Command::new("/usr/bin/sudo")
                .args(["/bin/mv", "-f"])
                .arg(&tmp_dest)
                .arg(target_exe)
                .status()?;
            if !mv_status.success() {
                let _ = Command::new("/usr/bin/sudo")
                    .args(["/bin/rm", "-f"])
                    .arg(&tmp_dest)
                    .status();
                return Err(io::Error::other(format!("sudo mv failed ({mv_status})")));
            }
            verify_binary_signature(target_exe)
        }
        Err(err) => Err(err),
    }
}

fn post_update_refresh(
    store: &Store,
    exe: &Path,
    refresh: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if refresh {
        let kernel_dir = store.kernel_dir();
        if kernel_dir.exists() {
            fs::remove_dir_all(&kernel_dir)?;
            eprintln!("Cleared cached base bundle at {}", kernel_dir.display());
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
    if !refresh && doctor_stdout.contains("default snapshot: outdated") {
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
    let Ok(entries) = fs::read_dir(temp_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let fname = entry.file_name();
            let s = fname.to_str()?;
            is_runtime_temp_name(s).then(|| entry.path())
        })
        .collect()
}

fn cleanup_runtime_temp_entries_in(temp_root: &Path) -> usize {
    let mut removed = 0usize;
    for path in find_runtime_temp_entries(temp_root) {
        let ok = match fs::symlink_metadata(&path) {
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

fn find_other_cowsh_in_path(removed_canon: &Path) -> Vec<PathBuf> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("cowsh");
        if candidate.is_file() {
            let cand_canon = candidate
                .canonicalize()
                .unwrap_or_else(|_| candidate.clone());
            if cand_canon != removed_canon && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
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
        fs::create_dir_all(tmp_sim.join("unrelated-dir")).unwrap();
        assert_eq!(cleanup_runtime_temp_entries_in(&tmp_sim), 4);
        assert!(tmp_sim.join("unrelated-dir").exists());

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
}
