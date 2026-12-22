use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use cowsh_vmm::sha256::sha256_file_hex;
use cowsh_vmm::snapshot::atomic_publish_dir;

use crate::store::Store;

pub const DEFAULT_BASE_URL: &str = "https://github.com/suhaibbinyounis/cowsh/releases/download/base-0.10.2/cowsh-base-arm64.tar.gz";
pub const DEFAULT_BASE_SHA256: &str =
    "e346634c5871a1e0f41a08cda17eefa526cbd307ff7c6ed50ce45ecf09d37ac3";

const BUNDLE_SHA256_MARKER: &str = "BUNDLE_SHA256";
const MAX_BASE_ARCHIVE_BYTES: u64 = 268_435_456; // 256 MiB compressed
const MAX_BASE_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB extracted

struct FetchLock {
    file: File,
}

impl FetchLock {
    fn acquire(lock_path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(lock_path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file })
    }
}

impl Drop for FetchLock {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub struct StagingCleanup(pub PathBuf);

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_base_url(url: &str) -> io::Result<()> {
    if !url.starts_with("https://")
        || url.len() <= "https://".len()
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("COWSH_BASE_URL must be a valid HTTPS URL (got `{url}`)"),
        ));
    }
    let after_scheme = &url["https://".len()..];
    let host_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    if host_end == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("COWSH_BASE_URL is missing a host (got `{url}`)"),
        ));
    }
    Ok(())
}

fn is_regular_non_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_file())
        .unwrap_or(false)
}

