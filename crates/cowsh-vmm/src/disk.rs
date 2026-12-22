use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ext4::validate_disk_size;

const CLONE_NOFOLLOW: u32 = 0x0001;
const COPY_BUF_BYTES: usize = 256 * 1024;

static CLONE_NONCE: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn fclonefileat(
        srcfd: libc::c_int,
        dst_dirfd: libc::c_int,
        dst: *const libc::c_char,
        flags: u32,
    ) -> libc::c_int;
}

#[derive(Debug)]
pub struct ClonedDisk {
    pub file: File,
    pub len: u64,
    pub preserved_path: Option<PathBuf>,
}

/// Clones `src_file` (already opened safely) into `temp_dir` using APFS `fclonefileat(2)`
/// when supported, falling back to streaming `read_at` copy on non-APFS or cross-device filesystems.
///
/// Unless `keep_disk` is true, the destination path is unlinked immediately via `unlinkat(2)`
/// after opening `O_RDWR`, so the CoW clone inode vanishes cleanly even if the host process is killed.
pub fn clone_disk_for_run(
    src_file: &File,
    temp_dir: &Path,
    keep_disk: bool,
) -> io::Result<ClonedDisk> {
    let meta = src_file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "snapshot disk backing is not a regular file",
        ));
    }
    let len = meta.len();
    validate_disk_size(len)?;

    fs::create_dir_all(temp_dir)?;
    let dir_fd = open_dir_nofollow(temp_dir)?;
    for _ in 0..16 {
        let dst_name = unique_clone_name();
        let c_name = CString::new(dst_name.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let clone_rc = unsafe {
            fclonefileat(
                src_file.as_raw_fd(),
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                CLONE_NOFOLLOW,
            )
        };
        let file = if clone_rc == 0 {
            if (meta.permissions().mode() & 0o200) == 0 {
                let chmod_rc = unsafe {
                    libc::fchmodat(
                        dir_fd.as_raw_fd(),
                        c_name.as_ptr(),
                        0o600,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if chmod_rc != 0 {
                    let err = io::Error::last_os_error();
                    unlink_at_logged(&dir_fd, &c_name, &dst_name);
                    return Err(err);
                }
            }
            let raw_fd = unsafe {
                libc::openat(
                    dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = io::Error::last_os_error();
                unlink_at_logged(&dir_fd, &c_name, &dst_name);
                return Err(err);
            }
            let opened = unsafe { File::from_raw_fd(raw_fd) };
            match opened.metadata() {
                Ok(m) if m.file_type().is_file() => opened,
                Ok(_) => {
                    unlink_at_logged(&dir_fd, &c_name, &dst_name);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cloned disk backing is not a regular file",
                    ));
                }
                Err(err) => {
                    unlink_at_logged(&dir_fd, &c_name, &dst_name);
                    return Err(err);
                }
            }
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            if matches!(
                err.raw_os_error(),
                Some(libc::EXDEV | libc::ENOTSUP | libc::EINVAL)
            ) {
                match copy_fd_to_dir_file(src_file, len, &dir_fd, &c_name, &dst_name) {
                    Ok(opened) => opened,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            } else {
                return Err(err);
            }
        };

        let preserved_path = if keep_disk {
            Some(temp_dir.join(dst_name))
        } else {
            let rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::ENOENT) {
                    eprintln!("cowsh: failed to unlink ephemeral disk clone {dst_name}: {err}");
                    return Err(err);
                }
            }
            None
        };

        return Ok(ClonedDisk {
            file,
            len,
            preserved_path,
        });
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique CoW clone path after retries",
    ))
}

