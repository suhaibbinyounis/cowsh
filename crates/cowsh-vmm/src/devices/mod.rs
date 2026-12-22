pub mod control;
pub mod net_nat;
pub mod pl011;
pub mod virtio_blk;
pub mod virtio_fs;
pub mod virtio_net;
pub mod virtio_queue;
pub mod virtio_snd;
pub mod virtio_vsock;

use std::io;

use cowsh_hv::Gic;

use crate::layout::{
    UART0_BASE, UART0_INTID, UART0_SIZE, UART1_BASE, UART1_INTID, UART1_SIZE, VIRTIO_BLK_BASE,
    VIRTIO_BLK_INTID, VIRTIO_BLK_SIZE, VIRTIO_FS_BASE, VIRTIO_FS_INTID, VIRTIO_FS_SIZE,
    VIRTIO_NET_BASE, VIRTIO_NET_INTID, VIRTIO_NET_SIZE, VIRTIO_SND_BASE, VIRTIO_SND_INTID,
    VIRTIO_SND_SIZE, VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_INTID, VIRTIO_VSOCK_SIZE,
};
use crate::memory::GuestMemory;
use control::ControlUart;
use pl011::{Pl011, Pl011State};
use virtio_blk::{VirtioBlk, VirtioBlkSnapshot};
use virtio_fs::{VirtioFs, VirtioFsSnapshot};
use virtio_net::{VirtioNet, VirtioNetSnapshot};
use virtio_snd::{VirtioSnd, VirtioSndSnapshot};
use virtio_vsock::{VirtioVsock, VirtioVsockSnapshot};

pub trait MmioDevice {
    fn read(&mut self, offset: u64, size: usize) -> u64;
    fn write(&mut self, offset: u64, size: usize, value: u64);
}

pub struct DeviceBus {
    pub uart0: Pl011,
    pub uart1: ControlUart,
    pub vsock: VirtioVsock,
    pub blk: VirtioBlk,
    pub net: VirtioNet,
    pub fs: VirtioFs,
    pub snd: VirtioSnd,
    uart0_irq_level: bool,
    uart1_irq_level: bool,
    vsock_irq_level: bool,
    blk_irq_level: bool,
    net_irq_level: bool,
    fs_irq_level: bool,
    snd_irq_level: bool,
}

impl DeviceBus {
    pub fn new(
        uart0_sink: Box<dyn std::io::Write + Send>,
        vsock_stdout: Box<dyn std::io::Write + Send>,
        vsock_stderr: Box<dyn std::io::Write + Send>,
    ) -> Self {
        Self {
            uart0: Pl011::new(uart0_sink),
            uart1: ControlUart::new(),
            vsock: VirtioVsock::new(vsock_stdout, vsock_stderr),
            blk: VirtioBlk::new(),
            net: VirtioNet::new(),
            fs: VirtioFs::new(),
            snd: VirtioSnd::new(),
            uart0_irq_level: false,
            uart1_irq_level: false,
            vsock_irq_level: false,
            blk_irq_level: false,
            net_irq_level: false,
            fs_irq_level: false,
            snd_irq_level: false,
        }
    }

    pub fn try_read(&mut self, ipa: u64, size: usize) -> Option<u64> {
        let end = size
            .checked_sub(1)
            .and_then(|d| ipa.checked_add(d as u64))?;
        if ipa >= UART0_BASE && end < UART0_BASE + UART0_SIZE {
            Some(self.uart0.read(ipa - UART0_BASE, size))
        } else if ipa >= UART1_BASE && end < UART1_BASE + UART1_SIZE {
            Some(self.uart1.uart.read(ipa - UART1_BASE, size))
        } else if ipa >= VIRTIO_VSOCK_BASE && end < VIRTIO_VSOCK_BASE + VIRTIO_VSOCK_SIZE {
            Some(self.vsock.read(ipa - VIRTIO_VSOCK_BASE, size))
        } else if ipa >= VIRTIO_BLK_BASE && end < VIRTIO_BLK_BASE + VIRTIO_BLK_SIZE {
            Some(self.blk.read(ipa - VIRTIO_BLK_BASE, size))
        } else if ipa >= VIRTIO_NET_BASE && end < VIRTIO_NET_BASE + VIRTIO_NET_SIZE {
            Some(self.net.read(ipa - VIRTIO_NET_BASE, size))
        } else if ipa >= VIRTIO_FS_BASE && end < VIRTIO_FS_BASE + VIRTIO_FS_SIZE {
            Some(self.fs.read(ipa - VIRTIO_FS_BASE, size))
        } else if ipa >= VIRTIO_SND_BASE && end < VIRTIO_SND_BASE + VIRTIO_SND_SIZE {
            Some(self.snd.read(ipa - VIRTIO_SND_BASE, size))
        } else {
            None
        }
    }

