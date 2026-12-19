use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use crate::devices::MmioDevice;
use crate::devices::virtio_queue::{VirtqChain, Virtqueue, VirtqueueState};
use crate::memory::GuestMemory;

const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_MMIO_VERSION: u32 = 2;
const VIRTIO_ID_FS: u32 = 26;
const COWSH_VENDOR_ID: u32 = 0x4357_5348; // "CWSH"

const VIRTIO_F_VERSION_1: u64 = 1 << 32;
const VIRTIO_MMIO_INT_VRING: u32 = 1;

const QUEUE_HIPRIO: usize = 0;
const QUEUE_REQUEST: usize = 1;
const QUEUE_MAX_SIZE: u16 = 128;

const FS_TAG_BYTES: usize = 36;
const FS_CONFIG_BYTES: usize = 40;
const MAX_FUSE_REQ_BYTES: usize = 2 * 1024 * 1024;
const MAX_WRITE_BYTES: u32 = 64 * 1024;
const MAX_READAHEAD_BYTES: u32 = 128 * 1024;

// FUSE protocol version and root node ID.
const FUSE_KERNEL_VERSION: u32 = 7;
const FUSE_KERNEL_MINOR_VERSION: u32 = 31;
const FUSE_ROOT_ID: u64 = 1;

// FUSE opcodes (Linux include/uapi/linux/fuse.h).
const FUSE_LOOKUP: u32 = 1;
const FUSE_FORGET: u32 = 2;
const FUSE_GETATTR: u32 = 3;
const FUSE_SETATTR: u32 = 4;
const FUSE_READLINK: u32 = 5;
const FUSE_SYMLINK: u32 = 6;
const FUSE_MKDIR: u32 = 9;
const FUSE_UNLINK: u32 = 10;
const FUSE_RMDIR: u32 = 11;
const FUSE_RENAME: u32 = 12;
const FUSE_OPEN: u32 = 14;
const FUSE_READ: u32 = 15;
const FUSE_WRITE: u32 = 16;
const FUSE_STATFS: u32 = 17;
const FUSE_RELEASE: u32 = 18;
const FUSE_FSYNC: u32 = 20;
const FUSE_FLUSH: u32 = 25;
const FUSE_INIT: u32 = 26;
const FUSE_OPENDIR: u32 = 27;
const FUSE_READDIR: u32 = 28;
const FUSE_RELEASEDIR: u32 = 29;
const FUSE_FSYNCDIR: u32 = 30;
const FUSE_ACCESS: u32 = 34;
const FUSE_CREATE: u32 = 35;
const FUSE_DESTROY: u32 = 38;
const FUSE_BATCH_FORGET: u32 = 42;
const FUSE_READDIRPLUS: u32 = 44;
const FUSE_RENAME2: u32 = 45;
const FUSE_LSEEK: u32 = 46;

// FUSE_INIT flags.
const FUSE_ASYNC_READ: u32 = 1 << 0;
const FUSE_BIG_WRITES: u32 = 1 << 5;
const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
const FUSE_READDIRPLUS_AUTO: u32 = 1 << 14;

// FUSE_SETATTR valid bits.
const FATTR_MODE: u32 = 1 << 0;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

// Linux ARM64 open(2) flags (asm-generic/fcntl.h).
const LINUX_O_ACCMODE: u32 = 0o3;
const LINUX_O_WRONLY: u32 = 0o1;
const LINUX_O_RDWR: u32 = 0o2;
const LINUX_O_CREAT: u32 = 0o100;
const LINUX_O_EXCL: u32 = 0o200;
const LINUX_O_TRUNC: u32 = 0o1000;
const LINUX_O_APPEND: u32 = 0o2000;

// Linux ARM64 errno values (these diverge from macOS above 34).
const LINUX_EPERM: i32 = 1;
const LINUX_ENOENT: i32 = 2;
const LINUX_EINTR: i32 = 4;
const LINUX_EIO: i32 = 5;
const LINUX_EBADF: i32 = 9;
const LINUX_EAGAIN: i32 = 11;
const LINUX_ENOMEM: i32 = 12;
const LINUX_EACCES: i32 = 13;
const LINUX_EBUSY: i32 = 16;
const LINUX_EEXIST: i32 = 17;
const LINUX_EXDEV: i32 = 18;
const LINUX_ENODEV: i32 = 19;
const LINUX_ENOTDIR: i32 = 20;
const LINUX_EISDIR: i32 = 21;
const LINUX_EINVAL: i32 = 22;
const LINUX_EMFILE: i32 = 24;
const LINUX_EFBIG: i32 = 27;
const LINUX_ENOSPC: i32 = 28;
const LINUX_ESPIPE: i32 = 29;
const LINUX_EROFS: i32 = 30;
const LINUX_EMLINK: i32 = 31;
const LINUX_EPIPE: i32 = 32;
const LINUX_ERANGE: i32 = 34;
const LINUX_ENAMETOOLONG: i32 = 36;
const LINUX_ENOSYS: i32 = 38;
const LINUX_ENOTEMPTY: i32 = 39;
const LINUX_ELOOP: i32 = 40;
const LINUX_EOPNOTSUPP: i32 = 95;

// Linux RENAME2 flags.
const LINUX_RENAME_NOREPLACE: u32 = 1 << 0;
const LINUX_RENAME_EXCHANGE: u32 = 1 << 1;

// Linux FUSE header sizes.
const FUSE_IN_HEADER_SIZE: usize = 40;
const FUSE_OUT_HEADER_SIZE: usize = 16;
const FUSE_ATTR_SIZE: usize = 88;
const FUSE_ENTRY_OUT_SIZE: usize = 128;
const FUSE_ATTR_OUT_SIZE: usize = 104;
const FUSE_OPEN_OUT_SIZE: usize = 16;
const FUSE_INIT_OUT_SIZE: usize = 64;
const FUSE_DIRENT_HEADER_SIZE: usize = 24;

// POSIX d_type constants (identical on macOS and Linux).
const DT_UNKNOWN: u32 = 0;
const DT_FIFO: u32 = 1;
const DT_CHR: u32 = 2;
const DT_DIR: u32 = 4;
const DT_BLK: u32 = 6;
const DT_REG: u32 = 8;
const DT_LNK: u32 = 10;
const DT_SOCK: u32 = 12;

/// Host directory configuration exported over VirtIO-fs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDir {
    pub host_path: PathBuf,
    pub tag: String,
    pub read_only: bool,
}

impl SharedDir {
    /// Creates a read-write shared directory with the default `"host"` mount tag.
    pub fn new(host_path: impl Into<PathBuf>) -> Self {
        Self {
            host_path: host_path.into(),
            tag: "host".to_owned(),
            read_only: false,
        }
    }

    /// Creates a read-only shared directory with the default `"host"` mount tag.
    pub fn read_only(host_path: impl Into<PathBuf>) -> Self {
        Self {
            host_path: host_path.into(),
            tag: "host".to_owned(),
            read_only: true,
        }
    }

    /// Overrides the VirtIO-fs mount tag (1..=36 UTF-8 bytes).
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = tag.into();
        self
    }
}

