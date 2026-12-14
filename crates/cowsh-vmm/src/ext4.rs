use std::fs::OpenOptions;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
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

const EXT4_FT_DIR: u8 = 2;
const BLOCKS_PER_GROUP_CAP: u32 = 32768; // 8 * 4096 bitmap bits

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

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let mut uuid = [0u8; 16];
    let _ = unsafe { libc::getentropy(uuid.as_mut_ptr().cast(), uuid.len()) };
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;

    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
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

    // Write primary and sparse backup superblocks + group descriptor tables.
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
            now_secs,
            uuid,
        );
        let sb_offset = u64::from(sb_block) * EXT_BLOCK_SIZE as u64
            + if g == 0 { EXT4_SUPER_OFFSET } else { 0 };
        file.seek(SeekFrom::Start(sb_offset))?;
        file.write_all(&sb)?;

        file.seek(SeekFrom::Start(
            u64::from(sb_block + 1) * EXT_BLOCK_SIZE as u64,
        ))?;
        file.write_all(&group_descs)?;
    }

    file.set_len(size_bytes)?;
    file.sync_all()?;
    Ok(())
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
    put_u32(
        &mut sb,
        0x64,
        EXT4_FEATURE_RO_COMPAT_SPARSE_SUPER | EXT4_FEATURE_RO_COMPAT_LARGE_FILE,
    );
    sb[0x68..0x78].copy_from_slice(&uuid);
    sb[0x78..0x82].copy_from_slice(b"cowsh-disk");
    put_u16(&mut sb, 0xe0, 32);
    sb
}

fn write_dir_inode(buf: &mut [u8], mode_perm: u16, links: u16, blk0: u32, now_secs: u32) {
    put_u16(buf, 0x00, 0x4000 | mode_perm);
    put_u32(buf, 0x04, EXT_BLOCK_SIZE as u32);
    put_u32(buf, 0x08, now_secs);
    put_u32(buf, 0x0c, now_secs);
    put_u32(buf, 0x10, now_secs);
    put_u16(buf, 0x1a, links);
    put_u32(buf, 0x1c, (EXT_BLOCK_SIZE / 512) as u32);
    put_u32(buf, 0x28, blk0);
    put_u16(buf, 0x80, 32);
}

fn write_dir_entry(
    blk: &mut [u8],
    offset: usize,
    inode: u32,
    name: &str,
    file_type: u8,
    rec_len: u16,
) -> usize {
    let nb = name.as_bytes();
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
    use std::io::Read;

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
            let _ = std::fs::remove_file(&path);
        }
    }
}
