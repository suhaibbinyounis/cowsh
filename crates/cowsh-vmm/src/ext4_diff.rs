use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ext4::{create_ext4_from_dir, validate_disk_size};
use crate::sha256::Sha256;

const EXT4_SUPER_OFFSET: u64 = 1024;
const EXT4_SUPER_MAGIC: u16 = 0xef53;
const EXT4_ROOT_INO: u32 = 2;

const EXT4_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const EXT4_FEATURE_INCOMPAT_64BIT: u32 = 0x0080;
const EXT4_FEATURE_INCOMPAT_INLINE_DATA: u32 = 0x10000;

const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const EXT4_INLINE_DATA_FL: u32 = 0x1000_0000;
const EXT4_EXTENT_MAGIC: u16 = 0xf30a;

const S_IFMT: u16 = 0xf000;
const S_IFLNK: u16 = 0xa000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;

const MAX_DIFF_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_PATCH_LINES: usize = 2048;
const MAX_EXTENT_DEPTH: usize = 5;
const MAX_EXTENT_NODE_VISITS: usize = 65_536;
const MAX_INDIRECT_VISITS: usize = 262_144;
const MAX_DIR_DEPTH: usize = 128;
const MAX_GDT_BYTES: usize = 64 * 1024 * 1024;
const MAX_HASH_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const HOST_PERM_MASK: u16 = 0o0777;
const SPARSE_ZERO_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ext4SuperSummary {
    pub block_size: u32,
    pub total_blocks: u64,
    pub total_inodes: u32,
    pub inode_size: u16,
    pub desc_size: u16,
    pub blocks_per_group: u32,
    pub inodes_per_group: u32,
    pub first_data_block: u32,
    pub incompat_features: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ext4EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ext4DiffChange {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ext4DiffEntry {
    pub change: Ext4DiffChange,
    pub kind: Ext4EntryKind,
    pub path: String,
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
    pub old_mode: Option<u16>,
    pub new_mode: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ext4DiffReport {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub entries: Vec<Ext4DiffEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ext4NodeSnapshot {
    kind: Ext4EntryKind,
    mode: u16,
    uid: u32,
    gid: u32,
    size: u64,
    sha256: Option<String>,
    symlink_target: Option<String>,
    preview: Option<Vec<u8>>,
}

/// Validates that `path` is a regular non-symlink ext2/ext3/ext4 image and returns superblock metadata.
pub fn validate_ext4_image(path: &Path) -> io::Result<Ext4SuperSummary> {
    let reader = Ext4Reader::open(path)?;
    Ok(reader.sb)
}

/// Diffs two ext2/ext3/ext4 filesystem images (`base` vs `clone`) in pure Rust.
pub fn diff_ext4(base: &Path, clone: &Path, include_patch: bool) -> io::Result<Ext4DiffReport> {
    let base_tree = Ext4Reader::open(base)?.read_tree(include_patch)?;
    let clone_tree = Ext4Reader::open(clone)?.read_tree(include_patch)?;

    let mut entries = Vec::new();
    let mut added = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;

    for (path, base_node) in &base_tree {
        match clone_tree.get(path) {
            None => {
                deleted += 1;
                entries.push(Ext4DiffEntry {
                    change: Ext4DiffChange::Deleted,
                    kind: base_node.kind,
                    path: path.clone(),
                    old_size: Some(base_node.size),
                    new_size: None,
                    old_mode: Some(base_node.mode & 0o7777),
                    new_mode: None,
                    old_target: base_node.symlink_target.clone(),
                    new_target: None,
                    patch: if include_patch {
                        preview_as_text(base_node.preview.as_deref())
                            .map(|old_t| unified_diff(path, Some(&old_t), None))
                    } else {
                        None
                    },
                });
            }
            Some(clone_node) if nodes_differ(base_node, clone_node) => {
                modified += 1;
                let patch = if include_patch
                    && base_node.kind == Ext4EntryKind::File
                    && clone_node.kind == Ext4EntryKind::File
                    && base_node.sha256 != clone_node.sha256
                {
                    match (
                        preview_as_text(base_node.preview.as_deref()),
                        preview_as_text(clone_node.preview.as_deref()),
                    ) {
                        (Some(old_t), Some(new_t)) => {
                            Some(unified_diff(path, Some(&old_t), Some(&new_t)))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                entries.push(Ext4DiffEntry {
                    change: Ext4DiffChange::Modified,
                    kind: clone_node.kind,
                    path: path.clone(),
                    old_size: Some(base_node.size),
                    new_size: Some(clone_node.size),
                    old_mode: Some(base_node.mode & 0o7777),
                    new_mode: Some(clone_node.mode & 0o7777),
                    old_target: base_node.symlink_target.clone(),
                    new_target: clone_node.symlink_target.clone(),
                    patch,
                });
            }
            Some(_) => {}
        }
    }

    for (path, clone_node) in &clone_tree {
        if !base_tree.contains_key(path) {
            added += 1;
            entries.push(Ext4DiffEntry {
                change: Ext4DiffChange::Added,
                kind: clone_node.kind,
                path: path.clone(),
                old_size: None,
                new_size: Some(clone_node.size),
                old_mode: None,
                new_mode: Some(clone_node.mode & 0o7777),
                old_target: None,
                new_target: clone_node.symlink_target.clone(),
                patch: if include_patch && clone_node.kind == Ext4EntryKind::File {
                    preview_as_text(clone_node.preview.as_deref())
                        .map(|new_t| unified_diff(path, None, Some(&new_t)))
                } else {
                    None
                },
            });
        }
    }

    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Ext4DiffReport {
        added,
        modified,
        deleted,
        entries,
    })
}

/// Extracts all files, directories, and symlinks from an ext4 image into `dest_dir`.
/// Skips `/lost+found` and rejects any path traversal components, duplicate or non-UTF-8 names,
/// and symlink-directory collisions.
pub fn extract_ext4_to_dir(img_path: &Path, dest_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dest_dir)?;
    let root_fd = open_dir_nofollow(dest_dir)?;
    let mut reader = Ext4Reader::open(img_path)?;
    let mut visited = HashSet::new();
    reader.extract_dir(EXT4_ROOT_INO, root_fd.as_raw_fd(), true, 0, &mut visited)
}

/// Applies only the Added, Modified, and Deleted entries from `report` (sourced from `clone_img`)
/// back onto `host_dir`. Used by `-v HOST:GUEST` to sync guest edits cleanly without clobbering
/// untouched files. Returns the number of applied entries.
pub fn apply_ext4_diff_to_host(
    clone_img: &Path,
    report: &Ext4DiffReport,
    host_dir: &Path,
) -> io::Result<usize> {
    if report.entries.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(host_dir)?;
    let _host_fd = open_dir_nofollow(host_dir)?;
    let mut reader = Ext4Reader::open(clone_img)?;
    let mut applied = 0usize;
    let mut pending_dir_modes: Vec<(PathBuf, u32)> = Vec::new();

    // 1. Create/update directories shallowest-first; defer final chmod (e.g. read-only dirs)
    //    until after child entries are created and deletions complete.
    let mut dir_updates: Vec<&Ext4DiffEntry> = report
        .entries
        .iter()
        .filter(|e| {
            e.kind == Ext4EntryKind::Directory
                && matches!(e.change, Ext4DiffChange::Added | Ext4DiffChange::Modified)
        })
        .collect();
    dir_updates.sort_by_key(|e| e.path.len());
    for entry in dir_updates {
        let Some(rel) = sanitize_ext4_rel_path(&entry.path)? else {
            continue;
        };
        let dst = ensure_dir_no_symlinks(host_dir, &rel)?;
        if let Some(mode) = entry.new_mode {
            pending_dir_modes.push((dst, u32::from(mode & HOST_PERM_MASK)));
        }
        applied += 1;
    }

    // 2. Write Added/Modified files and symlinks.
    for entry in &report.entries {
        if !matches!(
            entry.change,
            Ext4DiffChange::Added | Ext4DiffChange::Modified
        ) || entry.kind == Ext4EntryKind::Directory
        {
            continue;
        }
        let Some(rel) = sanitize_ext4_rel_path(&entry.path)? else {
            continue;
        };
        let dst = ensure_no_symlink_ancestors(host_dir, &rel)?;
        if let Some(parent_rel) = rel.parent()
            && !parent_rel.as_os_str().is_empty()
        {
            ensure_dir_no_symlinks(host_dir, parent_rel)?;
        }
        let Some(file_name) = dst.file_name() else {
            continue;
        };
        let Some(parent_path) = dst.parent() else {
            continue;
        };
        if let Some(inode) = reader.find_inode_by_path(&entry.path)? {
            let parent_fd = open_dir_nofollow(parent_path)?;
            let name_c = os_str_to_cstring(file_name)?;
            reader.extract_inode_at(&inode, parent_fd.as_raw_fd(), &name_c, true)?;
            applied += 1;
        }
    }

    // 3. Remove Deleted entries deepest-first so children are removed before parent dirs.
    let mut deletions: Vec<&Ext4DiffEntry> = report
        .entries
        .iter()
        .filter(|e| e.change == Ext4DiffChange::Deleted)
        .collect();
    deletions.sort_by_key(|e| std::cmp::Reverse(e.path.len()));
    for entry in deletions {
        let Some(rel) = sanitize_ext4_rel_path(&entry.path)? else {
            continue;
        };
        let dst = ensure_no_symlink_ancestors(host_dir, &rel)?;
        match fs::symlink_metadata(&dst) {
            Ok(meta) if meta.file_type().is_dir() => {
                fs::remove_dir_all(&dst)?;
                applied += 1;
            }
            Ok(_) => {
                fs::remove_file(&dst)?;
                applied += 1;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    // 4. Apply deferred directory permissions deepest-first so read-only parents don't block children.
    pending_dir_modes.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
    for (dir_path, mode) in pending_dir_modes {
        if let Ok(fd) = open_dir_nofollow(&dir_path) {
            let _ = unsafe { libc::fchmod(fd.as_raw_fd(), mode as libc::mode_t) };
        }
    }

    Ok(applied)
}

/// Resizes an existing ext4 disk image in place (preserving all files, directories, symlinks, and
/// permissions) by extracting to a private temporary staging directory next to `path`, rebuilding
/// at `new_size_bytes`, preserving original file permissions, and atomically replacing `path`.
pub fn resize_ext4_image(path: &Path, new_size_bytes: u64) -> io::Result<()> {
    validate_disk_size(new_size_bytes)?;
    let _ = validate_ext4_image(path)?;
    let orig_perms = fs::symlink_metadata(path)?.permissions();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let nonce = random_nonce_hex()?;
    let stage_dir = parent.join(format!(
        ".cowsh-resize-stage-{}-{nonce}",
        std::process::id()
    ));
    let tmp_img = parent.join(format!(
        ".cowsh-resize-{}-{nonce}.ext4.tmp",
        std::process::id()
    ));

    DirBuilder::new().mode(0o700).create(&stage_dir)?;
    let res = (|| -> io::Result<()> {
        extract_ext4_to_dir(path, &stage_dir)?;
        create_ext4_from_dir(&tmp_img, &stage_dir, Some(new_size_bytes))?;
        fs::set_permissions(&tmp_img, orig_perms)?;
        fs::rename(&tmp_img, path)?;
        Ok(())
    })();

    cleanup_stage_dir(&stage_dir);
    if res.is_err() {
        let _ = fs::remove_file(&tmp_img);
    }
    res
}

fn ensure_dir_no_symlinks(host_dir: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut cur = host_dir.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe relative path `{}`", rel.display()),
            ));
        };
        let parent_fd = open_dir_nofollow(&cur)?;
        let seg_c = os_str_to_cstring(seg)?;
        cur.push(seg);
        match fstatat_nofollow(parent_fd.as_raw_fd(), &seg_c) {
            Ok(st) => {
                if (st.st_mode as u32 & libc::S_IFMT as u32) == libc::S_IFLNK as u32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "refusing to traverse symlink `{}` during host volume sync",
                            cur.display()
                        ),
                    ));
                }
                if (st.st_mode as u32 & libc::S_IFMT as u32) != libc::S_IFDIR as u32 {
                    unlinkat_checked(parent_fd.as_raw_fd(), &seg_c, 0)?;
                    mkdirat_checked(parent_fd.as_raw_fd(), &seg_c, 0o700)?;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                mkdirat_checked(parent_fd.as_raw_fd(), &seg_c, 0o700)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(cur)
}

/// Verifies that no parent component between `host_dir` and `host_dir.join(rel)` is a symlink.
/// Prevents guest-created or pre-existing symlinks from redirecting `-v` sync-back writes or
/// deletions outside `host_dir`.
fn ensure_no_symlink_ancestors(host_dir: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut cur = host_dir.to_path_buf();
    if let Some(parent) = rel.parent() {
        for comp in parent.components() {
            let std::path::Component::Normal(seg) = comp else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsafe relative path `{}`", rel.display()),
                ));
            };
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "refusing to traverse symlink `{}` during host volume sync",
                            cur.display()
                        ),
                    ));
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                Err(err) => return Err(err),
            }
        }
    }
    Ok(host_dir.join(rel))
}