fn cached_bundle_matches(dest_dir: &Path, expected_sha: &str) -> bool {
    if !is_valid_sha256_hex(expected_sha) {
        return false;
    }
    let marker_ok =
        crate::store::read_regular_file_bounded(&dest_dir.join(BUNDLE_SHA256_MARKER), 4096)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| s.trim().eq_ignore_ascii_case(expected_sha.trim()))
            .unwrap_or(false);
    if !marker_ok {
        return false;
    }
    let sums_path = dest_dir.join("SHA256SUMS");
    match fs::symlink_metadata(&sums_path) {
        Ok(meta) if meta.file_type().is_file() => {
            let Ok(bytes) = crate::store::read_regular_file_bounded(&sums_path, 64 * 1024) else {
                return false;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                return false;
            };
            verify_sha256sums_entries(dest_dir, &text).is_ok()
        }
        Ok(_) => false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Returns true when the cached base kernel/initramfs bundle exists and matches
/// the expected pinned SHA-256 digest.
pub fn is_cached_base_up_to_date(store: &Store) -> bool {
    let kernel = store.kernel_default();
    let initrd = store.initrd_default();
    let dest_dir = store.kernel_dir();
    let expected_sha =
        std::env::var("COWSH_BASE_SHA256").unwrap_or_else(|_| DEFAULT_BASE_SHA256.to_owned());
    is_regular_non_symlink(&kernel)
        && is_regular_non_symlink(&initrd)
        && cached_bundle_matches(&dest_dir, &expected_sha)
}

/// Downloads and verifies the pinned ARM64 Linux kernel + BusyBox initramfs bundle
/// into `$COWSH_HOME/kernels/linux-arm64/` atomically if not already cached or outdated.
pub fn ensure_base_images(store: &Store) -> io::Result<(PathBuf, PathBuf)> {
    let kernel = store.kernel_default();
    let initrd = store.initrd_default();
    let dest_dir = store.kernel_dir();
    let expected_sha =
        std::env::var("COWSH_BASE_SHA256").unwrap_or_else(|_| DEFAULT_BASE_SHA256.to_owned());
    if !is_valid_sha256_hex(&expected_sha) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "COWSH_BASE_SHA256 must be a 64-character hexadecimal SHA-256 digest",
        ));
    }
    if is_regular_non_symlink(&kernel)
        && is_regular_non_symlink(&initrd)
        && cached_bundle_matches(&dest_dir, &expected_sha)
    {
        return Ok((kernel, initrd));
    }

    store.ensure()?;
    let kernels_dir = store.root().join("kernels");
    fs::create_dir_all(&kernels_dir)?;
    let _lock = FetchLock::acquire(&kernels_dir.join(".fetch-linux-arm64.lock"))?;

    if is_regular_non_symlink(&kernel)
        && is_regular_non_symlink(&initrd)
        && cached_bundle_matches(&dest_dir, &expected_sha)
    {
        return Ok((kernel, initrd));
    }

    let had_existing = is_regular_non_symlink(&kernel) && is_regular_non_symlink(&initrd);
    let url = std::env::var("COWSH_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned());
    validate_base_url(&url)?;

    let work_dir = {
        use std::os::unix::fs::DirBuilderExt;
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut attempt = 0u32;
        loop {
            let nonce = crate::store::next_temp_nonce();
            let candidate = kernels_dir.join(format!(
                ".staging-linux-arm64-{}-{nanos}-{nonce}",
                std::process::id()
            ));
            match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    };
    let _cleanup = StagingCleanup(work_dir.clone());

    let archive = work_dir.join("cowsh-base-arm64.tar.gz");
    if had_existing {
        eprintln!("Updating base ARM64 Linux kernel and initramfs from {url}...");
    } else {
        eprintln!("Downloading base ARM64 Linux kernel and initramfs from {url}...");
    }
    let status = Command::new("/usr/bin/curl")
        .args([
            "-fL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "5",
            "--max-time",
            "120",
            "--max-filesize",
            &MAX_BASE_ARCHIVE_BYTES.to_string(),
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "-o",
        ])
        .arg(&archive)
        .arg("--")
        .arg(&url)
        .status()?;
    if !status.success() {
        if had_existing {
            eprintln!(
                "cowsh: warning: failed updating base image ({status}); using existing cached bundle"
            );
            return Ok((kernel, initrd));
        }
        return Err(io::Error::other(format!(
            "curl failed downloading {url} ({status})"
        )));
    }

    eprintln!("Verifying base image SHA-256 checksum...");
    verify_sha256_file(&archive, &expected_sha)?;
    inspect_tar_archive(
        &archive,
        &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
        &["Image", "initramfs.cpio.gz"],
    )?;

    eprintln!("Extracting ARM64 Linux kernel and initramfs...");
    let extract_dir = work_dir.join("bundle");
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&extract_dir)?;
    }
    let tar_status = Command::new("/usr/bin/tar")
        .args(["--no-same-owner", "--no-same-permissions", "-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&extract_dir)
        .status()?;
    if !tar_status.success() {
        return Err(io::Error::other(format!(
            "tar failed extracting base bundle ({tar_status})"
        )));
    }

    verify_extracted_bundle(&extract_dir)?;
    fs::write(
        extract_dir.join(BUNDLE_SHA256_MARKER),
        format!("{}\n", expected_sha.trim()),
    )?;

    publish_bundle_dir(&extract_dir, &dest_dir, &kernels_dir)?;
    eprintln!("Base image cached at {}", dest_dir.display());

    if !is_regular_non_symlink(&kernel) || !is_regular_non_symlink(&initrd) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "published bundle is missing Image or initramfs.cpio.gz",
        ));
    }
    Ok((kernel, initrd))
}

pub fn inspect_tar_archive(
    archive: &Path,
    allowed_members: &[&str],
    required_members: &[&str],
) -> io::Result<()> {
    let names_out = Command::new("/usr/bin/tar")
        .arg("-tzf")
        .arg(archive)
        .output()?;
    if !names_out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("failed inspecting tarball listing ({})", names_out.status),
        ));
    }
    let verbose_out = Command::new("/usr/bin/tar")
        .arg("-tvzf")
        .arg(archive)
        .output()?;
    if !verbose_out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "failed inspecting detailed tarball listing ({})",
                verbose_out.status
            ),
        ));
    }
    validate_tar_listings(
        &String::from_utf8_lossy(&names_out.stdout),
        &String::from_utf8_lossy(&verbose_out.stdout),
        allowed_members,
        required_members,
    )
}

