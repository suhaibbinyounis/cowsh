use std::io;
use std::os::fd::RawFd;

use crate::devices::MmioDevice;
use crate::devices::net_nat::{GUEST_MAC, NetNat, NetPolicy};
use crate::devices::virtio_queue::{Virtqueue, VirtqueueState};
use crate::memory::GuestMemory;

const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_VERSION: u32 = 2;
const VIRTIO_DEVICE_NET: u32 = 1;
const VIRTIO_VENDOR_ID: u32 = 0x434f_5753;

const VIRTIO_F_VERSION_1: u64 = 1 << 32;
const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;

const VIRTIO_NET_S_LINK_UP: u16 = 1;
const VIRTIO_MMIO_INT_VRING: u32 = 1;
const VIRTIO_MMIO_INT_CONFIG: u32 = 2;

const VIRTIO_NET_HDR_LEN: usize = 12;
const MAX_NET_FRAME_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy)]
pub struct VirtioNetSnapshot {
    pub device_features_sel: u32,
    pub driver_features: u64,
    pub driver_features_sel: u32,
    pub queue_sel: u32,
    pub interrupt_status: u32,
    pub status: u32,
    pub queues: [VirtqueueState; 2],
    pub mac: [u8; 6],
}

pub struct VirtioNet {
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    interrupt_status: u32,
    status: u32,
    queues: [Virtqueue; 2], // 0 = RX, 1 = TX
    mac: [u8; 6],
    nat: Option<NetNat>,
    notify_wr: Option<RawFd>,
    work_pending: bool,
    scratch_tx: Vec<u8>,
}

impl Default for VirtioNet {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtioNet {
    pub fn new() -> Self {
        Self {
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            interrupt_status: 0,
            status: 0,
            queues: [Virtqueue::new(256), Virtqueue::new(256)],
            mac: GUEST_MAC,
            nat: None,
            notify_wr: None,
            work_pending: false,
            scratch_tx: Vec::new(),
        }
    }

    pub fn set_notify_fd(&mut self, fd: Option<RawFd>) {
        self.notify_wr = fd;
    }

    pub fn is_ready(&self) -> bool {
        self.status & 0x04 != 0
    }

    pub fn enable_nat(&mut self, port_forwards: &[(u16, u16)]) -> io::Result<()> {
        self.enable_nat_with_policy(port_forwards, NetPolicy::default())
    }

    pub fn enable_nat_with_policy(
        &mut self,
        port_forwards: &[(u16, u16)],
        policy: NetPolicy,
    ) -> io::Result<()> {
        let was_up = self.nat.is_some();
        self.nat = Some(NetNat::with_policy(port_forwards, policy)?);
        if !was_up && self.is_ready() {
            self.interrupt_status |= VIRTIO_MMIO_INT_CONFIG;
        }
        Ok(())
    }

    pub fn disable_nat(&mut self) {
        let was_up = self.nat.is_some();
        self.nat = None;
        if was_up && self.is_ready() {
            self.interrupt_status |= VIRTIO_MMIO_INT_CONFIG;
        }
    }

    pub fn nat_enabled(&self) -> bool {
        self.nat.is_some()
    }

    pub fn push_poll_fds(&self, out: &mut Vec<libc::pollfd>) {
        if let Some(ref nat) = self.nat {
            nat.push_poll_fds(out);
        }
    }

    pub fn poll_backend(&mut self, mem: &GuestMemory) -> io::Result<()> {
        if let Some(ref mut nat) = self.nat {
            let had_new = nat.poll_sockets();
            if had_new || nat.has_rx_frames() {
                self.drain_rx_to_guest(mem)?;
            }
        }
        Ok(())
    }

    pub fn irq_pending(&self) -> bool {
        self.interrupt_status != 0
    }

    pub fn has_pending_work(&self) -> bool {
        self.work_pending || self.nat.as_ref().is_some_and(NetNat::has_rx_frames)
    }

    pub fn reset_device(&mut self) {
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.interrupt_status = 0;
        self.status = 0;
        for q in &mut self.queues {
            q.reset();
        }
        self.work_pending = false;
    }

