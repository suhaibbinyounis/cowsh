use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const EXT_BLOCK_SIZE: usize = 4096;
pub const MIN_DISK_BYTES: u64 = 1024 * 1024;
pub const MAX_DISK_BYTES: u64 = 64 * 1024 * 1024 * 1024;

const EXT4_SUPER_OFFSET: u64 = 1024;
const EXT4_SUPER_MAGIC: u16 = 0xef53;
const EXT4_VALID_FS: u16 = 1;
const EXT4_ERRORS_CONTINUE: u16 = 1;
const EXT4_DYNAMIC_REV: u32 = 1;
const EXT4_INODE_SIZE: u16 = 256;
const EXT4_FIRST_INO: u32 = 11;
const EXT4_ROOT_INO: u32 = 2;
const EXT4_LOST_FOUND_INO: u32 = 11;

const EXT4_FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const EXT4_FEATURE_RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const EXT4_FEATURE_RO_COMPAT_LARGE_FILE: u32 = 0x0002;
const EXT4_FEATURE_RO_COMPAT_DIR_NLINK: u32 = 0x0020;

const EXT4_FT_REG_FILE: u8 = 1;
const EXT4_FT_DIR: u8 = 2;
const EXT4_FT_SYMLINK: u8 = 7;

const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;
const S_IFLNK: u16 = 0xa000;

const BLOCKS_PER_GROUP_CAP: u32 = 32768; // 8 * 4096 bitmap bits
const PTRS_PER_BLOCK: usize = EXT_BLOCK_SIZE / 4; // 1024
const MAX_FILE_BLOCKS: u64 = 12 + PTRS_PER_BLOCK as u64 + (PTRS_PER_BLOCK * PTRS_PER_BLOCK) as u64;
const MAX_DIR_DEPTH: usize = 128;
const DIR_NLINK_THRESHOLD: u32 = 65_000;
const MIN_EXT4_EPOCH_SECS: i64 = i32::MIN as i64;
const MAX_EXT4_EPOCH_SECS: i64 = (i32::MAX as i64) + (3i64 << 32);

pub fn validate_disk_size(bytes: u64) -> io::Result<()> {
    if !(MIN_DISK_BYTES..=MAX_DISK_BYTES).contains(&bytes) || !bytes.is_multiple_of(512) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "disk size {bytes} bytes must be 512-byte aligned between {} MiB and {} GiB",
                MIN_DISK_BYTES / (1024 * 1024),
                MAX_DISK_BYTES / (1024 * 1024 * 1024)
            ),
        ));
    }
    Ok(())
}

/// Formats a sparse, Linux `ext4`-mountable (ext2 Dynamic Rev, no-journal) disk image at `path`.
pub fn create_ext4_image(path: &Path, size_bytes: u64) -> io::Result<()> {
    validate_disk_size(size_bytes)?;
    let raw_blocks = u32::try_from(size_bytes / EXT_BLOCK_SIZE as u64).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "disk image exceeds 32-bit block limit",
        )
    })?;
    if raw_blocks < 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "disk image must contain at least 64 4 KiB blocks",
        ));
    }

    let blocks_per_group = raw_blocks.min(BLOCKS_PER_GROUP_CAP);
    let inodes_per_group = (((blocks_per_group / 4).clamp(64, 8192)) + 15) & !15;
    let inode_table_blocks =
        (inodes_per_group * u32::from(EXT4_INODE_SIZE)) / EXT_BLOCK_SIZE as u32;

    let mut num_groups = raw_blocks.div_ceil(blocks_per_group);
    let gdt_blocks = (num_groups * 32).div_ceil(EXT_BLOCK_SIZE as u32);
    let min_tail_blocks = 1 + gdt_blocks + 2 + inode_table_blocks + 4;
    let mut total_blocks = raw_blocks;
    if num_groups > 1 {
        let tail = total_blocks - (num_groups - 1) * blocks_per_group;
        if tail < min_tail_blocks {
            total_blocks = (num_groups - 1) * blocks_per_group;
            num_groups -= 1;
        }
    }
    let total_inodes = inodes_per_group * num_groups;

    let now_secs = now_unix_secs();
    let uuid = random_uuid()?;

    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;

    let mut group_descs = vec![0u8; (gdt_blocks as usize) * EXT_BLOCK_SIZE];
    let mut total_free_blocks = 0u32;
    let mut total_free_inodes = 0u32;
    let mut root_dir_block = 0u32;
    let mut lf_dir_block = 0u32;

    for g in 0..num_groups {
        let group_start = g * blocks_per_group;
        let group_blocks = if g + 1 == num_groups {
            total_blocks - group_start
        } else {
            blocks_per_group
        };
        let has_super = is_sparse_super_group(g);
        let overhead_prefix = if has_super { 1 + gdt_blocks } else { 0 };
        let bmap_block = group_start + overhead_prefix;
        let imap_block = bmap_block + 1;
        let itable_block = imap_block + 1;
        let data_start_rel = overhead_prefix + 2 + inode_table_blocks;

        let extra_data_used = if g == 0 {
            root_dir_block = group_start + data_start_rel;
            lf_dir_block = root_dir_block + 1;
            2
        } else {
            0
        };
        let used_blocks_in_group = data_start_rel + extra_data_used;
        let free_blocks = group_blocks - used_blocks_in_group;
        total_free_blocks += free_blocks;

        let used_inodes = if g == 0 { EXT4_FIRST_INO } else { 0 };
        let free_inodes = inodes_per_group - used_inodes;
        total_free_inodes += free_inodes;

        let mut bmap = [0u8; EXT_BLOCK_SIZE];
        mark_bits(&mut bmap, 0..used_blocks_in_group);
        mark_bits(&mut bmap, group_blocks..BLOCKS_PER_GROUP_CAP);
        write_block(&mut file, bmap_block, &bmap)?;

        let mut imap = [0u8; EXT_BLOCK_SIZE];
        mark_bits(&mut imap, 0..used_inodes);
        mark_bits(&mut imap, inodes_per_group..BLOCKS_PER_GROUP_CAP);
        write_block(&mut file, imap_block, &imap)?;

        let gd_off = (g as usize) * 32;
        group_descs[gd_off..gd_off + 4].copy_from_slice(&bmap_block.to_le_bytes());
        group_descs[gd_off + 4..gd_off + 8].copy_from_slice(&imap_block.to_le_bytes());
        group_descs[gd_off + 8..gd_off + 12].copy_from_slice(&itable_block.to_le_bytes());
        group_descs[gd_off + 12..gd_off + 14].copy_from_slice(&(free_blocks as u16).to_le_bytes());
        group_descs[gd_off + 14..gd_off + 16].copy_from_slice(&(free_inodes as u16).to_le_bytes());
        let dirs = if g == 0 { 2u16 } else { 0u16 };
        group_descs[gd_off + 16..gd_off + 18].copy_from_slice(&dirs.to_le_bytes());
    }

    // Write group 0 inode table entries (inode 2 = /, inode 11 = /lost+found).
    let g0_itable_block = 1 + gdt_blocks + 2;
    let mut itable = vec![0u8; (inode_table_blocks as usize) * EXT_BLOCK_SIZE];
    write_dir_inode(
        &mut itable[usize::from(EXT4_INODE_SIZE) * (EXT4_ROOT_INO as usize - 1)..],
        0o755,
        3,
        root_dir_block,
        now_secs,
    );
    write_dir_inode(
        &mut itable[usize::from(EXT4_INODE_SIZE) * (EXT4_LOST_FOUND_INO as usize - 1)..],
        0o700,
        2,
        lf_dir_block,
        now_secs,
    );
    file.seek(SeekFrom::Start(
        u64::from(g0_itable_block) * EXT_BLOCK_SIZE as u64,
    ))?;
    file.write_all(&itable)?;

    // Write directory data blocks for `/` and `/lost+found`.
    let mut root_blk = [0u8; EXT_BLOCK_SIZE];
    let off = write_dir_entry(&mut root_blk, 0, EXT4_ROOT_INO, ".", EXT4_FT_DIR, 12);
    let off = write_dir_entry(&mut root_blk, off, EXT4_ROOT_INO, "..", EXT4_FT_DIR, 12);
    write_dir_entry(
        &mut root_blk,
        off,
        EXT4_LOST_FOUND_INO,
        "lost+found",
        EXT4_FT_DIR,
        (EXT_BLOCK_SIZE - off) as u16,
    );
    write_block(&mut file, root_dir_block, &root_blk)?;

    let mut lf_blk = [0u8; EXT_BLOCK_SIZE];
    let off = write_dir_entry(&mut lf_blk, 0, EXT4_LOST_FOUND_INO, ".", EXT4_FT_DIR, 12);
    write_dir_entry(
        &mut lf_blk,
        off,
        EXT4_ROOT_INO,
        "..",
        EXT4_FT_DIR,
        (EXT_BLOCK_SIZE - off) as u16,
    );
    write_block(&mut file, lf_dir_block, &lf_blk)?;

    write_superblocks_and_gdt(
        &mut file,
        num_groups,
        blocks_per_group,
        total_inodes,
        total_blocks,
        total_free_blocks,
        total_free_inodes,
        inodes_per_group,
        now_secs,
        uuid,
        false,
        &group_descs,
    )?;

    file.set_len(size_bytes)?;
    file.sync_all()?;
    Ok(())
}

