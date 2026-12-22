use std::io;
use std::ops::Deref;
use std::ptr;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering, fence};

use crate::memory::GuestMemory;

pub const VRING_DESC_F_NEXT: u16 = 1;
pub const VRING_DESC_F_WRITE: u16 = 2;
pub const VRING_DESC_F_INDIRECT: u16 = 4;
const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1;
const DESC_SIZE: u64 = 16;
pub const MAX_VIRTQ_INDIRECT_DESCS: u16 = 1024;
pub const MAX_VIRTQ_CHAIN_BYTES: usize = 16 * 1024 * 1024;

/// Stack-allocated descriptor segment list for the common case of <= 8 segments per chain,
/// spilling to heap only for unusually fragmented scatter-gather chains.
#[derive(Debug, Clone)]
pub enum SegList {
    Inline { buf: [(u64, u32); 8], len: u8 },
    Heap(Vec<(u64, u32)>),
}

impl SegList {
    pub fn new() -> Self {
        Self::Inline {
            buf: [(0, 0); 8],
            len: 0,
        }
    }

    pub fn push(&mut self, seg: (u64, u32)) {
        match self {
            Self::Inline { buf, len } => {
                let idx = *len as usize;
                if idx < buf.len() {
                    buf[idx] = seg;
                    *len += 1;
                } else {
                    let mut vec = Vec::with_capacity(16);
                    vec.extend_from_slice(&buf[..]);
                    vec.push(seg);
                    *self = Self::Heap(vec);
                }
            }
            Self::Heap(vec) => vec.push(seg),
        }
    }
}

impl Default for SegList {
    fn default() -> Self {
        Self::new()
    }
}

