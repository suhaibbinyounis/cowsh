use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use cowsh_vmm::sha256::sha256_file_hex;
use cowsh_vmm::snapshot::atomic_publish_dir;

use crate::store::Store;

pub const DEFAULT_BASE_URL: &str =
    "https://github.com/suhaibbinyounis/cowsh/releases/download/base-0.9.0/cowsh-base-arm64.tar.gz";
pub const DEFAULT_BASE_SHA256: &str =
    "9d20480f00836f73f98b6f5105056ece4a2a9bf6596d4a67a19cdcd75396a12c";

const BUNDLE_SHA256_MARKER: &str = "BUNDLE_SHA256";

struct FetchLock {
    file: File,
}

impl FetchLock {
    fn acquire(lock_path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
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

fn cached_bundle_matches(dest_dir: &Path, expected_sha: &str) -> bool {
    fs::read_to_string(dest_dir.join(BUNDLE_SHA256_MARKER))
        .map(|s| s.trim().eq_ignore_ascii_case(expected_sha.trim()))
        .unwrap_or(false)
}

/// Returns true when the cached base kernel/initramfs bundle exists and matches
/// the expected pinned SHA-256 digest.
pub fn is_cached_base_up_to_date(store: &Store) -> bool {
    let kernel = store.kernel_default();
    let initrd = store.initrd_default();
    let dest_dir = store.kernel_dir();
    let expected_sha =
        std::env::var("COWSH_BASE_SHA256").unwrap_or_else(|_| DEFAULT_BASE_SHA256.to_owned());
    kernel.is_file() && initrd.is_file() && cached_bundle_matches(&dest_dir, &expected_sha)
}

/// Downloads and verifies the pinned ARM64 Linux kernel + BusyBox initramfs bundle
/// into `$COWSH_HOME/kernels/linux-arm64/` atomically if not already cached or outdated.
pub fn ensure_base_images(store: &Store) -> io::Result<(PathBuf, PathBuf)> {
    let kernel = store.kernel_default();
    let initrd = store.initrd_default();
    let dest_dir = store.kernel_dir();
    let expected_sha =
        std::env::var("COWSH_BASE_SHA256").unwrap_or_else(|_| DEFAULT_BASE_SHA256.to_owned());
    if kernel.is_file() && initrd.is_file() && cached_bundle_matches(&dest_dir, &expected_sha) {
        return Ok((kernel, initrd));
    }

    store.ensure()?;
    let kernels_dir = store.root().join("kernels");
    fs::create_dir_all(&kernels_dir)?;
    let _lock = FetchLock::acquire(&kernels_dir.join(".fetch-linux-arm64.lock"))?;

    if kernel.is_file() && initrd.is_file() && cached_bundle_matches(&dest_dir, &expected_sha) {
        return Ok((kernel, initrd));
    }

    let had_existing = kernel.is_file() && initrd.is_file();
    let url = std::env::var("COWSH_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned());

    let work_dir = kernels_dir.join(format!(".staging-linux-arm64-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)?;
    let _cleanup = StagingCleanup(work_dir.clone());

    let archive = work_dir.join("cowsh-base-arm64.tar.gz");
    if had_existing {
        eprintln!("Updating base ARM64 Linux kernel and initramfs from {url}...");
    } else {
        eprintln!("Downloading base ARM64 Linux kernel and initramfs from {url}...");
    }
    let status = Command::new("/usr/bin/curl")
        .args(["-fL", "--retry", "2", "--connect-timeout", "15", "-o"])
        .arg(&archive)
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
    fs::create_dir_all(&extract_dir)?;
    let tar_status = Command::new("/usr/bin/tar")
        .arg("-xzf")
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

    if !kernel.is_file() || !initrd.is_file() {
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
    let mut seen = BTreeMap::<String, ()>::new();
    for raw_line in names.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_tar_member(trimmed).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains disallowed path `{trimmed}`"),
            )
        })?;
        if !allowed_members.contains(&normalized) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains unexpected file `{normalized}`"),
            ));
        }
        seen.insert(normalized.to_owned(), ());
    }
    for required in required_members {
        if !seen.contains_key(*required) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive is missing required file `{required}`"),
            ));
        }
    }
    for line in verbose.lines() {
        let entry = line.trim();
        if entry.is_empty() {
            continue;
        }
        let kind = entry.chars().next().unwrap_or('?');
        if !matches!(kind, '-' | 'd') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive contains non-regular entry `{entry}`"),
            ));
        }
    }
    Ok(())
}

fn normalize_tar_member(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains("..") {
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
    if sums_path.is_file() {
        let meta = fs::symlink_metadata(&sums_path)?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SHA256SUMS is not a regular file",
            ));
        }
        let sums_text = fs::read_to_string(&sums_path)?;
        verify_sha256sums_entries(dir, &sums_text)?;
    }

    for name in ["Image", "initramfs.cpio.gz", "SHA256SUMS"] {
        let p = dir.join(name);
        if p.is_file() {
            File::open(&p)?.sync_all()?;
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

        let symlink_verbose = "lrwxr-xr-x  0 root root 0 Jan 1 00:00 Image -> /etc/passwd\n";
        assert!(
            validate_tar_listings(
                "Image\ninitramfs.cpio.gz\n",
                symlink_verbose,
                &[".", "SHA256SUMS", "Image", "initramfs.cpio.gz"],
                &["Image", "initramfs.cpio.gz"],
            )
            .is_err()
        );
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