enum SourceNodeKind {
    Dir {
        children: Vec<SourceEntry>,
    },
    File {
        host_path: PathBuf,
        size: u64,
        /// `(st_dev, st_ino)` captured during scan so `populate_file` verifies against TOCTOU swaps.
        source_id: (u64, u64),
        /// `(st_dev, st_ino)` for files with `st_nlink > 1` so hardlinks share one ext4 inode.
        hardlink_id: Option<(u64, u64)>,
    },
    Symlink {
        target: Vec<u8>,
    },
}

struct SourceEntry {
    name: Vec<u8>,
    mode_perm: u16,
    uid: u32,
    gid: u32,
    mtime: i64,
    kind: SourceNodeKind,
}

#[derive(Default)]
struct TreeStats {
    inodes: u64,
    blocks: u64,
}

fn scan_source_dir(
    dir: &Path,
    is_root: bool,
    depth: usize,
    stats: &mut TreeStats,
    seen_hardlinks: &mut HashSet<(u64, u64)>,
) -> io::Result<Vec<SourceEntry>> {
    if depth > MAX_DIR_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "source directory nesting exceeds maximum depth {MAX_DIR_DEPTH} at {}",
                dir.display()
            ),
        ));
    }
    let mut raw_entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    raw_entries.sort_by_key(|e| e.file_name());

    let mut children = Vec::with_capacity(raw_entries.len());
    let mut dir_bytes_in_cur_block = 24usize; // "." (12) + ".." (12)
    let mut dir_blocks = 1u64;
    if is_root {
        // Account for reserved /lost+found entry (8 + 10 = 18 -> 20 bytes) and its data block.
        dir_bytes_in_cur_block += dir_entry_min_len(b"lost+found".len());
        stats.blocks += 1;
    }

    for entry in raw_entries {
        let name_os = entry.file_name();
        let name = name_os.as_bytes().to_vec();
        if name.is_empty() || name.len() > 255 || name.contains(&b'/') || name.contains(&0) {
            continue;
        }
        if is_root && name.as_slice() == b"lost+found" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let ftype = meta.file_type();
        let mode_perm = (meta.mode() as u16) & 0o7777;
        let uid = meta.uid();
        let gid = meta.gid();
        let mtime = meta.mtime();

        let kind = if ftype.is_symlink() {
            let target = fs::read_link(&path)?.into_os_string().into_vec();
            stats.inodes += 1;
            if target.len() > 60 {
                stats.blocks += file_total_blocks(target.len() as u64);
            }
            SourceNodeKind::Symlink { target }
        } else if ftype.is_dir() {
            stats.inodes += 1;
            let sub_children = scan_source_dir(&path, false, depth + 1, stats, seen_hardlinks)?;
            SourceNodeKind::Dir {
                children: sub_children,
            }
        } else if ftype.is_file() {
            let size = meta.len();
            let data_blocks = size.div_ceil(EXT_BLOCK_SIZE as u64);
            if data_blocks > MAX_FILE_BLOCKS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "file {} ({size} bytes) exceeds double-indirect ext4 block limit",
                        path.display()
                    ),
                ));
            }
            let source_id = (meta.dev(), meta.ino());
            let hardlink_id = (meta.nlink() > 1).then_some(source_id);
            let is_new_inode = hardlink_id.is_none_or(|id| seen_hardlinks.insert(id));
            if is_new_inode {
                stats.inodes += 1;
                stats.blocks += total_blocks_for_data(data_blocks);
            }
            SourceNodeKind::File {
                host_path: path,
                size,
                source_id,
                hardlink_id,
            }
        } else {
            // Skip sockets, FIFOs, and special device nodes.
            continue;
        };

        let need = dir_entry_min_len(name.len());
        if dir_bytes_in_cur_block + need > EXT_BLOCK_SIZE {
            dir_blocks += 1;
            dir_bytes_in_cur_block = need;
        } else {
            dir_bytes_in_cur_block += need;
        }
        children.push(SourceEntry {
            name,
            mode_perm,
            uid,
            gid,
            mtime,
            kind,
        });
    }

    stats.blocks += total_blocks_for_data(dir_blocks);
    Ok(children)
}