    pub fn try_write(&mut self, ipa: u64, size: usize, value: u64) -> bool {
        let Some(end) = size.checked_sub(1).and_then(|d| ipa.checked_add(d as u64)) else {
            return false;
        };
        if ipa >= UART0_BASE && end < UART0_BASE + UART0_SIZE {
            self.uart0.write(ipa - UART0_BASE, size, value);
            true
        } else if ipa >= UART1_BASE && end < UART1_BASE + UART1_SIZE {
            self.uart1.uart.write(ipa - UART1_BASE, size, value);
            true
        } else if ipa >= VIRTIO_VSOCK_BASE && end < VIRTIO_VSOCK_BASE + VIRTIO_VSOCK_SIZE {
            self.vsock.write(ipa - VIRTIO_VSOCK_BASE, size, value);
            true
        } else if ipa >= VIRTIO_BLK_BASE && end < VIRTIO_BLK_BASE + VIRTIO_BLK_SIZE {
            self.blk.write(ipa - VIRTIO_BLK_BASE, size, value);
            true
        } else if ipa >= VIRTIO_NET_BASE && end < VIRTIO_NET_BASE + VIRTIO_NET_SIZE {
            self.net.write(ipa - VIRTIO_NET_BASE, size, value);
            true
        } else if ipa >= VIRTIO_FS_BASE && end < VIRTIO_FS_BASE + VIRTIO_FS_SIZE {
            self.fs.write(ipa - VIRTIO_FS_BASE, size, value);
            true
        } else if ipa >= VIRTIO_SND_BASE && end < VIRTIO_SND_BASE + VIRTIO_SND_SIZE {
            self.snd.write(ipa - VIRTIO_SND_BASE, size, value);
            true
        } else {
            false
        }
    }

    pub fn read(&mut self, ipa: u64, size: usize) -> u64 {
        self.try_read(ipa, size).unwrap_or(0)
    }

    pub fn write(&mut self, ipa: u64, size: usize, value: u64) {
        let _ = self.try_write(ipa, size, value);
    }

    pub fn process_virtio(&mut self, mem: &GuestMemory) -> io::Result<()> {
        if self.vsock.has_pending_work() {
            self.vsock.process(mem)?;
        }
        if self.blk.has_pending_work() {
            self.blk.process(mem)?;
        }
        if self.net.has_pending_work() {
            self.net.process(mem)?;
        }
        if self.fs.has_pending_work() {
            self.fs.process(mem)?;
        }
        if self.snd.has_pending_work() {
            self.snd.process(mem)?;
        }
        Ok(())
    }