#[derive(Debug, Clone)]
pub struct VirtioFsSnapshot {
    pub device_features_sel: u32,
    pub driver_features: u64,
    pub driver_features_sel: u32,
    pub queue_sel: u32,
    pub interrupt_status: u32,
    pub status: u32,
    pub queues: [VirtqueueState; 2],
}

#[derive(Debug, Clone)]
struct DirEntrySnapshot {
    name: Vec<u8>,
    ino: u64,
    typ: u32,
    is_dot: bool,
}

struct FsBackend {
    root_dir: PathBuf,
    read_only: bool,
    next_nodeid: u64,
    next_fh: u64,
    inodes: HashMap<u64, PathBuf>,
    path_to_nodeid: HashMap<PathBuf, u64>,
    lookup_counts: HashMap<u64, u64>,
    open_files: HashMap<u64, File>,
    open_dirs: HashMap<u64, (u64, Vec<DirEntrySnapshot>)>,
}

impl FsBackend {
    fn new(root_dir: PathBuf, read_only: bool) -> Self {
        let mut inodes = HashMap::new();
        let mut path_to_nodeid = HashMap::new();
        let mut lookup_counts = HashMap::new();
        inodes.insert(FUSE_ROOT_ID, root_dir.clone());
        path_to_nodeid.insert(root_dir.clone(), FUSE_ROOT_ID);
        lookup_counts.insert(FUSE_ROOT_ID, 1);
        Self {
            root_dir,
            read_only,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_fh: 1,
            inodes,
            path_to_nodeid,
            lookup_counts,
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
        }
    }