impl Deref for SegList {
    type Target = [(u64, u32)];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline { buf, len } => &buf[..*len as usize],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl From<Vec<(u64, u32)>> for SegList {
    fn from(vec: Vec<(u64, u32)>) -> Self {
        if vec.len() <= 8 {
            let mut buf = [(0, 0); 8];
            for (dst, &src) in buf.iter_mut().zip(vec.iter()) {
                *dst = src;
            }
            Self::Inline {
                buf,
                len: vec.len() as u8,
            }
        } else {
            Self::Heap(vec)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VirtqueueState {
    pub num: u16,
    pub ready: bool,
    pub desc_addr: u64,
    pub driver_addr: u64,
    pub device_addr: u64,
    pub last_avail_idx: u16,
    pub used_idx: u16,
}

#[derive(Debug, Clone, Copy)]
struct RawDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

impl RawDesc {
    fn read(mem: &GuestMemory, table_addr: u64, index: u16) -> io::Result<Self> {
        let addr = table_addr
            .checked_add(u64::from(index) * DESC_SIZE)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "virtq desc overflow"))?;
        let mut raw = [0u8; 16];
        read_volatile_bytes(mem, addr, &mut raw)?;
        Ok(Self {
            addr: u64::from_le_bytes(raw[0..8].try_into().unwrap()),
            len: u32::from_le_bytes(raw[8..12].try_into().unwrap()),
            flags: u16::from_le_bytes(raw[12..14].try_into().unwrap()),
            next: u16::from_le_bytes(raw[14..16].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone)]
pub struct VirtqChain {
    pub head_index: u16,
    pub readable: SegList,
    pub writable: SegList,
}

impl VirtqChain {
    pub fn checked_total_readable(&self) -> io::Result<usize> {
        checked_segment_total(&self.readable)
    }

    pub fn checked_total_writable(&self) -> io::Result<usize> {
        checked_segment_total(&self.writable)
    }

    pub fn total_readable(&self) -> usize {
        self.readable
            .iter()
            .fold(0usize, |acc, &(_, l)| acc.saturating_add(l as usize))
    }

    pub fn total_writable(&self) -> usize {
        self.writable
            .iter()
            .fold(0usize, |acc, &(_, l)| acc.saturating_add(l as usize))
    }

    pub fn read_all(&self, mem: &GuestMemory, out: &mut Vec<u8>) -> io::Result<()> {
        self.read_all_bounded(mem, out, MAX_VIRTQ_CHAIN_BYTES)
    }

    pub fn read_all_bounded(
        &self,
        mem: &GuestMemory,
        out: &mut Vec<u8>,
        max_bytes: usize,
    ) -> io::Result<()> {
        let total = self.checked_total_readable()?;
        if total > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("virtqueue readable chain {total} bytes exceeds limit {max_bytes}"),
            ));
        }
        for &(addr, len) in self.readable.iter() {
            let len = usize::try_from(len)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "virtq len overflow"))?;
            mem.validate_ipa_range(addr, len)?;
        }
        out.clear();
        out.try_reserve(total).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "virtqueue read buffer allocation failed",
            )
        })?;
        out.resize(total, 0);
        let mut off = 0usize;
        for &(addr, len) in self.readable.iter() {
            let len = len as usize;
            if len > 0 {
                read_volatile_bytes(mem, addr, &mut out[off..off + len])?;
                off += len;
            }
        }
        Ok(())
    }

    pub fn write_slices(&self, mem: &GuestMemory, slices: &[&[u8]]) -> io::Result<usize> {
        let total = slices.iter().try_fold(0usize, |acc, s| {
            acc.checked_add(s.len()).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "virtqueue write len overflow")
            })
        })?;
        let total_writable = self.checked_total_writable()?;
        if total > total_writable {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!("virtqueue writable chain {total_writable} bytes < payload {total} bytes"),
            ));
        }
        let mut seg_idx = 0usize;
        let mut seg_off = 0usize;
        let mut written = 0usize;
        for &src in slices {
            let mut src_off = 0usize;
            while src_off < src.len() {
                let (dst_addr, dst_len) = self.writable[seg_idx];
                let seg_rem = (dst_len as usize) - seg_off;
                let chunk = (src.len() - src_off).min(seg_rem);
                if chunk > 0 {
                    write_volatile_bytes(
                        mem,
                        dst_addr + seg_off as u64,
                        &src[src_off..src_off + chunk],
                    )?;
                    src_off += chunk;
                    seg_off += chunk;
                    written += chunk;
                }
                if seg_off == dst_len as usize {
                    seg_idx += 1;
                    seg_off = 0;
                }
            }
        }
        Ok(written)
    }

    pub fn write_last_byte(&self, mem: &GuestMemory, value: u8) -> io::Result<()> {
        let Some(&(addr, len)) = self.writable.iter().rev().find(|&&(_, l)| l > 0) else {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "virtqueue writable chain has no byte for status",
            ));
        };
        write_volatile_bytes(mem, addr + u64::from(len - 1), &[value])
    }
}

#[derive(Debug, Clone)]
pub struct Virtqueue {
    pub num_max: u16,
    pub num: u16,
    pub ready: bool,
    pub desc_addr: u64,
    pub driver_addr: u64,
    pub device_addr: u64,
    pub last_avail_idx: u16,
    pub used_idx: u16,
}

impl Virtqueue {
    pub fn new(num_max: u16) -> Self {
        Self {
            num_max,
            num: num_max,
            ready: false,
            desc_addr: 0,
            driver_addr: 0,
            device_addr: 0,
            last_avail_idx: 0,
            used_idx: 0,
        }
    }

    pub fn reset(&mut self) {
        self.num = self.num_max;
        self.ready = false;
        self.desc_addr = 0;
        self.driver_addr = 0;
        self.device_addr = 0;
        self.last_avail_idx = 0;
        self.used_idx = 0;
    }

    pub fn snapshot(&self) -> VirtqueueState {
        VirtqueueState {
            num: self.num,
            ready: self.ready,
            desc_addr: self.desc_addr,
            driver_addr: self.driver_addr,
            device_addr: self.device_addr,
            last_avail_idx: self.last_avail_idx,
            used_idx: self.used_idx,
        }
    }