    pub fn snapshot(&self) -> VirtioNetSnapshot {
        VirtioNetSnapshot {
            device_features_sel: self.device_features_sel,
            driver_features: self.driver_features,
            driver_features_sel: self.driver_features_sel,
            queue_sel: self.queue_sel,
            interrupt_status: self.interrupt_status,
            status: self.status,
            queues: [self.queues[0].snapshot(), self.queues[1].snapshot()],
            mac: self.mac,
        }
    }

    pub fn restore(&mut self, snap: &VirtioNetSnapshot) {
        self.device_features_sel = snap.device_features_sel;
        self.driver_features = snap.driver_features;
        self.driver_features_sel = snap.driver_features_sel;
        self.queue_sel = snap.queue_sel;
        self.interrupt_status = snap.interrupt_status;
        self.status = snap.status;
        self.queues[0].restore(snap.queues[0]);
        self.queues[1].restore(snap.queues[1]);
        self.mac = snap.mac;
        self.nat = None;
        self.work_pending = false;
    }

    fn device_features(&self) -> u64 {
        VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS
    }

    fn config_byte(&self, off: u64) -> u8 {
        match off {
            0..=5 => self.mac[off as usize],
            6 => {
                if self.nat.is_some() {
                    (VIRTIO_NET_S_LINK_UP & 0xff) as u8
                } else {
                    0
                }
            }
            7 => 0,
            _ => 0,
        }
    }

