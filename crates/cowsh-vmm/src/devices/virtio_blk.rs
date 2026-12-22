use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

use crate::devices::MmioDevice;
use crate::devices::virtio_queue::{Virtqueue, VirtqueueState};
use crate::memory::GuestMemory;

const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_MMIO_VERSION: u32 = 2;
const VIRTIO_ID_BLK: u32 = 2;
const COWSH_VENDOR_ID: u32 = 0x4357_5348; // "CWSH"

const VIRTIO_F_VERSION_1: u64 = 1u64 << 32;
const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_F_DISCARD: u64 = 1 << 13;
const VIRTIO_BLK_F_WRITE_ZEROES: u64 = 1 << 14;

const VIRTIO_MMIO_INT_VRING: u32 = 1;

const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_GET_ID: u32 = 8;
const VIRTIO_BLK_T_DISCARD: u32 = 11;
const VIRTIO_BLK_T_WRITE_ZEROES: u32 = 13;

const VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP: u32 = 1;
const DISCARD_WRITE_ZEROES_SEG_LEN: usize = 16;
const MAX_DISCARD_SECTORS: u32 = 2_097_152; // 1 GiB per segment
const MAX_DISCARD_TOTAL_SECTORS: u64 = MAX_DISCARD_SECTORS as u64; // 1 GiB total per request
const MAX_WRITE_ZEROES_ZEROFILL_BYTES: usize = 64 * 1024 * 1024; // 64 MiB cap per request
const MAX_PREADV_IOVS: usize = 1024;
const MAX_DISCARD_SEG: u32 = 16;
const DISCARD_SECTOR_ALIGNMENT: u32 = 8; // 4096-byte ext4 / APFS block

const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

const SECTOR_SIZE: u64 = 512;
const DEFAULT_BLK_SIZE: u32 = 4096;
const DEFAULT_SEG_MAX: u32 = 126;
const MAX_BLK_IO_BYTES: usize = 8 * 1024 * 1024;
const BLK_REQ_HDR_LEN: usize = 16;
const BLK_CONFIG_LEN: usize = 60;
const BLK_DEVICE_ID: &[u8; 20] = b"cowsh-virtio-blk\0\0\0\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioBlkSnapshot {
    pub device_features_sel: u32,
    pub driver_features: u64,
    pub driver_features_sel: u32,
    pub queue_sel: u32,
    pub interrupt_status: u32,
    pub status: u32,
    pub queue: VirtqueueState,
}

pub struct VirtioBlk {
    backing: Option<File>,
    disk_len: u64,
    capacity_sectors: u64,
    read_only: bool,
    ephemeral: bool,
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    interrupt_status: u32,
    status: u32,
    queue: Virtqueue,
    work_pending: bool,
}

impl Default for VirtioBlk {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioBlk {
    pub fn new() -> Self {
        Self {
            backing: None,
            disk_len: 0,
            capacity_sectors: 0,
            read_only: false,
            ephemeral: false,
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            interrupt_status: 0,
            status: 0,
            queue: Virtqueue::new(128),
            work_pending: false,
        }
    }

    pub fn attach_disk(&mut self, file: File, disk_len: u64, read_only: bool) {
        let effective_len = match file.metadata() {
            Ok(meta) if meta.file_type().is_file() => disk_len.min(meta.len()),
            _ => 0,
        };
        self.backing = Some(file);
        self.disk_len = effective_len;
        self.capacity_sectors = effective_len / SECTOR_SIZE;
        self.read_only = read_only;
    }

    pub fn set_ephemeral(&mut self, ephemeral: bool) {
        self.ephemeral = ephemeral;
    }

    pub fn is_attached(&self) -> bool {
        self.backing.is_some()
    }

    pub fn flush_backing(&mut self) -> io::Result<()> {
        if self.ephemeral || self.read_only {
            return Ok(());
        }
        if let Some(ref file) = self.backing {
            file.sync_data()?;
        }
        Ok(())
    }

    pub fn detach_and_flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.backing.take()
            && !self.ephemeral
            && !self.read_only
        {
            file.sync_all()?;
        }
        Ok(())
    }

    pub fn irq_pending(&self) -> bool {
        self.backing.is_some() && self.interrupt_status != 0
    }

    pub fn has_pending_work(&self) -> bool {
        self.backing.is_some() && self.work_pending
    }

    pub fn reset_device(&mut self) {
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.interrupt_status = 0;
        self.status = 0;
        self.queue.reset();
        self.work_pending = false;
    }

    pub fn snapshot(&self) -> VirtioBlkSnapshot {
        VirtioBlkSnapshot {
            device_features_sel: self.device_features_sel,
            driver_features: self.driver_features,
            driver_features_sel: self.driver_features_sel,
            queue_sel: self.queue_sel,
            interrupt_status: self.interrupt_status,
            status: self.status,
            queue: self.queue.snapshot(),
        }
    }