fn dir_entry_min_len(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

fn total_blocks_for_data(data: u64) -> u64 {
    if data == 0 {
        return 0;
    }
    let mut indirect = 0u64;
    if data > 12 {
        indirect += 1; // single indirect block
    }
    let single_cap = 12 + PTRS_PER_BLOCK as u64;
    if data > single_cap {
        let double_data = data - single_cap;
        let l1_blocks = double_data.div_ceil(PTRS_PER_BLOCK as u64);
        indirect += 1 + l1_blocks;
    }
    data + indirect
}

fn file_total_blocks(size: u64) -> u64 {
    if size == 0 {
        return 0;
    }
    total_blocks_for_data(size.div_ceil(EXT_BLOCK_SIZE as u64))
}

struct GroupState {
    group_start: u32,
    bmap_block: u32,
    imap_block: u32,
    itable_block: u32,
    bmap: [u8; EXT_BLOCK_SIZE],
    imap: [u8; EXT_BLOCK_SIZE],
    itable: Vec<u8>,
    free_blocks: u32,
    free_inodes: u32,
    dir_count: u16,
    next_block_rel: u32,
    next_ino_rel: u32,
    group_blocks: u32,
    inodes_per_group: u32,
}

const EXT4_WRITE_CHUNK_BLOCKS: usize = 64; // 256 KiB sequential write buffer

struct Ext4Builder {
    file: File,
    groups: Vec<GroupState>,
    blocks_per_group: u32,
    inodes_per_group: u32,
    gdt_blocks: u32,
    total_blocks: u32,
    total_inodes: u32,
    total_free_blocks: u32,
    total_free_inodes: u32,
    now_secs: i64,
    dir_nlink: bool,
    io_buf: Vec<u8>,
    hardlinks: HashMap<(u64, u64), u32>,
}

impl Ext4Builder {
    fn new(path: &Path, size_bytes: u64, needed_inodes: u64) -> io::Result<Self> {
        validate_disk_size(size_bytes)?;
        let raw_blocks = u32::try_from(size_bytes / EXT_BLOCK_SIZE as u64).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "disk image exceeds 32-bit block limit",
            )
        })?;
        if raw_blocks < 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "disk image must contain at least 64 4 KiB blocks",
            ));
        }

        let blocks_per_group = raw_blocks.min(BLOCKS_PER_GROUP_CAP);
        let initial_groups = raw_blocks.div_ceil(blocks_per_group);
        let min_inodes_per_group = (needed_inodes + u64::from(EXT4_FIRST_INO) + 64)
            .div_ceil(u64::from(initial_groups.max(1)));
        let base_inodes = u64::from((blocks_per_group / 4).clamp(64, 8192));
        let inodes_per_group_u64 = ((base_inodes.max(min_inodes_per_group) + 15) & !15)
            .min(u64::from(BLOCKS_PER_GROUP_CAP));
        let inodes_per_group = inodes_per_group_u64 as u32;
        let inode_table_blocks =
            (inodes_per_group * u32::from(EXT4_INODE_SIZE)) / EXT_BLOCK_SIZE as u32;

        let mut num_groups = initial_groups;
        let gdt_blocks = (num_groups * 32).div_ceil(EXT_BLOCK_SIZE as u32);
        let min_tail_blocks = 1 + gdt_blocks + 2 + inode_table_blocks + 4;
        let mut total_blocks = raw_blocks;
        if num_groups > 1 {
            let tail = total_blocks - (num_groups - 1) * blocks_per_group;
            if tail < min_tail_blocks {
                total_blocks = (num_groups - 1) * blocks_per_group;
                num_groups -= 1;
            }
        }
        let total_inodes = inodes_per_group * num_groups;
        if u64::from(total_inodes) < needed_inodes + u64::from(EXT4_FIRST_INO) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "disk image ({} MiB) has only {total_inodes} inodes, but source tree needs {}",
                    size_bytes / (1024 * 1024),
                    needed_inodes + u64::from(EXT4_FIRST_INO)
                ),
            ));
        }

        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;

        let mut groups = Vec::with_capacity(num_groups as usize);
        let mut total_free_blocks = 0u32;
        let mut total_free_inodes = 0u32;

        for g in 0..num_groups {
            let group_start = g * blocks_per_group;
            let group_blocks = if g + 1 == num_groups {
                total_blocks - group_start
            } else {
                blocks_per_group
            };
            let has_super = is_sparse_super_group(g);
            let overhead_prefix = if has_super { 1 + gdt_blocks } else { 0 };
            let bmap_block = group_start + overhead_prefix;
            let imap_block = bmap_block + 1;
            let itable_block = imap_block + 1;
            let data_start_rel = overhead_prefix + 2 + inode_table_blocks;
            if data_start_rel >= group_blocks {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "disk image is too small for its inode table",
                ));
            }

            let free_blocks = group_blocks - data_start_rel;
            let used_inodes = if g == 0 { EXT4_FIRST_INO } else { 0 };
            let free_inodes = inodes_per_group - used_inodes;
            total_free_blocks += free_blocks;
            total_free_inodes += free_inodes;

            let mut bmap = [0u8; EXT_BLOCK_SIZE];
            mark_bits(&mut bmap, 0..data_start_rel);
            mark_bits(&mut bmap, group_blocks..BLOCKS_PER_GROUP_CAP);

            let mut imap = [0u8; EXT_BLOCK_SIZE];
            mark_bits(&mut imap, 0..used_inodes);
            mark_bits(&mut imap, inodes_per_group..BLOCKS_PER_GROUP_CAP);

            groups.push(GroupState {
                group_start,
                bmap_block,
                imap_block,
                itable_block,
                bmap,
                imap,
                itable: vec![0u8; (inode_table_blocks as usize) * EXT_BLOCK_SIZE],
                free_blocks,
                free_inodes,
                dir_count: if g == 0 { 2 } else { 0 }, // / and /lost+found
                next_block_rel: data_start_rel,
                next_ino_rel: used_inodes,
                group_blocks,
                inodes_per_group,
            });
        }

        Ok(Self {
            file,
            groups,
            blocks_per_group,
            inodes_per_group,
            gdt_blocks,
            total_blocks,
            total_inodes,
            total_free_blocks,
            total_free_inodes,
            now_secs: now_unix_secs(),
            dir_nlink: false,
            io_buf: vec![0u8; EXT4_WRITE_CHUNK_BLOCKS * EXT_BLOCK_SIZE],
            hardlinks: HashMap::new(),
        })
    }

    fn alloc_block(&mut self) -> io::Result<u32> {
        let (blk, _) = self.alloc_contiguous_blocks(1)?;
        Ok(blk)
    }

    fn alloc_contiguous_blocks(&mut self, max_count: usize) -> io::Result<(u32, usize)> {
        debug_assert!(max_count > 0);
        for g in &mut self.groups {
            if g.free_blocks > 0 && g.next_block_rel < g.group_blocks {
                let avail = (g.group_blocks - g.next_block_rel).min(g.free_blocks) as usize;
                let n = max_count.min(avail);
                let start_rel = g.next_block_rel;
                g.next_block_rel += n as u32;
                g.free_blocks -= n as u32;
                mark_bits(&mut g.bmap, start_rel..start_rel + n as u32);
                self.total_free_blocks -= n as u32;
                return Ok((g.group_start + start_rel, n));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "ext4 image ran out of free blocks while populating directory",
        ))
    }

    fn alloc_inode(&mut self, is_dir: bool) -> io::Result<u32> {
        for (g_idx, g) in self.groups.iter_mut().enumerate() {
            if g.free_inodes > 0 && g.next_ino_rel < g.inodes_per_group {
                let rel = g.next_ino_rel;
                g.next_ino_rel += 1;
                g.free_inodes -= 1;
                if is_dir {
                    g.dir_count = g.dir_count.saturating_add(1);
                }
                g.imap[(rel / 8) as usize] |= 1 << (rel % 8);
                self.total_free_inodes -= 1;
                return Ok((g_idx as u32) * self.inodes_per_group + rel + 1);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "ext4 image ran out of free inodes while populating directory",
        ))
    }

    fn inode_slice_mut(&mut self, ino: u32) -> &mut [u8] {
        let g = ((ino - 1) / self.inodes_per_group) as usize;
        let idx = ((ino - 1) % self.inodes_per_group) as usize;
        let off = idx * usize::from(EXT4_INODE_SIZE);
        &mut self.groups[g].itable[off..off + usize::from(EXT4_INODE_SIZE)]
    }

    fn increment_inode_links(&mut self, ino: u32) -> io::Result<()> {
        let ibuf = self.inode_slice_mut(ino);
        let cur = u16::from_le_bytes([ibuf[0x1a], ibuf[0x1b]]);
        let next = cur.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "hardlink count exceeds ext4 u16::MAX limit",
            )
        })?;
        put_u16(ibuf, 0x1a, next);
        Ok(())
    }

    fn write_blocks_for_data(&mut self, data_blocks: &[u32]) -> io::Result<([u32; 15], u32)> {
        let mut i_block = [0u32; 15];
        let mut extra_meta_blocks = 0u32;
        let max_blocks = 12 + PTRS_PER_BLOCK + PTRS_PER_BLOCK * PTRS_PER_BLOCK;
        if data_blocks.len() > max_blocks {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file exceeds double-indirect ext4 block limit (~4 GiB)",
            ));
        }

        let direct_n = data_blocks.len().min(12);
        i_block[..direct_n].copy_from_slice(&data_blocks[..direct_n]);

        if data_blocks.len() > 12 {
            let s_end = data_blocks.len().min(12 + PTRS_PER_BLOCK);
            let s_blk = self.alloc_block()?;
            extra_meta_blocks += 1;
            let mut buf = [0u8; EXT_BLOCK_SIZE];
            for (i, &b) in data_blocks[12..s_end].iter().enumerate() {
                put_u32(&mut buf, i * 4, b);
            }
            write_block(&mut self.file, s_blk, &buf)?;
            i_block[12] = s_blk;
        }

        let single_cap = 12 + PTRS_PER_BLOCK;
        if data_blocks.len() > single_cap {
            let d_root = self.alloc_block()?;
            extra_meta_blocks += 1;
            let mut root_buf = [0u8; EXT_BLOCK_SIZE];
            for (chunk_idx, chunk) in data_blocks[single_cap..].chunks(PTRS_PER_BLOCK).enumerate() {
                let l1_blk = self.alloc_block()?;
                extra_meta_blocks += 1;
                let mut l1_buf = [0u8; EXT_BLOCK_SIZE];
                for (i, &b) in chunk.iter().enumerate() {
                    put_u32(&mut l1_buf, i * 4, b);
                }
                write_block(&mut self.file, l1_blk, &l1_buf)?;
                put_u32(&mut root_buf, chunk_idx * 4, l1_blk);
            }
            write_block(&mut self.file, d_root, &root_buf)?;
            i_block[13] = d_root;
        }

        Ok((i_block, (data_blocks.len() as u32) + extra_meta_blocks))
    }

    #[allow(clippy::too_many_arguments)]
    fn populate_file(
        &mut self,
        host_path: &Path,
        size: u64,
        source_id: (u64, u64),
        mode_perm: u16,
        uid: u32,
        gid: u32,
        mtime: i64,
    ) -> io::Result<u32> {
        let ino = self.alloc_inode(false)?;
        let num_blocks = size.div_ceil(EXT_BLOCK_SIZE as u64) as usize;
        let mut data_blocks = Vec::with_capacity(num_blocks);
        if size > 0 {
            let mut src = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(host_path)?;
            let fmeta = src.metadata()?;
            if !fmeta.file_type().is_file()
                || fmeta.dev() != source_id.0
                || fmeta.ino() != source_id.1
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "source file {} changed during ext4 population",
                        host_path.display()
                    ),
                ));
            }
            if fmeta.len() != size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "source file {} size changed during ext4 population",
                        host_path.display()
                    ),
                ));
            }
            let max_chunk_blocks = self.io_buf.len() / EXT_BLOCK_SIZE;
            let mut remaining = size;
            while remaining > 0 {
                let remaining_blocks = remaining.div_ceil(EXT_BLOCK_SIZE as u64) as usize;
                let want_blocks = remaining_blocks.min(max_chunk_blocks);
                let (start_blk, got_blocks) = self.alloc_contiguous_blocks(want_blocks)?;
                let chunk_cap = got_blocks * EXT_BLOCK_SIZE;
                let to_read = remaining.min(chunk_cap as u64) as usize;
                src.read_exact(&mut self.io_buf[..to_read])?;
                if to_read < chunk_cap {
                    self.io_buf[to_read..chunk_cap].fill(0);
                }
                self.file.seek(SeekFrom::Start(
                    u64::from(start_blk) * EXT_BLOCK_SIZE as u64,
                ))?;
                self.file.write_all(&self.io_buf[..chunk_cap])?;
                for offset in 0..got_blocks {
                    data_blocks.push(start_blk + offset as u32);
                }
                remaining -= to_read as u64;
            }
        }
        let (i_block, total_blks) = self.write_blocks_for_data(&data_blocks)?;
        let ibuf = self.inode_slice_mut(ino);
        write_inode_common(
            ibuf,
            S_IFREG | (mode_perm & 0o7777),
            uid,
            gid,
            size,
            1,
            total_blks * (EXT_BLOCK_SIZE as u32 / 512),
            mtime,
            &i_block,
        );
        Ok(ino)
    }

    fn populate_symlink(
        &mut self,
        target: &[u8],
        uid: u32,
        gid: u32,
        mtime: i64,
    ) -> io::Result<u32> {
        let ino = self.alloc_inode(false)?;
        if target.len() <= 60 {
            let ibuf = self.inode_slice_mut(ino);
            write_inode_common(
                ibuf,
                S_IFLNK | 0o777,
                uid,
                gid,
                target.len() as u64,
                1,
                0,
                mtime,
                &[0u32; 15],
            );
            ibuf[0x28..0x28 + target.len()].copy_from_slice(target);
        } else {
            let mut data_blocks = Vec::new();
            let mut buf = [0u8; EXT_BLOCK_SIZE];
            for chunk in target.chunks(EXT_BLOCK_SIZE) {
                buf.fill(0);
                buf[..chunk.len()].copy_from_slice(chunk);
                let blk = self.alloc_block()?;
                write_block(&mut self.file, blk, &buf)?;
                data_blocks.push(blk);
            }
            let (i_block, total_blks) = self.write_blocks_for_data(&data_blocks)?;
            let ibuf = self.inode_slice_mut(ino);
            write_inode_common(
                ibuf,
                S_IFLNK | 0o777,
                uid,
                gid,
                target.len() as u64,
                1,
                total_blks * (EXT_BLOCK_SIZE as u32 / 512),
                mtime,
                &i_block,
            );
        }
        Ok(ino)
    }

    #[allow(clippy::too_many_arguments)]
    fn populate_dir(
        &mut self,
        dir_ino: u32,
        parent_ino: u32,
        mode_perm: u16,
        uid: u32,
        gid: u32,
        mtime: i64,
        children: &[SourceEntry],
        include_lost_found: bool,
        depth: usize,
    ) -> io::Result<()> {
        if depth > MAX_DIR_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("directory nesting exceeds maximum depth {MAX_DIR_DEPTH}"),
            ));
        }
        let mut dir_entries: Vec<(u32, Vec<u8>, u8)> = Vec::with_capacity(children.len() + 3);
        dir_entries.push((dir_ino, b".".to_vec(), EXT4_FT_DIR));
        dir_entries.push((parent_ino, b"..".to_vec(), EXT4_FT_DIR));
        let mut subdir_count = 0u32;
        if include_lost_found {
            dir_entries.push((EXT4_LOST_FOUND_INO, b"lost+found".to_vec(), EXT4_FT_DIR));
            subdir_count += 1;
        }

        for child in children {
            match &child.kind {
                SourceNodeKind::Dir {
                    children: sub_children,
                } => {
                    let child_ino = self.alloc_inode(true)?;
                    self.populate_dir(
                        child_ino,
                        dir_ino,
                        child.mode_perm,
                        child.uid,
                        child.gid,
                        child.mtime,
                        sub_children,
                        false,
                        depth + 1,
                    )?;
                    dir_entries.push((child_ino, child.name.clone(), EXT4_FT_DIR));
                    subdir_count = subdir_count.saturating_add(1);
                }
                SourceNodeKind::File {
                    host_path,
                    size,
                    source_id,
                    hardlink_id,
                } => {
                    let child_ino = if let Some(id) = hardlink_id
                        && let Some(&existing_ino) = self.hardlinks.get(id)
                    {
                        self.increment_inode_links(existing_ino)?;
                        existing_ino
                    } else {
                        let ino = self.populate_file(
                            host_path,
                            *size,
                            *source_id,
                            child.mode_perm,
                            child.uid,
                            child.gid,
                            child.mtime,
                        )?;
                        if let Some(id) = hardlink_id {
                            self.hardlinks.insert(*id, ino);
                        }
                        ino
                    };
                    dir_entries.push((child_ino, child.name.clone(), EXT4_FT_REG_FILE));
                }
                SourceNodeKind::Symlink { target } => {
                    let child_ino =
                        self.populate_symlink(target, child.uid, child.gid, child.mtime)?;
                    dir_entries.push((child_ino, child.name.clone(), EXT4_FT_SYMLINK));
                }
            }
        }

        // Pack dir_entries into one or more 4 KiB blocks.
        let mut blocks: Vec<[u8; EXT_BLOCK_SIZE]> = Vec::new();
        let mut cur_block = [0u8; EXT_BLOCK_SIZE];
        let mut off = 0usize;
        let mut last_entry_off: Option<usize> = None;

        for (ino, name, ft) in &dir_entries {
            let need = dir_entry_min_len(name.len());
            if off + need > EXT_BLOCK_SIZE {
                if let Some(prev_off) = last_entry_off {
                    let stretched = (EXT_BLOCK_SIZE - prev_off) as u16;
                    put_u16(&mut cur_block, prev_off + 4, stretched);
                }
                blocks.push(cur_block);
                cur_block = [0u8; EXT_BLOCK_SIZE];
                off = 0;
            }
            write_dir_entry_bytes(&mut cur_block, off, *ino, name, *ft, need as u16);
            last_entry_off = Some(off);
            off += need;
        }
        if let Some(prev_off) = last_entry_off {
            let stretched = (EXT_BLOCK_SIZE - prev_off) as u16;
            put_u16(&mut cur_block, prev_off + 4, stretched);
        }
        blocks.push(cur_block);

        let mut dir_data_blocks = Vec::with_capacity(blocks.len());
        for blk_bytes in &blocks {
            let blk = self.alloc_block()?;
            write_block(&mut self.file, blk, blk_bytes)?;
            dir_data_blocks.push(blk);
        }
        let (i_block, total_blks) = self.write_blocks_for_data(&dir_data_blocks)?;
        let raw_links = 2u32.saturating_add(subdir_count);
        let links = if raw_links > DIR_NLINK_THRESHOLD {
            self.dir_nlink = true;
            1u16
        } else {
            raw_links as u16
        };
        let dir_size = (blocks.len() * EXT_BLOCK_SIZE) as u64;
        let ibuf = self.inode_slice_mut(dir_ino);
        write_inode_common(
            ibuf,
            S_IFDIR | (mode_perm & 0o7777),
            uid,
            gid,
            dir_size,
            links,
            total_blks * (EXT_BLOCK_SIZE as u32 / 512),
            mtime,
            &i_block,
        );
        Ok(())
    }

    fn finish(mut self, size_bytes: u64) -> io::Result<()> {
        // Populate /lost+found (inode 11).
        let lf_blk_idx = self.alloc_block()?;
        let mut lf_blk = [0u8; EXT_BLOCK_SIZE];
        let off = write_dir_entry(&mut lf_blk, 0, EXT4_LOST_FOUND_INO, ".", EXT4_FT_DIR, 12);
        write_dir_entry(
            &mut lf_blk,
            off,
            EXT4_ROOT_INO,
            "..",
            EXT4_FT_DIR,
            (EXT_BLOCK_SIZE - off) as u16,
        );
        write_block(&mut self.file, lf_blk_idx, &lf_blk)?;
        let now = self.now_secs;
        write_dir_inode(
            self.inode_slice_mut(EXT4_LOST_FOUND_INO),
            0o700,
            2,
            lf_blk_idx,
            now,
        );

        let num_groups = self.groups.len() as u32;
        let mut group_descs = vec![0u8; (self.gdt_blocks as usize) * EXT_BLOCK_SIZE];
        for (g_idx, g) in self.groups.iter().enumerate() {
            write_block(&mut self.file, g.bmap_block, &g.bmap)?;
            write_block(&mut self.file, g.imap_block, &g.imap)?;
            self.file.seek(SeekFrom::Start(
                u64::from(g.itable_block) * EXT_BLOCK_SIZE as u64,
            ))?;
            self.file.write_all(&g.itable)?;

            let gd_off = g_idx * 32;
            group_descs[gd_off..gd_off + 4].copy_from_slice(&g.bmap_block.to_le_bytes());
            group_descs[gd_off + 4..gd_off + 8].copy_from_slice(&g.imap_block.to_le_bytes());
            group_descs[gd_off + 8..gd_off + 12].copy_from_slice(&g.itable_block.to_le_bytes());
            group_descs[gd_off + 12..gd_off + 14]
                .copy_from_slice(&(g.free_blocks as u16).to_le_bytes());
            group_descs[gd_off + 14..gd_off + 16]
                .copy_from_slice(&(g.free_inodes as u16).to_le_bytes());
            group_descs[gd_off + 16..gd_off + 18].copy_from_slice(&g.dir_count.to_le_bytes());
        }

        let uuid = random_uuid()?;
        write_superblocks_and_gdt(
            &mut self.file,
            num_groups,
            self.blocks_per_group,
            self.total_inodes,
            self.total_blocks,
            self.total_free_blocks,
            self.total_free_inodes,
            self.inodes_per_group,
            self.now_secs,
            uuid,
            self.dir_nlink,
            &group_descs,
        )?;

        self.file.set_len(size_bytes)?;
        self.file.sync_all()?;
        Ok(())
    }
}

