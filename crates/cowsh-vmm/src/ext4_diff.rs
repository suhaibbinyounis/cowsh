use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
const MAX_EXTENT_DEPTH: usize = 8;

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
    let base_tree = Ext4Reader::open(base)?.read_tree()?;
    let clone_tree = Ext4Reader::open(clone)?.read_tree()?;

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
/// Skips `/lost+found` and rejects any path traversal components.
pub fn extract_ext4_to_dir(img_path: &Path, dest_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dest_dir)?;
    let mut reader = Ext4Reader::open(img_path)?;
    let mut visited = HashSet::new();
    reader.extract_dir(EXT4_ROOT_INO, dest_dir, true, &mut visited)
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
    let mut reader = Ext4Reader::open(clone_img)?;
    let mut applied = 0usize;

    // 1. Create/update directories shallowest-first.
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
        let dst = ensure_no_symlink_ancestors(host_dir, &rel)?;
        if let Ok(meta) = fs::symlink_metadata(&dst)
            && !meta.file_type().is_dir()
        {
            let _ = fs::remove_file(&dst);
        }
        fs::create_dir_all(&dst)?;
        if let Some(mode) = entry.new_mode {
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(u32::from(mode & 0o7777)));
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
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Some(inode) = reader.find_inode_by_path(&entry.path)? {
            reader.extract_inode_to_path(&inode, &dst)?;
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
                let _ = fs::remove_dir_all(&dst);
                applied += 1;
            }
            Ok(_) => {
                let _ = fs::remove_file(&dst);
                applied += 1;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    Ok(applied)
}