    pub fn restore(&mut self, state: VirtqueueState) {
        let valid_num = state.num > 0 && state.num <= self.num_max && state.num.is_power_of_two();
        if valid_num {
            self.num = state.num;
            self.ready = state.ready;
            self.desc_addr = state.desc_addr;
            self.driver_addr = state.driver_addr;
            self.device_addr = state.device_addr;
            self.last_avail_idx = state.last_avail_idx;
            self.used_idx = state.used_idx;
        } else {
            self.num = 0;
            self.ready = false;
            self.desc_addr = 0;
            self.driver_addr = 0;
            self.device_addr = 0;
            self.last_avail_idx = 0;
            self.used_idx = 0;
        }
    }

    fn is_configured(&self) -> bool {
        self.ready
            && self.num > 0
            && self.num <= self.num_max
            && self.num.is_power_of_two()
            && self.desc_addr != 0
            && self.driver_addr != 0
            && self.device_addr != 0
    }

    pub fn pop_avail(&mut self, mem: &GuestMemory) -> io::Result<Option<VirtqChain>> {
        if !self.is_configured() {
            return Ok(None);
        }
        let avail_idx_addr = self.driver_addr.checked_add(2).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "virtqueue avail addr overflow")
        })?;
        let avail_idx = read_u16(mem, avail_idx_addr)?;
        fence(Ordering::Acquire);
        let pending = avail_idx.wrapping_sub(self.last_avail_idx);
        if pending == 0 {
            return Ok(None);
        }
        if pending > self.num {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "virtqueue avail index out of bounds",
            ));
        }

        let ring_slot = u64::from(self.last_avail_idx % self.num);
        let slot_addr = self
            .driver_addr
            .checked_add(4 + ring_slot * 2)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "virtqueue avail slot overflow")
            })?;
        let head_index = read_u16(mem, slot_addr)?;
        if head_index >= self.num {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("virtqueue descriptor index {head_index} >= {}", self.num),
            ));
        }

        let mut readable = SegList::new();
        let mut writable = SegList::new();
        let first = RawDesc::read(mem, self.desc_addr, head_index)?;
        if (first.flags & VRING_DESC_F_INDIRECT) != 0 {
            if (first.flags & (VRING_DESC_F_NEXT | VRING_DESC_F_WRITE)) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "indirect virtqueue head descriptor must not set NEXT or WRITE",
                ));
            }
            if !first.addr.is_multiple_of(DESC_SIZE) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "indirect virtqueue descriptor table is not 16-byte aligned",
                ));
            }
            let byte_len = u64::from(first.len);
            let count = byte_len / DESC_SIZE;
            if count == 0
                || !byte_len.is_multiple_of(DESC_SIZE)
                || count > u64::from(MAX_VIRTQ_INDIRECT_DESCS)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid indirect virtqueue descriptor table",
                ));
            }
            let table_bytes = usize::try_from(byte_len).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "indirect table len overflow")
            })?;
            mem.validate_ipa_range(first.addr, table_bytes)?;
            let table_num = count as u16;
            walk_table(mem, first.addr, table_num, 0, &mut readable, &mut writable)?;
        } else {
            walk_table(
                mem,
                self.desc_addr,
                self.num,
                head_index,
                &mut readable,
                &mut writable,
            )?;
        }

        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);
        Ok(Some(VirtqChain {
            head_index,
            readable,
            writable,
        }))
    }

    /// Publishes a completed descriptor chain into the used ring and returns whether
    /// the guest expects an interrupt notification (`VRING_AVAIL_F_NO_INTERRUPT` clear).
    pub fn push_used(&mut self, mem: &GuestMemory, head_index: u16, len: u32) -> io::Result<bool> {
        if !self.is_configured() {
            return Ok(false);
        }
        let ring_slot = u64::from(self.used_idx % self.num);
        let elem_addr = self
            .device_addr
            .checked_add(4 + ring_slot * 8)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "virtqueue used elem overflow")
            })?;
        let used_idx_addr = self.device_addr.checked_add(2).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "virtqueue used idx overflow")
        })?;
        write_used_elem(mem, elem_addr, u32::from(head_index), len)?;

        fence(Ordering::Release);
        let next_used = self.used_idx.wrapping_add(1);
        write_u16_release(mem, used_idx_addr, next_used)?;
        self.used_idx = next_used;

        fence(Ordering::SeqCst);
        let avail_flags = read_u16(mem, self.driver_addr)?;
        Ok((avail_flags & VRING_AVAIL_F_NO_INTERRUPT) == 0)
    }
}