    pub fn sync_irqs(&mut self, gic: &Gic) -> Result<(), cowsh_hv::HvError> {
        let lvl0 = self.uart0.irq_pending();
        if lvl0 != self.uart0_irq_level {
            gic.set_spi(UART0_INTID, lvl0)?;
            self.uart0_irq_level = lvl0;
        }
        let lvl1 = self.uart1.uart.irq_pending();
        if lvl1 != self.uart1_irq_level {
            gic.set_spi(UART1_INTID, lvl1)?;
            self.uart1_irq_level = lvl1;
        }
        let lvl_vs = self.vsock.irq_pending();
        if lvl_vs != self.vsock_irq_level {
            gic.set_spi(VIRTIO_VSOCK_INTID, lvl_vs)?;
            self.vsock_irq_level = lvl_vs;
        }
        let lvl_blk = self.blk.irq_pending();
        if lvl_blk != self.blk_irq_level {
            gic.set_spi(VIRTIO_BLK_INTID, lvl_blk)?;
            self.blk_irq_level = lvl_blk;
        }
        let lvl_net = self.net.irq_pending();
        if lvl_net != self.net_irq_level {
            gic.set_spi(VIRTIO_NET_INTID, lvl_net)?;
            self.net_irq_level = lvl_net;
        }
        let lvl_fs = self.fs.irq_pending();
        if lvl_fs != self.fs_irq_level {
            gic.set_spi(VIRTIO_FS_INTID, lvl_fs)?;
            self.fs_irq_level = lvl_fs;
        }
        let lvl_snd = self.snd.irq_pending();
        if lvl_snd != self.snd_irq_level {
            gic.set_spi(VIRTIO_SND_INTID, lvl_snd)?;
            self.snd_irq_level = lvl_snd;
        }
        Ok(())
    }

    pub fn force_sync_irqs(&mut self, gic: &Gic) -> Result<(), cowsh_hv::HvError> {
        let lvl0 = self.uart0.irq_pending();
        gic.set_spi(UART0_INTID, lvl0)?;
        self.uart0_irq_level = lvl0;

        let lvl1 = self.uart1.uart.irq_pending();
        gic.set_spi(UART1_INTID, lvl1)?;
        self.uart1_irq_level = lvl1;

        let lvl_vs = self.vsock.irq_pending();
        gic.set_spi(VIRTIO_VSOCK_INTID, lvl_vs)?;
        self.vsock_irq_level = lvl_vs;

        let lvl_blk = self.blk.irq_pending();
        gic.set_spi(VIRTIO_BLK_INTID, lvl_blk)?;
        self.blk_irq_level = lvl_blk;

        let lvl_net = self.net.irq_pending();
        gic.set_spi(VIRTIO_NET_INTID, lvl_net)?;
        self.net_irq_level = lvl_net;

        let lvl_fs = self.fs.irq_pending();
        gic.set_spi(VIRTIO_FS_INTID, lvl_fs)?;
        self.fs_irq_level = lvl_fs;

        let lvl_snd = self.snd.irq_pending();
        gic.set_spi(VIRTIO_SND_INTID, lvl_snd)?;
        self.snd_irq_level = lvl_snd;
        Ok(())
    }

    pub fn any_irq_pending(&self) -> bool {
        self.uart0.irq_pending()
            || self.uart1.uart.irq_pending()
            || self.vsock.irq_pending()
            || self.blk.irq_pending()
            || self.net.irq_pending()
            || self.fs.irq_pending()
            || self.snd.irq_pending()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn restore_state(
        &mut self,
        uart0: Pl011State,
        uart1: Pl011State,
        vsock: Option<&VirtioVsockSnapshot>,
        blk: Option<&VirtioBlkSnapshot>,
        net: Option<&VirtioNetSnapshot>,
        fs: Option<&VirtioFsSnapshot>,
        snd: Option<&VirtioSndSnapshot>,
    ) {
        self.uart0.restore(uart0);
        self.uart1.uart.restore(uart1);
        if let Some(vs) = vsock {
            self.vsock.restore(vs);
        } else {
            self.vsock.reset_device();
        }
        if let Some(b) = blk {
            self.blk.restore(b);
        } else {
            self.blk.reset_device();
        }
        if let Some(n) = net {
            self.net.restore(n);
        } else {
            self.net.reset_device();
        }
        if let Some(f) = fs {
            self.fs.restore(f);
        } else {
            self.fs.disable();
        }
        if let Some(s) = snd {
            self.snd.restore(s);
        } else {
            self.snd.disable();
        }
        self.uart0_irq_level = false;
        self.uart1_irq_level = false;
        self.vsock_irq_level = false;
        self.blk_irq_level = false;
        self.net_irq_level = false;
        self.fs_irq_level = false;
        self.snd_irq_level = false;
    }
}