    pub fn restore(&mut self, snap: &VirtioBlkSnapshot) {
        self.device_features_sel = snap.device_features_sel;
        self.driver_features = snap.driver_features;
        self.driver_features_sel = snap.driver_features_sel;
        self.queue_sel = snap.queue_sel;
        self.interrupt_status = snap.interrupt_status;
        self.status = snap.status;
        self.queue.restore(snap.queue);
        self.work_pending = false;
    }

    fn device_features(&self) -> u64 {
        let mut features =
            VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH;
        if self.read_only {
            features |= VIRTIO_BLK_F_RO;
        } else {
            features |= VIRTIO_BLK_F_DISCARD | VIRTIO_BLK_F_WRITE_ZEROES;
        }
        features
    }

    pub fn process(&mut self, mem: &GuestMemory) -> io::Result<()> {
        self.work_pending = false;
        if self.backing.is_none() || !self.queue.ready {
            return Ok(());
        }
        let budget = usize::from(self.queue.num.max(1));
        let mut processed = 0usize;
        let mut need_irq = false;
        while processed < budget
            && let Some(chain) = self.queue.pop_avail(mem)?
        {
            let used_len = self.handle_chain(mem, &chain)?;
            if self.queue.push_used(mem, chain.head_index, used_len)? {
                need_irq = true;
            }
            processed += 1;
        }
        if processed == budget {
            self.work_pending = true;
        }
        if need_irq {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }

    fn handle_chain(
        &mut self,
        mem: &GuestMemory,
        chain: &crate::devices::virtio_queue::VirtqChain,
    ) -> io::Result<u32> {
        let total_w = chain.checked_total_writable()?;
        if total_w == 0 {
            return Ok(0);
        }
        let total_r = chain.checked_total_readable()?;
        if !(BLK_REQ_HDR_LEN..=BLK_REQ_HDR_LEN + MAX_BLK_IO_BYTES).contains(&total_r) {
            chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
            return Ok(1);
        }
        let Some(hdr) = read_blk_header(mem, &chain.readable)? else {
            chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
            return Ok(1);
        };
        let req_type = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());

        match req_type {
            VIRTIO_BLK_T_IN => {
                let data_len = total_w - 1;
                if total_r != BLK_REQ_HDR_LEN
                    || data_len > MAX_BLK_IO_BYTES
                    || !data_len.is_multiple_of(SECTOR_SIZE as usize)
                {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    Ok(1)
                } else if let Some(byte_off) = checked_disk_range(sector, data_len, self.disk_len) {
                    let fd = self.backing.as_ref().unwrap().as_raw_fd();
                    if preadv_into_guest(fd, mem, &chain.writable, data_len, byte_off).is_ok() {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_OK)?;
                        Ok((data_len + 1) as u32)
                    } else {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        Ok(1)
                    }
                } else {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    Ok(1)
                }
            }
            VIRTIO_BLK_T_OUT => {
                let data_len = total_r - BLK_REQ_HDR_LEN;
                if self.read_only
                    || total_w != 1
                    || data_len > MAX_BLK_IO_BYTES
                    || !data_len.is_multiple_of(SECTOR_SIZE as usize)
                {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    Ok(1)
                } else if let Some(byte_off) = checked_disk_range(sector, data_len, self.disk_len) {
                    let fd = self.backing.as_ref().unwrap().as_raw_fd();
                    let write_res = pwritev_from_guest(
                        fd,
                        mem,
                        &chain.readable,
                        BLK_REQ_HDR_LEN,
                        data_len,
                        byte_off,
                    );
                    let status = match write_res {
                        Ok(()) => VIRTIO_BLK_S_OK,
                        Err(_) => VIRTIO_BLK_S_IOERR,
                    };
                    chain.write_last_byte(mem, status)?;
                    Ok(1)
                } else {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    Ok(1)
                }
            }
            VIRTIO_BLK_T_FLUSH => {
                let status = if total_w != 1 {
                    VIRTIO_BLK_S_IOERR
                } else if self.ephemeral || self.read_only {
                    VIRTIO_BLK_S_OK
                } else {
                    match self.backing.as_ref().unwrap().sync_data() {
                        Ok(()) => VIRTIO_BLK_S_OK,
                        Err(_) => VIRTIO_BLK_S_IOERR,
                    }
                };
                chain.write_last_byte(mem, status)?;
                Ok(1)
            }
            VIRTIO_BLK_T_GET_ID => {
                let data_len = total_w - 1;
                let id_len = data_len.min(BLK_DEVICE_ID.len());
                let written =
                    chain.write_slices(mem, &[&BLK_DEVICE_ID[..id_len], &[VIRTIO_BLK_S_OK]])?;
                Ok(written as u32)
            }
            VIRTIO_BLK_T_DISCARD | VIRTIO_BLK_T_WRITE_ZEROES => {
                let is_write_zeroes = req_type == VIRTIO_BLK_T_WRITE_ZEROES;
                let data_len = total_r - BLK_REQ_HDR_LEN;
                if self.read_only
                    || total_w != 1
                    || data_len == 0
                    || !data_len.is_multiple_of(DISCARD_WRITE_ZEROES_SEG_LEN)
                    || data_len > (MAX_DISCARD_SEG as usize) * DISCARD_WRITE_ZEROES_SEG_LEN
                {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    return Ok(1);
                }
                let mut seg_bytes =
                    [0u8; (MAX_DISCARD_SEG as usize) * DISCARD_WRITE_ZEROES_SEG_LEN];
                if read_blk_payload(
                    mem,
                    &chain.readable,
                    BLK_REQ_HDR_LEN,
                    &mut seg_bytes[..data_len],
                )
                .is_err()
                {
                    chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                    return Ok(1);
                }
                let mut parsed: Vec<(u64, usize, u32)> = Vec::new();
                let mut total_sectors = 0u64;
                let mut required_zerofill = 0usize;
                for seg in seg_bytes[..data_len]
                    .as_chunks::<DISCARD_WRITE_ZEROES_SEG_LEN>()
                    .0
                {
                    let seg_sector = u64::from_le_bytes(seg[0..8].try_into().unwrap());
                    let num_sectors = u32::from_le_bytes(seg[8..12].try_into().unwrap());
                    let flags = u32::from_le_bytes(seg[12..16].try_into().unwrap());
                    let valid_flags = if is_write_zeroes {
                        (flags & !VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP) == 0
                    } else {
                        flags == 0
                    };
                    if !valid_flags || num_sectors > MAX_DISCARD_SECTORS {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        return Ok(1);
                    }
                    if num_sectors == 0 {
                        continue;
                    }
                    let Some(next_total) = total_sectors.checked_add(u64::from(num_sectors)) else {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        return Ok(1);
                    };
                    if next_total > MAX_DISCARD_TOTAL_SECTORS {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        return Ok(1);
                    }
                    total_sectors = next_total;
                    let Some(byte_len) = (num_sectors as usize).checked_mul(SECTOR_SIZE as usize)
                    else {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        return Ok(1);
                    };
                    let Some(byte_off) = checked_disk_range(seg_sector, byte_len, self.disk_len)
                    else {
                        chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                        return Ok(1);
                    };
                    if is_write_zeroes && (flags & VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP) == 0 {
                        let Some(next_z) = required_zerofill.checked_add(byte_len) else {
                            chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                            return Ok(1);
                        };
                        if next_z > MAX_WRITE_ZEROES_ZEROFILL_BYTES {
                            chain.write_last_byte(mem, VIRTIO_BLK_S_IOERR)?;
                            return Ok(1);
                        }
                        required_zerofill = next_z;
                    }
                    parsed.push((byte_off, byte_len, flags));
                }

                let fd = self.backing.as_ref().unwrap().as_raw_fd();
                let mut zero_budget = MAX_WRITE_ZEROES_ZEROFILL_BYTES;
                let mut status = VIRTIO_BLK_S_OK;
                for (byte_off, byte_len, flags) in parsed {
                    if is_write_zeroes {
                        let (head, mid, tail) = split_4k_aligned(byte_off, byte_len as u64);
                        let mid_punched = if (flags & VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP) != 0 {
                            mid.is_some_and(|(moff, mlen)| punch_hole_apfs(fd, moff, mlen))
                        } else {
                            false
                        };
                        let mut ranges = [(0u64, 0u64); 3];
                        let mut rc = 0usize;
                        if let Some(r) = head {
                            ranges[rc] = r;
                            rc += 1;
                        }
                        if let Some(r) = mid
                            && !mid_punched
                        {
                            ranges[rc] = r;
                            rc += 1;
                        }
                        if let Some(r) = tail {
                            ranges[rc] = r;
                            rc += 1;
                        }
                        let mut failed = false;
                        for &(roff, rlen) in &ranges[..rc] {
                            let Ok(rlen_usize) = usize::try_from(rlen) else {
                                failed = true;
                                break;
                            };
                            if rlen_usize > zero_budget {
                                failed = true;
                                break;
                            }
                            zero_budget -= rlen_usize;
                            if pwrite_zeroes(fd, roff, rlen_usize).is_err() {
                                failed = true;
                                break;
                            }
                        }
                        if failed {
                            status = VIRTIO_BLK_S_IOERR;
                            break;
                        }
                    } else {
                        // Advisory discard: punch aligned sparse interior on APFS to reclaim blocks.
                        let (_, mid, _) = split_4k_aligned(byte_off, byte_len as u64);
                        if let Some((moff, mlen)) = mid {
                            let _ = punch_hole_apfs(fd, moff, mlen);
                        }
                    }
                }
                chain.write_last_byte(mem, status)?;
                Ok(1)
            }
            _ => {
                chain.write_last_byte(mem, VIRTIO_BLK_S_UNSUPP)?;
                Ok(1)
            }
        }
    }

    fn read_config(&self, off: u64, size: usize) -> u64 {
        let mut cfg = [0u8; BLK_CONFIG_LEN];
        cfg[0..8].copy_from_slice(&self.capacity_sectors.to_le_bytes());
        cfg[12..16].copy_from_slice(&DEFAULT_SEG_MAX.to_le_bytes());
        cfg[20..24].copy_from_slice(&DEFAULT_BLK_SIZE.to_le_bytes());
        if !self.read_only {
            cfg[36..40].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
            cfg[40..44].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
            cfg[44..48].copy_from_slice(&DISCARD_SECTOR_ALIGNMENT.to_le_bytes());
            cfg[48..52].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
            cfg[52..56].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
            cfg[56] = 1; // write_zeroes_may_unmap
        }

        let Ok(start) = usize::try_from(off) else {
            return 0;
        };
        let mut out = 0u64;
        for i in 0..size.min(8) {
            if let Some(&b) = start.checked_add(i).and_then(|idx| cfg.get(idx)) {
                out |= u64::from(b) << (i * 8);
            }
        }
        out
    }

    fn selected_queue(&self) -> Option<&Virtqueue> {
        (self.queue_sel == 0).then_some(&self.queue)
    }

    fn selected_queue_mut(&mut self) -> Option<&mut Virtqueue> {
        (self.queue_sel == 0).then_some(&mut self.queue)
    }
}