fn sanitize_ext4_rel_path(ext4_path: &str) -> io::Result<Option<PathBuf>> {
    let trimmed = ext4_path.trim_start_matches('/');
    if trimmed.is_empty() || trimmed == "lost+found" || trimmed.starts_with("lost+found/") {
        return Ok(None);
    }
    let mut out = PathBuf::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsafe ext4 path component in `{ext4_path}`"),
            ));
        }
        out.push(part);
    }
    Ok(Some(out))
}

fn nodes_differ(a: &Ext4NodeSnapshot, b: &Ext4NodeSnapshot) -> bool {
    a.kind != b.kind
        || (a.mode & 0o7777) != (b.mode & 0o7777)
        || a.uid != b.uid
        || a.gid != b.gid
        || (a.kind != Ext4EntryKind::Directory && a.size != b.size)
        || a.sha256 != b.sha256
        || a.symlink_target != b.symlink_target
}

fn preview_as_text(bytes: Option<&[u8]>) -> Option<String> {
    let data = bytes?;
    if data.contains(&0) {
        return None;
    }
    std::str::from_utf8(data).ok().map(str::to_owned)
}

fn sanitize_diff_header_path(path: &str) -> String {
    path.chars()
        .map(|c| if c == '\r' || c == '\n' { '?' } else { c })
        .collect()
}

fn unified_diff(path: &str, old_text: Option<&str>, new_text: Option<&str>) -> String {
    let mut out = String::new();
    let safe_path = sanitize_diff_header_path(path);
    match (old_text, new_text) {
        (None, Some(new_s)) => {
            let lines: Vec<&str> = split_lines_keep_empty(new_s);
            let _ = writeln!(out, "--- /dev/null");
            let _ = writeln!(out, "+++ b{safe_path}");
            let _ = writeln!(out, "@@ -0,0 +1,{} @@", lines.len());
            for line in lines.iter().take(MAX_PATCH_LINES) {
                let _ = writeln!(out, "+{line}");
            }
            if lines.len() > MAX_PATCH_LINES {
                let _ = writeln!(
                    out,
                    " (diff truncated: {} more lines)",
                    lines.len() - MAX_PATCH_LINES
                );
            }
        }
        (Some(old_s), None) => {
            let lines: Vec<&str> = split_lines_keep_empty(old_s);
            let _ = writeln!(out, "--- a{safe_path}");
            let _ = writeln!(out, "+++ /dev/null");
            let _ = writeln!(out, "@@ -1,{} +0,0 @@", lines.len());
            for line in lines.iter().take(MAX_PATCH_LINES) {
                let _ = writeln!(out, "-{line}");
            }
            if lines.len() > MAX_PATCH_LINES {
                let _ = writeln!(
                    out,
                    " (diff truncated: {} more lines)",
                    lines.len() - MAX_PATCH_LINES
                );
            }
        }
        (Some(old_s), Some(new_s)) => {
            let a = split_lines_keep_empty(old_s);
            let b = split_lines_keep_empty(new_s);
            let _ = writeln!(out, "--- a{safe_path}");
            let _ = writeln!(out, "+++ b{safe_path}");
            if a.len() <= MAX_PATCH_LINES
                && b.len() <= MAX_PATCH_LINES
                && a.len().saturating_mul(b.len()) <= 512 * 1024
            {
                write_lcs_hunk(&mut out, &a, &b);
            } else {
                let _ = writeln!(out, "@@ -1,{} +1,{} @@", a.len(), b.len());
                let _ = writeln!(out, " (diff too large for line-by-line patch)");
            }
        }
        (None, None) => {}
    }
    out
}

