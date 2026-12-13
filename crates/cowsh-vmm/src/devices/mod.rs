pub mod control;
pub mod pl011;

use cowsh_hv::Gic;

use crate::layout::{UART0_BASE, UART0_INTID, UART0_SIZE, UART1_BASE, UART1_INTID, UART1_SIZE};
use control::ControlUart;
use pl011::{Pl011, Pl011State};

pub trait MmioDevice {
    fn read(&mut self, offset: u64, size: usize) -> u64;
    fn write(&mut self, offset: u64, size: usize, value: u64);
}

pub struct DeviceBus {
    pub uart0: Pl011,
    pub uart1: ControlUart,
    uart0_irq_level: bool,
    uart1_irq_level: bool,
}

impl DeviceBus {
    pub fn new(uart0_sink: Box<dyn std::io::Write + Send>) -> Self {
        Self {
            uart0: Pl011::new(uart0_sink),
            uart1: ControlUart::new(),
            uart0_irq_level: false,
            uart1_irq_level: false,
        }
    }

    pub fn read(&mut self, ipa: u64, size: usize) -> u64 {
        if (UART0_BASE..UART0_BASE + UART0_SIZE).contains(&ipa) {
            self.uart0.read(ipa - UART0_BASE, size)
        } else if (UART1_BASE..UART1_BASE + UART1_SIZE).contains(&ipa) {
            self.uart1.uart.read(ipa - UART1_BASE, size)
        } else {
            0
        }
    }

    pub fn write(&mut self, ipa: u64, size: usize, value: u64) {
        if (UART0_BASE..UART0_BASE + UART0_SIZE).contains(&ipa) {
            self.uart0.write(ipa - UART0_BASE, size, value);
        } else if (UART1_BASE..UART1_BASE + UART1_SIZE).contains(&ipa) {
            self.uart1.uart.write(ipa - UART1_BASE, size, value);
        }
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
        Ok(())
    }

    pub fn force_sync_irqs(&mut self, gic: &Gic) -> Result<(), cowsh_hv::HvError> {
        self.uart0_irq_level = self.uart0.irq_pending();
        gic.set_spi(UART0_INTID, self.uart0_irq_level)?;
        self.uart1_irq_level = self.uart1.uart.irq_pending();
        gic.set_spi(UART1_INTID, self.uart1_irq_level)?;
        Ok(())
    }

    pub fn any_irq_pending(&self) -> bool {
        self.uart0.irq_pending() || self.uart1.uart.irq_pending()
    }

    pub fn restore_uart_state(&mut self, uart0: Pl011State, uart1: Pl011State) {
        self.uart0.restore(uart0);
        self.uart1.uart.restore(uart1);
    }
}