fn checked_segment_total(segs: &[(u64, u32)]) -> io::Result<usize> {
    segs.iter().try_fold(0usize, |acc, &(_, len)| {
        let len = usize::try_from(len).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "virtqueue descriptor overflow")
        })?;
        acc.checked_add(len).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "virtqueue aggregate length overflow",
            )
        })
    })
}

fn walk_table(
    mem: &GuestMemory,
    table_addr: u64,
    table_num: u16,
    start_idx: u16,
    readable: &mut SegList,
    writable: &mut SegList,
) -> io::Result<()> {
    let mut idx = start_idx;
    let mut steps = 0u16;
    let mut total_r = 0usize;
    let mut total_w = 0usize;
    let mut seen_write = false;
    loop {
        if idx >= table_num || steps >= table_num {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "virtqueue descriptor chain loop or out-of-bounds index",
            ));
        }
        steps += 1;
        let desc = RawDesc::read(mem, table_addr, idx)?;
        if (desc.flags & VRING_DESC_F_INDIRECT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "nested indirect virtqueue descriptors are invalid",
            ));
        }
        let len = usize::try_from(desc.len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "virtqueue descriptor length overflow",
            )
        })?;
        mem.validate_ipa_range(desc.addr, len)?;
        if (desc.flags & VRING_DESC_F_WRITE) != 0 {
            seen_write = true;
            total_w = total_w.checked_add(len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "virtqueue write len overflow")
            })?;
            if total_w > mem.size() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "virtqueue writable chain exceeds guest RAM size",
                ));
            }
            writable.push((desc.addr, desc.len));
        } else {
            if seen_write {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "readable virtqueue descriptor after writable descriptor",
                ));
            }
            total_r = total_r.checked_add(len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "virtqueue read len overflow")
            })?;
            if total_r > mem.size() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "virtqueue readable chain exceeds guest RAM size",
                ));
            }
            readable.push((desc.addr, desc.len));
        }
        if (desc.flags & VRING_DESC_F_NEXT) == 0 {
            break;
        }
        idx = desc.next;
    }
    Ok(())
}

fn read_volatile_bytes(mem: &GuestMemory, ipa: u64, out: &mut [u8]) -> io::Result<()> {
    let src = mem.host_mut_ptr_at_ipa(ipa, out.len())?.cast_const();
    let mut i = 0usize;
    let total = out.len();
    while i < total && !((src as usize + i).is_multiple_of(8)) {
        out[i] = unsafe { ptr::read_volatile(src.add(i)) };
        i += 1;
    }
    while i + 8 <= total {
        let word = unsafe { ptr::read_volatile(src.add(i).cast::<u64>()) };
        out[i..i + 8].copy_from_slice(&word.to_ne_bytes());
        i += 8;
    }
    while i < total {
        out[i] = unsafe { ptr::read_volatile(src.add(i)) };
        i += 1;
    }
    Ok(())
}