fn split_lines_keep_empty(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.strip_suffix('\n').unwrap_or(s).split('\n').collect()
}

fn write_lcs_hunk(out: &mut String, a: &[&str], b: &[&str]) {
    let n = a.len();
    let m = b.len();
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let _ = writeln!(out, "@@ -1,{n} +1,{m} @@");
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            let _ = writeln!(out, " {}", a[i]);
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            let _ = writeln!(out, "-{}", a[i]);
            i += 1;
        } else {
            let _ = writeln!(out, "+{}", b[j]);
            j += 1;
        }
    }
    while i < n {
        let _ = writeln!(out, "-{}", a[i]);
        i += 1;
    }
    while j < m {
        let _ = writeln!(out, "+{}", b[j]);
        j += 1;
    }
}

struct Ext4Reader {
    file: File,
    file_len: u64,
    sb: Ext4SuperSummary,
    inode_tables: Vec<u64>,
}

#[derive(Debug, Clone)]
struct RawInode {
    mode: u16,
    uid: u32,
    gid: u32,
    size: u64,
    blocks_lo: u32,
    flags: u32,
    file_acl: u64,
    i_block: [u8; 60],
}

enum BlockSpan<'a> {
    Data(&'a [u8]),
    Zero(u64),
}

struct ExtentWalkState {
    cursor: u64,
    num_logical_blocks: u64,
    remaining: u64,
    bs: usize,
    next_min_logical: u64,
    visited_blocks: HashSet<u64>,
    node_visits: usize,
    stopped: bool,
}

struct IndirectWalkState {
    remaining: u64,
    bs: usize,
    per_blk: u64,
    visited_blocks: HashSet<u64>,
    visits: usize,
}

