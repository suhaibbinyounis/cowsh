pub mod control;
pub mod net_nat;
pub mod pl011;
pub mod virtio_blk;
pub mod virtio_net;
pub mod virtio_queue;
pub mod virtio_vsock;

use std::io;

use cowsh_hv::Gic;

use crate::layout::{
    UART0_BASE, UART0_INTID, UART0_SIZE, UART1_BASE, UART1_INTID, UART1_SIZE, VIRTIO_BLK_BASE,
    VIRTIO_BLK_INTID, VIRTIO_BLK_SIZE, VIRTIO_NET_BASE, VIRTIO_NET_INTID, VIRTIO_NET_SIZE,
    VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_INTID, VIRTIO_VSOCK_SIZE,
};
use crate::memory::GuestMemory;
use control::ControlUart;
use pl011::{Pl011, Pl011State};
use virtio_blk::{VirtioBlk, VirtioBlkSnapshot};
use virtio_net::{VirtioNet, VirtioNetSnapshot};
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
    uart0_irq_level: bool,
    uart1_irq_level: bool,
    vsock_irq_level: bool,
    blk_irq_level: bool,
    net_irq_level: bool,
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
            uart0_irq_level: false,
            uart1_irq_level: false,
            vsock_irq_level: false,
            blk_irq_level: false,
            net_irq_level: false,
        }
    }

    pub fn read(&mut self, ipa: u64, size: usize) -> u64 {
        if (UART0_BASE..UART0_BASE + UART0_SIZE).contains(&ipa) {
            self.uart0.read(ipa - UART0_BASE, size)
        } else if (UART1_BASE..UART1_BASE + UART1_SIZE).contains(&ipa) {
            self.uart1.uart.read(ipa - UART1_BASE, size)
        } else if (VIRTIO_VSOCK_BASE..VIRTIO_VSOCK_BASE + VIRTIO_VSOCK_SIZE).contains(&ipa) {
            self.vsock.read(ipa - VIRTIO_VSOCK_BASE, size)
        } else if (VIRTIO_BLK_BASE..VIRTIO_BLK_BASE + VIRTIO_BLK_SIZE).contains(&ipa) {
            self.blk.read(ipa - VIRTIO_BLK_BASE, size)
        } else if (VIRTIO_NET_BASE..VIRTIO_NET_BASE + VIRTIO_NET_SIZE).contains(&ipa) {
            self.net.read(ipa - VIRTIO_NET_BASE, size)
        } else {
            0
        }
    }

    pub fn write(&mut self, ipa: u64, size: usize, value: u64) {
        if (UART0_BASE..UART0_BASE + UART0_SIZE).contains(&ipa) {
            self.uart0.write(ipa - UART0_BASE, size, value);
        } else if (UART1_BASE..UART1_BASE + UART1_SIZE).contains(&ipa) {
            self.uart1.uart.write(ipa - UART1_BASE, size, value);
        } else if (VIRTIO_VSOCK_BASE..VIRTIO_VSOCK_BASE + VIRTIO_VSOCK_SIZE).contains(&ipa) {
            self.vsock.write(ipa - VIRTIO_VSOCK_BASE, size, value);
        } else if (VIRTIO_BLK_BASE..VIRTIO_BLK_BASE + VIRTIO_BLK_SIZE).contains(&ipa) {
            self.blk.write(ipa - VIRTIO_BLK_BASE, size, value);
        } else if (VIRTIO_NET_BASE..VIRTIO_NET_BASE + VIRTIO_NET_SIZE).contains(&ipa) {
            self.net.write(ipa - VIRTIO_NET_BASE, size, value);
        }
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
        Ok(())
    }

    pub fn force_sync_irqs(&mut self, gic: &Gic) -> Result<(), cowsh_hv::HvError> {
        self.uart0_irq_level = self.uart0.irq_pending();
        gic.set_spi(UART0_INTID, self.uart0_irq_level)?;
        self.uart1_irq_level = self.uart1.uart.irq_pending();
        gic.set_spi(UART1_INTID, self.uart1_irq_level)?;
        self.vsock_irq_level = self.vsock.irq_pending();
        gic.set_spi(VIRTIO_VSOCK_INTID, self.vsock_irq_level)?;
        self.blk_irq_level = self.blk.irq_pending();
        gic.set_spi(VIRTIO_BLK_INTID, self.blk_irq_level)?;
        self.net_irq_level = self.net.irq_pending();
        gic.set_spi(VIRTIO_NET_INTID, self.net_irq_level)?;
        Ok(())
    }

    pub fn any_irq_pending(&self) -> bool {
        self.uart0.irq_pending()
            || self.uart1.uart.irq_pending()
            || self.vsock.irq_pending()
            || self.blk.irq_pending()
            || self.net.irq_pending()
    }

    pub fn restore_state(
        &mut self,
        uart0: Pl011State,
        uart1: Pl011State,
        vsock: Option<&VirtioVsockSnapshot>,
        blk: Option<&VirtioBlkSnapshot>,
        net: Option<&VirtioNetSnapshot>,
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
    }
}