/// Resizes an existing ext4 disk image in place (preserving all files, directories, symlinks, and
/// permissions) by extracting to a temporary staging directory, rebuilding at `new_size_bytes`,
/// and atomically replacing `path`.
pub fn resize_ext4_image(path: &Path, new_size_bytes: u64) -> io::Result<()> {
    validate_disk_size(new_size_bytes)?;
    let _ = validate_ext4_image(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stage_dir =
        std::env::temp_dir().join(format!("cowsh-resize-stage-{}-{nanos}", std::process::id()));
    let tmp_img = parent.join(format!(
        ".cowsh-resize-{}-{nanos}.ext4.tmp",
        std::process::id()
    ));

    let res = (|| -> io::Result<()> {
        extract_ext4_to_dir(path, &stage_dir)?;
        create_ext4_from_dir(&tmp_img, &stage_dir, Some(new_size_bytes))?;
        fs::rename(&tmp_img, path)?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&stage_dir);
    if res.is_err() {
        let _ = fs::remove_file(&tmp_img);
    }
    res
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

fn unified_diff(path: &str, old_text: Option<&str>, new_text: Option<&str>) -> String {
    let mut out = String::new();
    match (old_text, new_text) {
        (None, Some(new_s)) => {
            let lines: Vec<&str> = split_lines_keep_empty(new_s);
            let _ = writeln!(out, "--- /dev/null");
            let _ = writeln!(out, "+++ b{path}");
            let _ = writeln!(out, "@@ -0,0 +1,{} @@", lines.len());
            for line in lines {
                let _ = writeln!(out, "+{line}");
            }
        }
        (Some(old_s), None) => {
            let lines: Vec<&str> = split_lines_keep_empty(old_s);
            let _ = writeln!(out, "--- a{path}");
            let _ = writeln!(out, "+++ /dev/null");
            let _ = writeln!(out, "@@ -1,{} +0,0 @@", lines.len());
            for line in lines {
                let _ = writeln!(out, "-{line}");
            }
        }
        (Some(old_s), Some(new_s)) => {
            let a = split_lines_keep_empty(old_s);
            let b = split_lines_keep_empty(new_s);
            let _ = writeln!(out, "--- a{path}");
            let _ = writeln!(out, "+++ b{path}");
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
    i_block: [u8; 60],
}

impl Ext4Reader {
    fn open(path: &Path) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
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
        let mut file = File::open(path)?;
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
        if log_block_size > 6 {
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
        let rev_level = get_u32(&sb_buf, 0x4c);
        let inode_size = if rev_level >= 1 {
            get_u16(&sb_buf, 0x58).max(128)
        } else {
            128
        };
        let raw_desc_size = get_u16(&sb_buf, 0xfe);
        let desc_size = if is_64bit && raw_desc_size >= 64 {
            raw_desc_size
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

        let gdt_offset = u64::from(first_data_block + 1) * u64::from(block_size);
        let gdt_bytes_len = (num_groups as usize) * usize::from(desc_size);
        if gdt_offset.saturating_add(gdt_bytes_len as u64) > file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 group descriptor table extends past image end",
            ));
        }
        let mut gdt = vec![0u8; gdt_bytes_len];
        file.seek(SeekFrom::Start(gdt_offset))?;
        file.read_exact(&mut gdt)?;

        let mut inode_tables = Vec::with_capacity(num_groups as usize);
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

    fn read_tree(&mut self) -> io::Result<BTreeMap<String, Ext4NodeSnapshot>> {
        let mut out = BTreeMap::new();
        let mut visited_dirs = HashSet::new();
        self.walk_dir(EXT4_ROOT_INO, "", &mut visited_dirs, &mut out)?;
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

        for chunk in dir_bytes.chunks(bs) {
            let mut off = 0usize;
            while off + 8 <= chunk.len() {
                let entry_ino = get_u32(chunk, off);
                let rec_len = usize::from(get_u16(chunk, off + 4));
                let name_len = usize::from(chunk[off + 6]);
                let file_type = if has_filetype { chunk[off + 7] } else { 0 };
                if rec_len < 8 || off + rec_len > chunk.len() {
                    break;
                }
                if entry_ino != 0 && file_type != 0xde && name_len > 0 && 8 + name_len <= rec_len {
                    let raw_name = &chunk[off + 8..off + 8 + name_len];
                    let name = String::from_utf8_lossy(raw_name).into_owned();
                    if name != "." && name != ".." {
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
        for part in trimmed.split('/') {
            if part.is_empty() {
                continue;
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
        dest_dir: &Path,
        is_root: bool,
        visited: &mut HashSet<u32>,
    ) -> io::Result<()> {
        if !visited.insert(ino) {
            return Ok(());
        }
        let entries = self.list_dir_entries(ino)?;
        for (child_ino, name) in entries {
            if (is_root && name == "lost+found")
                || name.contains('/')
                || name.contains('\0')
                || name == ".."
            {
                continue;
            }
            let child_inode = self.read_inode(child_ino)?;
            let dst = dest_dir.join(&name);
            if (child_inode.mode & S_IFMT) == S_IFDIR {
                fs::create_dir_all(&dst)?;
                let _ = fs::set_permissions(
                    &dst,
                    fs::Permissions::from_mode(u32::from(child_inode.mode & 0o7777)),
                );
                self.extract_dir(child_ino, &dst, false, visited)?;
            } else {
                self.extract_inode_to_path(&child_inode, &dst)?;
            }
        }
        Ok(())
    }

    fn extract_inode_to_path(&mut self, inode: &RawInode, dst: &Path) -> io::Result<()> {
        if let Ok(meta) = fs::symlink_metadata(dst) {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(dst)?;
            } else {
                fs::remove_file(dst)?;
            }
        }
        match inode.mode & S_IFMT {
            S_IFREG => {
                let mut out = File::create(dst)?;
                self.stream_inode_bytes(inode, inode.size, |chunk| out.write_all(chunk))?;
                out.flush()?;
                let _ = fs::set_permissions(
                    dst,
                    fs::Permissions::from_mode(u32::from(inode.mode & 0o7777)),
                );
                Ok(())
            }
            S_IFLNK => {
                let target_bytes = if inode.blocks_lo == 0
                    && (inode.flags & EXT4_INLINE_DATA_FL) == 0
                    && inode.size <= 60
                {
                    inode.i_block[..inode.size as usize].to_vec()
                } else {
                    self.read_inode_all_bytes(inode, 64 * 1024)?
                };
                let target = String::from_utf8_lossy(&target_bytes).into_owned();
                std::os::unix::fs::symlink(target, dst)
            }
            S_IFDIR => {
                fs::create_dir_all(dst)?;
                let _ = fs::set_permissions(
                    dst,
                    fs::Permissions::from_mode(u32::from(inode.mode & 0o7777)),
                );
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn walk_dir(
        &mut self,
        ino: u32,
        prefix: &str,
        visited_dirs: &mut HashSet<u32>,
        out: &mut BTreeMap<String, Ext4NodeSnapshot>,
    ) -> io::Result<()> {
        if !visited_dirs.insert(ino) {
            return Ok(());
        }
        let inode = self.read_inode(ino)?;
        if (inode.mode & S_IFMT) != S_IFDIR {
            return Ok(());
        }
        let dir_bytes = self.read_inode_all_bytes(&inode, 64 * 1024 * 1024)?;
        let bs = self.sb.block_size as usize;
        let has_filetype = (self.sb.incompat_features & EXT4_FEATURE_INCOMPAT_FILETYPE) != 0;

        for chunk in dir_bytes.chunks(bs) {
            let mut off = 0usize;
            while off + 8 <= chunk.len() {
                let entry_ino = get_u32(chunk, off);
                let rec_len = usize::from(get_u16(chunk, off + 4));
                let name_len = usize::from(chunk[off + 6]);
                let file_type = if has_filetype { chunk[off + 7] } else { 0 };
                if rec_len < 8 || off + rec_len > chunk.len() {
                    break;
                }
                if entry_ino != 0 && file_type != 0xde && name_len > 0 && 8 + name_len <= rec_len {
                    let raw_name = &chunk[off + 8..off + 8 + name_len];
                    let name = String::from_utf8_lossy(raw_name);
                    if name != "." && name != ".." {
                        let child_path = format!("{prefix}/{name}");
                        let child_inode = self.read_inode(entry_ino)?;
                        let snap = self.snapshot_inode(&child_inode)?;
                        let is_dir = snap.kind == Ext4EntryKind::Directory;
                        out.insert(child_path.clone(), snap);
                        if is_dir {
                            self.walk_dir(entry_ino, &child_path, visited_dirs, out)?;
                        }
                    }
                }
                off += rec_len;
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
            .and_then(|b| b.checked_add(idx * u64::from(self.sb.inode_size)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "inode offset overflow"))?;
        let mut buf = vec![0u8; usize::from(self.sb.inode_size)];
        if offset + (buf.len() as u64) > self.file_len {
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

        let mut i_block = [0u8; 60];
        i_block.copy_from_slice(&buf[0x28..0x64]);

        Ok(RawInode {
            mode,
            uid: uid_lo | (uid_hi << 16),
            gid: gid_lo | (gid_hi << 16),
            size: size_lo | (size_hi << 32),
            blocks_lo: get_u32(&buf, 0x1c),
            flags: get_u32(&buf, 0x20),
            i_block,
        })
    }

    fn snapshot_inode(&mut self, inode: &RawInode) -> io::Result<Ext4NodeSnapshot> {
        let kind = match inode.mode & S_IFMT {
            S_IFREG => Ext4EntryKind::File,
            S_IFDIR => Ext4EntryKind::Directory,
            S_IFLNK => Ext4EntryKind::Symlink,
            _ => Ext4EntryKind::Other,
        };
        match kind {
            Ext4EntryKind::File => {
                let (sha, preview) = self.hash_and_preview_file(inode)?;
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
                let target_bytes = if inode.blocks_lo == 0
                    && (inode.flags & EXT4_INLINE_DATA_FL) == 0
                    && inode.size <= 60
                {
                    inode.i_block[..inode.size as usize].to_vec()
                } else {
                    self.read_inode_all_bytes(inode, 64 * 1024)?
                };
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

    fn hash_and_preview_file(&mut self, inode: &RawInode) -> io::Result<(String, Option<Vec<u8>>)> {
        if (self.sb.incompat_features & EXT4_FEATURE_INCOMPAT_INLINE_DATA) != 0
            && (inode.flags & EXT4_INLINE_DATA_FL) != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ext4 inline_data files are unsupported by diff reader",
            ));
        }
        let mut hasher = Sha256::new();
        let capture_preview = inode.size <= MAX_DIFF_PREVIEW_BYTES as u64;
        let mut preview = capture_preview.then(|| Vec::with_capacity(inode.size as usize));
        self.stream_inode_bytes(inode, inode.size, |chunk| {
            hasher.update(chunk);
            if let Some(buf) = preview.as_mut() {
                buf.extend_from_slice(chunk);
            }
            Ok(())
        })?;
        Ok((hasher.finalize_hex(), preview))
    }

    fn read_inode_all_bytes(&mut self, inode: &RawInode, cap: u64) -> io::Result<Vec<u8>> {
        let len = inode.size.min(cap);
        let mut out = Vec::with_capacity(len as usize);
        self.stream_inode_bytes(inode, len, |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(out)
    }

    fn stream_inode_bytes(
        &mut self,
        inode: &RawInode,
        target_len: u64,
        mut sink: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if target_len == 0 {
            return Ok(());
        }
        let bs = usize::try_from(self.sb.block_size).unwrap_or(4096);
        let num_logical_blocks = target_len.div_ceil(bs as u64);
        let mut remaining = target_len;
        let mut block_buf = vec![0u8; bs];

        if (inode.flags & EXT4_EXTENTS_FL) != 0 {
            let mut extents = Vec::new();
            self.collect_extents(&inode.i_block, 0, &mut extents)?;
            let mut cursor = 0u64;
            for ext in extents {
                if remaining == 0 || cursor >= num_logical_blocks {
                    break;
                }
                if u64::from(ext.logical_block) > cursor {
                    let gap_blocks =
                        (u64::from(ext.logical_block) - cursor).min(num_logical_blocks - cursor);
                    emit_zeros(gap_blocks, bs, &mut remaining, &mut sink)?;
                    cursor += gap_blocks;
                }
                if remaining == 0 {
                    break;
                }
                let ext_start = u64::from(ext.logical_block);
                let ext_end = ext_start + u64::from(ext.len);
                if ext_end <= cursor {
                    continue;
                }
                let skip = (cursor - ext_start) as usize;
                for idx in skip..usize::from(ext.len) {
                    if remaining == 0 {
                        break;
                    }
                    let take = remaining.min(bs as u64) as usize;
                    if ext.unwritten || ext.phys_block == 0 {
                        block_buf[..take].fill(0);
                    } else {
                        self.read_block_into(ext.phys_block + idx as u64, &mut block_buf)?;
                    }
                    sink(&block_buf[..take])?;
                    remaining -= take as u64;
                    cursor += 1;
                }
            }
            if remaining > 0 {
                let tail_blocks = remaining.div_ceil(bs as u64);
                emit_zeros(tail_blocks, bs, &mut remaining, &mut sink)?;
            }
            return Ok(());
        }

        // Classic ext2/ext3 direct + indirect block map.
        let mut blocks = Vec::new();
        self.collect_indirect_blocks(&inode.i_block, num_logical_blocks, &mut blocks)?;
        for phys in blocks {
            if remaining == 0 {
                break;
            }
            let take = remaining.min(bs as u64) as usize;
            if phys == 0 {
                block_buf[..take].fill(0);
            } else {
                self.read_block_into(u64::from(phys), &mut block_buf)?;
            }
            sink(&block_buf[..take])?;
            remaining -= take as u64;
        }
        Ok(())
    }

    fn collect_extents(
        &mut self,
        node_bytes: &[u8],
        depth_guard: usize,
        out: &mut Vec<ExtentLeaf>,
    ) -> io::Result<()> {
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
        if entries > max_entries || 12 + entries * 12 > node_bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ext4 extent entry count out of bounds",
            ));
        }
        if depth == 0 {
            for i in 0..entries {
                let off = 12 + i * 12;
                let ee_block = get_u32(node_bytes, off);
                let raw_len = get_u16(node_bytes, off + 4);
                let unwritten = raw_len > 32768;
                let len = if unwritten { raw_len - 32768 } else { raw_len };
                let ee_start_hi = u64::from(get_u16(node_bytes, off + 6));
                let ee_start_lo = u64::from(get_u32(node_bytes, off + 8));
                out.push(ExtentLeaf {
                    logical_block: ee_block,
                    len,
                    phys_block: (ee_start_hi << 32) | ee_start_lo,
                    unwritten,
                });
            }
        } else {
            let bs = self.sb.block_size as usize;
            let mut child_buf = vec![0u8; bs];
            for i in 0..entries {
                let off = 12 + i * 12;
                let leaf_lo = u64::from(get_u32(node_bytes, off + 4));
                let leaf_hi = u64::from(get_u16(node_bytes, off + 8));
                let child_block = (leaf_hi << 32) | leaf_lo;
                self.read_block_into(child_block, &mut child_buf)?;
                self.collect_extents(&child_buf, depth_guard + 1, out)?;
            }
        }
        Ok(())
    }

    fn collect_indirect_blocks(
        &mut self,
        i_block: &[u8; 60],
        needed: u64,
        out: &mut Vec<u32>,
    ) -> io::Result<()> {
        let mut ptrs = [0u32; 15];
        for (idx, dst) in ptrs.iter_mut().enumerate() {
            *dst = get_u32(i_block, idx * 4);
        }
        for &p in &ptrs[..12] {
            if (out.len() as u64) >= needed {
                return Ok(());
            }
            out.push(p);
        }
        let per_blk = (self.sb.block_size / 4) as u64;
        if (out.len() as u64) < needed {
            self.walk_indirect_level(ptrs[12], 1, per_blk, needed, out)?;
        }
        if (out.len() as u64) < needed {
            self.walk_indirect_level(ptrs[13], 2, per_blk, needed, out)?;
        }
        if (out.len() as u64) < needed {
            self.walk_indirect_level(ptrs[14], 3, per_blk, needed, out)?;
        }
        Ok(())
    }

    fn walk_indirect_level(
        &mut self,
        block: u32,
        level: u8,
        per_blk: u64,
        needed: u64,
        out: &mut Vec<u32>,
    ) -> io::Result<()> {
        if (out.len() as u64) >= needed {
            return Ok(());
        }
        if block == 0 {
            let span = per_blk.saturating_pow(u32::from(level));
            let zeros = span.min(needed - out.len() as u64);
            out.resize(out.len() + zeros as usize, 0);
            return Ok(());
        }
        let mut buf = vec![0u8; self.sb.block_size as usize];
        self.read_block_into(u64::from(block), &mut buf)?;
        for &chunk in buf.as_chunks::<4>().0 {
            if (out.len() as u64) >= needed {
                break;
            }
            let ptr = u32::from_le_bytes(chunk);
            if level == 1 {
                out.push(ptr);
            } else {
                self.walk_indirect_level(ptr, level - 1, per_blk, needed, out)?;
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
        if offset + (buf.len() as u64) > self.file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ext4 block {block} extends past image end"),
            ));
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)
    }
}

struct ExtentLeaf {
    logical_block: u32,
    len: u16,
    phys_block: u64,
    unwritten: bool,
}

fn emit_zeros(
    blocks: u64,
    bs: usize,
    remaining: &mut u64,
    sink: &mut impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let zeros = vec![0u8; bs];
    for _ in 0..blocks {
        if *remaining == 0 {
            break;
        }
        let take = (*remaining).min(bs as u64) as usize;
        sink(&zeros[..take])?;
        *remaining -= take as u64;
    }
    Ok(())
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
}