fn validate_tar_listings(
    names: &str,
    verbose: &str,
    allowed_members: &[&str],
    required_members: &[&str],
) -> io::Result<()> {
    let name_lines: Vec<&str> = names
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let verbose_lines: Vec<&str> = verbose
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if name_lines.len() != verbose_lines.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "archive name and verbose listing counts do not match",
        ));
    }

    let mut seen = BTreeMap::<String, ()>::new();
    let mut total_bytes: u64 = 0;
    for (raw_name, vline) in name_lines.iter().zip(verbose_lines.iter()) {
        if raw_name.chars().any(char::is_control) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains control character in path `{raw_name}`"),
            ));
        }
        let normalized = normalize_tar_member(raw_name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains disallowed path `{raw_name}`"),
            )
        })?;
        if !allowed_members.contains(&normalized) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains unexpected file `{normalized}`"),
            ));
        }
        if seen.insert(normalized.to_owned(), ()).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains duplicate entry `{normalized}`"),
            ));
        }
        let kind = vline.chars().next().unwrap_or('?');
        if !matches!(kind, '-' | 'd') || vline.contains(" link to ") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains non-regular entry `{vline}`"),
            ));
        }
        if !vline.ends_with(raw_name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive verbose listing does not match name `{raw_name}`"),
            ));
        }
        let size_str = vline.split_whitespace().nth(4).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed verbose tar entry `{vline}`"),
            )
        })?;
        let entry_size = size_str.parse::<u64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid size in verbose tar entry `{vline}`"),
            )
        })?;
        total_bytes = total_bytes.checked_add(entry_size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "archive uncompressed size overflow",
            )
        })?;
        if total_bytes > MAX_BASE_UNCOMPRESSED_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive uncompressed size exceeds {MAX_BASE_UNCOMPRESSED_BYTES} bytes"),
            ));
        }
    }
    for required in required_members {
        if !seen.contains_key(*required) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive is missing required file `{required}`"),
            ));
        }
    }
    Ok(())
}

fn normalize_tar_member(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains("..")
        || raw.contains('\0')
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let stripped = raw.strip_prefix("./").unwrap_or(raw);
    let stripped = stripped.trim_end_matches('/');
    if stripped.is_empty() {
        return Some(".");
    }
    if stripped.contains('/') {
        return None;
    }
    Some(stripped)
}

fn verify_extracted_bundle(dir: &Path) -> io::Result<()> {
    for required in ["Image", "initramfs.cpio.gz"] {
        let meta = fs::symlink_metadata(dir.join(required))?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("extracted `{required}` is not a regular file"),
            ));
        }
    }

    let sums_path = dir.join("SHA256SUMS");
    match fs::symlink_metadata(&sums_path) {
        Ok(meta) if meta.file_type().is_file() => {
            let bytes = crate::store::read_regular_file_bounded(&sums_path, 64 * 1024)?;
            let sums_text = String::from_utf8(bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            verify_sha256sums_entries(dir, &sums_text)?;
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SHA256SUMS is not a regular file",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    for name in ["Image", "initramfs.cpio.gz", "SHA256SUMS"] {
        let p = dir.join(name);
        match fs::symlink_metadata(&p) {
            Ok(meta) if meta.file_type().is_file() => {
                File::open(&p)?.sync_all()?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("extracted `{name}` is not a regular file"),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn verify_sha256sums_entries(dir: &Path, sums_text: &str) -> io::Result<()> {
    let entries = parse_sha256sums(sums_text)?;
    for required in ["Image", "initramfs.cpio.gz"] {
        if !entries.contains_key(required) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("SHA256SUMS is missing digest for `{required}`"),
            ));
        }
    }
    for (name, expected) in entries {
        verify_sha256_file(&dir.join(&name), &expected)?;
    }
    Ok(())
}

fn parse_sha256sums(text: &str) -> io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let digest = parts.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "malformed SHA256SUMS line")
        })?;
        let raw_file = parts.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "malformed SHA256SUMS line")
        })?;
        if parts.next().is_some()
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed SHA256SUMS entry `{trimmed}`"),
            ));
        }
        let file = raw_file.trim_start_matches('*');
        let file = normalize_tar_member(file).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("disallowed filename in SHA256SUMS: `{raw_file}`"),
            )
        })?;
        if file == "." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid directory entry in SHA256SUMS",
            ));
        }
        out.insert(file.to_owned(), digest.to_owned());
    }
    Ok(out)
}