/// Formats a sparse `ext4` image at `dest_path` and populates it directly from host directory
/// `src_dir` (regular files, directories, symlinks, and Unix permission bits) in pure Rust.
///
/// When `size_bytes` is `None`, automatically sizes the image with generous free space headroom.
/// Returns the final logical image size in bytes.
pub fn create_ext4_from_dir(
    dest_path: &Path,
    src_dir: &Path,
    size_bytes: Option<u64>,
) -> io::Result<u64> {
    let src_meta = fs::metadata(src_dir)?;
    if !src_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", src_dir.display()),
        ));
    }
    let mut stats = TreeStats::default();
    let mut seen_hardlinks = HashSet::new();
    let root_children = scan_source_dir(src_dir, true, 0, &mut stats, &mut seen_hardlinks)?;

    let final_size = match size_bytes {
        Some(req) => {
            validate_disk_size(req)?;
            req
        }
        None => {
            // Ensure enough block groups for ceil(needed_inodes / BLOCKS_PER_GROUP_CAP)
            // as well as data blocks + inode tables + 50% headroom + 16 MiB floor.
            let needed_inodes = stats
                .inodes
                .saturating_add(u64::from(EXT4_FIRST_INO))
                .saturating_add(64);
            let min_inode_groups = needed_inodes
                .div_ceil(u64::from(BLOCKS_PER_GROUP_CAP))
                .max(1);
            let group_bytes = u64::from(BLOCKS_PER_GROUP_CAP) * EXT_BLOCK_SIZE as u64;
            let min_bytes_for_inodes = (min_inode_groups - 1)
                .saturating_mul(group_bytes)
                .saturating_add(16 * 1024 * 1024);
            let max_itable_blocks_per_group = (u64::from(BLOCKS_PER_GROUP_CAP)
                * u64::from(EXT4_INODE_SIZE))
                / EXT_BLOCK_SIZE as u64;
            let group_overhead_bytes = min_inode_groups
                .saturating_mul(max_itable_blocks_per_group + 64)
                .saturating_mul(EXT_BLOCK_SIZE as u64);
            let data_bytes = stats
                .blocks
                .saturating_add(64)
                .saturating_mul(EXT_BLOCK_SIZE as u64);
            let needed = data_bytes.saturating_add(group_overhead_bytes);
            let with_headroom = needed
                .saturating_add(needed / 2)
                .saturating_add(16 * 1024 * 1024)
                .max(min_bytes_for_inodes)
                .max(16 * 1024 * 1024);
            let mb = with_headroom.div_ceil(1024 * 1024);
            let rounded = mb.saturating_mul(1024 * 1024);
            if rounded > MAX_DISK_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "source tree requires ~{mb} MiB ext4 image, exceeding MAX_DISK_BYTES ({} GiB)",
                        MAX_DISK_BYTES / (1024 * 1024 * 1024)
                    ),
                ));
            }
            rounded
        }
    };

    let mut builder = Ext4Builder::new(dest_path, final_size, stats.inodes)?;
    let root_perm = (src_meta.mode() as u16) & 0o7777;
    builder.populate_dir(
        EXT4_ROOT_INO,
        EXT4_ROOT_INO,
        if root_perm == 0 { 0o755 } else { root_perm },
        src_meta.uid(),
        src_meta.gid(),
        src_meta.mtime(),
        &root_children,
        true,
        0,
    )?;
    builder.finish(final_size)?;
    Ok(final_size)
}