/// Populates a staging `base.ext4` from an existing source disk using APFS `fclonefileat(2)`
/// (falling back cleanly to `read_at` copy across filesystems) so the caller's source image is never mutated.
pub fn clone_or_copy_to_staging(src: &Path, dst: &Path) -> io::Result<u64> {
    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let src_fd = unsafe {
        libc::open(
            c_src.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if src_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let src_file = unsafe { File::from_raw_fd(src_fd) };
    let meta = src_file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("disk image {} is not a regular file", src.display()),
        ));
    }
    let len = meta.len();
    validate_disk_size(len)?;

    let parent = match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let dst_name = dst.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "invalid destination disk path")
    })?;
    let dst_name_str = dst_name.to_string_lossy();
    let c_name = CString::new(dst_name.as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let dir_fd = open_dir_nofollow(parent)?;

    let unlink_rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0) };
    if unlink_rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            return Err(err);
        }
    }

    let rc = unsafe {
        fclonefileat(
            src_file.as_raw_fd(),
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            CLONE_NOFOLLOW,
        )
    };
    if rc == 0 {
        let opened_fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if opened_fd < 0 {
            let err = io::Error::last_os_error();
            unlink_at_logged(&dir_fd, &c_name, &dst_name_str);
            return Err(err);
        }
        let cloned = unsafe { File::from_raw_fd(opened_fd) };
        if (meta.permissions().mode() & 0o200) == 0 {
            let chmod_rc = unsafe { libc::fchmod(cloned.as_raw_fd(), 0o600) };
            if chmod_rc != 0 {
                let err = io::Error::last_os_error();
                unlink_at_logged(&dir_fd, &c_name, &dst_name_str);
                return Err(err);
            }
        }
        cloned.sync_data()?;
    } else {
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::EXDEV | libc::ENOTSUP | libc::EINVAL)
        ) {
            let _dst = copy_fd_to_dir_file(&src_file, len, &dir_fd, &c_name, &dst_name_str)?;
        } else {
            return Err(err);
        }
    }
    Ok(len)
}

fn copy_fd_to_dir_file(
    src_file: &File,
    len: u64,
    dir_fd: &File,
    c_name: &CString,
    display_name: &str,
) -> io::Result<File> {
    let raw_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut dst = unsafe { File::from_raw_fd(raw_fd) };
    let copy_res = (|| {
        let mut buf = vec![0u8; COPY_BUF_BYTES];
        let mut offset = 0u64;
        while offset < len {
            let remaining = (len - offset).min(buf.len() as u64) as usize;
            let n = match src_file.read_at(&mut buf[..remaining], offset) {
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "source disk image truncated during copy",
                ));
            }
            dst.write_all(&buf[..n])?;
            offset += n as u64;
        }
        dst.sync_data()?;
        Ok(())
    })();
    if let Err(err) = copy_res {
        unlink_at_logged(dir_fd, c_name, display_name);
        return Err(err);
    }
    Ok(dst)
}

fn unlink_at_logged(dir_fd: &File, c_name: &CString, display_name: &str) {
    let rc = unsafe { libc::unlinkat(dir_fd.as_raw_fd(), c_name.as_ptr(), 0) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("cowsh: failed to unlink temporary disk clone {display_name}: {err}");
        }
    }
}

fn unique_clone_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let nonce = CLONE_NONCE.fetch_add(1, Ordering::Relaxed);
    format!("run-{}-{nanos}-{nonce}.ext4", std::process::id())
}

fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    let c_dir = CString::new(dir.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let fd = unsafe {
        libc::open(
            c_dir.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext4::create_ext4_image;
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn apfs_clonefile_isolates_writes_and_keeps_base_immutable() {
        let base_dir =
            std::env::temp_dir().join(format!("cowsh-clone-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();
        let src_path = base_dir.join("base.ext4");
        create_ext4_image(&src_path, 2 * 1024 * 1024).unwrap();

        let src_file = File::open(&src_path).unwrap();
        let mut clone1 = clone_disk_for_run(&src_file, &base_dir, false).unwrap();
        assert!(clone1.preserved_path.is_none());
        clone1.file.seek(SeekFrom::Start(128 * 1024)).unwrap();
        clone1.file.write_all(b"CLONE1_DIRTY").unwrap();

        let mut clone2 = clone_disk_for_run(&src_file, &base_dir, true).unwrap();
        let preserved = clone2.preserved_path.clone().unwrap();
        assert!(preserved.is_file());
        let mut check = [0u8; 12];
        clone2.file.seek(SeekFrom::Start(128 * 1024)).unwrap();
        clone2.file.read_exact(&mut check).unwrap();
        assert_eq!(check, [0u8; 12]);
        let clone3 = clone_disk_for_run(&src_file, &base_dir, true).unwrap();
        let preserved3 = clone3.preserved_path.clone().unwrap();
        assert_ne!(preserved, preserved3);
        assert!(preserved.is_file());
        assert!(preserved3.is_file());

        drop(clone1);
        drop(clone2);
        drop(clone3);
        let _ = fs::remove_dir_all(&base_dir);
    }
}