fn write_volatile_bytes(mem: &GuestMemory, ipa: u64, data: &[u8]) -> io::Result<()> {
    let dst = mem.host_mut_ptr_at_ipa(ipa, data.len())?;
    let mut i = 0usize;
    let total = data.len();
    while i < total && !((dst as usize + i).is_multiple_of(8)) {
        unsafe { ptr::write_volatile(dst.add(i), data[i]) };
        i += 1;
    }
    while i + 8 <= total {
        let word = u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
        unsafe { ptr::write_volatile(dst.add(i).cast::<u64>(), word) };
        i += 8;
    }
    while i < total {
        unsafe { ptr::write_volatile(dst.add(i), data[i]) };
        i += 1;
    }
    Ok(())
}

fn read_u16(mem: &GuestMemory, ipa: u64) -> io::Result<u16> {
    let ptr = mem.host_mut_ptr_at_ipa(ipa, 2)?;
    if !(ptr as usize).is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "virtqueue ring u16 address is misaligned",
        ));
    }
    let val = unsafe { AtomicU16::from_ptr(ptr.cast()) }.load(Ordering::Acquire);
    Ok(u16::from_le(val))
}

fn write_u16_release(mem: &GuestMemory, ipa: u64, value: u16) -> io::Result<()> {
    let ptr = mem.host_mut_ptr_at_ipa(ipa, 2)?;
    if !(ptr as usize).is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "virtqueue ring u16 address is misaligned",
        ));
    }
    unsafe { AtomicU16::from_ptr(ptr.cast()) }.store(value.to_le(), Ordering::Release);
    Ok(())
}