fn publish_bundle_dir(staged: &Path, dest: &Path, parent: &Path) -> io::Result<()> {
    atomic_publish_dir(staged, dest, true)?;
    if let Ok(d) = File::open(parent) {
        let _ = d.sync_all();
    }
    Ok(())
}

pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> io::Result<()> {
    let actual = sha256_file_hex(path)?;
    if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "SHA-256 mismatch for {}: expected {}, got {actual}",
                path.display(),
                expected_hex.trim()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_clean_tar_listing_and_rejects_traversal() {
        let names = "./Image\n./initramfs.cpio.gz\n./SHA256SUMS\n";
        let verbose = "-rw-r--r--  0 root root  123 Jan  1 00:00 ./Image\n\
                       -rw-r--r--  0 root root  456 Jan  1 00:00 ./initramfs.cpio.gz\n\
                       -rw-r--r--  0 root root   99 Jan  1 00:00 ./SHA256SUMS\n";
        validate_tar_listings(
            names,
            verbose,
            &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
            &["Image", "initramfs.cpio.gz"],
        )
        .unwrap();

        assert!(
            validate_tar_listings(
                "../evil\nImage\ninitramfs.cpio.gz\n",
                verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );
        assert!(
            validate_tar_listings(
                "/etc/passwd\nImage\ninitramfs.cpio.gz\n",
                verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );
        assert!(
            validate_tar_listings(
                "sub/Image\ninitramfs.cpio.gz\n",
                verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );

        let symlink_verbose = "lrwxr-xr-x  0 root root 0 Jan 1 00:00 Image -> /etc/passwd\n\
                               -rw-r--r--  0 root root 10 Jan 1 00:00 initramfs.cpio.gz\n";
        assert!(
            validate_tar_listings(
                "Image\ninitramfs.cpio.gz\n",
                symlink_verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );

        // Duplicate entries and mismatched counts must be rejected.
        let dup_verbose = "-rw-r--r--  0 root root 10 Jan 1 00:00 Image\n\
                           -rw-r--r--  0 root root 10 Jan 1 00:00 ./Image\n\
                           -rw-r--r--  0 root root 10 Jan 1 00:00 initramfs.cpio.gz\n";
        assert!(
            validate_tar_listings(
                "Image\n./Image\ninitramfs.cpio.gz\n",
                dup_verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );
        assert!(
            validate_tar_listings(
                "Image\ninitramfs.cpio.gz\n",
                "-rw-r--r--  0 root root 10 Jan 1 00:00 Image\n",
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );
        assert!(validate_base_url("http://example.com/a.tar.gz").is_err());
        assert!(validate_base_url("file:///tmp/a.tar.gz").is_err());
        assert!(validate_base_url("https://example.com/a.tar.gz").is_ok());
    }

    #[test]
    fn parses_valid_sha256sums() {
        let raw = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  Image\n\
                   fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210  initramfs.cpio.gz\n";
        let parsed = parse_sha256sums(raw).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parse_sha256sums("deadbeef  ../Image\n").is_err());
    }
}
