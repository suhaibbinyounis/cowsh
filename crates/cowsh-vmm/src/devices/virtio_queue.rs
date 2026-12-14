use std::io;
use std::sync::atomic::{Ordering, fence};

use crate::memory::GuestMemory;

pub const VRING_DESC_F_NEXT: u16 = 1;
pub const VRING_DESC_F_WRITE: u16 = 2;
pub const VRING_DESC_F_INDIRECT: u16 = 4;
const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1;
const DESC_SIZE: u64 = 16;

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
        mem.read_at_ipa(addr, &mut raw)?;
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
    pub readable: Vec<(u64, u32)>,
    pub writable: Vec<(u64, u32)>,
}

impl VirtqChain {
    pub fn total_readable(&self) -> usize {
        self.readable.iter().map(|&(_, l)| l as usize).sum()
    }

    pub fn total_writable(&self) -> usize {
        self.writable.iter().map(|&(_, l)| l as usize).sum()
    }

    pub fn read_all(&self, mem: &GuestMemory, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        out.reserve(self.total_readable());
        for &(addr, len) in &self.readable {
            let start = out.len();
            out.resize(start + len as usize, 0);
            mem.read_at_ipa(addr, &mut out[start..])?;
        }
        Ok(())
    }

    pub fn write_slices(&self, mem: &mut GuestMemory, slices: &[&[u8]]) -> io::Result<usize> {
        let total: usize = slices.iter().map(|s| s.len()).sum();
        if total > self.total_writable() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "virtqueue writable chain {} bytes < payload {} bytes",
                    self.total_writable(),
                    total
                ),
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
                    mem.write_at_ipa(dst_addr + seg_off as u64, &src[src_off..src_off + chunk])?;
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

    pub fn write_last_byte(&self, mem: &mut GuestMemory, value: u8) -> io::Result<()> {
        let Some(&(addr, len)) = self.writable.iter().rev().find(|&&(_, l)| l > 0) else {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "virtqueue writable chain has no byte for status",
            ));
        };
        mem.write_at_ipa(addr + u64::from(len - 1), &[value])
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
        self.num = state.num.min(self.num_max);
        self.ready = state.ready;
        self.desc_addr = state.desc_addr;
        self.driver_addr = state.driver_addr;
        self.device_addr = state.device_addr;
        self.last_avail_idx = state.last_avail_idx;
        self.used_idx = state.used_idx;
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
        let avail_idx = read_u16(mem, self.driver_addr + 2)?;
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
        let head_index = read_u16(mem, self.driver_addr + 4 + ring_slot * 2)?;
        if head_index >= self.num {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("virtqueue descriptor index {head_index} >= {}", self.num),
            ));
        }
        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);

        let mut readable = Vec::with_capacity(2);
        let mut writable = Vec::with_capacity(2);
        let first = RawDesc::read(mem, self.desc_addr, head_index)?;
        if (first.flags & VRING_DESC_F_INDIRECT) != 0 {
            let count = (first.len as u64) / DESC_SIZE;
            if count == 0 || !u64::from(first.len).is_multiple_of(DESC_SIZE) || count > 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid indirect virtqueue descriptor table",
                ));
            }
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

        Ok(Some(VirtqChain {
            head_index,
            readable,
            writable,
        }))
    }

    /// Publishes a completed descriptor chain into the used ring and returns whether
    /// the guest expects an interrupt notification (`VRING_AVAIL_F_NO_INTERRUPT` clear).
    pub fn push_used(
        &mut self,
        mem: &mut GuestMemory,
        head_index: u16,
        len: u32,
    ) -> io::Result<bool> {
        if !self.is_configured() {
            return Ok(false);
        }
        let ring_slot = u64::from(self.used_idx % self.num);
        let elem_addr = self.device_addr + 4 + ring_slot * 8;
        let mut elem = [0u8; 8];
        elem[0..4].copy_from_slice(&u32::from(head_index).to_le_bytes());
        elem[4..8].copy_from_slice(&len.to_le_bytes());
        mem.write_at_ipa(elem_addr, &elem)?;

        fence(Ordering::Release);
        self.used_idx = self.used_idx.wrapping_add(1);
        mem.write_at_ipa(self.device_addr + 2, &self.used_idx.to_le_bytes())?;

        fence(Ordering::SeqCst);
        let avail_flags = read_u16(mem, self.driver_addr)?;
        Ok((avail_flags & VRING_AVAIL_F_NO_INTERRUPT) == 0)
    }
}

fn walk_table(
    mem: &GuestMemory,
    table_addr: u64,
    table_num: u16,
    start_idx: u16,
    readable: &mut Vec<(u64, u32)>,
    writable: &mut Vec<(u64, u32)>,
) -> io::Result<()> {
    let mut idx = start_idx;
    let mut steps = 0u16;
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
        if (desc.flags & VRING_DESC_F_WRITE) != 0 {
            writable.push((desc.addr, desc.len));
        } else {
            readable.push((desc.addr, desc.len));
        }
        if (desc.flags & VRING_DESC_F_NEXT) == 0 {
            break;
        }
        idx = desc.next;
    }
    Ok(())
}

fn read_u16(mem: &GuestMemory, ipa: u64) -> io::Result<u16> {
    let mut raw = [0u8; 2];
    mem.read_at_ipa(ipa, &mut raw)?;
    Ok(u16::from_le_bytes(raw))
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
        assert_eq!(
            chain.write_slices(&mut mem, &[b"REPLY_", b"OK"]).unwrap(),
            8
        );

        let notify = vq.push_used(&mut mem, chain.head_index, 8).unwrap();
        assert!(notify);
        assert!(vq.pop_avail(&mem).unwrap().is_none());

        let mut got_w = [0u8; 8];
        mem.read_at_ipa(buf_w, &mut got_w).unwrap();
        assert_eq!(&got_w, b"REPLY_OK");
        assert_eq!(read_u16(&mem, device_addr + 2).unwrap(), 1);
    }
}
