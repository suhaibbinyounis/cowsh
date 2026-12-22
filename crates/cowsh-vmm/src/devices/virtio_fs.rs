use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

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
const MAX_WRITE_BYTES: u32 = 128 * 1024;
const MAX_READAHEAD_BYTES: u32 = 256 * 1024;
const MAX_OPEN_FILES: usize = 512;
const MAX_OPEN_DIRS: usize = 64;
const MAX_CACHED_DIR_FDS: usize = 64;
const MAX_DIR_ENTRIES: usize = 65_536;
const MAX_INODES: usize = 65_536;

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
const LINUX_ENXIO: i32 = 6;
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
const LINUX_EPROTO_FALLBACK: i32 = 71;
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

    /// Overrides the VirtIO-fs mount tag (1..=36 UTF-8 bytes without NUL).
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

struct OpenFileHandle {
    nodeid: u64,
    file: File,
}

struct FsBackend {
    root_fd: Arc<OwnedFd>,
    read_only: bool,
    next_nodeid: u64,
    next_fh: u64,
    /// Relative paths under `root_fd` (`PathBuf::new()` for `FUSE_ROOT_ID`).
    inodes: HashMap<u64, PathBuf>,
    path_to_nodeid: HashMap<PathBuf, u64>,
    lookup_counts: HashMap<u64, u64>,
    open_files: HashMap<u64, OpenFileHandle>,
    open_dirs: HashMap<u64, (u64, Vec<DirEntrySnapshot>)>,
    /// Bounded cache of confined `O_DIRECTORY | O_NOFOLLOW` FDs keyed by relative path.
    dir_fd_cache: HashMap<PathBuf, Arc<OwnedFd>>,
}