    fn alloc_fh(&mut self) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.wrapping_add(1).max(1);
        fh
    }

    fn get_or_insert_nodeid(&mut self, path: PathBuf, bump_lookup: bool) -> u64 {
        if let Some(&id) = self.path_to_nodeid.get(&path) {
            if bump_lookup {
                *self.lookup_counts.entry(id).or_insert(0) += 1;
            }
            return id;
        }
        let id = self.next_nodeid;
        self.next_nodeid = self.next_nodeid.wrapping_add(1).max(FUSE_ROOT_ID + 1);
        self.inodes.insert(id, path.clone());
        self.path_to_nodeid.insert(path, id);
        if bump_lookup {
            self.lookup_counts.insert(id, 1);
        }
        id
    }

    fn forget_node(&mut self, nodeid: u64, nlookup: u64) {
        if nodeid == FUSE_ROOT_ID || nlookup == 0 {
            return;
        }
        let remove = if let Some(count) = self.lookup_counts.get_mut(&nodeid) {
            *count = count.saturating_sub(nlookup);
            *count == 0
        } else {
            false
        };
        if remove {
            self.lookup_counts.remove(&nodeid);
            if let Some(path) = self.inodes.remove(&nodeid) {
                self.path_to_nodeid.remove(&path);
            }
        }
    }

    fn node_path(&self, nodeid: u64) -> Result<&Path, i32> {
        self.inodes
            .get(&nodeid)
            .map(PathBuf::as_path)
            .ok_or(LINUX_ENOENT)
    }

    fn ensure_confined_dir(&self, path: &Path) -> Result<PathBuf, i32> {
        let canon = fs::canonicalize(path).map_err(io_err_to_linux)?;
        if !canon.starts_with(&self.root_dir) {
            return Err(LINUX_EACCES);
        }
        Ok(canon)
    }

    /// Confirms an existing path does not escape `root_dir` via a symlink.
    fn ensure_confined_open(&self, path: &Path) -> Result<PathBuf, i32> {
        let meta = fs::symlink_metadata(path).map_err(io_err_to_linux)?;
        if meta.file_type().is_symlink() {
            let canon = fs::canonicalize(path).map_err(io_err_to_linux)?;
            if !canon.starts_with(&self.root_dir) {
                return Err(LINUX_EACCES);
            }
            return Ok(canon);
        }
        if !path.starts_with(&self.root_dir) {
            return Err(LINUX_EACCES);
        }
        Ok(path.to_path_buf())
    }

    fn resolve_child(&self, parent_id: u64, name: &[u8]) -> Result<PathBuf, i32> {
        let comp = validate_component(name)?;
        let parent = self.node_path(parent_id)?.to_path_buf();
        let parent_canon = self.ensure_confined_dir(&parent)?;
        Ok(parent_canon.join(comp))
    }

    fn update_paths_after_rename(&mut self, old_path: &Path, new_path: &Path) {
        let affected: Vec<(u64, PathBuf)> = self
            .inodes
            .iter()
            .filter_map(|(&id, p)| {
                if p == old_path {
                    Some((id, new_path.to_path_buf()))
                } else if let Ok(rel) = p.strip_prefix(old_path) {
                    Some((id, new_path.join(rel)))
                } else {
                    None
                }
            })
            .collect();
        for (id, updated) in affected {
            if let Some(prev) = self.inodes.insert(id, updated.clone()) {
                self.path_to_nodeid.remove(&prev);
            }
            self.path_to_nodeid.insert(updated, id);
        }
    }

    fn handle_request(&mut self, req: &[u8]) -> Option<Vec<u8>> {
        if req.len() < FUSE_IN_HEADER_SIZE {
            return None;
        }
        let opcode = read_u32(req, 4);
        let unique = read_u64(req, 8);
        let nodeid = read_u64(req, 16);
        let body = &req[FUSE_IN_HEADER_SIZE..];

        match opcode {
            FUSE_FORGET => {
                if body.len() >= 8 {
                    let nlookup = read_u64(body, 0);
                    self.forget_node(nodeid, nlookup);
                }
                return None;
            }
            FUSE_BATCH_FORGET => {
                if body.len() >= 8 {
                    let count = read_u32(body, 0) as usize;
                    let mut off = 8;
                    for _ in 0..count {
                        if off + 16 > body.len() {
                            break;
                        }
                        let id = read_u64(body, off);
                        let nlookup = read_u64(body, off + 8);
                        self.forget_node(id, nlookup);
                        off += 16;
                    }
                }
                return None;
            }
            _ => {}
        }

        let result: Result<Vec<u8>, i32> = match opcode {
            FUSE_INIT => self.op_init(body),
            FUSE_DESTROY => {
                self.open_files.clear();
                self.open_dirs.clear();
                Ok(Vec::new())
            }
            FUSE_LOOKUP => self.op_lookup(nodeid, body),
            FUSE_GETATTR => self.op_getattr(nodeid, body),
            FUSE_SETATTR => self.op_setattr(nodeid, body),
            FUSE_READLINK => self.op_readlink(nodeid),
            FUSE_SYMLINK => self.op_symlink(nodeid, body),
            FUSE_MKDIR => self.op_mkdir(nodeid, body),
            FUSE_UNLINK => self.op_unlink(nodeid, body),
            FUSE_RMDIR => self.op_rmdir(nodeid, body),
            FUSE_RENAME => self.op_rename(nodeid, body, false),
            FUSE_RENAME2 => self.op_rename(nodeid, body, true),
            FUSE_OPEN => self.op_open(nodeid, body),
            FUSE_CREATE => self.op_create(nodeid, body),
            FUSE_READ => self.op_read(body),
            FUSE_WRITE => self.op_write(body),
            FUSE_FLUSH => self.op_flush(body),
            FUSE_FSYNC => self.op_fsync(body),
            FUSE_RELEASE => {
                if body.len() >= 8 {
                    let fh = read_u64(body, 0);
                    self.open_files.remove(&fh);
                }
                Ok(Vec::new())
            }
            FUSE_OPENDIR => self.op_opendir(nodeid),
            FUSE_READDIR => self.op_readdir(body, false),
            FUSE_READDIRPLUS => self.op_readdir(body, true),
            FUSE_RELEASEDIR => {
                if body.len() >= 8 {
                    let fh = read_u64(body, 0);
                    self.open_dirs.remove(&fh);
                }
                Ok(Vec::new())
            }
            FUSE_FSYNCDIR => {
                if self.read_only {
                    Err(LINUX_EROFS)
                } else {
                    Ok(Vec::new())
                }
            }
            FUSE_STATFS => self.op_statfs(),
            FUSE_ACCESS => self.op_access(nodeid, body),
            FUSE_LSEEK => self.op_lseek(body),
            _ => Err(LINUX_ENOSYS),
        };

        Some(encode_fuse_reply(unique, result))
    }

    fn op_init(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 16 {
            return Err(LINUX_EINVAL);
        }
        let major = read_u32(body, 0);
        let _minor = read_u32(body, 4);
        let max_readahead = read_u32(body, 8).min(MAX_READAHEAD_BYTES);
        let in_flags = read_u32(body, 12);
        if major != FUSE_KERNEL_VERSION {
            return Err(LINUX_EPROTO_FALLBACK);
        }
        let supported =
            FUSE_ASYNC_READ | FUSE_BIG_WRITES | FUSE_DO_READDIRPLUS | FUSE_READDIRPLUS_AUTO;
        let flags = in_flags & supported;

        let mut out = vec![0u8; FUSE_INIT_OUT_SIZE];
        write_u32(&mut out, 0, FUSE_KERNEL_VERSION);
        write_u32(&mut out, 4, FUSE_KERNEL_MINOR_VERSION);
        write_u32(&mut out, 8, max_readahead);
        write_u32(&mut out, 12, flags);
        write_u16(&mut out, 16, 16); // max_background
        write_u16(&mut out, 18, 12); // congestion_threshold
        write_u32(&mut out, 20, MAX_WRITE_BYTES);
        write_u32(&mut out, 24, 1); // time_gran (1 ns)
        write_u16(&mut out, 28, 32); // max_pages
        Ok(out)
    }

    fn op_lookup(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = read_cstr(body)?;
        let child_path = self.resolve_child(parent_id, name)?;
        let meta = fs::symlink_metadata(&child_path).map_err(io_err_to_linux)?;
        let nodeid = self.get_or_insert_nodeid(child_path, true);
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out(&mut out, nodeid, &meta);
        Ok(out)
    }

    fn op_getattr(&self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let meta = if body.len() >= 16 && (read_u32(body, 0) & FATTR_FH) != 0 {
            let fh = read_u64(body, 8);
            if let Some(file) = self.open_files.get(&fh) {
                file.metadata().map_err(io_err_to_linux)?
            } else {
                let path = self.node_path(nodeid)?;
                fs::symlink_metadata(path).map_err(io_err_to_linux)?
            }
        } else {
            let path = self.node_path(nodeid)?;
            fs::symlink_metadata(path).map_err(io_err_to_linux)?
        };
        let mut out = vec![0u8; FUSE_ATTR_OUT_SIZE];
        encode_attr_out(&mut out, nodeid, &meta);
        Ok(out)
    }

    fn op_setattr(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() < 88 {
            return Err(LINUX_EINVAL);
        }
        let valid = read_u32(body, 0);
        let fh = read_u64(body, 8);
        let size = read_u64(body, 16);
        let atime = read_u64(body, 32) as i64;
        let mtime = read_u64(body, 40) as i64;
        let atimensec = read_u32(body, 56) as i64;
        let mtimensec = read_u32(body, 60) as i64;
        let mode = read_u32(body, 68);

        let path = self.node_path(nodeid)?.to_path_buf();
        let target_path = self.ensure_confined_open(&path)?;

        if (valid & FATTR_SIZE) != 0 {
            if (valid & FATTR_FH) != 0
                && let Some(file) = self.open_files.get(&fh)
            {
                file.set_len(size).map_err(io_err_to_linux)?;
            } else {
                let file = OpenOptions::new()
                    .write(true)
                    .open(&target_path)
                    .map_err(io_err_to_linux)?;
                file.set_len(size).map_err(io_err_to_linux)?;
            }
        }
        if (valid & FATTR_MODE) != 0 {
            fs::set_permissions(&target_path, fs::Permissions::from_mode(mode & 0o7777))
                .map_err(io_err_to_linux)?;
        }
        if (valid & (FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW)) != 0 {
            let ts_atime = if (valid & FATTR_ATIME_NOW) != 0 {
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_NOW,
                }
            } else if (valid & FATTR_ATIME) != 0 {
                libc::timespec {
                    tv_sec: atime,
                    tv_nsec: atimensec,
                }
            } else {
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                }
            };
            let ts_mtime = if (valid & FATTR_MTIME_NOW) != 0 {
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_NOW,
                }
            } else if (valid & FATTR_MTIME) != 0 {
                libc::timespec {
                    tv_sec: mtime,
                    tv_nsec: mtimensec,
                }
            } else {
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                }
            };
            let c_path = path_to_cstring(&path)?;
            let times = [ts_atime, ts_mtime];
            let rc = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(io_err_to_linux(io::Error::last_os_error()));
            }
        }

        let meta = fs::symlink_metadata(&path).map_err(io_err_to_linux)?;
        let mut out = vec![0u8; FUSE_ATTR_OUT_SIZE];
        encode_attr_out(&mut out, nodeid, &meta);
        Ok(out)
    }

    fn op_readlink(&self, nodeid: u64) -> Result<Vec<u8>, i32> {
        let path = self.node_path(nodeid)?;
        let target = fs::read_link(path).map_err(io_err_to_linux)?;
        Ok(target.as_os_str().as_bytes().to_vec())
    }

    fn op_symlink(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let (name, rest) = split_cstr(body)?;
        let target_bytes = read_cstr(rest)?;
        let link_path = self.resolve_child(parent_id, name)?;
        let target_str = std::str::from_utf8(target_bytes).map_err(|_| LINUX_EINVAL)?;
        symlink(target_str, &link_path).map_err(io_err_to_linux)?;
        let meta = fs::symlink_metadata(&link_path).map_err(io_err_to_linux)?;
        let nodeid = self.get_or_insert_nodeid(link_path, true);
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out(&mut out, nodeid, &meta);
        Ok(out)
    }

    fn op_mkdir(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() < 8 {
            return Err(LINUX_EINVAL);
        }
        let mode = read_u32(body, 0);
        let umask = read_u32(body, 4);
        let name = read_cstr(&body[8..])?;
        let dir_path = self.resolve_child(parent_id, name)?;
        fs::create_dir(&dir_path).map_err(io_err_to_linux)?;
        let eff_mode = (mode & !umask) & 0o7777;
        if eff_mode != 0 {
            let _ = fs::set_permissions(&dir_path, fs::Permissions::from_mode(eff_mode));
        }
        let meta = fs::symlink_metadata(&dir_path).map_err(io_err_to_linux)?;
        let nodeid = self.get_or_insert_nodeid(dir_path, true);
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out(&mut out, nodeid, &meta);
        Ok(out)
    }

    fn op_unlink(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let name = read_cstr(body)?;
        let child_path = self.resolve_child(parent_id, name)?;
        fs::remove_file(&child_path).map_err(io_err_to_linux)?;
        if let Some(id) = self.path_to_nodeid.remove(&child_path) {
            self.inodes.remove(&id);
            self.lookup_counts.remove(&id);
        }
        Ok(Vec::new())
    }

    fn op_rmdir(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let name = read_cstr(body)?;
        let child_path = self.resolve_child(parent_id, name)?;
        fs::remove_dir(&child_path).map_err(io_err_to_linux)?;
        if let Some(id) = self.path_to_nodeid.remove(&child_path) {
            self.inodes.remove(&id);
            self.lookup_counts.remove(&id);
        }
        Ok(Vec::new())
    }

    fn op_rename(
        &mut self,
        old_parent_id: u64,
        body: &[u8],
        is_rename2: bool,
    ) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let header_len = if is_rename2 { 16 } else { 8 };
        if body.len() < header_len {
            return Err(LINUX_EINVAL);
        }
        let new_parent_id = read_u64(body, 0);
        let flags = if is_rename2 { read_u32(body, 8) } else { 0 };
        if (flags & LINUX_RENAME_EXCHANGE) != 0
            || (flags & !(LINUX_RENAME_NOREPLACE | LINUX_RENAME_EXCHANGE)) != 0
        {
            return Err(LINUX_EINVAL);
        }
        let (old_name, rest) = split_cstr(&body[header_len..])?;
        let new_name = read_cstr(rest)?;
        let old_path = self.resolve_child(old_parent_id, old_name)?;
        let new_path = self.resolve_child(new_parent_id, new_name)?;
        if (flags & LINUX_RENAME_NOREPLACE) != 0 && fs::symlink_metadata(&new_path).is_ok() {
            return Err(LINUX_EEXIST);
        }
        fs::rename(&old_path, &new_path).map_err(io_err_to_linux)?;
        self.update_paths_after_rename(&old_path, &new_path);
        Ok(Vec::new())
    }

    fn op_open(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 8 {
            return Err(LINUX_EINVAL);
        }
        let flags = read_u32(body, 0);
        let acc = flags & LINUX_O_ACCMODE;
        let wants_write = acc == LINUX_O_WRONLY
            || acc == LINUX_O_RDWR
            || (flags & (LINUX_O_TRUNC | LINUX_O_APPEND | LINUX_O_CREAT)) != 0;
        if self.read_only && wants_write {
            return Err(LINUX_EROFS);
        }
        let path = self.node_path(nodeid)?.to_path_buf();
        let target = self.ensure_confined_open(&path)?;

        let mut opts = OpenOptions::new();
        match acc {
            LINUX_O_WRONLY => {
                opts.write(true);
            }
            LINUX_O_RDWR => {
                opts.read(true).write(true);
            }
            _ => {
                opts.read(true);
            }
        }
        if (flags & LINUX_O_TRUNC) != 0 {
            opts.truncate(true);
        }
        if (flags & LINUX_O_APPEND) != 0 {
            opts.append(true);
        }
        let file = opts.open(&target).map_err(io_err_to_linux)?;
        let fh = self.alloc_fh();
        self.open_files.insert(fh, file);
        let mut out = vec![0u8; FUSE_OPEN_OUT_SIZE];
        write_u64(&mut out, 0, fh);
        Ok(out)
    }

    fn op_create(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() < 16 {
            return Err(LINUX_EINVAL);
        }
        let flags = read_u32(body, 0);
        let mode = read_u32(body, 4);
        let umask = read_u32(body, 8);
        let name = read_cstr(&body[16..])?;
        let child_path = self.resolve_child(parent_id, name)?;

        let mut opts = OpenOptions::new();
        let acc = flags & LINUX_O_ACCMODE;
        match acc {
            LINUX_O_WRONLY => {
                opts.write(true);
            }
            _ => {
                opts.read(true).write(true);
            }
        }
        if (flags & LINUX_O_EXCL) != 0 {
            opts.create_new(true);
        } else {
            opts.create(true);
        }
        if (flags & LINUX_O_TRUNC) != 0 {
            opts.truncate(true);
        }
        if (flags & LINUX_O_APPEND) != 0 {
            opts.append(true);
        }
        let file = opts.open(&child_path).map_err(io_err_to_linux)?;
        let eff_mode = (mode & !umask) & 0o7777;
        if eff_mode != 0 {
            let _ = fs::set_permissions(&child_path, fs::Permissions::from_mode(eff_mode));
        }
        let meta = file.metadata().map_err(io_err_to_linux)?;
        let nodeid = self.get_or_insert_nodeid(child_path, true);
        let fh = self.alloc_fh();
        self.open_files.insert(fh, file);

        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE + FUSE_OPEN_OUT_SIZE];
        encode_entry_out(&mut out[..FUSE_ENTRY_OUT_SIZE], nodeid, &meta);
        write_u64(&mut out, FUSE_ENTRY_OUT_SIZE, fh);
        Ok(out)
    }

    fn op_read(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 20 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let offset = read_u64(body, 8);
        let size = (read_u32(body, 16) as usize).min(MAX_FUSE_REQ_BYTES);
        let file = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let mut buf = vec![0u8; size];
        let mut filled = 0usize;
        while filled < size {
            match file.read_at(&mut buf[filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_err_to_linux(e)),
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }

    fn op_write(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() < 40 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let offset = read_u64(body, 8);
        let size = read_u32(body, 16) as usize;
        let data = body.get(40..40 + size).ok_or(LINUX_EINVAL)?;
        let file = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let mut written = 0usize;
        while written < data.len() {
            match file.write_at(&data[written..], offset + written as u64) {
                Ok(0) => return Err(LINUX_EIO),
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_err_to_linux(e)),
            }
        }
        let mut out = vec![0u8; 8];
        write_u32(&mut out, 0, written as u32);
        Ok(out)
    }

    fn op_flush(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 8 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        if !self.open_files.contains_key(&fh) {
            return Err(LINUX_EBADF);
        }
        Ok(Vec::new())
    }

    fn op_fsync(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() < 16 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let flags = read_u32(body, 8);
        let file = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        if (flags & 1) != 0 {
            file.sync_data().map_err(io_err_to_linux)?;
        } else {
            file.sync_all().map_err(io_err_to_linux)?;
        }
        Ok(Vec::new())
    }

    fn op_opendir(&mut self, nodeid: u64) -> Result<Vec<u8>, i32> {
        let path = self.node_path(nodeid)?.to_path_buf();
        let target = self.ensure_confined_dir(&path)?;
        let dir_meta = fs::symlink_metadata(&target).map_err(io_err_to_linux)?;
        let mut entries = Vec::new();
        entries.push(DirEntrySnapshot {
            name: b".".to_vec(),
            ino: dir_meta.ino(),
            typ: DT_DIR,
            is_dot: true,
        });
        entries.push(DirEntrySnapshot {
            name: b"..".to_vec(),
            ino: dir_meta.ino(),
            typ: DT_DIR,
            is_dot: true,
        });
        for item in fs::read_dir(&target).map_err(io_err_to_linux)? {
            let item = item.map_err(io_err_to_linux)?;
            let name = item.file_name().as_bytes().to_vec();
            if name.is_empty() || name == b"." || name == b".." {
                continue;
            }
            let meta = fs::symlink_metadata(item.path()).map_err(io_err_to_linux)?;
            entries.push(DirEntrySnapshot {
                name,
                ino: meta.ino(),
                typ: mode_to_dtype(meta.mode()),
                is_dot: false,
            });
        }
        let fh = self.alloc_fh();
        self.open_dirs.insert(fh, (nodeid, entries));
        let mut out = vec![0u8; FUSE_OPEN_OUT_SIZE];
        write_u64(&mut out, 0, fh);
        Ok(out)
    }

    fn op_readdir(&mut self, body: &[u8], plus: bool) -> Result<Vec<u8>, i32> {
        if body.len() < 20 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let offset = read_u64(body, 8) as usize;
        let max_size = (read_u32(body, 16) as usize).min(MAX_FUSE_REQ_BYTES);
        let (dir_nodeid, entries) = self.open_dirs.get(&fh).cloned().ok_or(LINUX_EBADF)?;
        let dir_path = self.node_path(dir_nodeid)?.to_path_buf();

        let mut out = Vec::with_capacity(max_size.min(16 * 1024));
        for (idx, entry) in entries.iter().enumerate().skip(offset) {
            let next_off = (idx + 1) as u64;
            let name_len = entry.name.len();
            let dirent_len = align_up_8(FUSE_DIRENT_HEADER_SIZE + name_len);
            let record_len = if plus {
                FUSE_ENTRY_OUT_SIZE + dirent_len
            } else {
                dirent_len
            };
            if out.len() + record_len > max_size {
                break;
            }
            if plus {
                let mut entry_out = [0u8; FUSE_ENTRY_OUT_SIZE];
                if !entry.is_dot {
                    let child_path = dir_path.join(std::ffi::OsStr::from_bytes(&entry.name));
                    if let Ok(meta) = fs::symlink_metadata(&child_path) {
                        let child_id = self.get_or_insert_nodeid(child_path, true);
                        encode_entry_out(&mut entry_out, child_id, &meta);
                    }
                }
                out.extend_from_slice(&entry_out);
            }
            let start = out.len();
            out.resize(start + dirent_len, 0);
            write_u64(&mut out, start, entry.ino);
            write_u64(&mut out, start + 8, next_off);
            write_u32(&mut out, start + 16, name_len as u32);
            write_u32(&mut out, start + 20, entry.typ);
            out[start + FUSE_DIRENT_HEADER_SIZE..start + FUSE_DIRENT_HEADER_SIZE + name_len]
                .copy_from_slice(&entry.name);
        }
        Ok(out)
    }

    fn op_statfs(&self) -> Result<Vec<u8>, i32> {
        let c_path = path_to_cstring(&self.root_dir)?;
        let mut st = unsafe { std::mem::zeroed::<libc::statvfs>() };
        if unsafe { libc::statvfs(c_path.as_ptr(), &mut st) } != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        let mut out = vec![0u8; 80];
        write_u64(&mut out, 0, st.f_blocks as u64);
        write_u64(&mut out, 8, st.f_bfree as u64);
        write_u64(&mut out, 16, st.f_bavail as u64);
        write_u64(&mut out, 24, st.f_files as u64);
        write_u64(&mut out, 32, st.f_ffree as u64);
        write_u32(&mut out, 40, st.f_bsize as u32);
        write_u32(&mut out, 44, st.f_namemax as u32);
        write_u32(&mut out, 48, st.f_frsize as u32);
        Ok(out)
    }

    fn op_access(&self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 4 {
            return Err(LINUX_EINVAL);
        }
        let mask = read_u32(body, 0);
        if self.read_only && (mask & (libc::W_OK as u32)) != 0 {
            return Err(LINUX_EROFS);
        }
        let path = self.node_path(nodeid)?;
        let c_path = path_to_cstring(path)?;
        let rc = unsafe { libc::access(c_path.as_ptr(), mask as libc::c_int) };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        Ok(Vec::new())
    }

    fn op_lseek(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 20 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let offset = read_u64(body, 8);
        let whence = read_u32(body, 16);
        let file = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let len = file.metadata().map_err(io_err_to_linux)?.len();
        // SEEK_DATA (3) / SEEK_HOLE (4): report a single contiguous data region.
        let new_off = match whence {
            3 => {
                if offset >= len {
                    return Err(6); // ENXIO
                }
                offset
            }
            4 => {
                if offset >= len {
                    return Err(6); // ENXIO
                }
                len
            }
            _ => return Err(LINUX_EINVAL),
        };
        let mut out = vec![0u8; 8];
        write_u64(&mut out, 0, new_off);
        Ok(out)
    }
}