impl MmioDevice for VirtioBlk {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if self.backing.is_none() {
            return if offset == 0x000 {
                u64::from(VIRTIO_MMIO_MAGIC)
            } else {
                0
            };
        }
        if offset >= 0x100 {
            return self.read_config(offset - 0x100, size);
        }
        let val = match offset {
            0x000 => VIRTIO_MMIO_MAGIC,
            0x004 => VIRTIO_MMIO_VERSION,
            0x008 => VIRTIO_ID_BLK,
            0x00c => COWSH_VENDOR_ID,
            0x010 => {
                let f = self.device_features();
                if self.device_features_sel == 0 {
                    f as u32
                } else if self.device_features_sel == 1 {
                    (f >> 32) as u32
                } else {
                    0
                }
            }
            0x034 => self.selected_queue().map_or(0, |q| u32::from(q.num_max)),
            0x044 => self.selected_queue().map_or(0, |q| u32::from(q.ready)),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0fc => 0,
            _ => 0,
        };
        u64::from(val)
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        if self.backing.is_none() {
            return;
        }
        let val = value as u32;
        match offset {
            0x014 => self.device_features_sel = val,
            0x020 => {
                if self.driver_features_sel == 0 {
                    self.driver_features = (self.driver_features & !0xffff_ffff) | u64::from(val);
                } else if self.driver_features_sel == 1 {
                    self.driver_features =
                        (self.driver_features & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x024 => self.driver_features_sel = val,
            0x030 => self.queue_sel = val,
            0x038 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    let v = (val as u16).min(q.num_max);
                    if v > 0 && v.is_power_of_two() {
                        q.num = v;
                    }
                }
            }
            0x044 => {
                if let Some(q) = self.selected_queue_mut() {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                if val == 0 {
                    self.work_pending = true;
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
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.selected_queue_mut()
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

fn checked_disk_range(sector: u64, len: usize, disk_len: u64) -> Option<u64> {
    let off = sector.checked_mul(SECTOR_SIZE)?;
    let end = off.checked_add(len as u64)?;
    (end <= disk_len && end <= i64::MAX as u64).then_some(off)
}

type ByteRange = (u64, u64);

fn split_4k_aligned(
    offset: u64,
    len: u64,
) -> (Option<ByteRange>, Option<ByteRange>, Option<ByteRange>) {
    if len == 0 {
        return (None, None, None);
    }
    let Some(end) = offset.checked_add(len) else {
        return (None, None, None);
    };
    let align = 4096u64;
    let mid_start = (offset.saturating_add(align - 1)) & !(align - 1);
    let mid_end = end & !(align - 1);
    if mid_start >= mid_end {
        return (Some((offset, len)), None, None);
    }
    let head = (offset < mid_start).then_some((offset, mid_start - offset));
    let mid = Some((mid_start, mid_end - mid_start));
    let tail = (mid_end < end).then_some((mid_end, end - mid_end));
    (head, mid, tail)
}

fn read_blk_header(
    mem: &GuestMemory,
    readable: &[(u64, u32)],
) -> io::Result<Option<[u8; BLK_REQ_HDR_LEN]>> {
    let mut hdr = [0u8; BLK_REQ_HDR_LEN];
    let mut copied = 0usize;
    for &(addr, len) in readable {
        let take = (len as usize).min(BLK_REQ_HDR_LEN - copied);
        if take > 0 {
            mem.read_at_ipa(addr, &mut hdr[copied..copied + take])?;
            copied += take;
            if copied == BLK_REQ_HDR_LEN {
                return Ok(Some(hdr));
            }
        }
    }
    Ok(None)
}

fn read_blk_payload(
    mem: &GuestMemory,
    readable: &[(u64, u32)],
    mut skip: usize,
    dst: &mut [u8],
) -> io::Result<()> {
    let mut copied = 0usize;
    for &(addr, len) in readable {
        if copied >= dst.len() {
            break;
        }
        let len = len as usize;
        if skip >= len {
            skip -= len;
            continue;
        }
        let start = skip;
        skip = 0;
        let take = (len - start).min(dst.len() - copied);
        if take > 0 {
            mem.read_at_ipa(addr + start as u64, &mut dst[copied..copied + take])?;
            copied += take;
        }
    }
    if copied < dst.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "virtio-blk payload shorter than expected",
        ));
    }
    Ok(())
}

fn punch_hole_apfs(fd: libc::c_int, offset: u64, len: u64) -> bool {
    #[cfg(target_os = "macos")]
    {
        if len == 0
            || !offset.is_multiple_of(4096)
            || !len.is_multiple_of(4096)
            || offset.checked_add(len).is_none_or(|e| e > i64::MAX as u64)
        {
            return false;
        }
        let mut fp = libc::fpunchhole_t {
            fp_flags: 0,
            reserved: 0,
            fp_offset: offset as libc::off_t,
            fp_length: len as libc::off_t,
        };
        unsafe { libc::fcntl(fd, libc::F_PUNCHHOLE, &mut fp) == 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (fd, offset, len);
        false
    }
}

fn pwrite_zeroes(fd: libc::c_int, mut offset: u64, mut remaining: usize) -> io::Result<()> {
    static ZERO_CHUNK: [u8; 65536] = [0u8; 65536];
    if offset
        .checked_add(remaining as u64)
        .is_none_or(|e| e > i64::MAX as u64)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "virtio-blk write_zeroes offset overflow",
        ));
    }
    while remaining > 0 {
        let take = remaining.min(ZERO_CHUNK.len());
        let rc = unsafe {
            libc::pwrite(
                fd,
                ZERO_CHUNK.as_ptr().cast::<libc::c_void>(),
                take,
                offset as libc::off_t,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "zero-byte write during virtio-blk write_zeroes",
            ));
        }
        let n = rc as usize;
        offset += n as u64;
        remaining -= n;
    }
    Ok(())
}