#[allow(clippy::too_many_arguments)]
fn write_superblocks_and_gdt(
    file: &mut File,
    num_groups: u32,
    blocks_per_group: u32,
    total_inodes: u32,
    total_blocks: u32,
    total_free_blocks: u32,
    total_free_inodes: u32,
    inodes_per_group: u32,
    now_secs: i64,
    uuid: [u8; 16],
    dir_nlink: bool,
    group_descs: &[u8],
) -> io::Result<()> {
    for g in 0..num_groups {
        if !is_sparse_super_group(g) {
            continue;
        }
        let sb_block = g * blocks_per_group;
        let sb = build_superblock(
            total_inodes,
            total_blocks,
            total_free_blocks,
            total_free_inodes,
            blocks_per_group,
            inodes_per_group,
            g as u16,
            now_secs as u32,
            uuid,
            dir_nlink,
        );
        let sb_offset = u64::from(sb_block) * EXT_BLOCK_SIZE as u64
            + if g == 0 { EXT4_SUPER_OFFSET } else { 0 };
        file.seek(SeekFrom::Start(sb_offset))?;
        file.write_all(&sb)?;

        file.seek(SeekFrom::Start(
            u64::from(sb_block + 1) * EXT_BLOCK_SIZE as u64,
        ))?;
        file.write_all(group_descs)?;
    }
    Ok(())
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn random_uuid() -> io::Result<[u8; 16]> {
    let mut uuid = [0u8; 16];
    let rc = unsafe { libc::getentropy(uuid.as_mut_ptr().cast(), uuid.len()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    Ok(uuid)
}

#[allow(clippy::too_many_arguments)]
fn build_superblock(
    total_inodes: u32,
    total_blocks: u32,
    free_blocks: u32,
    free_inodes: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    group_nr: u16,
    now_secs: u32,
    uuid: [u8; 16],
    dir_nlink: bool,
) -> [u8; 1024] {
    let mut sb = [0u8; 1024];
    put_u32(&mut sb, 0x00, total_inodes);
    put_u32(&mut sb, 0x04, total_blocks);
    put_u32(&mut sb, 0x08, 0);
    put_u32(&mut sb, 0x0c, free_blocks);
    put_u32(&mut sb, 0x10, free_inodes);
    put_u32(&mut sb, 0x14, 0); // first data block = 0 for 4 KiB blocks
    put_u32(&mut sb, 0x18, 2); // 1024 << 2 = 4096
    put_u32(&mut sb, 0x1c, 2);
    put_u32(&mut sb, 0x20, blocks_per_group);
    put_u32(&mut sb, 0x24, blocks_per_group);
    put_u32(&mut sb, 0x28, inodes_per_group);
    put_u32(&mut sb, 0x30, now_secs);
    put_u16(&mut sb, 0x34, 0);
    put_u16(&mut sb, 0x36, u16::MAX);
    put_u16(&mut sb, 0x38, EXT4_SUPER_MAGIC);
    put_u16(&mut sb, 0x3a, EXT4_VALID_FS);
    put_u16(&mut sb, 0x3c, EXT4_ERRORS_CONTINUE);
    put_u32(&mut sb, 0x40, now_secs);
    put_u32(&mut sb, 0x48, 0);
    put_u32(&mut sb, 0x4c, EXT4_DYNAMIC_REV);
    put_u32(&mut sb, 0x54, EXT4_FIRST_INO);
    put_u16(&mut sb, 0x58, EXT4_INODE_SIZE);
    put_u16(&mut sb, 0x5a, group_nr);
    put_u32(&mut sb, 0x5c, 0);
    put_u32(&mut sb, 0x60, EXT4_FEATURE_INCOMPAT_FILETYPE);
    let mut ro_compat = EXT4_FEATURE_RO_COMPAT_SPARSE_SUPER | EXT4_FEATURE_RO_COMPAT_LARGE_FILE;
    if dir_nlink {
        ro_compat |= EXT4_FEATURE_RO_COMPAT_DIR_NLINK;
    }
    put_u32(&mut sb, 0x64, ro_compat);
    sb[0x68..0x78].copy_from_slice(&uuid);
    sb[0x78..0x82].copy_from_slice(b"cowsh-disk");
    // s_desc_size lives at 0xfe; leave s_journal_inum (0xe0..0xe4) zero.
    put_u16(&mut sb, 0xfe, 32);
    sb
}

fn encode_ext4_time(ts: i64) -> (u32, u32) {
    let clamped = ts.clamp(MIN_EXT4_EPOCH_SECS, MAX_EXT4_EPOCH_SECS);
    let lo = clamped as i32;
    let extra = (((clamped.wrapping_sub(i64::from(lo))) >> 32) & 0x3) as u32;
    (lo as u32, extra)
}

#[allow(clippy::too_many_arguments)]
fn write_inode_common(
    buf: &mut [u8],
    mode: u16,
    uid: u32,
    gid: u32,
    size: u64,
    links: u16,
    sectors_512: u32,
    ts: i64,
    i_block: &[u32; 15],
) {
    let (ts_lo, ts_extra) = encode_ext4_time(ts);
    put_u16(buf, 0x00, mode);
    put_u16(buf, 0x02, uid as u16);
    put_u32(buf, 0x04, size as u32);
    put_u32(buf, 0x08, ts_lo);
    put_u32(buf, 0x0c, ts_lo);
    put_u32(buf, 0x10, ts_lo);
    put_u16(buf, 0x18, gid as u16);
    put_u16(buf, 0x1a, links);
    put_u32(buf, 0x1c, sectors_512);
    for (idx, &blk) in i_block.iter().enumerate() {
        put_u32(buf, 0x28 + idx * 4, blk);
    }
    if (mode & 0xf000) == S_IFREG {
        put_u32(buf, 0x6c, (size >> 32) as u32);
    }
    put_u16(buf, 0x78, (uid >> 16) as u16);
    put_u16(buf, 0x7a, (gid >> 16) as u16);
    put_u16(buf, 0x80, 32);
    put_u32(buf, 0x84, ts_extra); // i_ctime_extra
    put_u32(buf, 0x88, ts_extra); // i_mtime_extra
    put_u32(buf, 0x8c, ts_extra); // i_atime_extra
    put_u32(buf, 0x90, ts_lo); // i_crtime
    put_u32(buf, 0x94, ts_extra); // i_crtime_extra
}

fn write_dir_inode(buf: &mut [u8], mode_perm: u16, links: u16, blk0: u32, now_secs: i64) {
    let mut i_block = [0u32; 15];
    i_block[0] = blk0;
    write_inode_common(
        buf,
        S_IFDIR | mode_perm,
        0,
        0,
        EXT_BLOCK_SIZE as u64,
        links,
        (EXT_BLOCK_SIZE / 512) as u32,
        now_secs,
        &i_block,
    );
}

fn write_dir_entry(
    blk: &mut [u8],
    offset: usize,
    inode: u32,
    name: &str,
    file_type: u8,
    rec_len: u16,
) -> usize {
    write_dir_entry_bytes(blk, offset, inode, name.as_bytes(), file_type, rec_len)
}

fn write_dir_entry_bytes(
    blk: &mut [u8],
    offset: usize,
    inode: u32,
    nb: &[u8],
    file_type: u8,
    rec_len: u16,
) -> usize {
    put_u32(blk, offset, inode);
    put_u16(blk, offset + 4, rec_len);
    blk[offset + 6] = nb.len() as u8;
    blk[offset + 7] = file_type;
    blk[offset + 8..offset + 8 + nb.len()].copy_from_slice(nb);
    offset + usize::from(rec_len)
}

fn write_block(
    file: &mut std::fs::File,
    block_idx: u32,
    data: &[u8; EXT_BLOCK_SIZE],
) -> io::Result<()> {
    file.seek(SeekFrom::Start(
        u64::from(block_idx) * EXT_BLOCK_SIZE as u64,
    ))?;
    file.write_all(data)
}

fn mark_bits(bitmap: &mut [u8], range: std::ops::Range<u32>) {
    for idx in range {
        let byte = (idx / 8) as usize;
        if let Some(slot) = bitmap.get_mut(byte) {
            *slot |= 1 << (idx % 8);
        }
    }
}

fn is_sparse_super_group(g: u32) -> bool {
    g <= 1 || is_power_of(g, 3) || is_power_of(g, 5) || is_power_of(g, 7)
}

fn is_power_of(mut n: u32, base: u32) -> bool {
    if n < base {
        return false;
    }
    while n.is_multiple_of(base) {
        n /= base;
    }
    n == 1
}

fn put_u16(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext4_diff::{Ext4DiffChange, Ext4EntryKind, diff_ext4, validate_ext4_image};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn creates_valid_sparse_single_and_multi_group_ext4_images() {
        for mb in [2u64, 200u64] {
            let path =
                std::env::temp_dir().join(format!("cowsh-ext4-{mb}mb-{}.img", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let bytes = mb * 1024 * 1024;
            create_ext4_image(&path, bytes).unwrap();

            let meta = std::fs::metadata(&path).unwrap();
            assert_eq!(meta.len(), bytes);

            let mut f = std::fs::File::open(&path).unwrap();
            let mut sb = [0u8; 1024];
            f.seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
            f.read_exact(&mut sb).unwrap();
            assert_eq!(u16::from_le_bytes([sb[0x38], sb[0x39]]), EXT4_SUPER_MAGIC);
            assert_eq!(u32::from_le_bytes(sb[0x18..0x1c].try_into().unwrap()), 2);
            assert_eq!(u16::from_le_bytes([sb[0x58], sb[0x59]]), EXT4_INODE_SIZE);
            assert_eq!(u32::from_le_bytes(sb[0xe0..0xe4].try_into().unwrap()), 0);
            assert_eq!(u16::from_le_bytes([sb[0xfe], sb[0xff]]), 32);
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn encodes_ext4_extra_timestamps_and_preserves_epoch_zero_and_uid_gid() {
        let mut buf = [0u8; EXT4_INODE_SIZE as usize];
        write_inode_common(
            &mut buf,
            S_IFREG | 0o644,
            0x0001_0042,
            0x0002_0077,
            12,
            1,
            8,
            0,
            &[0; 15],
        );
        assert_eq!(u16::from_le_bytes([buf[0x02], buf[0x03]]), 0x0042);
        assert_eq!(u16::from_le_bytes([buf[0x78], buf[0x79]]), 0x0001);
        assert_eq!(u16::from_le_bytes([buf[0x18], buf[0x19]]), 0x0077);
        assert_eq!(u16::from_le_bytes([buf[0x7a], buf[0x7b]]), 0x0002);
        assert_eq!(u32::from_le_bytes(buf[0x10..0x14].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(buf[0x88..0x8c].try_into().unwrap()), 0);

        let y2040 = 2_208_988_800i64;
        let (lo, extra) = encode_ext4_time(y2040);
        assert_eq!(extra, 1);
        let decoded = i64::from(lo as i32) + (i64::from(extra & 3) << 32);
        assert_eq!(decoded, y2040);
    }

    #[test]
    fn populates_ext4_from_directory_with_nested_indirect_files_and_symlinks() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-pop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::create_dir_all(src.join("nested/deep")).unwrap();

        // Small executable script
        let script = src.join("bin/hello.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        // Large non-block-aligned file (> 256 KiB) to exercise multi-chunk contiguous writes
        // and single-indirect blocks, plus a 0-byte file to verify the empty-file fast path.
        let big = src.join("nested/deep/big.bin");
        let big_data: Vec<u8> = (0..(300 * 1024 + 123)).map(|i| (i % 251) as u8).collect();
        fs::write(&big, &big_data).unwrap();
        fs::write(src.join("nested/deep/empty.txt"), b"").unwrap();

        // Short inline symlink + long (>60B) block-backed symlink
        std::os::unix::fs::symlink("bin/hello.sh", src.join("short_link")).unwrap();
        let long_target = format!("nested/deep/{}", "a".repeat(70));
        std::os::unix::fs::symlink(&long_target, src.join("long_link")).unwrap();

        let empty_img = root.join("empty.ext4");
        create_ext4_image(&empty_img, 16 * 1024 * 1024).unwrap();

        let pop_img = root.join("populated.ext4");
        let final_size = create_ext4_from_dir(&pop_img, &src, None).unwrap();
        assert!(final_size >= 16 * 1024 * 1024);
        validate_ext4_image(&pop_img).unwrap();

        let report = diff_ext4(&empty_img, &pop_img, false).unwrap();
        assert!(report.added >= 7, "unexpected report: {report:?}");
        assert_eq!(report.deleted, 0);

        let script_entry = report
            .entries
            .iter()
            .find(|e| e.path == "/bin/hello.sh")
            .expect("missing /bin/hello.sh");
        assert_eq!(script_entry.change, Ext4DiffChange::Added);
        assert_eq!(script_entry.kind, Ext4EntryKind::File);
        assert_eq!(script_entry.new_mode, Some(0o755));

        let big_entry = report
            .entries
            .iter()
            .find(|e| e.path == "/nested/deep/big.bin")
            .expect("missing /nested/deep/big.bin");
        assert_eq!(big_entry.new_size, Some(big_data.len() as u64));

        let short_link = report
            .entries
            .iter()
            .find(|e| e.path == "/short_link")
            .expect("missing /short_link");
        assert_eq!(short_link.new_target.as_deref(), Some("bin/hello.sh"));

        let long_link = report
            .entries
            .iter()
            .find(|e| e.path == "/long_link")
            .expect("missing /long_link");
        assert_eq!(long_link.new_target.as_deref(), Some(long_target.as_str()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deduplicates_hardlinked_files_into_shared_inode() {
        let root = std::env::temp_dir().join(format!("cowsh-ext4-hl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let single_src = root.join("single");
        let linked_src = root.join("linked");
        fs::create_dir_all(&single_src).unwrap();
        fs::create_dir_all(&linked_src).unwrap();

        // 64 KiB payload (16 data blocks + 1 indirect block = 17 blocks).
        let payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i % 251) as u8).collect();
        fs::write(single_src.join("busybox"), &payload).unwrap();
        fs::write(linked_src.join("busybox"), &payload).unwrap();
        fs::hard_link(linked_src.join("busybox"), linked_src.join("sh")).unwrap();
        fs::hard_link(linked_src.join("busybox"), linked_src.join("ls")).unwrap();

        let img_size = 16 * 1024 * 1024;
        let single_img = root.join("single.ext4");
        let linked_img = root.join("linked.ext4");
        create_ext4_from_dir(&single_img, &single_src, Some(img_size)).unwrap();
        create_ext4_from_dir(&linked_img, &linked_src, Some(img_size)).unwrap();
        validate_ext4_image(&linked_img).unwrap();

        let read_sb_free = |p: &Path| -> (u32, u32) {
            let mut f = File::open(p).unwrap();
            let mut sb = [0u8; 1024];
            f.seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
            f.read_exact(&mut sb).unwrap();
            (
                u32::from_le_bytes(sb[0x0c..0x10].try_into().unwrap()),
                u32::from_le_bytes(sb[0x10..0x14].try_into().unwrap()),
            )
        };
        let (single_free_blks, single_free_inos) = read_sb_free(&single_img);
        let (linked_free_blks, linked_free_inos) = read_sb_free(&linked_img);

        // All 3 hardlinked entries share 1 inode and 17 blocks instead of 3 inodes and 51 blocks.
        assert_eq!(linked_free_inos, single_free_inos);
        assert_eq!(linked_free_blks, single_free_blks);

        // Verify all 3 paths are visible with identical size.
        let empty_img = root.join("empty.ext4");
        create_ext4_image(&empty_img, img_size).unwrap();
        let report = diff_ext4(&empty_img, &linked_img, false).unwrap();
        for name in ["/busybox", "/sh", "/ls"] {
            let entry = report
                .entries
                .iter()
                .find(|e| e.path == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(entry.new_size, Some(payload.len() as u64));
        }

        let _ = fs::remove_dir_all(&root);
    }
}