impl FsBackend {
    fn new(root_dir: PathBuf, read_only: bool) -> io::Result<Self> {
        let root_fd = Arc::new(open_dir_nofollow_abs(&root_dir)?);
        let mut inodes = HashMap::new();
        let mut path_to_nodeid = HashMap::new();
        let mut lookup_counts = HashMap::new();
        inodes.insert(FUSE_ROOT_ID, PathBuf::new());
        path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);
        lookup_counts.insert(FUSE_ROOT_ID, 1);
        Ok(Self {
            root_fd,
            read_only,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_fh: 1,
            inodes,
            path_to_nodeid,
            lookup_counts,
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
            dir_fd_cache: HashMap::new(),
        })
    }

    fn reset_inodes(&mut self) {
        self.inodes.clear();
        self.path_to_nodeid.clear();
        self.lookup_counts.clear();
        self.dir_fd_cache.clear();
        self.inodes.insert(FUSE_ROOT_ID, PathBuf::new());
        self.path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);
        self.lookup_counts.insert(FUSE_ROOT_ID, 1);
    }

    fn invalidate_dir_cache(&mut self, rel: &Path) {
        if rel.as_os_str().is_empty() {
            self.dir_fd_cache.clear();
        } else {
            self.dir_fd_cache.retain(|p, _| !p.starts_with(rel));
        }
    }

    fn alloc_fh(&mut self) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.wrapping_add(1).max(1);
        fh
    }

    fn get_or_insert_nodeid(&mut self, rel_path: PathBuf, bump_lookup: bool) -> Result<u64, i32> {
        if let Some(&id) = self.path_to_nodeid.get(&rel_path) {
            if bump_lookup {
                let count = self.lookup_counts.entry(id).or_insert(0);
                *count = count.saturating_add(1);
            }
            return Ok(id);
        }
        if self.inodes.len() >= MAX_INODES {
            return Err(LINUX_ENOSPC);
        }
        let id = self.next_nodeid;
        self.next_nodeid = self.next_nodeid.wrapping_add(1).max(FUSE_ROOT_ID + 1);
        self.inodes.insert(id, rel_path.clone());
        self.path_to_nodeid.insert(rel_path, id);
        if bump_lookup {
            self.lookup_counts.insert(id, 1);
        }
        Ok(id)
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
            if let Some(rel) = self.inodes.remove(&nodeid) {
                if self.path_to_nodeid.get(&rel) == Some(&nodeid) {
                    self.path_to_nodeid.remove(&rel);
                }
                self.invalidate_dir_cache(&rel);
            }
        }
    }

    fn node_rel_path(&self, nodeid: u64) -> Result<&Path, i32> {
        self.inodes
            .get(&nodeid)
            .map(PathBuf::as_path)
            .ok_or(LINUX_ENOENT)
    }

    /// Walks every component of `rel_dir` from `self.root_fd` using `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
    /// Never follows intermediate symlinks and rejects `..`, `.`, root, or prefix components.
    fn open_dir_rel_nofollow(&mut self, rel_dir: &Path) -> Result<Arc<OwnedFd>, i32> {
        if rel_dir.as_os_str().is_empty() {
            return Ok(Arc::clone(&self.root_fd));
        }
        if let Some(cached) = self.dir_fd_cache.get(rel_dir) {
            return Ok(Arc::clone(cached));
        }
        let mut current: Option<OwnedFd> = None;
        for comp in rel_dir.components() {
            let name = match comp {
                Component::Normal(s) => validate_component(s.as_bytes())?,
                _ => return Err(LINUX_EINVAL),
            };
            let c_name = CString::new(name).map_err(|_| LINUX_EINVAL)?;
            let parent_fd = current
                .as_ref()
                .map_or(self.root_fd.as_raw_fd(), AsRawFd::as_raw_fd);
            let next_fd = openat_dir_nofollow(parent_fd, &c_name)?;
            current = Some(next_fd);
        }
        match current {
            Some(fd) => {
                let arc = Arc::new(fd);
                if self.dir_fd_cache.len() >= MAX_CACHED_DIR_FDS {
                    self.dir_fd_cache.clear();
                }
                self.dir_fd_cache
                    .insert(rel_dir.to_path_buf(), Arc::clone(&arc));
                Ok(arc)
            }
            None => Ok(Arc::clone(&self.root_fd)),
        }
    }

    /// Opens the confined parent directory FD of `rel_path` and validates the final component.
    fn open_parent_and_leaf(
        &mut self,
        rel_path: &Path,
    ) -> Result<(Arc<OwnedFd>, CString, PathBuf), i32> {
        let mut comps: Vec<&str> = Vec::new();
        for comp in rel_path.components() {
            match comp {
                Component::Normal(s) => comps.push(validate_component(s.as_bytes())?),
                _ => return Err(LINUX_EINVAL),
            }
        }
        let leaf = comps.pop().ok_or(LINUX_EINVAL)?;
        let mut parent_rel = PathBuf::new();
        for c in &comps {
            parent_rel.push(c);
        }
        let parent_fd = self.open_dir_rel_nofollow(&parent_rel)?;
        let c_leaf = CString::new(leaf).map_err(|_| LINUX_EINVAL)?;
        Ok((parent_fd, c_leaf, rel_path.to_path_buf()))
    }

    fn open_child_parent(
        &mut self,
        parent_id: u64,
        name: &[u8],
    ) -> Result<(Arc<OwnedFd>, CString, PathBuf), i32> {
        let comp = validate_component(name)?;
        let parent_rel = self.node_rel_path(parent_id)?.to_path_buf();
        let parent_fd = self.open_dir_rel_nofollow(&parent_rel)?;
        let c_name = CString::new(comp).map_err(|_| LINUX_EINVAL)?;
        Ok((parent_fd, c_name, parent_rel.join(comp)))
    }

    fn update_paths_after_rename(&mut self, old_rel: &Path, new_rel: &Path) {
        if old_rel == new_rel {
            return;
        }
        // Evict any existing inode(s) overwritten at `new_rel` (or beneath it) so two nodeids
        // never alias the same relative path after an overwrite rename.
        let victims: Vec<u64> = self
            .inodes
            .iter()
            .filter_map(|(&id, p)| {
                if id != FUSE_ROOT_ID
                    && (p == new_rel || p.starts_with(new_rel))
                    && !(p == old_rel || p.starts_with(old_rel))
                {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        for vid in victims {
            self.lookup_counts.remove(&vid);
            if let Some(prev) = self.inodes.remove(&vid)
                && self.path_to_nodeid.get(&prev) == Some(&vid)
            {
                self.path_to_nodeid.remove(&prev);
            }
        }

        let affected: Vec<(u64, PathBuf)> = self
            .inodes
            .iter()
            .filter_map(|(&id, p)| {
                if p == old_rel {
                    Some((id, new_rel.to_path_buf()))
                } else if let Ok(rest) = p.strip_prefix(old_rel) {
                    Some((id, new_rel.join(rest)))
                } else {
                    None
                }
            })
            .collect();
        for (id, updated) in affected {
            if let Some(prev) = self.inodes.insert(id, updated.clone())
                && self.path_to_nodeid.get(&prev) == Some(&id)
            {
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
                    let count = (read_u32(body, 0) as usize).min(body.len() / 16);
                    let mut off = 8usize;
                    for _ in 0..count {
                        let Some(next) = off.checked_add(16) else {
                            break;
                        };
                        if next > body.len() {
                            break;
                        }
                        let id = read_u64(body, off);
                        let nlookup = read_u64(body, off + 8);
                        self.forget_node(id, nlookup);
                        off = next;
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
                self.reset_inodes();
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
            FUSE_FSYNCDIR => self.op_fsyncdir(nodeid, body),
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
        write_u16(&mut out, 28, 64); // max_pages
        Ok(out)
    }

    fn stat_node(&mut self, nodeid: u64) -> Result<libc::stat, i32> {
        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        if rel.as_os_str().is_empty() {
            fstat_fd(self.root_fd.as_raw_fd())
        } else {
            let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
            fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)
        }
    }

    fn op_lookup(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = read_cstr(body)?;
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;
        let st = fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)?;
        let nodeid = self.get_or_insert_nodeid(child_rel, true)?;
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out_stat(&mut out, nodeid, &st);
        Ok(out)
    }

    fn op_getattr(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let st = if body.len() >= 16 && (read_u32(body, 0) & FATTR_FH) != 0 {
            let fh = read_u64(body, 8);
            if let Some(handle) = self.open_files.get(&fh) {
                if handle.nodeid != nodeid {
                    return Err(LINUX_EBADF);
                }
                fstat_fd(handle.file.as_raw_fd())?
            } else {
                self.stat_node(nodeid)?
            }
        } else {
            self.stat_node(nodeid)?
        };
        let mut out = vec![0u8; FUSE_ATTR_OUT_SIZE];
        encode_attr_out_stat(&mut out, nodeid, &st);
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

        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        let is_root = rel.as_os_str().is_empty();

        if (valid & FATTR_SIZE) != 0 {
            if (valid & FATTR_FH) != 0 {
                let handle = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
                if handle.nodeid != nodeid {
                    return Err(LINUX_EBADF);
                }
                handle.file.set_len(size).map_err(io_err_to_linux)?;
            } else {
                if is_root {
                    return Err(LINUX_EISDIR);
                }
                let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
                let fd = openat_regular_nofollow(
                    parent_fd.as_raw_fd(),
                    &leaf,
                    libc::O_WRONLY,
                    0,
                    false,
                )?;
                let file = File::from(fd);
                file.set_len(size).map_err(io_err_to_linux)?;
            }
        }
        if (valid & FATTR_MODE) != 0 {
            // Strip setuid/setgid/sticky bits on host files; preserve owner rwx on share root.
            let mut eff_mode = mode & 0o0777;
            if is_root {
                eff_mode |= 0o0700;
                fchmod_fd(self.root_fd.as_raw_fd(), eff_mode)?;
            } else {
                let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
                let st = fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)?;
                if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
                    return Err(LINUX_EACCES);
                }
                if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                    let dfd = openat_dir_nofollow(parent_fd.as_raw_fd(), &leaf)?;
                    fchmod_fd(dfd.as_raw_fd(), eff_mode)?;
                } else if (st.st_mode & libc::S_IFMT) == libc::S_IFREG {
                    let rfd = openat_regular_nofollow(
                        parent_fd.as_raw_fd(),
                        &leaf,
                        libc::O_RDONLY,
                        0,
                        false,
                    )?;
                    fchmod_fd(rfd.as_raw_fd(), eff_mode)?;
                } else {
                    return Err(LINUX_EACCES);
                }
            }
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
            let times = [ts_atime, ts_mtime];
            let rc = if is_root {
                unsafe { libc::futimens(self.root_fd.as_raw_fd(), times.as_ptr()) }
            } else {
                let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
                unsafe {
                    libc::utimensat(
                        parent_fd.as_raw_fd(),
                        leaf.as_ptr(),
                        times.as_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                }
            };
            if rc != 0 {
                return Err(io_err_to_linux(io::Error::last_os_error()));
            }
        }

        let st = self.stat_node(nodeid)?;
        let mut out = vec![0u8; FUSE_ATTR_OUT_SIZE];
        encode_attr_out_stat(&mut out, nodeid, &st);
        Ok(out)
    }

    fn op_readlink(&mut self, nodeid: u64) -> Result<Vec<u8>, i32> {
        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        if rel.as_os_str().is_empty() {
            return Err(LINUX_EINVAL);
        }
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            libc::readlinkat(
                parent_fd.as_raw_fd(),
                leaf.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        buf.truncate(n as usize);
        Ok(buf)
    }

    fn op_symlink(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let (name, rest) = split_cstr(body)?;
        let target_bytes = read_cstr(rest)?;
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;
        let c_target = CString::new(target_bytes).map_err(|_| LINUX_EINVAL)?;
        let rc =
            unsafe { libc::symlinkat(c_target.as_ptr(), parent_fd.as_raw_fd(), leaf.as_ptr()) };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        let st = fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)?;
        let nodeid = self.get_or_insert_nodeid(child_rel, true)?;
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out_stat(&mut out, nodeid, &st);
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
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;
        let eff_mode = (mode & !umask) & 0o0777;
        let rc = unsafe {
            libc::mkdirat(
                parent_fd.as_raw_fd(),
                leaf.as_ptr(),
                eff_mode as libc::mode_t,
            )
        };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        if eff_mode != 0
            && let Ok(dfd) = openat_dir_nofollow(parent_fd.as_raw_fd(), &leaf)
        {
            let _ = fchmod_fd(dfd.as_raw_fd(), eff_mode);
        }
        let st = fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)?;
        let nodeid = self.get_or_insert_nodeid(child_rel, true)?;
        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE];
        encode_entry_out_stat(&mut out, nodeid, &st);
        Ok(out)
    }

    fn op_unlink(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let name = read_cstr(body)?;
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;
        let rc = unsafe { libc::unlinkat(parent_fd.as_raw_fd(), leaf.as_ptr(), 0) };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        if let Some(id) = self.path_to_nodeid.remove(&child_rel) {
            self.inodes.remove(&id);
            self.lookup_counts.remove(&id);
        }
        self.invalidate_dir_cache(&child_rel);
        Ok(Vec::new())
    }

    fn op_rmdir(&mut self, parent_id: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        let name = read_cstr(body)?;
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;
        let rc =
            unsafe { libc::unlinkat(parent_fd.as_raw_fd(), leaf.as_ptr(), libc::AT_REMOVEDIR) };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        if let Some(id) = self.path_to_nodeid.remove(&child_rel) {
            self.inodes.remove(&id);
            self.lookup_counts.remove(&id);
        }
        self.invalidate_dir_cache(&child_rel);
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
        let (old_parent_fd, old_leaf, old_rel) = self.open_child_parent(old_parent_id, old_name)?;
        let (new_parent_fd, new_leaf, new_rel) = self.open_child_parent(new_parent_id, new_name)?;

        let rc = if (flags & LINUX_RENAME_NOREPLACE) != 0 {
            unsafe {
                libc::renameatx_np(
                    old_parent_fd.as_raw_fd(),
                    old_leaf.as_ptr(),
                    new_parent_fd.as_raw_fd(),
                    new_leaf.as_ptr(),
                    libc::RENAME_EXCL,
                )
            }
        } else {
            unsafe {
                libc::renameat(
                    old_parent_fd.as_raw_fd(),
                    old_leaf.as_ptr(),
                    new_parent_fd.as_raw_fd(),
                    new_leaf.as_ptr(),
                )
            }
        };
        if rc != 0 {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        self.update_paths_after_rename(&old_rel, &new_rel);
        self.invalidate_dir_cache(&old_rel);
        self.invalidate_dir_cache(&new_rel);
        Ok(Vec::new())
    }

    fn op_open(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 8 {
            return Err(LINUX_EINVAL);
        }
        if self.open_files.len() >= MAX_OPEN_FILES {
            return Err(LINUX_EMFILE);
        }
        let flags = read_u32(body, 0);
        let acc = flags & LINUX_O_ACCMODE;
        let wants_write = acc == LINUX_O_WRONLY
            || acc == LINUX_O_RDWR
            || (flags & (LINUX_O_TRUNC | LINUX_O_APPEND | LINUX_O_CREAT)) != 0;
        if self.read_only && wants_write {
            return Err(LINUX_EROFS);
        }
        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        if rel.as_os_str().is_empty() {
            return Err(LINUX_EISDIR);
        }
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
        let mut host_flags = match acc {
            LINUX_O_WRONLY => libc::O_WRONLY,
            LINUX_O_RDWR => libc::O_RDWR,
            _ => libc::O_RDONLY,
        };
        if (flags & LINUX_O_TRUNC) != 0 {
            host_flags |= libc::O_TRUNC;
        }
        if (flags & LINUX_O_APPEND) != 0 {
            host_flags |= libc::O_APPEND;
        }
        let fd = openat_regular_nofollow(parent_fd.as_raw_fd(), &leaf, host_flags, 0, false)?;
        let file = File::from(fd);
        let fh = self.alloc_fh();
        self.open_files.insert(fh, OpenFileHandle { nodeid, file });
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
        if self.open_files.len() >= MAX_OPEN_FILES {
            return Err(LINUX_EMFILE);
        }
        let flags = read_u32(body, 0);
        let mode = read_u32(body, 4);
        let umask = read_u32(body, 8);
        let name = read_cstr(&body[16..])?;
        let (parent_fd, leaf, child_rel) = self.open_child_parent(parent_id, name)?;

        let acc = flags & LINUX_O_ACCMODE;
        let mut host_flags = match acc {
            LINUX_O_WRONLY => libc::O_WRONLY,
            _ => libc::O_RDWR,
        };
        host_flags |= libc::O_CREAT;
        if (flags & LINUX_O_EXCL) != 0 {
            host_flags |= libc::O_EXCL;
        }
        if (flags & LINUX_O_TRUNC) != 0 {
            host_flags |= libc::O_TRUNC;
        }
        if (flags & LINUX_O_APPEND) != 0 {
            host_flags |= libc::O_APPEND;
        }
        // Never allow setuid/setgid/sticky bits from guest creates.
        let eff_mode = (mode & !umask) & 0o0777;
        // Open strictly via openat(..., O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC) so symlinks
        // inside the share can never redirect FUSE_CREATE outside `root_dir`.
        let fd = openat_regular_nofollow(parent_fd.as_raw_fd(), &leaf, host_flags, eff_mode, true)?;
        if eff_mode != 0 {
            let _ = fchmod_fd(fd.as_raw_fd(), eff_mode);
        }
        let st = fstat_fd(fd.as_raw_fd())?;
        let file = File::from(fd);
        let nodeid = self.get_or_insert_nodeid(child_rel, true)?;
        let fh = self.alloc_fh();
        self.open_files.insert(fh, OpenFileHandle { nodeid, file });

        let mut out = vec![0u8; FUSE_ENTRY_OUT_SIZE + FUSE_OPEN_OUT_SIZE];
        encode_entry_out_stat(&mut out[..FUSE_ENTRY_OUT_SIZE], nodeid, &st);
        write_u64(&mut out, FUSE_ENTRY_OUT_SIZE, fh);
        Ok(out)
    }

    fn op_read(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 20 {
            return Err(LINUX_EINVAL);
        }
        let fh = read_u64(body, 0);
        let offset = read_u64(body, 8);
        let req_size = (read_u32(body, 16) as usize).min(MAX_FUSE_REQ_BYTES);
        let handle = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let file_len = handle.file.metadata().map_err(io_err_to_linux)?.len();
        let avail = file_len.saturating_sub(offset);
        let alloc_size = req_size.min(avail.min(MAX_FUSE_REQ_BYTES as u64) as usize);
        let mut buf = vec![0u8; alloc_size];
        let mut filled = 0usize;
        while filled < alloc_size {
            let Some(pos) = offset.checked_add(filled as u64) else {
                break;
            };
            match handle.file.read_at(&mut buf[filled..], pos) {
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
        let end = 40usize.checked_add(size).ok_or(LINUX_EINVAL)?;
        let data = body.get(40..end).ok_or(LINUX_EINVAL)?;
        let handle = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let mut written = 0usize;
        while written < data.len() {
            let pos = offset.checked_add(written as u64).ok_or(LINUX_EFBIG)?;
            match handle.file.write_at(&data[written..], pos) {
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
        let handle = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        if (flags & 1) != 0 {
            handle.file.sync_data().map_err(io_err_to_linux)?;
        } else {
            handle.file.sync_all().map_err(io_err_to_linux)?;
        }
        Ok(Vec::new())
    }

    fn op_fsyncdir(&self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.read_only {
            return Err(LINUX_EROFS);
        }
        if body.len() >= 8 {
            let fh = read_u64(body, 0);
            let (dir_nodeid, _) = self.open_dirs.get(&fh).ok_or(LINUX_EBADF)?;
            if *dir_nodeid != nodeid {
                return Err(LINUX_EBADF);
            }
        }
        Ok(Vec::new())
    }

    fn op_opendir(&mut self, nodeid: u64) -> Result<Vec<u8>, i32> {
        if self.open_dirs.len() >= MAX_OPEN_DIRS {
            return Err(LINUX_EMFILE);
        }
        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        let dir_fd = self.open_dir_rel_nofollow(&rel)?;
        let dir_st = fstat_fd(dir_fd.as_raw_fd())?;
        let scan_fd = dup_fd_cloexec(dir_fd.as_raw_fd())?;
        let mut entries = Vec::new();
        entries.push(DirEntrySnapshot {
            name: b".".to_vec(),
            ino: dir_st.st_ino,
            typ: DT_DIR,
            is_dot: true,
        });
        entries.push(DirEntrySnapshot {
            name: b"..".to_vec(),
            ino: dir_st.st_ino,
            typ: DT_DIR,
            is_dot: true,
        });

        let raw_scan = scan_fd.as_raw_fd();
        let dir_ptr = unsafe { libc::fdopendir(raw_scan) };
        if dir_ptr.is_null() {
            return Err(io_err_to_linux(io::Error::last_os_error()));
        }
        // `fdopendir` takes ownership of `raw_scan`.
        std::mem::forget(scan_fd);
        struct DirGuard(*mut libc::DIR);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let _dir_guard = DirGuard(dir_ptr);

        loop {
            if entries.len() >= MAX_DIR_ENTRIES {
                break;
            }
            let dent = unsafe { libc::readdir(dir_ptr) };
            if dent.is_null() {
                break;
            }
            let c_name = unsafe { CStr::from_ptr((*dent).d_name.as_ptr()) };
            let name_bytes = c_name.to_bytes();
            if name_bytes.is_empty() || name_bytes == b"." || name_bytes == b".." {
                continue;
            }
            let d_type = unsafe { (*dent).d_type };
            let (ino, typ) = if d_type != libc::DT_UNKNOWN {
                (unsafe { (*dent).d_ino }, u32::from(d_type))
            } else {
                let st = match fstatat_nofollow(dir_fd.as_raw_fd(), c_name) {
                    Ok(s) => s,
                    Err(LINUX_ENOENT) => continue,
                    Err(e) => return Err(e),
                };
                (st.st_ino, mode_to_dtype(u32::from(st.st_mode)))
            };
            entries.push(DirEntrySnapshot {
                name: name_bytes.to_vec(),
                ino,
                typ,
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

        // Borrow `open_dirs` without cloning the full entry vector (avoids O(N^2) allocations).
        let (dir_nodeid, page_entries): (u64, Vec<DirEntrySnapshot>) = {
            let (dir_nodeid, entries) = self.open_dirs.get(&fh).ok_or(LINUX_EBADF)?;
            let mut total = 0usize;
            let mut page = Vec::new();
            for entry in entries.iter().skip(offset) {
                let dirent_len = align_up_8(FUSE_DIRENT_HEADER_SIZE + entry.name.len());
                let record_len = if plus {
                    FUSE_ENTRY_OUT_SIZE + dirent_len
                } else {
                    dirent_len
                };
                let Some(next_total) = total.checked_add(record_len) else {
                    break;
                };
                if next_total > max_size {
                    break;
                }
                total = next_total;
                page.push(entry.clone());
            }
            (*dir_nodeid, page)
        };

        let dir_rel = self.node_rel_path(dir_nodeid)?.to_path_buf();
        let dir_fd = if plus {
            Some(self.open_dir_rel_nofollow(&dir_rel)?)
        } else {
            None
        };

        let mut out = Vec::with_capacity(max_size.min(16 * 1024));
        for (i, entry) in page_entries.iter().enumerate() {
            let next_off = (offset + i + 1) as u64;
            let name_len = entry.name.len();
            let dirent_len = align_up_8(FUSE_DIRENT_HEADER_SIZE + name_len);
            if plus {
                let mut entry_out = [0u8; FUSE_ENTRY_OUT_SIZE];
                if !entry.is_dot
                    && let Some(ref dfd) = dir_fd
                    && let Ok(comp) = validate_component(&entry.name)
                    && let Ok(c_name) = CString::new(comp)
                    && let Ok(st) = fstatat_nofollow(dfd.as_raw_fd(), &c_name)
                    && let Ok(child_id) = self.get_or_insert_nodeid(dir_rel.join(comp), true)
                {
                    encode_entry_out_stat(&mut entry_out, child_id, &st);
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
        let mut st = unsafe { std::mem::zeroed::<libc::statvfs>() };
        if unsafe { libc::fstatvfs(self.root_fd.as_raw_fd(), &mut st) } != 0 {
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

    fn op_access(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if body.len() < 4 {
            return Err(LINUX_EINVAL);
        }
        let mask = read_u32(body, 0);
        if self.read_only && (mask & (libc::W_OK as u32)) != 0 {
            return Err(LINUX_EROFS);
        }
        let rel = self.node_rel_path(nodeid)?.to_path_buf();
        if rel.as_os_str().is_empty() {
            if mask == libc::F_OK as u32 {
                return Ok(Vec::new());
            }
            let st = fstat_fd(self.root_fd.as_raw_fd())?;
            return check_mode_access(u32::from(st.st_mode), mask);
        }
        let (parent_fd, leaf, _) = self.open_parent_and_leaf(&rel)?;
        let st = fstatat_nofollow(parent_fd.as_raw_fd(), &leaf)?;
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return Err(LINUX_EACCES);
        }
        let rc = unsafe {
            libc::faccessat(
                parent_fd.as_raw_fd(),
                leaf.as_ptr(),
                mask as libc::c_int,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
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
        let handle = self.open_files.get(&fh).ok_or(LINUX_EBADF)?;
        let len = handle.file.metadata().map_err(io_err_to_linux)?.len();
        // SEEK_DATA (3) / SEEK_HOLE (4): report a single contiguous data region.
        let new_off = match whence {
            3 => {
                if offset >= len {
                    return Err(LINUX_ENXIO);
                }
                offset
            }
            4 => {
                if offset >= len {
                    return Err(LINUX_ENXIO);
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
        if tag_bytes.is_empty() || tag_bytes.len() > FS_TAG_BYTES || tag_bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("virtio-fs tag must be 1..={FS_TAG_BYTES} UTF-8 bytes without NUL"),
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
        let backend = FsBackend::new(canon, dir.read_only)?;
        self.config = [0u8; FS_CONFIG_BYTES];
        self.config[..tag_bytes.len()].copy_from_slice(tag_bytes);
        self.config[FS_TAG_BYTES..FS_CONFIG_BYTES].copy_from_slice(&1u32.to_le_bytes());
        self.present = true;
        self.backend = Some(backend);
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
        let mut more_work = false;
        for q_idx in [QUEUE_HIPRIO, QUEUE_REQUEST] {
            if !self.queues[q_idx].ready {
                continue;
            }
            let budget = usize::from(self.queues[q_idx].num).max(1);
            let mut processed = 0usize;
            while processed < budget {
                let Some(chain) = self.queues[q_idx].pop_avail(mem)? else {
                    break;
                };
                let written = self.handle_chain(mem, &chain)?;
                if self.queues[q_idx].push_used(mem, chain.head_index, written)? {
                    raised = true;
                }
                processed += 1;
            }
            if processed >= budget {
                more_work = true;
            }
        }
        if more_work {
            self.notify_pending = true;
        }
        if raised {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    fn handle_chain(&mut self, mem: &GuestMemory, chain: &VirtqChain) -> io::Result<u32> {
        self.req_buf.clear();
        chain.read_all_bounded(mem, &mut self.req_buf, MAX_FUSE_REQ_BYTES)?;

        // Zero-copy FUSE_READ fast path: preadv directly from the host file into guest
        // writable descriptors after the 16-byte FUSE out header, skipping heap allocation
        // and intermediate buffer copies.
        if let Some(ref backend) = self.backend
            && self.req_buf.len() >= FUSE_IN_HEADER_SIZE + 20
            && read_u32(&self.req_buf, 4) == FUSE_READ
            && !chain.writable.is_empty()
        {
            let max_writable = chain.checked_total_writable()?;
            if max_writable < FUSE_OUT_HEADER_SIZE {
                if self.req_buf.capacity() > 256 * 1024 {
                    self.req_buf = Vec::new();
                }
                return Ok(0);
            }
            let unique = read_u64(&self.req_buf, 8);
            let fh = read_u64(&self.req_buf, FUSE_IN_HEADER_SIZE);
            let offset = read_u64(&self.req_buf, FUSE_IN_HEADER_SIZE + 8);
            let req_size = (read_u32(&self.req_buf, FUSE_IN_HEADER_SIZE + 16) as usize)
                .min(MAX_FUSE_REQ_BYTES);
            if let Some(handle) = backend.open_files.get(&fh) {
                let max_payload = max_writable - FUSE_OUT_HEADER_SIZE;
                let want = req_size.min(max_payload);
                let res = preadv_fuse_into_guest(
                    handle.file.as_raw_fd(),
                    mem,
                    &chain.writable,
                    FUSE_OUT_HEADER_SIZE,
                    want,
                    offset,
                );
                if self.req_buf.capacity() > 256 * 1024 {
                    self.req_buf = Vec::new();
                }
                match res {
                    Ok(filled) => {
                        let total = FUSE_OUT_HEADER_SIZE + filled;
                        let mut hdr = [0u8; FUSE_OUT_HEADER_SIZE];
                        write_u32(&mut hdr, 0, total as u32);
                        write_u32(&mut hdr, 4, 0);
                        write_u64(&mut hdr, 8, unique);
                        chain.write_slices(mem, &[&hdr])?;
                        return Ok(total as u32);
                    }
                    Err(errno) => {
                        let err_reply = encode_fuse_reply(unique, Err(errno));
                        let written = chain.write_slices(mem, &[&err_reply])?;
                        return Ok(written as u32);
                    }
                }
            }
        }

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
        if max_writable < FUSE_OUT_HEADER_SIZE {
            if self.req_buf.capacity() > 256 * 1024 {
                self.req_buf = Vec::new();
            }
            return Ok(0);
        }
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
        let Ok(off) = usize::try_from(offset) else {
            return 0;
        };
        let len = size.min(8);
        let mut buf = [0u8; 8];
        for (i, dst) in buf.iter_mut().take(len).enumerate() {
            if let Some(idx) = off.checked_add(i)
                && let Some(&b) = self.config.get(idx)
            {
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
                    && !q.ready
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
                if (val as usize) < self.queues.len() {
                    self.notify_pending = true;
                }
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
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr =
                        (q.driver_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & 0xffff_ffff_0000_0000) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr =
                        (q.device_addr & 0x0000_0000_ffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

fn open_dir_nofollow_abs(path: &Path) -> io::Result<OwnedFd> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn openat_dir_nofollow(parent_fd: RawFd, name: &CStr) -> Result<OwnedFd, i32> {
    let raw = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(LINUX_EACCES);
        }
        return Err(io_err_to_linux(err));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn openat_regular_nofollow(
    parent_fd: RawFd,
    name: &CStr,
    flags: libc::c_int,
    mode: u32,
    is_create: bool,
) -> Result<OwnedFd, i32> {
    let open_flags = flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let raw = unsafe { libc::openat(parent_fd, name.as_ptr(), open_flags, mode as libc::c_uint) };
    if raw < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(LINUX_EACCES);
        }
        return Err(io_err_to_linux(err));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(fd.as_raw_fd())?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(if is_create { LINUX_EACCES } else { LINUX_ENXIO });
    }
    // Clear O_NONBLOCK after verifying the descriptor refers to a regular file.
    let fl = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if fl >= 0 && (fl & libc::O_NONBLOCK) != 0 {
        let _ = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK) };
    }
    Ok(fd)
}

fn dup_fd_cloexec(fd: RawFd) -> Result<OwnedFd, i32> {
    let raw = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io_err_to_linux(io::Error::last_os_error()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn fstat_fd(fd: RawFd) -> Result<libc::stat, i32> {
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io_err_to_linux(io::Error::last_os_error()));
    }
    Ok(st)
}

fn fstatat_nofollow(parent_fd: RawFd, name: &CStr) -> Result<libc::stat, i32> {
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstatat(parent_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io_err_to_linux(io::Error::last_os_error()));
    }
    Ok(st)
}

fn fchmod_fd(fd: RawFd, mode: u32) -> Result<(), i32> {
    if unsafe { libc::fchmod(fd, (mode & 0o0777) as libc::mode_t) } != 0 {
        return Err(io_err_to_linux(io::Error::last_os_error()));
    }
    Ok(())
}

fn check_mode_access(mode: u32, mask: u32) -> Result<Vec<u8>, i32> {
    if (mask & (libc::R_OK as u32)) != 0 && (mode & 0o400) == 0 {
        return Err(LINUX_EACCES);
    }
    if (mask & (libc::W_OK as u32)) != 0 && (mode & 0o200) == 0 {
        return Err(LINUX_EACCES);
    }
    if (mask & (libc::X_OK as u32)) != 0 && (mode & 0o100) == 0 {
        return Err(LINUX_EACCES);
    }
    Ok(Vec::new())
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

fn encode_attr_stat(buf: &mut [u8], ino: u64, st: &libc::stat) {
    debug_assert!(buf.len() >= FUSE_ATTR_SIZE);
    write_u64(buf, 0, ino);
    write_u64(buf, 8, st.st_size.max(0) as u64);
    write_u64(buf, 16, st.st_blocks.max(0) as u64);
    write_u64(buf, 24, st.st_atime as u64);
    write_u64(buf, 32, st.st_mtime as u64);
    write_u64(buf, 40, st.st_ctime as u64);
    write_u32(buf, 48, st.st_atime_nsec as u32);
    write_u32(buf, 52, st.st_mtime_nsec as u32);
    write_u32(buf, 56, st.st_ctime_nsec as u32);
    write_u32(buf, 60, u32::from(st.st_mode));
    write_u32(buf, 64, u32::from(st.st_nlink));
    // Guest processes run as root (uid=0, gid=0); map host ownership so apps
    // like Firefox, Chromium, and git do not reject mounted host directories
    // owned by a macOS host uid (e.g. 501).
    write_u32(buf, 68, 0);
    write_u32(buf, 72, 0);
    write_u32(buf, 76, st.st_rdev as u32);
    write_u32(buf, 80, st.st_blksize.max(0) as u32);
    write_u32(buf, 84, 0);
}

fn encode_entry_out_stat(buf: &mut [u8], nodeid: u64, st: &libc::stat) {
    debug_assert!(buf.len() >= FUSE_ENTRY_OUT_SIZE);
    write_u64(buf, 0, nodeid);
    write_u64(buf, 8, 0); // generation
    write_u64(buf, 16, 1); // entry_valid (1s)
    write_u64(buf, 24, 1); // attr_valid (1s)
    write_u32(buf, 32, 0); // entry_valid_nsec
    write_u32(buf, 36, 0); // attr_valid_nsec
    encode_attr_stat(&mut buf[40..40 + FUSE_ATTR_SIZE], nodeid, st);
}

fn encode_attr_out_stat(buf: &mut [u8], nodeid: u64, st: &libc::stat) {
    debug_assert!(buf.len() >= FUSE_ATTR_OUT_SIZE);
    write_u64(buf, 0, 1); // attr_valid (1s)
    write_u32(buf, 8, 0); // attr_valid_nsec
    write_u32(buf, 12, 0); // dummy
    encode_attr_stat(&mut buf[16..16 + FUSE_ATTR_SIZE], nodeid, st);
}

#[allow(dead_code)]
fn _unused_meta_check(_m: &Metadata) -> u64 {
    _m.ino()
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
    let nul = bytes.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
    Ok(&bytes[..nul])
}

fn split_cstr(bytes: &[u8]) -> Result<(&[u8], &[u8]), i32> {
    let nul = bytes.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
    Ok((&bytes[..nul], &bytes[nul + 1..]))
}

fn io_err_to_linux(err: io::Error) -> i32 {
    if let Some(raw) = err.raw_os_error() {
        return match raw {
            libc::EPERM => LINUX_EPERM,
            libc::ENOENT => LINUX_ENOENT,
            libc::EINTR => LINUX_EINTR,
            libc::EIO => LINUX_EIO,
            libc::ENXIO => LINUX_ENXIO,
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

fn preadv_fuse_into_guest(
    fd: RawFd,
    mem: &GuestMemory,
    writable: &[(u64, u32)],
    skip_bytes: usize,
    want: usize,
    offset: u64,
) -> Result<usize, i32> {
    if want == 0 {
        return Ok(0);
    }
    if offset
        .checked_add(want as u64)
        .is_none_or(|end| end > i64::MAX as u64)
    {
        return Err(LINUX_EINVAL);
    }
    let mut iov_stack = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; 16];
    let mut iov_heap: Vec<libc::iovec> = Vec::new();
    let mut count = 0usize;
    let mut skip = skip_bytes;
    let mut remaining = want;
    for &(addr, len) in writable {
        if remaining == 0 {
            break;
        }
        let desc_len = len as usize;
        if skip >= desc_len {
            skip -= desc_len;
            continue;
        }
        let start_addr = addr.checked_add(skip as u64).ok_or(LINUX_EIO)?;
        let take = (desc_len - skip).min(remaining);
        skip = 0;
        if take == 0 {
            continue;
        }
        let ptr = mem
            .host_mut_ptr_at_ipa(start_addr, take)
            .map_err(|_| LINUX_EIO)?;
        let iov = libc::iovec {
            iov_base: ptr.cast::<libc::c_void>(),
            iov_len: take,
        };
        if iov_heap.is_empty() && count < iov_stack.len() {
            iov_stack[count] = iov;
            count += 1;
        } else {
            if iov_heap.is_empty() {
                iov_heap.reserve(writable.len());
                iov_heap.extend_from_slice(&iov_stack[..count]);
            }
            iov_heap.push(iov);
        }
        remaining -= take;
    }
    let iovs: &mut [libc::iovec] = if iov_heap.is_empty() {
        &mut iov_stack[..count]
    } else {
        &mut iov_heap
    };
    let mut idx = 0usize;
    let mut filled = 0usize;
    let mut cur_off = offset;
    while idx < iovs.len() {
        let batch = (iovs.len() - idx).min(libc::IOV_MAX as usize);
        let n = unsafe {
            libc::preadv(
                fd,
                iovs[idx..].as_ptr(),
                batch as libc::c_int,
                cur_off as libc::off_t,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io_err_to_linux(err));
        }
        if n == 0 {
            break;
        }
        let mut got = n as usize;
        filled += got;
        cur_off += got as u64;
        while got > 0 && idx < iovs.len() {
            if got >= iovs[idx].iov_len {
                got -= iovs[idx].iov_len;
                idx += 1;
            } else {
                iovs[idx].iov_base = unsafe { iovs[idx].iov_base.cast::<u8>().add(got).cast() };
                iovs[idx].iov_len -= got;
                got = 0;
            }
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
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
        let mut fs_be = FsBackend::new(canon, false).unwrap();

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

        let reply = fs_be
            .handle_request(&make_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"hello.txt\0"))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let hello_id = read_u64(payload, 0);
        assert!(hello_id > FUSE_ROOT_ID);
        assert_eq!(read_u32(payload, 40 + 68), 0);
        assert_eq!(read_u32(payload, 40 + 72), 0);

        let open_body = [0u8; 8];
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

        let mut create_body = vec![0u8; 16];
        write_u32(&mut create_body, 0, LINUX_O_RDWR | LINUX_O_CREAT);
        write_u32(&mut create_body, 4, 0o4644); // SUID bit must be stripped
        create_body.extend_from_slice(b"guest.txt\0");
        let reply = fs_be
            .handle_request(&make_req(FUSE_CREATE, 5, FUSE_ROOT_ID, &create_body))
            .unwrap();
        let (err, _, payload) = parse_reply(&reply);
        assert_eq!(err, 0);
        let guest_id = read_u64(payload, 0);
        let guest_fh = read_u64(payload, FUSE_ENTRY_OUT_SIZE);
        let created_mode = read_u32(payload, 40 + 60);
        assert_eq!(created_mode & 0o7000, 0);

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
    fn read_only_and_root_confinement_reject_escape_create_access_and_fifo() {
        let root = temp_root("ro");
        let outside = temp_root("outside");
        let secret_path = outside.join("secret.txt");
        fs::write(&secret_path, b"top-secret").unwrap();
        symlink(&secret_path, root.join("escape-link")).unwrap();
        let dangling_target = outside.join("should-not-exist.txt");
        symlink(&dangling_target, root.join("dangling-escape")).unwrap();
        fs::write(root.join("ok.txt"), b"safe").unwrap();

        let fifo_path = root.join("pipe");
        let c_fifo = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let canon = fs::canonicalize(&root).unwrap();
        let mut fs_ro = FsBackend::new(canon.clone(), true).unwrap();

        // Path traversal component is rejected.
        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"..\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EINVAL);

        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"a/b\0"))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EINVAL);

        // Symlink pointing outside root can be lstat'd, but OPEN and ACCESS must be denied.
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

        let reply = fs_ro
            .handle_request(&make_req(FUSE_ACCESS, 40, link_id, &0u32.to_le_bytes()))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EACCES);

        // FIFO open fails cleanly without blocking.
        let reply = fs_ro
            .handle_request(&make_req(FUSE_LOOKUP, 41, FUSE_ROOT_ID, b"pipe\0"))
            .unwrap();
        let fifo_id = read_u64(parse_reply(&reply).2, 0);
        let reply = fs_ro
            .handle_request(&make_req(FUSE_OPEN, 42, fifo_id, &[0u8; 8]))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_ENXIO);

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

        // FUSE_CREATE on RW share MUST refuse to follow existing or dangling symlinks.
        let mut fs_rw = FsBackend::new(canon, false).unwrap();
        let mut create_existing = vec![0u8; 16];
        write_u32(
            &mut create_existing,
            0,
            LINUX_O_RDWR | LINUX_O_CREAT | LINUX_O_TRUNC,
        );
        write_u32(&mut create_existing, 4, 0o644);
        create_existing.extend_from_slice(b"escape-link\0");
        let reply = fs_rw
            .handle_request(&make_req(FUSE_CREATE, 8, FUSE_ROOT_ID, &create_existing))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EACCES);
        assert_eq!(fs::read(&secret_path).unwrap(), b"top-secret");

        let mut create_dangling = vec![0u8; 16];
        write_u32(&mut create_dangling, 0, LINUX_O_RDWR | LINUX_O_CREAT);
        write_u32(&mut create_dangling, 4, 0o644);
        create_dangling.extend_from_slice(b"dangling-escape\0");
        let reply = fs_rw
            .handle_request(&make_req(FUSE_CREATE, 9, FUSE_ROOT_ID, &create_dangling))
            .unwrap();
        assert_eq!(parse_reply(&reply).0, -LINUX_EACCES);
        assert!(!dangling_target.exists());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn mmio_config_space_exposes_tag_and_queue_count() {
        let root = temp_root("mmio");
        let mut dev = VirtioFs::new();
        assert_eq!(dev.read(0x008, 4), 0);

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