const LINUX_EPROTO_FALLBACK: i32 = 71;

/// VirtIO-MMIO v2 filesystem device (device ID 26) serving a confined host directory over FUSE.
pub struct VirtioFs {
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    interrupt_status: u32,
    status: u32,
    queues: [Virtqueue; 2],
    notify_pending: bool,
    config: [u8; FS_CONFIG_BYTES],
    present: bool,
    backend: Option<FsBackend>,
    req_buf: Vec<u8>,
}

impl Default for VirtioFs {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioFs {
    pub fn new() -> Self {
        let mut config = [0u8; FS_CONFIG_BYTES];
        config[0..4].copy_from_slice(b"host");
        config[FS_TAG_BYTES..FS_CONFIG_BYTES].copy_from_slice(&1u32.to_le_bytes());
        Self {
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            interrupt_status: 0,
            status: 0,
            queues: [
                Virtqueue::new(QUEUE_MAX_SIZE),
                Virtqueue::new(QUEUE_MAX_SIZE),
            ],
            notify_pending: false,
            config,
            present: false,
            backend: None,
            req_buf: Vec::new(),
        }
    }

    /// Exposes the VirtIO-fs MMIO device with tag `"host"` and no attached directory yet,
    /// allowing Linux to probe the driver during snapshot freeze and bind a directory on thaw.
    pub fn advertise_idle(&mut self) {
        self.present = true;
    }