fn pwritev_from_guest(
    fd: libc::c_int,
    mem: &GuestMemory,
    readable: &[(u64, u32)],
    mut skip: usize,
    mut remaining: usize,
    mut offset: u64,
) -> io::Result<()> {
    if remaining == 0 {
        return Ok(());
    }
    if offset
        .checked_add(remaining as u64)
        .is_none_or(|e| e > i64::MAX as u64)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "virtio-blk write offset overflow",
        ));
    }
    let mut iov_stack = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; 16];
    let mut iov_heap: Vec<libc::iovec> = Vec::new();
    let mut count = 0usize;
    for &(addr, len) in readable {
        if remaining == 0 {
            break;
        }
        let len = len as usize;
        if skip >= len {
            skip -= len;
            continue;
        }
        let start = skip;
        skip = 0;
        let take = (len - start).min(remaining);
        if take == 0 {
            continue;
        }
        let ptr = mem.host_mut_ptr_at_ipa(addr + start as u64, take)?;
        let iov = libc::iovec {
            iov_base: ptr.cast::<libc::c_void>(),
            iov_len: take,
        };
        if iov_heap.is_empty() && count < iov_stack.len() {
            iov_stack[count] = iov;
            count += 1;
        } else {
            if iov_heap.is_empty() {
                iov_heap.reserve(readable.len());
                iov_heap.extend_from_slice(&iov_stack[..count]);
            }
            iov_heap.push(iov);
        }
        remaining -= take;
    }
    if remaining > 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "virtio-blk payload shorter than expected",
        ));
    }
    let iovs: &mut [libc::iovec] = if iov_heap.is_empty() {
        &mut iov_stack[..count]
    } else {
        iov_heap.as_mut_slice()
    };
    let mut idx = 0usize;
    while idx < iovs.len() {
        let iovcnt = (iovs.len() - idx).min(MAX_PREADV_IOVS) as libc::c_int;
        let rc = unsafe { libc::pwritev(fd, iovs[idx..].as_ptr(), iovcnt, offset as libc::off_t) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "zero-byte write during virtio-blk pwritev",
            ));
        }
        let mut n = rc as usize;
        offset += n as u64;
        while n > 0 && idx < iovs.len() {
            if n >= iovs[idx].iov_len {
                n -= iovs[idx].iov_len;
                idx += 1;
            } else {
                iovs[idx].iov_base = unsafe { iovs[idx].iov_base.cast::<u8>().add(n).cast() };
                iovs[idx].iov_len -= n;
                n = 0;
            }
        }
    }
    Ok(())
}