impl Ext4Reader {
    fn open(path: &Path) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a regular file", path.display()),
            ));
        }
        let file_len = meta.len();
        if file_len < EXT4_SUPER_OFFSET + 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is too small to contain an ext4 superblock",
                    path.display()
                ),
            ));
        }
        let mut sb_buf = [0u8; 1024];
        file.seek(SeekFrom::Start(EXT4_SUPER_OFFSET))?;
        file.read_exact(&mut sb_buf)?;

        let magic = get_u16(&sb_buf, 0x38);
        if magic != EXT4_SUPER_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has invalid ext4 superblock magic 0x{magic:04x}",
                    path.display()
                ),
            ));
        }

        let log_block_size = get_u32(&sb_buf, 0x18);
        if log_block_size > 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported ext4 block size shift {log_block_size}"),
            ));
        }
        let block_size = 1024u32 << log_block_size;
        let incompat = get_u32(&sb_buf, 0x60);
        let is_64bit = (incompat & EXT4_FEATURE_INCOMPAT_64BIT) != 0;

        let blocks_lo = get_u32(&sb_buf, 0x04);
        let blocks_hi = if is_64bit { get_u32(&sb_buf, 0x150) } else { 0 };
        let total_blocks = (u64::from(blocks_hi) << 32) | u64::from(blocks_lo);

        let total_inodes = get_u32(&sb_buf, 0x00);
        let first_data_block = get_u32(&sb_buf, 0x14);
        let blocks_per_group = get_u32(&sb_buf, 0x20);
        let inodes_per_group = get_u32(&sb_buf, 0x28);
        if blocks_per_group == 0 || inodes_per_group == 0 || total_blocks == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ext4 geometry (zero group counts)",
            ));
        }
        if first_data_block >= total_blocks.min(u64::from(u32::MAX)) as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ext4 first_data_block",
            ));
        }
        let rev_level = get_u32(&sb_buf, 0x4c);
        let inode_size = if rev_level >= 1 {
            let sz = get_u16(&sb_buf, 0x58);
            if sz < 128 || !sz.is_power_of_two() || u32::from(sz) > block_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid ext4 inode size {sz}"),
                ));
            }
            sz
        } else {
            128
        };
        let raw_desc_size = get_u16(&sb_buf, 0xfe);
        let desc_size = if is_64bit {
            let sz = if raw_desc_size == 0 {
                64
            } else {
                raw_desc_size
            };
            if !(64..=1024).contains(&sz) || !sz.is_power_of_two() || u32::from(sz) > block_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid 64-bit ext4 group descriptor size {sz}"),
                ));
            }
            sz
        } else {
            32
        };

        let sb = Ext4SuperSummary {
            block_size,
            total_blocks,
            total_inodes,
            inode_size,
            desc_size,
            blocks_per_group,
            inodes_per_group,
            first_data_block,
            incompat_features: incompat,
        };

        let num_groups = total_blocks
            .saturating_sub(u64::from(first_data_block))
            .div_ceil(u64::from(blocks_per_group))
            .max(1);
        if num_groups > 1_048_576 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 group count exceeds bounds",
            ));
        }
        if u64::from(total_inodes) > num_groups.saturating_mul(u64::from(inodes_per_group)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 total_inodes exceeds group table capacity",
            ));
        }

        let gdt_block = u64::from(first_data_block)
            .checked_add(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gdt block overflow"))?;
        let gdt_offset = gdt_block
            .checked_mul(u64::from(block_size))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gdt offset overflow"))?;
        let gdt_bytes_len = usize::try_from(num_groups)
            .ok()
            .and_then(|ng| ng.checked_mul(usize::from(desc_size)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gdt size overflow"))?;
        if gdt_bytes_len > MAX_GDT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 group descriptor table exceeds size cap",
            ));
        }
        let gdt_end = gdt_offset
            .checked_add(gdt_bytes_len as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "gdt end overflow"))?;
        if gdt_end > file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 group descriptor table extends past image end",
            ));
        }
        let mut gdt = Vec::new();
        gdt.try_reserve_exact(gdt_bytes_len)
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "gdt allocation failed"))?;
        gdt.resize(gdt_bytes_len, 0);
        file.seek(SeekFrom::Start(gdt_offset))?;
        file.read_exact(&mut gdt)?;

        let mut inode_tables = Vec::new();
        inode_tables
            .try_reserve_exact(num_groups as usize)
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "itable vec OOM"))?;
        for g in 0..(num_groups as usize) {
            let off = g * usize::from(desc_size);
            let lo = get_u32(&gdt, off + 0x08);
            let hi = if is_64bit && desc_size >= 64 {
                get_u32(&gdt, off + 0x28)
            } else {
                0
            };
            inode_tables.push((u64::from(hi) << 32) | u64::from(lo));
        }

        Ok(Self {
            file,
            file_len,
            sb,
            inode_tables,
        })
    }

    fn read_tree(&mut self, include_patch: bool) -> io::Result<BTreeMap<String, Ext4NodeSnapshot>> {
        let mut out = BTreeMap::new();
        let mut visited_dirs = HashSet::new();
        let mut file_cache: HashMap<u32, (String, Option<Vec<u8>>)> = HashMap::new();
        self.walk_dir(
            EXT4_ROOT_INO,
            "",
            0,
            include_patch,
            &mut visited_dirs,
            &mut file_cache,
            &mut out,
        )?;
        Ok(out)
    }

    fn list_dir_entries(&mut self, ino: u32) -> io::Result<Vec<(u32, String)>> {
        let inode = self.read_inode(ino)?;
        if (inode.mode & S_IFMT) != S_IFDIR {
            return Ok(Vec::new());
        }
        let dir_bytes = self.read_inode_all_bytes(&inode, 64 * 1024 * 1024)?;
        let bs = self.sb.block_size as usize;
        let has_filetype = (self.sb.incompat_features & EXT4_FEATURE_INCOMPAT_FILETYPE) != 0;
        let mut entries = Vec::new();
        let mut seen_names = HashSet::new();

        for chunk in dir_bytes.chunks(bs) {
            let mut off = 0usize;
            while off + 8 <= chunk.len() {
                let entry_ino = get_u32(chunk, off);
                let rec_len_u16 = get_u16(chunk, off + 4);
                let rec_len = if rec_len_u16 == 0xffff {
                    chunk.len() - off
                } else {
                    usize::from(rec_len_u16)
                };
                if rec_len < 8 || !rec_len.is_multiple_of(4) || off + rec_len > chunk.len() {
                    break;
                }
                let raw_name_len = chunk[off + 6];
                let raw_ft = chunk[off + 7];
                if !has_filetype && raw_ft != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ext2 directory entry name_len exceeds 255 bytes",
                    ));
                }
                let name_len = usize::from(raw_name_len);
                let file_type = if has_filetype { raw_ft } else { 0 };
                if entry_ino != 0 && file_type != 0xde && name_len > 0 && 8 + name_len <= rec_len {
                    let raw_name = &chunk[off + 8..off + 8 + name_len];
                    if let Some(name) = parse_dirent_name(raw_name)? {
                        if !seen_names.insert(name.clone()) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("duplicate directory entry `{name}` in inode {ino}"),
                            ));
                        }
                        entries.push((entry_ino, name));
                    }
                }
                off += rec_len;
            }
        }
        Ok(entries)
    }

    fn find_inode_by_path(&mut self, ext4_path: &str) -> io::Result<Option<RawInode>> {
        let trimmed = ext4_path.trim_start_matches('/');
        if trimmed.is_empty() {
            return self.read_inode(EXT4_ROOT_INO).map(Some);
        }
        let mut cur_ino = EXT4_ROOT_INO;
        let mut depth = 0usize;
        for part in trimmed.split('/') {
            if part.is_empty() {
                continue;
            }
            depth += 1;
            if depth > MAX_DIR_DEPTH {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ext4 path lookup exceeds maximum depth",
                ));
            }
            let entries = self.list_dir_entries(cur_ino)?;
            let Some((next_ino, _)) = entries.into_iter().find(|(_, n)| n == part) else {
                return Ok(None);
            };
            cur_ino = next_ino;
        }
        self.read_inode(cur_ino).map(Some)
    }

    fn extract_dir(
        &mut self,
        ino: u32,
        dir_fd: RawFd,
        is_root: bool,
        depth: usize,
        visited: &mut HashSet<u32>,
    ) -> io::Result<()> {
        if depth > MAX_DIR_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 directory nesting exceeds maximum depth {MAX_DIR_DEPTH}"),
            ));
        }
        if !visited.insert(ino) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 directory cycle detected at inode {ino}"),
            ));
        }
        let entries = self.list_dir_entries(ino)?;
        let mut created_names = HashSet::with_capacity(entries.len());
        for (child_ino, name) in entries {
            if is_root && name == "lost+found" {
                continue;
            }
            if !created_names.insert(name.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("duplicate entry `{name}` during ext4 extraction"),
                ));
            }
            let child_inode = self.read_inode(child_ino)?;
            if child_inode.mode == 0 {
                continue;
            }
            let name_c = CString::new(name.as_str()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid NUL byte in entry name")
            })?;
            if (child_inode.mode & S_IFMT) == S_IFDIR {
                match fstatat_nofollow(dir_fd, &name_c) {
                    Ok(st) if (st.st_mode as u32 & libc::S_IFMT as u32) != libc::S_IFDIR as u32 => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("refusing to replace non-directory `{name}` with directory"),
                        ));
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        mkdirat_checked(dir_fd, &name_c, 0o700)?;
                    }
                    Err(err) => return Err(err),
                }
                let sub_fd = open_dir_at_nofollow(dir_fd, &name_c)?;
                self.extract_dir(child_ino, sub_fd.as_raw_fd(), false, depth + 1, visited)?;
                let mode = (child_inode.mode & HOST_PERM_MASK) as libc::mode_t;
                let _ = unsafe { libc::fchmod(sub_fd.as_raw_fd(), mode) };
            } else {
                self.extract_inode_at(&child_inode, dir_fd, &name_c, false)?;
            }
        }
        Ok(())
    }

    fn extract_inode_at(
        &mut self,
        inode: &RawInode,
        parent_fd: RawFd,
        name_c: &CString,
        replace_existing: bool,
    ) -> io::Result<()> {
        if inode.mode == 0 {
            return Ok(());
        }
        match fstatat_nofollow(parent_fd, name_c) {
            Ok(st) => {
                if !replace_existing {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "colliding entry `{}` during ext4 extraction",
                            name_c.to_string_lossy()
                        ),
                    ));
                }
                if (st.st_mode as u32 & libc::S_IFMT as u32) == libc::S_IFDIR as u32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "refusing to replace directory `{}` with non-directory entry",
                            name_c.to_string_lossy()
                        ),
                    ));
                }
                unlinkat_checked(parent_fd, name_c, 0)?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        match inode.mode & S_IFMT {
            S_IFREG => {
                if inode.size > i64::MAX as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ext4 file size exceeds host seek range",
                    ));
                }
                let raw_fd = unsafe {
                    libc::openat(
                        parent_fd,
                        name_c.as_ptr(),
                        libc::O_WRONLY
                            | libc::O_CREAT
                            | libc::O_EXCL
                            | libc::O_NOFOLLOW
                            | libc::O_CLOEXEC,
                        0o600 as libc::c_uint,
                    )
                };
                if raw_fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut out = unsafe { File::from_raw_fd(raw_fd) };
                self.stream_inode_spans(inode, inode.size, |span| match span {
                    BlockSpan::Data(chunk) => out.write_all(chunk),
                    BlockSpan::Zero(len) => {
                        let mut rem = len;
                        while rem > 0 {
                            let step = rem.min(i64::MAX as u64) as i64;
                            out.seek(SeekFrom::Current(step))?;
                            rem -= step as u64;
                        }
                        Ok(())
                    }
                })?;
                out.set_len(inode.size)?;
                out.flush()?;
                let mode = (inode.mode & HOST_PERM_MASK) as libc::mode_t;
                let _ = unsafe { libc::fchmod(out.as_raw_fd(), mode) };
                Ok(())
            }
            S_IFLNK => {
                let target_bytes = self.read_symlink_target_bytes(inode)?;
                let target = String::from_utf8(target_bytes).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 symlink target")
                })?;
                let target_c = CString::new(target.as_str()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "NUL byte in symlink target")
                })?;
                if unsafe { libc::symlinkat(target_c.as_ptr(), parent_fd, name_c.as_ptr()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
            S_IFDIR => {
                mkdirat_checked(
                    parent_fd,
                    name_c,
                    (inode.mode & HOST_PERM_MASK) as libc::mode_t,
                )?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_dir(
        &mut self,
        ino: u32,
        prefix: &str,
        depth: usize,
        include_patch: bool,
        visited_dirs: &mut HashSet<u32>,
        file_cache: &mut HashMap<u32, (String, Option<Vec<u8>>)>,
        out: &mut BTreeMap<String, Ext4NodeSnapshot>,
    ) -> io::Result<()> {
        if depth > MAX_DIR_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 directory nesting exceeds maximum depth {MAX_DIR_DEPTH}"),
            ));
        }
        if !visited_dirs.insert(ino) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 directory cycle detected at inode {ino}"),
            ));
        }
        // list_dir_entries drops dir_bytes before we recurse into subdirectories.
        let entries = self.list_dir_entries(ino)?;
        for (entry_ino, name) in entries {
            let child_path = format!("{prefix}/{name}");
            let child_inode = self.read_inode(entry_ino)?;
            if child_inode.mode == 0 {
                continue;
            }
            let snap = self.snapshot_inode(entry_ino, &child_inode, include_patch, file_cache)?;
            let is_dir = snap.kind == Ext4EntryKind::Directory;
            if out.insert(child_path.clone(), snap).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("duplicate ext4 path `{child_path}`"),
                ));
            }
            if is_dir {
                self.walk_dir(
                    entry_ino,
                    &child_path,
                    depth + 1,
                    include_patch,
                    visited_dirs,
                    file_cache,
                    out,
                )?;
            }
        }
        Ok(())
    }

    fn read_inode(&mut self, ino: u32) -> io::Result<RawInode> {
        if ino == 0 || ino > self.sb.total_inodes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("out-of-range ext4 inode {ino}"),
            ));
        }
        let group = ((ino - 1) / self.sb.inodes_per_group) as usize;
        let idx = ((ino - 1) % self.sb.inodes_per_group) as u64;
        let table_block = *self.inode_tables.get(group).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("missing group descriptor {group}"),
            )
        })?;
        let offset = table_block
            .checked_mul(u64::from(self.sb.block_size))
            .and_then(|b| {
                idx.checked_mul(u64::from(self.sb.inode_size))
                    .and_then(|delta| b.checked_add(delta))
            })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "inode offset overflow"))?;
        let mut buf = vec![0u8; usize::from(self.sb.inode_size)];
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "inode end overflow"))?;
        if end > self.file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("inode {ino} extends past image end"),
            ));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut buf)?;

        let mode = get_u16(&buf, 0x00);
        let size_lo = u64::from(get_u32(&buf, 0x04));
        let size_hi = if (mode & S_IFMT) == S_IFREG {
            u64::from(get_u32(&buf, 0x6c))
        } else {
            0
        };
        let uid_lo = u32::from(get_u16(&buf, 0x02));
        let gid_lo = u32::from(get_u16(&buf, 0x18));
        let uid_hi = u32::from(get_u16(&buf, 0x78));
        let gid_hi = u32::from(get_u16(&buf, 0x7a));
        let flags = get_u32(&buf, 0x20);
        if mode != 0
            && (self.sb.incompat_features & EXT4_FEATURE_INCOMPAT_INLINE_DATA) != 0
            && (flags & EXT4_INLINE_DATA_FL) != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("ext4 inline_data inode {ino} is unsupported"),
            ));
        }
        let file_acl_lo = u64::from(get_u32(&buf, 0x68));
        let file_acl_hi = u64::from(get_u16(&buf, 0x76));

        let mut i_block = [0u8; 60];
        i_block.copy_from_slice(&buf[0x28..0x64]);

        Ok(RawInode {
            mode,
            uid: uid_lo | (uid_hi << 16),
            gid: gid_lo | (gid_hi << 16),
            size: size_lo | (size_hi << 32),
            blocks_lo: get_u32(&buf, 0x1c),
            flags,
            file_acl: file_acl_lo | (file_acl_hi << 32),
            i_block,
        })
    }

    fn read_symlink_target_bytes(&mut self, inode: &RawInode) -> io::Result<Vec<u8>> {
        let ea_sectors = if inode.file_acl != 0 {
            self.sb.block_size / 512
        } else {
            0
        };
        let is_fast = (inode.flags & EXT4_EXTENTS_FL) == 0
            && inode.size <= 60
            && (inode.blocks_lo == 0 || (inode.file_acl != 0 && inode.blocks_lo == ea_sectors));
        if is_fast {
            Ok(inode.i_block[..inode.size as usize].to_vec())
        } else {
            self.read_inode_all_bytes(inode, 64 * 1024)
        }
    }

    fn snapshot_inode(
        &mut self,
        ino: u32,
        inode: &RawInode,
        include_patch: bool,
        file_cache: &mut HashMap<u32, (String, Option<Vec<u8>>)>,
    ) -> io::Result<Ext4NodeSnapshot> {
        let kind = match inode.mode & S_IFMT {
            S_IFREG => Ext4EntryKind::File,
            S_IFDIR => Ext4EntryKind::Directory,
            S_IFLNK => Ext4EntryKind::Symlink,
            _ => Ext4EntryKind::Other,
        };
        match kind {
            Ext4EntryKind::File => {
                let (sha, preview) = if let Some(cached) = file_cache.get(&ino) {
                    cached.clone()
                } else {
                    let computed = self.hash_and_preview_file(inode, include_patch)?;
                    file_cache.insert(ino, computed.clone());
                    computed
                };
                Ok(Ext4NodeSnapshot {
                    kind,
                    mode: inode.mode,
                    uid: inode.uid,
                    gid: inode.gid,
                    size: inode.size,
                    sha256: Some(sha),
                    symlink_target: None,
                    preview,
                })
            }
            Ext4EntryKind::Symlink => {
                let target_bytes = self.read_symlink_target_bytes(inode)?;
                Ok(Ext4NodeSnapshot {
                    kind,
                    mode: inode.mode,
                    uid: inode.uid,
                    gid: inode.gid,
                    size: inode.size,
                    sha256: None,
                    symlink_target: Some(String::from_utf8_lossy(&target_bytes).into_owned()),
                    preview: None,
                })
            }
            Ext4EntryKind::Directory | Ext4EntryKind::Other => Ok(Ext4NodeSnapshot {
                kind,
                mode: inode.mode,
                uid: inode.uid,
                gid: inode.gid,
                size: inode.size,
                sha256: None,
                symlink_target: None,
                preview: None,
            }),
        }
    }

    fn hash_and_preview_file(
        &mut self,
        inode: &RawInode,
        include_patch: bool,
    ) -> io::Result<(String, Option<Vec<u8>>)> {
        if inode.size > MAX_HASH_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "ext4 file size {} exceeds diff hash limit ({MAX_HASH_FILE_BYTES})",
                    inode.size
                ),
            ));
        }
        let mut hasher = Sha256::new();
        let capture_preview = include_patch && inode.size <= MAX_DIFF_PREVIEW_BYTES as u64;
        let mut preview = capture_preview.then(|| Vec::with_capacity(inode.size as usize));
        let zeros = vec![0u8; SPARSE_ZERO_CHUNK_BYTES];
        self.stream_inode_spans(inode, inode.size, |span| match span {
            BlockSpan::Data(chunk) => {
                hasher.update(chunk);
                if let Some(buf) = preview.as_mut() {
                    buf.extend_from_slice(chunk);
                }
                Ok(())
            }
            BlockSpan::Zero(mut len) => {
                while len > 0 {
                    let take = len.min(zeros.len() as u64) as usize;
                    hasher.update(&zeros[..take]);
                    if let Some(buf) = preview.as_mut() {
                        buf.extend_from_slice(&zeros[..take]);
                    }
                    len -= take as u64;
                }
                Ok(())
            }
        })?;
        Ok((hasher.finalize_hex(), preview))
    }

    fn read_inode_all_bytes(&mut self, inode: &RawInode, cap: u64) -> io::Result<Vec<u8>> {
        let len = inode.size.min(cap);
        let mut out = Vec::with_capacity(len as usize);
        let zeros = vec![0u8; SPARSE_ZERO_CHUNK_BYTES];
        self.stream_inode_spans(inode, len, |span| match span {
            BlockSpan::Data(chunk) => {
                out.extend_from_slice(chunk);
                Ok(())
            }
            BlockSpan::Zero(mut rem) => {
                while rem > 0 {
                    let take = rem.min(zeros.len() as u64) as usize;
                    out.extend_from_slice(&zeros[..take]);
                    rem -= take as u64;
                }
                Ok(())
            }
        })?;
        Ok(out)
    }

    fn stream_inode_spans(
        &mut self,
        inode: &RawInode,
        target_len: u64,
        mut sink: impl FnMut(BlockSpan<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        if target_len == 0 {
            return Ok(());
        }
        let bs = usize::try_from(self.sb.block_size).unwrap_or(4096);
        let num_logical_blocks = target_len.div_ceil(bs as u64);

        if (inode.flags & EXT4_EXTENTS_FL) != 0 {
            let mut state = ExtentWalkState {
                cursor: 0,
                num_logical_blocks,
                remaining: target_len,
                bs,
                next_min_logical: 0,
                visited_blocks: HashSet::new(),
                node_visits: 0,
                stopped: false,
            };
            self.stream_extents(&inode.i_block, 0, None, &mut state, &mut sink)?;
            if state.remaining > 0 {
                sink(BlockSpan::Zero(state.remaining))?;
            }
            return Ok(());
        }

        // Classic ext2/ext3 direct + indirect block map (streamed lazily with DAG cycle guard).
        let mut state = IndirectWalkState {
            remaining: target_len,
            bs,
            per_blk: (self.sb.block_size / 4) as u64,
            visited_blocks: HashSet::new(),
            visits: 0,
        };
        let mut ptrs = [0u32; 15];
        for (idx, dst) in ptrs.iter_mut().enumerate() {
            *dst = get_u32(&inode.i_block, idx * 4);
        }
        let mut block_buf = vec![0u8; bs];
        for &p in &ptrs[..12] {
            if state.remaining == 0 {
                return Ok(());
            }
            self.emit_data_or_zero(
                u64::from(p),
                &mut block_buf,
                &mut state.remaining,
                &mut sink,
            )?;
        }
        for (slot, level) in [(12usize, 1u8), (13usize, 2u8), (14usize, 3u8)] {
            if state.remaining == 0 {
                break;
            }
            self.stream_indirect_level(ptrs[slot], level, &mut state, &mut block_buf, &mut sink)?;
        }
        Ok(())
    }

    fn emit_data_or_zero(
        &mut self,
        phys_block: u64,
        block_buf: &mut [u8],
        remaining: &mut u64,
        sink: &mut impl FnMut(BlockSpan<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        if *remaining == 0 {
            return Ok(());
        }
        let take = (*remaining).min(block_buf.len() as u64);
        if phys_block == 0 {
            sink(BlockSpan::Zero(take))?;
        } else {
            self.read_block_into(phys_block, block_buf)?;
            sink(BlockSpan::Data(&block_buf[..take as usize]))?;
        }
        *remaining -= take;
        Ok(())
    }

    fn stream_extents(
        &mut self,
        node_bytes: &[u8],
        depth_guard: usize,
        expected_depth: Option<u16>,
        state: &mut ExtentWalkState,
        sink: &mut impl FnMut(BlockSpan<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        if state.stopped || state.remaining == 0 || state.cursor >= state.num_logical_blocks {
            state.stopped = true;
            return Ok(());
        }
        state.node_visits += 1;
        if state.node_visits > MAX_EXTENT_NODE_VISITS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 extent tree exceeds node visit cap",
            ));
        }
        if depth_guard > MAX_EXTENT_DEPTH || node_bytes.len() < 12 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupted ext4 extent header",
            ));
        }
        let magic = get_u16(node_bytes, 0);
        if magic != EXT4_EXTENT_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected ext4 extent magic 0x{magic:04x}"),
            ));
        }
        let entries = usize::from(get_u16(node_bytes, 2));
        let max_entries = usize::from(get_u16(node_bytes, 4));
        let depth = get_u16(node_bytes, 6);
        if depth_guard == 0 && (max_entries > 4 || usize::from(depth) > MAX_EXTENT_DEPTH) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid root ext4 extent header bounds",
            ));
        }
        if let Some(exp) = expected_depth
            && depth != exp
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 extent child depth mismatch: expected {exp}, got {depth}"),
            ));
        }
        if entries > max_entries || 12 + max_entries * 12 > node_bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 extent entry count out of bounds",
            ));
        }
        if depth == 0 {
            let mut block_buf = vec![0u8; state.bs];
            for i in 0..entries {
                if state.remaining == 0 || state.cursor >= state.num_logical_blocks {
                    state.stopped = true;
                    return Ok(());
                }
                let off = 12 + i * 12;
                let ee_block = u64::from(get_u32(node_bytes, off));
                let raw_len = get_u16(node_bytes, off + 4);
                let unwritten = raw_len > 32768;
                let len = if unwritten { raw_len - 32768 } else { raw_len };
                if len == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ext4 extent leaf has zero length",
                    ));
                }
                if ee_block < state.next_min_logical {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ext4 extents are not strictly increasing and non-overlapping",
                    ));
                }
                let ext_end = ee_block
                    .checked_add(u64::from(len))
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "extent overflow"))?;
                state.next_min_logical = ext_end;
                if ee_block >= state.num_logical_blocks {
                    state.stopped = true;
                    return Ok(());
                }
                if ee_block > state.cursor {
                    let gap_blocks =
                        (ee_block - state.cursor).min(state.num_logical_blocks - state.cursor);
                    let gap_bytes = gap_blocks
                        .checked_mul(state.bs as u64)
                        .unwrap_or(state.remaining)
                        .min(state.remaining);
                    sink(BlockSpan::Zero(gap_bytes))?;
                    state.remaining -= gap_bytes;
                    state.cursor += gap_blocks;
                    if state.remaining == 0 {
                        state.stopped = true;
                        return Ok(());
                    }
                }
                let ee_start_hi = u64::from(get_u16(node_bytes, off + 6));
                let ee_start_lo = u64::from(get_u32(node_bytes, off + 8));
                let phys_start = (ee_start_hi << 32) | ee_start_lo;
                let take_blocks =
                    (ext_end - state.cursor).min(state.num_logical_blocks - state.cursor);
                if unwritten || phys_start == 0 {
                    let zero_bytes = take_blocks
                        .checked_mul(state.bs as u64)
                        .unwrap_or(state.remaining)
                        .min(state.remaining);
                    sink(BlockSpan::Zero(zero_bytes))?;
                    state.remaining -= zero_bytes;
                    state.cursor += take_blocks;
                } else {
                    for idx in 0..take_blocks {
                        if state.remaining == 0 {
                            state.stopped = true;
                            return Ok(());
                        }
                        let phys = phys_start.checked_add(idx).ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "extent phys overflow")
                        })?;
                        self.emit_data_or_zero(phys, &mut block_buf, &mut state.remaining, sink)?;
                        state.cursor += 1;
                    }
                }
            }
        } else {
            let mut prev_ei_block: Option<u32> = None;
            let mut child_buf = vec![0u8; state.bs];
            for i in 0..entries {
                if state.stopped || state.remaining == 0 || state.cursor >= state.num_logical_blocks
                {
                    state.stopped = true;
                    return Ok(());
                }
                let off = 12 + i * 12;
                let ei_block = get_u32(node_bytes, off);
                if let Some(prev) = prev_ei_block
                    && ei_block <= prev
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ext4 extent index blocks are not strictly increasing",
                    ));
                }
                prev_ei_block = Some(ei_block);
                if u64::from(ei_block) >= state.num_logical_blocks {
                    state.stopped = true;
                    return Ok(());
                }
                let leaf_lo = u64::from(get_u32(node_bytes, off + 4));
                let leaf_hi = u64::from(get_u16(node_bytes, off + 8));
                let child_block = (leaf_hi << 32) | leaf_lo;
                if !state.visited_blocks.insert(child_block) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("ext4 extent DAG cycle detected at block {child_block}"),
                    ));
                }
                self.read_block_into(child_block, &mut child_buf)?;
                self.stream_extents(&child_buf, depth_guard + 1, Some(depth - 1), state, sink)?;
            }
        }
        Ok(())
    }

    fn stream_indirect_level(
        &mut self,
        block: u32,
        level: u8,
        state: &mut IndirectWalkState,
        block_buf: &mut [u8],
        sink: &mut impl FnMut(BlockSpan<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        if state.remaining == 0 {
            return Ok(());
        }
        if block == 0 {
            let span_blocks = state.per_blk.saturating_pow(u32::from(level));
            let zero_bytes = span_blocks
                .saturating_mul(state.bs as u64)
                .min(state.remaining);
            sink(BlockSpan::Zero(zero_bytes))?;
            state.remaining -= zero_bytes;
            return Ok(());
        }
        let blk_u64 = u64::from(block);
        state.visits += 1;
        if state.visits > MAX_INDIRECT_VISITS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 indirect block tree exceeds visit cap",
            ));
        }
        if !state.visited_blocks.insert(blk_u64) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 indirect block DAG cycle detected at block {blk_u64}"),
            ));
        }
        let mut ptr_buf = vec![0u8; state.bs];
        self.read_block_into(blk_u64, &mut ptr_buf)?;
        for &chunk in ptr_buf.as_chunks::<4>().0 {
            if state.remaining == 0 {
                break;
            }
            let ptr = u32::from_le_bytes(chunk);
            if level == 1 {
                self.emit_data_or_zero(u64::from(ptr), block_buf, &mut state.remaining, sink)?;
            } else {
                self.stream_indirect_level(ptr, level - 1, state, block_buf, sink)?;
            }
        }
        Ok(())
    }

    fn read_block_into(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()> {
        if block >= self.sb.total_blocks {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "ext4 block {block} exceeds filesystem block count {}",
                    self.sb.total_blocks
                ),
            ));
        }
        let offset = block
            .checked_mul(u64::from(self.sb.block_size))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "block offset overflow"))?;
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "block end overflow"))?;
        if end > self.file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 block {block} extends past image end"),
            ));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)
    }
}