    pub fn attach_dir(&mut self, dir: &SharedDir) -> io::Result<()> {
        let tag_bytes = dir.tag.as_bytes();
        if tag_bytes.is_empty() || tag_bytes.len() > FS_TAG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("virtio-fs tag must be 1..={FS_TAG_BYTES} UTF-8 bytes"),
            ));
        }
        let canon = fs::canonicalize(&dir.host_path)?;
        if !canon.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "virtio-fs shared path {} is not a directory",
                    dir.host_path.display()
                ),
            ));
        }
        self.config = [0u8; FS_CONFIG_BYTES];
        self.config[..tag_bytes.len()].copy_from_slice(tag_bytes);
        self.config[FS_TAG_BYTES..FS_CONFIG_BYTES].copy_from_slice(&1u32.to_le_bytes());
        self.present = true;
        self.backend = Some(FsBackend::new(canon, dir.read_only));
        Ok(())
    }

    pub fn detach(&mut self) {
        self.backend = None;
    }

    pub fn disable(&mut self) {
        self.present = false;
        self.backend = None;
        self.reset_device();
    }

    pub fn is_present(&self) -> bool {
        self.present
    }

    pub fn is_attached(&self) -> bool {
        self.backend.is_some()
    }

    pub fn is_ready(&self) -> bool {
        self.present && self.queues[QUEUE_REQUEST].ready && (self.status & 0x04) != 0
    }

    pub fn irq_pending(&self) -> bool {
        self.present && self.interrupt_status != 0
    }

    pub fn has_pending_work(&self) -> bool {
        self.present && self.notify_pending
    }

    pub fn reset_device(&mut self) {
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.interrupt_status = 0;
        self.status = 0;
        self.notify_pending = false;
        for q in &mut self.queues {
            q.reset();
        }
    }

    pub fn snapshot(&self) -> VirtioFsSnapshot {
        VirtioFsSnapshot {
            device_features_sel: self.device_features_sel,
            driver_features: self.driver_features,
            driver_features_sel: self.driver_features_sel,
            queue_sel: self.queue_sel,
            interrupt_status: self.interrupt_status,
            status: self.status,
            queues: [
                self.queues[QUEUE_HIPRIO].snapshot(),
                self.queues[QUEUE_REQUEST].snapshot(),
            ],
        }
    }

    pub fn restore(&mut self, snap: &VirtioFsSnapshot) {
        self.present = true;
        self.device_features_sel = snap.device_features_sel;
        self.driver_features = snap.driver_features;
        self.driver_features_sel = snap.driver_features_sel;
        self.queue_sel = snap.queue_sel;
        self.interrupt_status = snap.interrupt_status;
        self.status = snap.status;
        self.queues[QUEUE_HIPRIO].restore(snap.queues[QUEUE_HIPRIO]);
        self.queues[QUEUE_REQUEST].restore(snap.queues[QUEUE_REQUEST]);
        self.notify_pending = false;
    }

    pub fn process(&mut self, mem: &GuestMemory) -> io::Result<()> {
        if !self.present {
            self.notify_pending = false;
            return Ok(());
        }
        self.notify_pending = false;
        let mut raised = false;
        for q_idx in [QUEUE_HIPRIO, QUEUE_REQUEST] {
            if !self.queues[q_idx].ready {
                continue;
            }
            while let Some(chain) = self.queues[q_idx].pop_avail(mem)? {
                let written = self.handle_chain(mem, &chain)?;
                if self.queues[q_idx].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
            }
        }
        if raised {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    fn handle_chain(&mut self, mem: &GuestMemory, chain: &VirtqChain) -> io::Result<u32> {
        self.req_buf.clear();
        chain.read_all_bounded(mem, &mut self.req_buf, MAX_FUSE_REQ_BYTES)?;
        let reply = if let Some(ref mut backend) = self.backend {
            let Some(reply) = backend.handle_request(&self.req_buf) else {
                if self.req_buf.capacity() > 256 * 1024 {
                    self.req_buf = Vec::new();
                }
                return Ok(0);
            };
            reply
        } else {
            if self.req_buf.len() < FUSE_IN_HEADER_SIZE {
                return Ok(0);
            }
            let opcode = read_u32(&self.req_buf, 4);
            if opcode == FUSE_FORGET || opcode == FUSE_BATCH_FORGET {
                return Ok(0);
            }
            encode_fuse_reply(read_u64(&self.req_buf, 8), Err(LINUX_ENODEV))
        };
        if chain.writable.is_empty() {
            if self.req_buf.capacity() > 256 * 1024 {
                self.req_buf = Vec::new();
            }
            return Ok(0);
        }
        let max_writable = chain.checked_total_writable()?;
        let to_write = if reply.len() > max_writable {
            let unique = if self.req_buf.len() >= 16 {
                read_u64(&self.req_buf, 8)
            } else {
                0
            };
            encode_fuse_reply(unique, Err(LINUX_ERANGE))
        } else {
            reply
        };
        if self.req_buf.capacity() > 256 * 1024 {
            self.req_buf = Vec::new();
        }
        let written = chain.write_slices(mem, &[&to_write])?;
        Ok(written as u32)
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        let off = offset as usize;
        let len = size.min(8);
        let mut buf = [0u8; 8];
        for (i, dst) in buf.iter_mut().take(len).enumerate() {
            if let Some(&b) = self.config.get(off + i) {
                *dst = b;
            }
        }
        u64::from_le_bytes(buf)
    }
}

impl MmioDevice for VirtioFs {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if !self.present {
            return if offset == 0x000 {
                u64::from(VIRTIO_MMIO_MAGIC)
            } else {
                0
            };
        }
        if offset >= 0x100 {
            return self.read_config(offset - 0x100, size);
        }
        match offset {
            0x000 => u64::from(VIRTIO_MMIO_MAGIC),
            0x004 => u64::from(VIRTIO_MMIO_VERSION),
            0x008 => u64::from(VIRTIO_ID_FS),
            0x00c => u64::from(COWSH_VENDOR_ID),
            0x010 => {
                let feats = VIRTIO_F_VERSION_1;
                match self.device_features_sel {
                    0 => feats & 0xffff_ffff,
                    1 => feats >> 32,
                    _ => 0,
                }
            }
            0x034 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u64::from(q.num_max)),
            0x044 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u64::from(q.ready)),
            0x060 => u64::from(self.interrupt_status),
            0x070 => u64::from(self.status),
            0x0fc => 0, // ConfigGeneration
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        if !self.present {
            return;
        }
        let val = value as u32;
        match offset {
            0x014 => self.device_features_sel = val,
            0x020 => match self.driver_features_sel {
                0 => {
                    self.driver_features =
                        (self.driver_features & 0xffff_ffff_0000_0000) | u64::from(val);
                }
                1 => {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
                _ => {}
            },
            0x024 => self.driver_features_sel = val,
            0x030 => self.queue_sel = val,
            0x038 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && val > 0
                    && val <= u32::from(q.num_max)
                    && val.is_power_of_two()
                {
                    q.num = val as u16;
                }
            }
            0x044 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                self.notify_pending = true;
            }
            0x064 => {
                self.interrupt_status &= !val;
            }
            0x070 => {
                if val == 0 {
                    self.reset_device();
                } else {
                    self.status = val;
                }
            }
            0x080 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.driver_addr =
                        (q.driver_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.device_addr = (q.device_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.device_addr =
                        (q.device_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

fn encode_fuse_reply(unique: u64, res: Result<Vec<u8>, i32>) -> Vec<u8> {
    match res {
        Ok(payload) => {
            let total = (FUSE_OUT_HEADER_SIZE + payload.len()) as u32;
            let mut out = Vec::with_capacity(total as usize);
            out.extend_from_slice(&total.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&unique.to_le_bytes());
            out.extend_from_slice(&payload);
            out
        }
        Err(errno) => {
            let mut out = Vec::with_capacity(FUSE_OUT_HEADER_SIZE);
            out.extend_from_slice(&(FUSE_OUT_HEADER_SIZE as u32).to_le_bytes());
            out.extend_from_slice(&(-errno).to_le_bytes());
            out.extend_from_slice(&unique.to_le_bytes());
            out
        }
    }
}

fn encode_attr(buf: &mut [u8], ino: u64, meta: &Metadata) {
    debug_assert!(buf.len() >= FUSE_ATTR_SIZE);
    write_u64(buf, 0, ino);
    write_u64(buf, 8, meta.size());
    write_u64(buf, 16, meta.blocks());
    write_u64(buf, 24, meta.atime() as u64);
    write_u64(buf, 32, meta.mtime() as u64);
    write_u64(buf, 40, meta.ctime() as u64);
    write_u32(buf, 48, meta.atime_nsec() as u32);
    write_u32(buf, 52, meta.mtime_nsec() as u32);
    write_u32(buf, 56, meta.ctime_nsec() as u32);
    write_u32(buf, 60, meta.mode());
    write_u32(buf, 64, meta.nlink() as u32);
    // Guest processes run as root (uid=0, gid=0); map host ownership so apps
    // like Firefox, Chromium, and git do not reject mounted host directories
    // owned by a macOS host uid (e.g. 501).
    write_u32(buf, 68, 0);
    write_u32(buf, 72, 0);
    write_u32(buf, 76, meta.rdev() as u32);
    write_u32(buf, 80, meta.blksize() as u32);
    write_u32(buf, 84, 0);
}

fn encode_entry_out(buf: &mut [u8], nodeid: u64, meta: &Metadata) {
    debug_assert!(buf.len() >= FUSE_ENTRY_OUT_SIZE);
    write_u64(buf, 0, nodeid);
    write_u64(buf, 8, 0); // generation
    write_u64(buf, 16, 1); // entry_valid (1s)
    write_u64(buf, 24, 1); // attr_valid (1s)
    write_u32(buf, 32, 0); // entry_valid_nsec
    write_u32(buf, 36, 0); // attr_valid_nsec
    encode_attr(&mut buf[40..40 + FUSE_ATTR_SIZE], nodeid, meta);
}

fn encode_attr_out(buf: &mut [u8], nodeid: u64, meta: &Metadata) {
    debug_assert!(buf.len() >= FUSE_ATTR_OUT_SIZE);
    write_u64(buf, 0, 1); // attr_valid (1s)
    write_u32(buf, 8, 0); // attr_valid_nsec
    write_u32(buf, 12, 0); // dummy
    encode_attr(&mut buf[16..16 + FUSE_ATTR_SIZE], nodeid, meta);
}

fn mode_to_dtype(mode: u32) -> u32 {
    match mode & 0o170000 {
        0o010000 => DT_FIFO,
        0o020000 => DT_CHR,
        0o040000 => DT_DIR,
        0o060000 => DT_BLK,
        0o100000 => DT_REG,
        0o120000 => DT_LNK,
        0o140000 => DT_SOCK,
        _ => DT_UNKNOWN,
    }
}

fn validate_component(name: &[u8]) -> Result<&str, i32> {
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') || name.contains(&0)
    {
        return Err(LINUX_EINVAL);
    }
    std::str::from_utf8(name).map_err(|_| LINUX_EINVAL)
}

fn read_cstr(bytes: &[u8]) -> Result<&[u8], i32> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Ok(&bytes[..end])
}

fn split_cstr(bytes: &[u8]) -> Result<(&[u8], &[u8]), i32> {
    let nul = bytes.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
    Ok((&bytes[..nul], &bytes[nul + 1..]))
}

fn path_to_cstring(path: &Path) -> Result<CString, i32> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| LINUX_EINVAL)
}

fn io_err_to_linux(err: io::Error) -> i32 {
    if let Some(raw) = err.raw_os_error() {
        return match raw {
            libc::EPERM => LINUX_EPERM,
            libc::ENOENT => LINUX_ENOENT,
            libc::EINTR => LINUX_EINTR,
            libc::EIO => LINUX_EIO,
            libc::EBADF => LINUX_EBADF,
            libc::EAGAIN => LINUX_EAGAIN,
            libc::ENOMEM => LINUX_ENOMEM,
            libc::EACCES => LINUX_EACCES,
            libc::EBUSY => LINUX_EBUSY,
            libc::EEXIST => LINUX_EEXIST,
            libc::EXDEV => LINUX_EXDEV,
            libc::ENOTDIR => LINUX_ENOTDIR,
            libc::EISDIR => LINUX_EISDIR,
            libc::EINVAL => LINUX_EINVAL,
            libc::EMFILE => LINUX_EMFILE,
            libc::EFBIG => LINUX_EFBIG,
            libc::ENOSPC => LINUX_ENOSPC,
            libc::ESPIPE => LINUX_ESPIPE,
            libc::EROFS => LINUX_EROFS,
            libc::EMLINK => LINUX_EMLINK,
            libc::EPIPE => LINUX_EPIPE,
            libc::ERANGE => LINUX_ERANGE,
            libc::ENAMETOOLONG => LINUX_ENAMETOOLONG,
            libc::ENOSYS => LINUX_ENOSYS,
            libc::ENOTEMPTY => LINUX_ENOTEMPTY,
            libc::ELOOP => LINUX_ELOOP,
            libc::EOPNOTSUPP => LINUX_EOPNOTSUPP,
            _ => LINUX_EIO,
        };
    }
    match err.kind() {
        io::ErrorKind::NotFound => LINUX_ENOENT,
        io::ErrorKind::PermissionDenied => LINUX_EACCES,
        io::ErrorKind::AlreadyExists => LINUX_EEXIST,
        io::ErrorKind::InvalidInput => LINUX_EINVAL,
        io::ErrorKind::DirectoryNotEmpty => LINUX_ENOTEMPTY,
        io::ErrorKind::NotADirectory => LINUX_ENOTDIR,
        io::ErrorKind::IsADirectory => LINUX_EISDIR,
        io::ErrorKind::ReadOnlyFilesystem => LINUX_EROFS,
        _ => LINUX_EIO,
    }
}

fn align_up_8(n: usize) -> usize {
    (n + 7) & !7
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn write_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn write_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

    fn temp_root(label: &str) -> PathBuf {
        let n = TEST_NONCE.fetch_add(1, Ordering::Relaxed);
        let name = format!("cowsh-virtio-fs-{label}-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_req(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        let total = (FUSE_IN_HEADER_SIZE + body.len()) as u32;
        let mut req = vec![0u8; total as usize];
        write_u32(&mut req, 0, total);
        write_u32(&mut req, 4, opcode);
        write_u64(&mut req, 8, unique);
        write_u64(&mut req, 16, nodeid);
        req[FUSE_IN_HEADER_SIZE..].copy_from_slice(body);
        req
    }

    fn parse_reply(reply: &[u8]) -> (i32, u64, &[u8]) {
        assert!(reply.len() >= FUSE_OUT_HEADER_SIZE);
        let len = read_u32(reply, 0) as usize;
        assert_eq!(len, reply.len());
        let err = i32::from_le_bytes(reply[4..8].try_into().unwrap());
        let unique = read_u64(reply, 8);
        (err, unique, &reply[FUSE_OUT_HEADER_SIZE..])
    }

    #[test]
    fn fuse_init_lookup_create_read_write_rename_unlink_roundtrip() {
        let root = temp_root("rw");
        fs::write(root.join("hello.txt"), b"from-host").unwrap();
        let canon = fs::canonicalize(&root).unwrap();
        let mut fs_be = FsBackend::new(canon, false);

        // 1. FUSE_INIT
        let mut init_body = vec![0u8; 16];
        write_u32(&mut init_body, 0, 7);
        write_u32(&mut init_body, 4, 39);
        write_u32(&mut init_body, 8, 131_072);
        write_u32(&mut init_body, 12, FUSE_DO_READDIRPLUS | FUSE_BIG_WRITES);
        let reply = fs_be
            .handle_request(&make_req(FUSE_INIT, 1, 0, &init_body))
            .unwrap();
        let (err, unique, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        assert_eq!(unique, 1);
        assert_eq!(payload.len(), FUSE_INIT_OUT_SIZE);
        assert_eq!(read_u32(payload, 0), 7);
        assert_eq!(read_u32(payload, 4), 31);

        // 2. LOOKUP + OPEN + READ existing host file
        let reply = fs_be
            .handle_request(&make_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"hello.txt\0"))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let hello_id = read_u64(payload, 0);
        assert!(hello_id > FUSE_ROOT_ID);
        assert_eq!(read_u32(payload, 40 + 68), 0); // uid mapped to guest root
        assert_eq!(read_u32(payload, 40 + 72), 0); // gid mapped to guest root

        let open_body = [0u8; 8]; // O_RDONLY
        let reply = fs_be
            .handle_request(&make_req(FUSE_OPEN, 3, hello_id, &open_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let fh = read_u64(payload, 0);

        let mut read_body = vec![0u8; 40];
        write_u64(&mut read_body, 0, fh);
        write_u64(&mut read_body, 8, 0);
        write_u32(&mut read_body, 16, 64);
        let reply = fs_be
            .handle_request(&make_req(FUSE_READ, 4, hello_id, &read_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        assert_eq!(payload, b"from-host");

        // 3. CREATE + WRITE + RELEASE
        let mut create_body = vec![0u8; 16];
        write_u32(&mut create_body, 0, LINUX_O_RDWR | LINUX_O_CREAT);
        write_u32(&mut create_body, 4, 0o644);
        create_body.extend_from_slice(b"guest.txt\0");
        let reply = fs_be
            .handle_request(&make_req(FUSE_CREATE, 5, FUSE_ROOT_ID, &create_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let guest_id = read_u64(payload, 0);
        let guest_fh = read_u64(payload, FUSE_ENTRY_OUT_SIZE);

        let data = b"hello-from-guest";
        let mut write_body = vec![0u8; 40 + data.len()];
        write_u64(&mut write_body, 0, guest_fh);
        write_u64(&mut write_body, 8, 0);
        write_u32(&mut write_body, 16, data.len() as u32);
        write_body[40..].copy_from_slice(data);
        let reply = fs_be
            .handle_request(&make_req(FUSE_WRITE, 6, guest_id, &write_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        assert_eq!(read_u32(payload, 0) as usize, data.len());
        assert_eq!(fs::read(root.join("guest.txt")).unwrap(), data);

        // 4. MKDIR + RENAME into subdir + UNLINK + RMDIR
        let mut mkdir_body = vec![0u8; 8];
        write_u32(&mut mkdir_body, 0, 0o755);
        mkdir_body.extend_from_slice(b"sub\0");
        let reply = fs_be
            .handle_request(&make_req(FUSE_MKDIR, 7, FUSE_ROOT_ID, &mkdir_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let sub_id = read_u64(payload, 0);

        let mut rename_body = Vec::new();
        rename_body.extend_from_slice(&sub_id.to_le_bytes());
        rename_body.extend_from_slice(b"guest.txt\0moved.txt\0");
        let reply = fs_be
            .handle_request(&make_req(FUSE_RENAME, 8, FUSE_ROOT_ID, &rename_body))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, 0);
        assert!(root.join("sub/moved.txt").is_file());

        let reply = fs_be
            .handle_request(&make_req(FUSE_UNLINK, 9, sub_id, b"moved.txt\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, 0);
        let reply = fs_be
            .handle_request(&make_req(FUSE_RMDIR, 10, FUSE_ROOT_ID, b"sub\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, 0);
        assert!(!root.join("sub").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_only_and_root_confinement_reject_escape_and_writes() {
        let root = temp_root("ro");
        let outside = temp_root("outside");
        fs::write(outside.join("secret.txt"), b"top-secret").unwrap();
        symlink(outside.join("secret.txt"), root.join("escape-link")).unwrap();
        fs::write(root.join("ok.txt"), b"safe").unwrap();

        let canon = fs::canonicalize(&root).unwrap();
        let mut fs_ro = FsBackend::new(canon, true);

        // Path traversal component is rejected.
        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"..\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EINVAL);

        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"a/b\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EINVAL);

        // Symlink pointing outside root can be lstat'd, but OPEN must be denied.
        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 3, FUSE_ROOT_ID, b"escape-link\0"))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let link_id = read_u64(payload, 0);
        let reply = fs_ro
            .handle_request(&make_req(FUSE_OPEN, 4, link_id, &[0u8; 8]))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EACCES);

        // Mutating ops on read-only share return -EROFS.
        let mut mkdir_body = vec![0u8; 8];
        write_u32(&mut mkdir_body, 0, 0o755);
        mkdir_body.extend_from_slice(b"blocked\0");
        let reply = fs_ro
            .handle_request(&make_req(FUSE_MKDIR, 5, FUSE_ROOT_ID, &mkdir_body))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EROFS);

        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 6, FUSE_ROOT_ID, b"ok.txt\0"))
            .unwrap();
        let ok_id = read_u64(parse_reply(&reply).2, 0);
        let mut open_rw = vec![0u8; 8];
        write_u32(&mut open_rw, 0, LINUX_O_RDWR);
        let reply = fs_ro
            .handle_request(&make_req(FUSE_OPEN, 7, ok_id, &open_rw))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EROFS);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn mmio_config_space_exposes_tag_and_queue_count() {
        let root = temp_root("mmio");
        let mut dev = VirtioFs::new();
        assert_eq!(dev.read(0x008, 4), 0); // unattached reports DeviceID 0

        dev.attach_dir(&SharedDir::new(&root).with_tag("workspace"))
            .unwrap();
        assert_eq!(dev.read(0x000, 4), u64::from(VIRTIO_MMIO_MAGIC));
        assert_eq!(dev.read(0x004, 4), u64::from(VIRTIO_MMIO_VERSION));
        assert_eq!(dev.read(0x008, 4), u64::from(VIRTIO_ID_FS));
        let mut tag = Vec::new();
        for i in 0..9u64 {
            tag.push(dev.read(0x100 + i, 1) as u8);
        }
        assert_eq!(tag, b"workspace");
        assert_eq!(dev.read(0x100 + FS_TAG_BYTES as u64, 4), 1);

        let _ = fs::remove_dir_all(&root);
    }
}