fn preadv_into_guest(
    fd: libc::c_int,
    mem: &GuestMemory,
    writable: &[(u64, u32)],
    mut remaining: usize,
    mut offset: u64,
) -> io::Result<()> {
    if remaining == 0 {
        return Ok(());
    }
    if offset
        .checked_add(remaining as u64)
        .is_none_or(|e| e > i64::MAX as u64)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "virtio-blk read offset overflow",
        ));
    }
    let mut iov_stack = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; 16];
    let mut iov_heap: Vec<libc::iovec> = Vec::new();
    let mut count = 0usize;
    for &(addr, len) in writable {
        if remaining == 0 {
            break;
        }
        let take = (len as usize).min(remaining);
        if take == 0 {
            continue;
        }
        let ptr = mem.host_mut_ptr_at_ipa(addr, take)?;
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
        iov_heap.as_mut_slice()
    };
    let mut idx = 0usize;
    while idx < iovs.len() {
        let iovcnt = (iovs.len() - idx).min(MAX_PREADV_IOVS) as libc::c_int;
        let rc = unsafe { libc::preadv(fd, iovs[idx..].as_ptr(), iovcnt, offset as libc::off_t) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF during virtio-blk preadv",
            ));
        }
        let mut n = rc as usize;
        offset += n as u64;
        while n > 0 && idx < iovs.len() {
            if n >= iovs[idx].iov_len {
                n -= iovs[idx].iov_len;
                idx += 1;
            } else {
                iovs[idx].iov_base = unsafe { iovs[idx].iov_base.cast::<u8>().add(n).cast() };
                iovs[idx].iov_len -= n;
                n = 0;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::virtio_queue::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
    use crate::layout::RAM_BASE;
    use std::fs::OpenOptions;

    fn setup_queue(dev: &mut VirtioBlk, base: u64, num: u16) {
        dev.write(0x030, 4, 0);
        dev.write(0x038, 4, u64::from(num));
        dev.write(0x080, 4, base);
        dev.write(0x084, 4, base >> 32);
        let drv = base + 0x1000;
        let device = base + 0x2000;
        dev.write(0x090, 4, drv);
        dev.write(0x094, 4, drv >> 32);
        dev.write(0x0a0, 4, device);
        dev.write(0x0a4, 4, device >> 32);
        dev.write(0x044, 4, 1);
    }

    fn write_desc(
        mem: &mut GuestMemory,
        base: u64,
        idx: u16,
        addr: u64,
        len: u32,
        flags: u16,
        next: u16,
    ) {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&addr.to_le_bytes());
        raw[8..12].copy_from_slice(&len.to_le_bytes());
        raw[12..14].copy_from_slice(&flags.to_le_bytes());
        raw[14..16].copy_from_slice(&next.to_le_bytes());
        mem.write_at_ipa(base + u64::from(idx) * 16, &raw).unwrap();
    }

    fn post_avail(mem: &mut GuestMemory, base: u64, avail_pos: u16, head: u16) {
        let drv = base + 0x1000;
        mem.write_at_ipa(drv + 4 + u64::from(avail_pos) * 2, &head.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(drv + 2, &(avail_pos + 1).to_le_bytes())
            .unwrap();
    }

    #[test]
    fn virtio_blk_handles_write_flush_read_and_bounds_errors() {
        let path = std::env::temp_dir().join(format!("cowsh-blk-unit-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.set_len(64 * 1024).unwrap();

        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut blk = VirtioBlk::new();
        assert_eq!(blk.read(0x008, 4), 0);

        blk.attach_disk(file, 64 * 1024, false);
        assert_eq!(blk.read(0x000, 4), u64::from(VIRTIO_MMIO_MAGIC));
        assert_eq!(blk.read(0x008, 4), u64::from(VIRTIO_ID_BLK));
        assert_eq!(blk.read(0x100, 8), 128);

        let q_base = RAM_BASE + 0x1_0000;
        setup_queue(&mut blk, q_base, 16);

        // OUT write 512 bytes at sector 3.
        let hdr_ipa = RAM_BASE + 0x2_0000;
        let data_ipa = RAM_BASE + 0x2_1000;
        let status_ipa = RAM_BASE + 0x2_2000;
        let mut out_hdr = [0u8; 16];
        out_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
        out_hdr[8..16].copy_from_slice(&3u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &out_hdr).unwrap();
        let payload = [0x5au8; 512];
        mem.write_at_ipa(data_ipa, &payload).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        write_desc(&mut mem, q_base, 0, hdr_ipa, 16, VRING_DESC_F_NEXT, 1);
        write_desc(&mut mem, q_base, 1, data_ipa, 512, VRING_DESC_F_NEXT, 2);
        write_desc(&mut mem, q_base, 2, status_ipa, 1, VRING_DESC_F_WRITE, 0);
        post_avail(&mut mem, q_base, 0, 0);
        blk.write(0x050, 4, 0);
        blk.process(&mem).unwrap();
        let mut st = [0xffu8; 1];
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);
        assert!(blk.irq_pending());
        blk.write(0x064, 4, 1);
        assert!(!blk.irq_pending());

        // FLUSH.
        let mut flush_hdr = [0u8; 16];
        flush_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_FLUSH.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &flush_hdr).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        write_desc(&mut mem, q_base, 3, hdr_ipa, 16, VRING_DESC_F_NEXT, 4);
        write_desc(&mut mem, q_base, 4, status_ipa, 1, VRING_DESC_F_WRITE, 0);
        post_avail(&mut mem, q_base, 1, 3);
        blk.write(0x050, 4, 0);
        blk.process(&mem).unwrap();
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // IN read back 512 bytes from sector 3.
        let read_ipa = RAM_BASE + 0x2_3000;
        let mut in_hdr = [0u8; 16];
        in_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
        in_hdr[8..16].copy_from_slice(&3u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &in_hdr).unwrap();
        mem.write_at_ipa(read_ipa, &[0u8; 512]).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        write_desc(&mut mem, q_base, 5, hdr_ipa, 16, VRING_DESC_F_NEXT, 6);
        write_desc(
            &mut mem,
            q_base,
            6,
            read_ipa,
            512,
            VRING_DESC_F_WRITE | VRING_DESC_F_NEXT,
            7,
        );
        write_desc(&mut mem, q_base, 7, status_ipa, 1, VRING_DESC_F_WRITE, 0);
        post_avail(&mut mem, q_base, 2, 5);
        blk.write(0x050, 4, 0);
        blk.process(&mem).unwrap();
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);
        let mut read_back = [0u8; 512];
        mem.read_at_ipa(read_ipa, &mut read_back).unwrap();
        assert_eq!(read_back, payload);

        // Out-of-bounds read must set IOERR in final status byte.
        in_hdr[8..16].copy_from_slice(&128u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &in_hdr).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        write_desc(&mut mem, q_base, 8, hdr_ipa, 16, VRING_DESC_F_NEXT, 9);
        write_desc(
            &mut mem,
            q_base,
            9,
            read_ipa,
            512,
            VRING_DESC_F_WRITE | VRING_DESC_F_NEXT,
            10,
        );
        write_desc(&mut mem, q_base, 10, status_ipa, 1, VRING_DESC_F_WRITE, 0);
        post_avail(&mut mem, q_base, 3, 8);
        blk.write(0x050, 4, 0);
        blk.process(&mem).unwrap();
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        // Oversized IN request exceeding MAX_BLK_IO_BYTES returns IOERR without panicking/OOM.
        in_hdr[8..16].copy_from_slice(&0u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &in_hdr).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let big_chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![(hdr_ipa, 16)]),
            writable: crate::devices::virtio_queue::SegList::from(vec![
                (read_ipa, (MAX_BLK_IO_BYTES + 512) as u32),
                (status_ipa, 1),
            ]),
        };
        assert_eq!(blk.handle_chain(&mem, &big_chain).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        drop(blk);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn virtio_blk_handles_discard_and_write_zeroes() {
        let path =
            std::env::temp_dir().join(format!("cowsh-blk-discard-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.set_len(64 * 1024).unwrap();

        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut blk = VirtioBlk::new();
        blk.attach_disk(file, 64 * 1024, false);

        // Verify feature bits and config space expose DISCARD + WRITE_ZEROES.
        blk.write(0x014, 4, 0);
        let low_features = blk.read(0x010, 4);
        assert_ne!(low_features & (VIRTIO_BLK_F_DISCARD as u32) as u64, 0);
        assert_ne!(low_features & (VIRTIO_BLK_F_WRITE_ZEROES as u32) as u64, 0);
        assert_eq!(blk.read(0x100 + 36, 4), u64::from(MAX_DISCARD_SECTORS));
        assert_eq!(blk.read(0x100 + 40, 4), u64::from(MAX_DISCARD_SEG));
        assert_eq!(blk.read(0x100 + 44, 4), u64::from(DISCARD_SECTOR_ALIGNMENT));
        assert_eq!(blk.read(0x100 + 56, 1), 1);

        let q_base = RAM_BASE + 0x1_0000;
        setup_queue(&mut blk, q_base, 16);

        let hdr_ipa = RAM_BASE + 0x2_0000;
        let data_ipa = RAM_BASE + 0x2_1000;
        let status_ipa = RAM_BASE + 0x2_4000;

        // Write 8 KiB of 0xAB starting at sector 8 (offset 4096).
        let mut out_hdr = [0u8; 16];
        out_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
        out_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &out_hdr).unwrap();
        mem.write_at_ipa(data_ipa, &[0xABu8; 8192]).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, 8192),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &chain).unwrap(), 1);
        let mut st = [0xffu8; 1];
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // WRITE_ZEROES with UNMAP flag on the first 4 KiB (sectors 8..16).
        let mut wz_hdr = [0u8; 16];
        wz_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_WRITE_ZEROES.to_le_bytes());
        let mut seg = [0u8; 16];
        seg[0..8].copy_from_slice(&8u64.to_le_bytes());
        seg[8..12].copy_from_slice(&8u32.to_le_bytes());
        seg[12..16].copy_from_slice(&VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &wz_hdr).unwrap();
        mem.write_at_ipa(data_ipa, &seg).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let wz_chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, 16),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &wz_chain).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // DISCARD on the second 4 KiB (sectors 16..24).
        let mut disc_hdr = [0u8; 16];
        disc_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_DISCARD.to_le_bytes());
        seg[0..8].copy_from_slice(&16u64.to_le_bytes());
        seg[8..12].copy_from_slice(&8u32.to_le_bytes());
        seg[12..16].copy_from_slice(&0u32.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &disc_hdr).unwrap();
        mem.write_at_ipa(data_ipa, &seg).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let disc_chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, 16),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &disc_chain).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_OK);

        // Read back the first 4 KiB; WRITE_ZEROES guarantees all zeroes.
        let read_ipa = RAM_BASE + 0x3_0000;
        let mut in_hdr = [0u8; 16];
        in_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
        in_hdr[8..16].copy_from_slice(&8u64.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &in_hdr).unwrap();
        mem.write_at_ipa(read_ipa, &[0xFFu8; 4096]).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let in_chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![(hdr_ipa, 16)]),
            writable: crate::devices::virtio_queue::SegList::from(vec![
                (read_ipa, 4096),
                (status_ipa, 1),
            ]),
        };
        assert_eq!(blk.handle_chain(&mem, &in_chain).unwrap(), 4097);
        let mut buf = [0xFFu8; 4096];
        mem.read_at_ipa(read_ipa, &mut buf).unwrap();
        assert_eq!(buf, [0u8; 4096]);

        drop(blk);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn virtio_blk_enforces_discard_sector_caps_oversized_out_and_ready_locks() {
        let path = std::env::temp_dir().join(format!("cowsh-blk-caps-{}.img", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.set_len(64 * 1024).unwrap();

        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut blk = VirtioBlk::new();
        // Oversized declared disk_len must clamp to actual file size.
        blk.attach_disk(file, 1024 * 1024 * 1024, false);
        assert_eq!(blk.disk_len, 64 * 1024);
        assert_eq!(blk.capacity_sectors, 128);

        let q_base = RAM_BASE + 0x1_0000;
        setup_queue(&mut blk, q_base, 16);
        // Once ready, QueueNum and ring address writes must be ignored.
        blk.write(0x038, 4, 8);
        blk.write(0x080, 4, RAM_BASE + 0x5_0000);
        assert_eq!(blk.queue.num, 16);
        assert_eq!(blk.queue.desc_addr, q_base);

        let hdr_ipa = RAM_BASE + 0x2_0000;
        let data_ipa = RAM_BASE + 0x2_1000;
        let status_ipa = RAM_BASE + 0x2_4000;
        let mut st = [0xffu8; 1];

        // DISCARD segment exceeding MAX_DISCARD_SECTORS returns IOERR.
        let mut disc_hdr = [0u8; 16];
        disc_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_DISCARD.to_le_bytes());
        let mut seg = [0u8; 16];
        seg[0..8].copy_from_slice(&0u64.to_le_bytes());
        seg[8..12].copy_from_slice(&(MAX_DISCARD_SECTORS + 1).to_le_bytes());
        seg[12..16].copy_from_slice(&0u32.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &disc_hdr).unwrap();
        mem.write_at_ipa(data_ipa, &seg).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let chain = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, 16),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &chain).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        // Two DISCARD segments individually <= MAX_DISCARD_SECTORS but summing > MAX_DISCARD_TOTAL_SECTORS.
        let mut two_segs = [0u8; 32];
        two_segs[8..12].copy_from_slice(&MAX_DISCARD_SECTORS.to_le_bytes());
        two_segs[24..28].copy_from_slice(&1u32.to_le_bytes());
        mem.write_at_ipa(data_ipa, &two_segs).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let chain_two = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, 32),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &chain_two).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        // Oversized T_OUT returns IOERR cleanly instead of Err aborting the VM.
        let mut out_hdr = [0u8; 16];
        out_hdr[0..4].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &out_hdr).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        let big_out = crate::devices::virtio_queue::VirtqChain {
            head_index: 0,
            readable: crate::devices::virtio_queue::SegList::from(vec![
                (hdr_ipa, 16),
                (data_ipa, (MAX_BLK_IO_BYTES + 512) as u32),
            ]),
            writable: crate::devices::virtio_queue::SegList::from(vec![(status_ipa, 1)]),
        };
        assert_eq!(blk.handle_chain(&mem, &big_out).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        // Non-zero flags on DISCARD returns IOERR.
        seg[8..12].copy_from_slice(&8u32.to_le_bytes());
        seg[12..16].copy_from_slice(&1u32.to_le_bytes());
        mem.write_at_ipa(hdr_ipa, &disc_hdr).unwrap();
        mem.write_at_ipa(data_ipa, &seg).unwrap();
        mem.write_at_ipa(status_ipa, &[0xff]).unwrap();
        assert_eq!(blk.handle_chain(&mem, &chain).unwrap(), 1);
        mem.read_at_ipa(status_ipa, &mut st).unwrap();
        assert_eq!(st[0], VIRTIO_BLK_S_IOERR);

        drop(blk);
        let _ = std::fs::remove_file(&path);
    }
}