fn parse_dirent_name(raw_name: &[u8]) -> io::Result<Option<String>> {
    let name = std::str::from_utf8(raw_name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid non-UTF-8 ext4 directory entry name",
        )
    })?;
    if name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe separator or NUL in ext4 directory entry name",
        ));
    }
    if name == "." || name == ".." {
        return Ok(None);
    }
    Ok(Some(name.to_owned()))
}

fn os_str_to_cstring(s: &std::ffi::OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "NUL byte in path component"))
}

fn open_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    let c = os_str_to_cstring(path.as_os_str())?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_dir_at_nofollow(parent_fd: RawFd, name_c: &CString) -> io::Result<OwnedFd> {
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn fstatat_nofollow(parent_fd: RawFd, name_c: &CString) -> io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            parent_fd,
            name_c.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn mkdirat_checked(parent_fd: RawFd, name_c: &CString, mode: libc::mode_t) -> io::Result<()> {
    if unsafe { libc::mkdirat(parent_fd, name_c.as_ptr(), mode) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    Ok(())
}

fn unlinkat_checked(parent_fd: RawFd, name_c: &CString, flags: libc::c_int) -> io::Result<()> {
    if unsafe { libc::unlinkat(parent_fd, name_c.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn random_nonce_hex() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut out = String::with_capacity(16);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn make_writable_recursive(dir: &Path, depth: usize) {
    if depth > MAX_DIR_DEPTH {
        return;
    }
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_dir()
    {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Ok(em) = fs::symlink_metadata(&p)
                    && em.file_type().is_dir()
                {
                    make_writable_recursive(&p, depth + 1);
                }
            }
        }
    }
}

fn cleanup_stage_dir(stage_dir: &Path) {
    if fs::remove_dir_all(stage_dir).is_err() {
        make_writable_recursive(stage_dir, 0);
        let _ = fs::remove_dir_all(stage_dir);
    }
}

fn get_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn get_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext4::{EXT_BLOCK_SIZE, create_ext4_image};

    #[test]
    fn reads_created_ext4_and_diffs_identical_images_as_empty() {
        let dir = std::env::temp_dir().join(format!("cowsh-ext4-diff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img1 = dir.join("base.ext4");
        let img2 = dir.join("clone.ext4");
        create_ext4_image(&img1, 4 * 1024 * 1024).unwrap();
        fs::copy(&img1, &img2).unwrap();

        let sb = validate_ext4_image(&img1).unwrap();
        assert_eq!(sb.block_size, EXT_BLOCK_SIZE as u32);

        let report = diff_ext4(&img1, &img2, true).unwrap();
        assert_eq!(report.added, 0);
        assert_eq!(report.modified, 0);
        assert_eq!(report.deleted, 0);
        assert!(report.entries.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unified_diff_reports_added_modified_and_deleted_lines() {
        let p = unified_diff("/hello.txt", Some("one\ntwo\n"), Some("one\nthree\n"));
        assert!(p.contains("--- a/hello.txt"));
        assert!(p.contains("+++ b/hello.txt"));
        assert!(p.contains("-two"));
        assert!(p.contains("+three"));
    }

    #[test]
    fn rejects_non_ext4_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("cowsh-ext4-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.ext4");
        fs::write(&bad, vec![0u8; 4096]).unwrap();
        assert!(validate_ext4_image(&bad).is_err());

        let link = dir.join("link.ext4");
        std::os::unix::fs::symlink(&bad, &link).unwrap();
        assert!(validate_ext4_image(&link).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrips_extract_resize_and_apply_diff_to_host() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-rt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src_a = root.join("src_a");
        let src_b = root.join("src_b");
        let host_sync = root.join("host_sync");
        fs::create_dir_all(src_a.join("sub")).unwrap();
        fs::write(src_a.join("keep.txt"), b"untouched").unwrap();
        fs::write(src_a.join("edit.txt"), b"old").unwrap();
        fs::write(src_a.join("sub/remove.txt"), b"bye").unwrap();

        // Mirror src_a into host_sync
        fs::create_dir_all(host_sync.join("sub")).unwrap();
        fs::write(host_sync.join("keep.txt"), b"untouched").unwrap();
        fs::write(host_sync.join("edit.txt"), b"old").unwrap();
        fs::write(host_sync.join("sub/remove.txt"), b"bye").unwrap();

        // Build modified tree src_b
        fs::create_dir_all(src_b.join("sub")).unwrap();
        fs::write(src_b.join("keep.txt"), b"untouched").unwrap();
        fs::write(src_b.join("edit.txt"), b"new-content").unwrap();
        fs::write(src_b.join("added.txt"), b"hello-from-vm").unwrap();
        std::os::unix::fs::symlink("added.txt", src_b.join("link.txt")).unwrap();

        let img_a = root.join("a.ext4");
        let img_b = root.join("b.ext4");
        create_ext4_from_dir(&img_a, &src_a, Some(16 * 1024 * 1024)).unwrap();
        create_ext4_from_dir(&img_b, &src_b, Some(16 * 1024 * 1024)).unwrap();

        // Resize img_b to 32 MiB and verify contents survive
        resize_ext4_image(&img_b, 32 * 1024 * 1024).unwrap();
        assert_eq!(fs::metadata(&img_b).unwrap().len(), 32 * 1024 * 1024);

        let report = diff_ext4(&img_a, &img_b, false).unwrap();
        let applied = apply_ext4_diff_to_host(&img_b, &report, &host_sync).unwrap();
        assert!(applied >= 4);
        assert_eq!(
            fs::read_to_string(host_sync.join("keep.txt")).unwrap(),
            "untouched"
        );
        assert_eq!(
            fs::read_to_string(host_sync.join("edit.txt")).unwrap(),
            "new-content"
        );
        assert_eq!(
            fs::read_to_string(host_sync.join("added.txt")).unwrap(),
            "hello-from-vm"
        );
        assert!(!host_sync.join("sub/remove.txt").exists());
        assert_eq!(
            fs::read_link(host_sync.join("link.txt")).unwrap(),
            PathBuf::from("added.txt")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_ext4_diff_rejects_symlink_traversal_outside_host_dir() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-symesc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src_a = root.join("src_a");
        let src_b = root.join("src_b");
        let host_sync = root.join("host_sync");
        let outside = root.join("outside");
        fs::create_dir_all(&src_a).unwrap();
        fs::create_dir_all(src_b.join("escape")).unwrap();
        fs::write(src_b.join("escape/pwned.txt"), b"escaped").unwrap();

        fs::create_dir_all(&host_sync).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, host_sync.join("escape")).unwrap();

        let img_a = root.join("a.ext4");
        let img_b = root.join("b.ext4");
        create_ext4_from_dir(&img_a, &src_a, Some(16 * 1024 * 1024)).unwrap();
        create_ext4_from_dir(&img_b, &src_b, Some(16 * 1024 * 1024)).unwrap();

        let report = Ext4DiffReport {
            added: 1,
            modified: 0,
            deleted: 0,
            entries: vec![Ext4DiffEntry {
                change: Ext4DiffChange::Added,
                kind: Ext4EntryKind::File,
                path: "/escape/pwned.txt".to_owned(),
                old_size: None,
                new_size: Some(7),
                old_mode: None,
                new_mode: Some(0o644),
                old_target: None,
                new_target: None,
                patch: None,
            }],
        };

        let err = apply_ext4_diff_to_host(&img_b, &report, &host_sync).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(!outside.join("pwned.txt").exists());
        assert!(outside.join("secret.txt").exists());

        let del_report = Ext4DiffReport {
            added: 0,
            modified: 0,
            deleted: 1,
            entries: vec![Ext4DiffEntry {
                change: Ext4DiffChange::Deleted,
                kind: Ext4EntryKind::File,
                path: "/escape/secret.txt".to_owned(),
                old_size: Some(4),
                new_size: None,
                old_mode: Some(0o644),
                new_mode: None,
                old_target: None,
                new_target: None,
                patch: None,
            }],
        };
        let err_del = apply_ext4_diff_to_host(&img_b, &del_report, &host_sync).unwrap_err();
        assert_eq!(err_del.kind(), io::ErrorKind::InvalidData);
        assert!(outside.join("secret.txt").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_blocks_colliding_symlink_and_dir_and_duplicate_names() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-dup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let img = root.join("base.ext4");
        create_ext4_image(&img, 4 * 1024 * 1024).unwrap();

        // Pre-populate destination with a symlink named `sub` pointing outside.
        let outside = root.join("outside");
        let dest = root.join("dest");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&dest).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("sub")).unwrap();

        // Craft a directory entry `sub` (pointing to inode 11, lost+found renamed test via subdir)
        // in root dir block directly to verify extract_ext4_to_dir rejects symlink+dir collision.
        let mut reader = Ext4Reader::open(&img).unwrap();
        let root_inode = reader.read_inode(EXT4_ROOT_INO).unwrap();
        let root_blk0 = get_u32(&root_inode.i_block, 0);
        drop(reader);
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&img)
                .unwrap();
            let mut blk = [0u8; 4096];
            f.seek(SeekFrom::Start(u64::from(root_blk0) * 4096))
                .unwrap();
            f.read_exact(&mut blk).unwrap();
            // Rewrite lost+found entry name to "sub" (len 3, ft=2) with rec_len=4072.
            blk[24 + 4..24 + 6].copy_from_slice(&(4072u16).to_le_bytes());
            blk[24 + 6] = 3;
            blk[24 + 7] = 2;
            blk[24 + 8..24 + 11].copy_from_slice(b"sub");
            f.seek(SeekFrom::Start(u64::from(root_blk0) * 4096))
                .unwrap();
            f.write_all(&blk).unwrap();
        }
        let err = extract_ext4_to_dir(&img, &dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Also verify duplicate dirent names in the same directory are rejected.
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&img)
                .unwrap();
            let mut blk = [0u8; 4096];
            f.seek(SeekFrom::Start(u64::from(root_blk0) * 4096))
                .unwrap();
            f.read_exact(&mut blk).unwrap();
            blk[24 + 4..24 + 6].copy_from_slice(&12u16.to_le_bytes());
            blk[36..40].copy_from_slice(&11u32.to_le_bytes());
            blk[36 + 4..36 + 6].copy_from_slice(&(4060u16).to_le_bytes());
            blk[36 + 6] = 3;
            blk[36 + 7] = 2;
            blk[36 + 8..36 + 11].copy_from_slice(b"sub");
            f.seek(SeekFrom::Start(u64::from(root_blk0) * 4096))
                .unwrap();
            f.write_all(&blk).unwrap();
        }
        let fresh = root.join("fresh");
        let err_dup = extract_ext4_to_dir(&img, &fresh).unwrap_err();
        assert_eq!(err_dup.kind(), io::ErrorKind::InvalidData);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_extent_dag_cycle_and_excess_depth() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-extdag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let img = root.join("ext.ext4");
        create_ext4_image(&img, 4 * 1024 * 1024).unwrap();

        // Write a self-referencing extent index block at block 100.
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&img)
            .unwrap();
        let mut ext_blk = [0u8; 4096];
        ext_blk[0..2].copy_from_slice(&EXT4_EXTENT_MAGIC.to_le_bytes());
        ext_blk[2..4].copy_from_slice(&1u16.to_le_bytes()); // entries = 1
        ext_blk[4..6].copy_from_slice(&340u16.to_le_bytes()); // max_entries = 340
        ext_blk[6..8].copy_from_slice(&1u16.to_le_bytes()); // depth = 1
        ext_blk[12..16].copy_from_slice(&0u32.to_le_bytes()); // ei_block = 0
        ext_blk[16..20].copy_from_slice(&100u32.to_le_bytes()); // ei_leaf_lo = 100 (self cycle!)
        f.seek(SeekFrom::Start(100 * 4096)).unwrap();
        f.write_all(&ext_blk).unwrap();
        drop(f);

        let mut reader = Ext4Reader::open(&img).unwrap();
        let mut root_hdr = [0u8; 60];
        root_hdr[0..2].copy_from_slice(&EXT4_EXTENT_MAGIC.to_le_bytes());
        root_hdr[2..4].copy_from_slice(&1u16.to_le_bytes());
        root_hdr[4..6].copy_from_slice(&4u16.to_le_bytes());
        root_hdr[6..8].copy_from_slice(&2u16.to_le_bytes()); // depth = 2
        root_hdr[12..16].copy_from_slice(&0u32.to_le_bytes());
        root_hdr[16..20].copy_from_slice(&100u32.to_le_bytes());
        let inode = RawInode {
            mode: S_IFREG | 0o644,
            uid: 0,
            gid: 0,
            size: 8192,
            blocks_lo: 8,
            flags: EXT4_EXTENTS_FL,
            file_acl: 0,
            i_block: root_hdr,
        };
        let err = reader
            .stream_inode_spans(&inode, 8192, |_| Ok(()))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Excess root depth (> MAX_EXTENT_DEPTH = 5) is also rejected.
        let mut deep_hdr = root_hdr;
        deep_hdr[6..8].copy_from_slice(&6u16.to_le_bytes());
        let deep_inode = RawInode {
            i_block: deep_hdr,
            ..inode
        };
        let err_deep = reader
            .stream_inode_spans(&deep_inode, 8192, |_| Ok(()))
            .unwrap_err();
        assert_eq!(err_deep.kind(), io::ErrorKind::InvalidData);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn streams_huge_sparse_file_without_allocating_block_table() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-sparse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let img = root.join("sparse.ext4");
        create_ext4_image(&img, 4 * 1024 * 1024).unwrap();

        let mut reader = Ext4Reader::open(&img).unwrap();
        let sparse_size = 1u64 << 40; // 1 TiB sparse file with zero allocated blocks
        let sparse_inode = RawInode {
            mode: S_IFREG | 0o644,
            uid: 0,
            gid: 0,
            size: sparse_size,
            blocks_lo: 0,
            flags: 0,
            file_acl: 0,
            i_block: [0u8; 60],
        };
        let dest_fd = open_dir_nofollow(&root).unwrap();
        let name_c = CString::new("huge.bin").unwrap();
        reader
            .extract_inode_at(&sparse_inode, dest_fd.as_raw_fd(), &name_c, false)
            .unwrap();
        assert_eq!(
            fs::metadata(root.join("huge.bin")).unwrap().len(),
            sparse_size
        );

        // Diff hashing rejects > 64 GiB instead of hanging CPU, and streams cleanly.
        let err_hash = reader
            .hash_and_preview_file(&sparse_inode, false)
            .unwrap_err();
        assert_eq!(err_hash.kind(), io::ErrorKind::InvalidData);

        let _ = fs::remove_dir_all(&root);
    }
}
