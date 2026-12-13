use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::store::Store;

pub const DEFAULT_BASE_URL: &str =
    "https://github.com/suhaibbinyounis/cowsh/releases/download/v0.1.0/cowsh-base-arm64.tar.gz";
pub const DEFAULT_BASE_SHA256: &str =
    "f1d5f812d52b6cce091b34b748b1af2c4a38fa375906681a75ca47eae2b38f85";

/// Downloads and verifies the pinned ARM64 Linux kernel + BusyBox initramfs bundle
/// into `$COWSH_HOME/kernels/linux-arm64/` if not already cached.
pub fn ensure_base_images(store: &Store) -> io::Result<(PathBuf, PathBuf)> {
    let kernel = store.kernel_default();
    let initrd = store.initrd_default();
    if kernel.is_file() && initrd.is_file() {
        return Ok((kernel, initrd));
    }

    store.ensure()?;
    let url = std::env::var("COWSH_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned());
    let expected_sha =
        std::env::var("COWSH_BASE_SHA256").unwrap_or_else(|_| DEFAULT_BASE_SHA256.to_owned());

    let work_dir = store
        .root()
        .join("tmp")
        .join(format!("fetch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)?;

    let res = (|| {
        let archive = work_dir.join("cowsh-base-arm64.tar.gz");
        eprintln!("Downloading base ARM64 Linux kernel and initramfs from {url}...");
        let status = Command::new("/usr/bin/curl")
            .args(["-fSL", "--retry", "2", "-o"])
            .arg(&archive)
            .arg(&url)
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "curl failed downloading {url} ({status})"
            )));
        }

        verify_sha256(&archive, &expected_sha)?;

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
                "tar failed extracting base bundle ({tar_status})"
            )));
        }

        let sums_path = extract_dir.join("SHA256SUMS");
        if sums_path.is_file() {
            let check = Command::new("/usr/bin/shasum")
                .args(["-a", "256", "-c", "SHA256SUMS"])
                .current_dir(&extract_dir)
                .status()?;
            if !check.success() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "base image internal SHA256SUMS verification failed",
                ));
            }
        }

        let dest_dir = store.kernel_dir();
        fs::create_dir_all(&dest_dir)?;
        for name in ["Image", "initramfs.cpio.gz", "SHA256SUMS"] {
            let src = extract_dir.join(name);
            if src.is_file() {
                let tmp_dst = dest_dir.join(format!(".{name}.{}.tmp", std::process::id()));
                fs::copy(&src, &tmp_dst)?;
                fs::rename(&tmp_dst, dest_dir.join(name))?;
            }
        }

        if !kernel.is_file() || !initrd.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "downloaded archive is missing Image or initramfs.cpio.gz",
            ));
        }
        Ok((kernel.clone(), initrd.clone()))
    })();

    let _ = fs::remove_dir_all(&work_dir);
    res
}

fn verify_sha256(path: &Path, expected_hex: &str) -> io::Result<()> {
    let out = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other("shasum -a 256 failed"));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let actual = parse_shasum_hex(&stdout)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unexpected shasum output"))?;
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

fn parse_shasum_hex(stdout: &str) -> Option<&str> {
    stdout.split_whitespace().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shasum_output() {
        assert_eq!(
            parse_shasum_hex("abc123  /tmp/foo.tar.gz\n"),
            Some("abc123")
        );
    }
}