fn write_used_elem(mem: &GuestMemory, ipa: u64, id: u32, len: u32) -> io::Result<()> {
    let ptr = mem.host_mut_ptr_at_ipa(ipa, 8)?;
    if (ptr as usize).is_multiple_of(4) {
        unsafe {
            AtomicU32::from_ptr(ptr.cast()).store(id.to_le(), Ordering::Relaxed);
            AtomicU32::from_ptr(ptr.add(4).cast()).store(len.to_le(), Ordering::Relaxed);
        }
        Ok(())
    } else {
        let mut elem = [0u8; 8];
        elem[0..4].copy_from_slice(&id.to_le_bytes());
        elem[4..8].copy_from_slice(&len.to_le_bytes());
        write_volatile_bytes(mem, ipa, &elem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::RAM_BASE;

    #[test]
    fn split_virtqueue_pops_chained_descriptors_and_writes_used() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let desc_addr = RAM_BASE + 0x1_0000;
        let driver_addr = RAM_BASE + 0x1_1000;
        let device_addr = RAM_BASE + 0x1_2000;
        let buf_r = RAM_BASE + 0x2_0000;
        let buf_w = RAM_BASE + 0x2_1000;

        mem.write_at_ipa(buf_r, b"HELLO_VIRTQ").unwrap();

        // Descriptor 0: readable -> buf_r (next=1)
        let mut d0 = [0u8; 16];
        d0[0..8].copy_from_slice(&buf_r.to_le_bytes());
        d0[8..12].copy_from_slice(&11u32.to_le_bytes());
        d0[12..14].copy_from_slice(&VRING_DESC_F_NEXT.to_le_bytes());
        d0[14..16].copy_from_slice(&1u16.to_le_bytes());
        mem.write_at_ipa(desc_addr, &d0).unwrap();

        // Descriptor 1: writable -> buf_w
        let mut d1 = [0u8; 16];
        d1[0..8].copy_from_slice(&buf_w.to_le_bytes());
        d1[8..12].copy_from_slice(&64u32.to_le_bytes());
        d1[12..14].copy_from_slice(&VRING_DESC_F_WRITE.to_le_bytes());
        mem.write_at_ipa(desc_addr + 16, &d1).unwrap();

        // Avail ring: idx=1, ring[0]=0
        mem.write_at_ipa(driver_addr + 2, &1u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(driver_addr + 4, &0u16.to_le_bytes())
            .unwrap();

        let mut vq = Virtqueue::new(8);
        vq.num = 8;
        vq.ready = true;
        vq.desc_addr = desc_addr;
        vq.driver_addr = driver_addr;
        vq.device_addr = device_addr;

        let chain = vq.pop_avail(&mem).unwrap().unwrap();
        assert_eq!(chain.head_index, 0);
        let mut read_buf = Vec::new();
        chain.read_all(&mem, &mut read_buf).unwrap();
        assert_eq!(&read_buf, b"HELLO_VIRTQ");
        assert_eq!(chain.write_slices(&mem, &[b"REPLY_", b"OK"]).unwrap(), 8);

        let notify = vq.push_used(&mem, chain.head_index, 8).unwrap();
        assert!(notify);
        assert!(vq.pop_avail(&mem).unwrap().is_none());

        let mut got_w = [0u8; 8];
        mem.read_at_ipa(buf_w, &mut got_w).unwrap();
        assert_eq!(&got_w, b"REPLY_OK");
        assert_eq!(read_u16(&mem, device_addr + 2).unwrap(), 1);
    }

    #[test]
    fn rejects_out_of_ram_and_oversized_descriptor_chains_before_allocation() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let desc_addr = RAM_BASE + 0x1_0000;
        let driver_addr = RAM_BASE + 0x1_1000;
        let device_addr = RAM_BASE + 0x1_2000;

        // 1. Descriptor claiming 0xFFFF_FFFF bytes must fail at pop_avail before any Vec reserve.
        let mut bogus = [0u8; 16];
        bogus[0..8].copy_from_slice(&(RAM_BASE + 0x2_0000).to_le_bytes());
        bogus[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        mem.write_at_ipa(desc_addr, &bogus).unwrap();
        mem.write_at_ipa(driver_addr + 2, &1u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(driver_addr + 4, &0u16.to_le_bytes())
            .unwrap();

        let mut vq = Virtqueue::new(8);
        vq.num = 8;
        vq.ready = true;
        vq.desc_addr = desc_addr;
        vq.driver_addr = driver_addr;
        vq.device_addr = device_addr;

        assert_eq!(
            vq.pop_avail(&mem).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        // 2. Repeated in-RAM descriptors summing > RAM size must fail in walk_table.
        let half_ram = (512 * 1024 + 64) as u32;
        let mut d0 = [0u8; 16];
        d0[0..8].copy_from_slice(&(RAM_BASE + 0x2_0000).to_le_bytes());
        d0[8..12].copy_from_slice(&half_ram.to_le_bytes());
        d0[12..14].copy_from_slice(&VRING_DESC_F_NEXT.to_le_bytes());
        d0[14..16].copy_from_slice(&1u16.to_le_bytes());
        let mut d1 = [0u8; 16];
        d1[0..8].copy_from_slice(&(RAM_BASE + 0x2_0000).to_le_bytes());
        d1[8..12].copy_from_slice(&half_ram.to_le_bytes());
        mem.write_at_ipa(desc_addr, &d0).unwrap();
        mem.write_at_ipa(desc_addr + 16, &d1).unwrap();
        mem.write_at_ipa(driver_addr + 2, &2u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(driver_addr + 6, &0u16.to_le_bytes())
            .unwrap();
        assert_eq!(
            vq.pop_avail(&mem).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        // 3. Valid in-RAM chain exceeding custom read_all_bounded limit fails cleanly with capacity unchanged.
        let chain = VirtqChain {
            head_index: 0,
            readable: SegList::from(vec![(RAM_BASE + 0x2_0000, 4096)]),
            writable: SegList::new(),
        };
        let mut out = Vec::new();
        let err = chain.read_all_bounded(&mem, &mut out, 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(out.capacity(), 0);
    }

    #[test]
    fn rejects_near_max_ring_addresses_without_overflow() {
        let mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut vq = Virtqueue::new(8);
        vq.num = 8;
        vq.ready = true;
        vq.desc_addr = RAM_BASE + 0x1_0000;
        vq.driver_addr = u64::MAX - 1;
        vq.device_addr = RAM_BASE + 0x1_2000;
        assert_eq!(
            vq.pop_avail(&mem).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        vq.driver_addr = RAM_BASE + 0x1_1000;
        vq.device_addr = u64::MAX - 1;
        assert_eq!(
            vq.push_used(&mem, 0, 0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn enforces_indirect_flags_alignment_order_and_restore_validation() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let desc_addr = RAM_BASE + 0x1_0000;
        let driver_addr = RAM_BASE + 0x1_1000;
        let device_addr = RAM_BASE + 0x1_2000;
        let ind_addr = RAM_BASE + 0x2_0000;

        let mut vq = Virtqueue::new(8);
        vq.num = 8;
        vq.ready = true;
        vq.desc_addr = desc_addr;
        vq.driver_addr = driver_addr;
        vq.device_addr = device_addr;

        // 1. Indirect head with F_NEXT must fail without advancing last_avail_idx.
        let mut d0 = [0u8; 16];
        d0[0..8].copy_from_slice(&ind_addr.to_le_bytes());
        d0[8..12].copy_from_slice(&16u32.to_le_bytes());
        d0[12..14].copy_from_slice(&(VRING_DESC_F_INDIRECT | VRING_DESC_F_NEXT).to_le_bytes());
        mem.write_at_ipa(desc_addr, &d0).unwrap();
        mem.write_at_ipa(driver_addr + 2, &1u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(driver_addr + 4, &0u16.to_le_bytes())
            .unwrap();
        assert!(vq.pop_avail(&mem).is_err());
        assert_eq!(vq.last_avail_idx, 0);

        // 2. Indirect head with F_WRITE must fail.
        d0[12..14].copy_from_slice(&(VRING_DESC_F_INDIRECT | VRING_DESC_F_WRITE).to_le_bytes());
        mem.write_at_ipa(desc_addr, &d0).unwrap();
        assert!(vq.pop_avail(&mem).is_err());
        assert_eq!(vq.last_avail_idx, 0);

        // 3. Misaligned indirect table address must fail.
        d0[0..8].copy_from_slice(&(ind_addr + 8).to_le_bytes());
        d0[12..14].copy_from_slice(&VRING_DESC_F_INDIRECT.to_le_bytes());
        mem.write_at_ipa(desc_addr, &d0).unwrap();
        assert!(vq.pop_avail(&mem).is_err());
        assert_eq!(vq.last_avail_idx, 0);

        // 4. Readable descriptor after writable descriptor must fail without advancing last_avail_idx.
        let mut w_desc = [0u8; 16];
        w_desc[0..8].copy_from_slice(&(RAM_BASE + 0x3_0000).to_le_bytes());
        w_desc[8..12].copy_from_slice(&16u32.to_le_bytes());
        w_desc[12..14].copy_from_slice(&(VRING_DESC_F_WRITE | VRING_DESC_F_NEXT).to_le_bytes());
        w_desc[14..16].copy_from_slice(&1u16.to_le_bytes());
        let mut r_desc = [0u8; 16];
        r_desc[0..8].copy_from_slice(&(RAM_BASE + 0x3_1000).to_le_bytes());
        r_desc[8..12].copy_from_slice(&16u32.to_le_bytes());
        mem.write_at_ipa(desc_addr, &w_desc).unwrap();
        mem.write_at_ipa(desc_addr + 16, &r_desc).unwrap();
        assert!(vq.pop_avail(&mem).is_err());
        assert_eq!(vq.last_avail_idx, 0);

        // 5. restore() disables queue when num is invalid (0, non-power-of-two, > num_max).
        for bad_num in [0u16, 3u16, 16u16] {
            vq.restore(VirtqueueState {
                num: bad_num,
                ready: true,
                desc_addr,
                driver_addr,
                device_addr,
                last_avail_idx: 2,
                used_idx: 1,
            });
            assert!(!vq.ready);
            assert_eq!(vq.num, 0);
        }
    }
}