    pub fn process(&mut self, mem: &GuestMemory) -> io::Result<()> {
        self.work_pending = false;
        let mut need_irq = false;
        let mut had_tx = false;

        if self.queues[1].ready {
            let budget = usize::from(self.queues[1].num.max(1));
            let mut processed = 0usize;
            while processed < budget
                && let Some(chain) = self.queues[1].pop_avail(mem)?
            {
                let mut scratch = std::mem::take(&mut self.scratch_tx);
                scratch.clear();
                let read_res = chain.read_all_bounded(
                    mem,
                    &mut scratch,
                    VIRTIO_NET_HDR_LEN + MAX_NET_FRAME_BYTES,
                );
                if let Err(err) = read_res {
                    self.scratch_tx = scratch;
                    return Err(err);
                }
                if self.queues[1].push_used(mem, chain.head_index, 0)? {
                    need_irq = true;
                }
                if scratch.len() > VIRTIO_NET_HDR_LEN
                    && let Some(ref mut nat) = self.nat
                {
                    nat.handle_guest_tx(&scratch[VIRTIO_NET_HDR_LEN..]);
                    had_tx = true;
                }
                self.scratch_tx = scratch;
                processed += 1;
            }
            if processed == budget {
                self.work_pending = true;
            }
        }

        if need_irq {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        if let Some(ref mut nat) = self.nat {
            let _ = nat.poll_sockets();
            self.drain_rx_to_guest(mem)?;
            if had_tx && let Some(fd) = self.notify_wr {
                let byte = [1u8];
                unsafe {
                    let _ = libc::write(fd, byte.as_ptr().cast(), 1);
                }
            }
        }
        Ok(())
    }

    fn drain_rx_to_guest(&mut self, mem: &GuestMemory) -> io::Result<()> {
        let Some(ref mut nat) = self.nat else {
            return Ok(());
        };
        if !self.queues[0].ready {
            return Ok(());
        }
        let mut need_irq = false;
        let mut hdr = [0u8; VIRTIO_NET_HDR_LEN];
        hdr[10..12].copy_from_slice(&1u16.to_le_bytes()); // num_buffers = 1
        let budget = usize::from(self.queues[0].num.max(1));
        let mut processed = 0usize;
        while processed < budget && nat.has_rx_frames() {
            let Some(chain) = self.queues[0].pop_avail(mem)? else {
                break;
            };
            let Some(frame) = nat.pop_rx_frame() else {
                break;
            };
            let needed = hdr.len() + frame.len();
            let written = if chain.checked_total_writable()? < needed {
                0
            } else {
                chain.write_slices(mem, &[&hdr, &frame])?
            };
            if self.queues[0].push_used(mem, chain.head_index, written as u32)? {
                need_irq = true;
            }
            processed += 1;
        }
        if processed == budget && nat.has_rx_frames() {
            self.work_pending = true;
        }
        if need_irq {
            self.interrupt_status |= VIRTIO_MMIO_INT_VRING;
        }
        Ok(())
    }
}

impl MmioDevice for VirtioNet {
    fn read(&mut self, offset: u64, size: usize) -> u64 {
        if offset >= 0x100 {
            let mut val = 0u64;
            let cfg_off = offset - 0x100;
            for i in 0..size.min(8) {
                if let Some(pos) = cfg_off.checked_add(i as u64) {
                    val |= u64::from(self.config_byte(pos)) << (i * 8);
                }
            }
            return val;
        }
        let val = match offset {
            0x000 => VIRTIO_MAGIC,
            0x004 => VIRTIO_VERSION,
            0x008 => VIRTIO_DEVICE_NET,
            0x00c => VIRTIO_VENDOR_ID,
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
            0x034 => u32::from(
                self.queues
                    .get(self.queue_sel as usize)
                    .map_or(0, |q| q.num_max),
            ),
            0x044 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u32::from(q.ready)),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0fc => 1, // ConfigGeneration
            _ => 0,
        };
        u64::from(val)
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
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
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    let v = (val as u16).min(q.num_max);
                    if v > 0 && v.is_power_of_two() {
                        q.num = v;
                    }
                }
            }
            0x044 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                if (val as usize) < self.queues.len() {
                    self.work_pending = true;
                }
            }
            0x064 => self.interrupt_status &= !val,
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
                    q.desc_addr = (q.desc_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x084 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.desc_addr = (q.desc_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x090 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x094 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.driver_addr = (q.driver_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            0x0a0 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & !0xffff_ffff) | u64::from(val);
                }
            }
            0x0a4 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize)
                    && !q.ready
                {
                    q.device_addr = (q.device_addr & 0xffff_ffff) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::net_nat::{GATEWAY_IP, GUEST_IP};
    use crate::devices::virtio_queue::VRING_DESC_F_WRITE;
    use crate::layout::RAM_BASE;

    #[test]
    fn virtio_net_drops_oversized_rx_frame_and_validates_queue_num() {
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, 1024 * 1024).unwrap();
        let mut net = VirtioNet::new();
        net.enable_nat(&[]).unwrap();

        net.write(0x030, 4, 0);
        net.write(0x038, 4, 3);
        assert_eq!(net.queues[0].num, 256);
        net.write(0x038, 4, 8);
        assert_eq!(net.queues[0].num, 8);

        let rx_ring = RAM_BASE + 0x1_0000;
        net.write(0x080, 4, rx_ring);
        net.write(0x084, 4, rx_ring >> 32);
        net.write(0x090, 4, rx_ring + 0x1000);
        net.write(0x094, 4, (rx_ring + 0x1000) >> 32);
        net.write(0x0a0, 4, rx_ring + 0x2000);
        net.write(0x0a4, 4, (rx_ring + 0x2000) >> 32);
        net.write(0x044, 4, 1);

        let mut desc = [0u8; 16];
        desc[0..8].copy_from_slice(&(RAM_BASE + 0x3_0000).to_le_bytes());
        desc[8..12].copy_from_slice(&16u32.to_le_bytes());
        desc[12..14].copy_from_slice(&VRING_DESC_F_WRITE.to_le_bytes());
        mem.write_at_ipa(rx_ring, &desc).unwrap();
        mem.write_at_ipa(rx_ring + 0x1004, &0u16.to_le_bytes())
            .unwrap();
        mem.write_at_ipa(rx_ring + 0x1002, &1u16.to_le_bytes())
            .unwrap();

        let mut arp = Vec::with_capacity(42);
        arp.extend_from_slice(&[0xff; 6]);
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&0x0806u16.to_be_bytes());
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&0x0800u16.to_be_bytes());
        arp.push(6);
        arp.push(4);
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&GUEST_IP.octets());
        arp.extend_from_slice(&[0; 6]);
        arp.extend_from_slice(&GATEWAY_IP.octets());
        net.nat.as_mut().unwrap().handle_guest_tx(&arp);
        assert!(net.has_pending_work());

        net.poll_backend(&mem).unwrap();
        assert!(!net.nat.as_ref().unwrap().has_rx_frames());
        let mut used_len = [0u8; 4];
        mem.read_at_ipa(rx_ring + 0x2008, &mut used_len).unwrap();
        assert_eq!(u32::from_le_bytes(used_len), 0);
    }
}
