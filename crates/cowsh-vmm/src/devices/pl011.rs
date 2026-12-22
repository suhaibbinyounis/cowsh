use std::collections::VecDeque;
use std::io::Write;

use crate::devices::MmioDevice;

const UARTDR: u64 = 0x000;
const UARTRSR_ECR: u64 = 0x004;
const UARTFR: u64 = 0x018;
const UARTILPR: u64 = 0x020;
const UARTIBRD: u64 = 0x024;
const UARTFBRD: u64 = 0x028;
const UARTLCR_H: u64 = 0x02C;
const UARTCR: u64 = 0x030;
const UARTIFLS: u64 = 0x034;
const UARTIMSC: u64 = 0x038;
const UARTRIS: u64 = 0x03C;
const UARTMIS: u64 = 0x040;
const UARTICR: u64 = 0x044;
const UARTDMACR: u64 = 0x048;

// Flag Register bits
const FR_RXFE: u32 = 1 << 4;
const FR_TXFE: u32 = 1 << 7;

// Interrupt bits
const INT_RX: u32 = 1 << 4;
const INT_TX: u32 = 1 << 5;
const INT_RT: u32 = 1 << 6;

pub const MAX_RX_QUEUE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pl011State {
    pub ilpr: u32,
    pub ibrd: u32,
    pub fbrd: u32,
    pub lcr_h: u32,
    pub cr: u32,
    pub ifls: u32,
    pub imsc: u32,
    pub ris: u32,
    pub dmacr: u32,
}

impl Default for Pl011State {
    fn default() -> Self {
        Self {
            ilpr: 0,
            ibrd: 0,
            fbrd: 0,
            lcr_h: 0,
            cr: 0x0301, // UARTEN | TXE | RXE
            ifls: 0x12,
            imsc: 0,
            ris: 0,
            dmacr: 0,
        }
    }
}

pub struct Pl011 {
    state: Pl011State,
    rx_queue: VecDeque<u8>,
    sink: Box<dyn Write + Send>,
    muted: bool,
}

impl Pl011 {
    pub fn new(sink: Box<dyn Write + Send>) -> Self {
        Self {
            state: Pl011State::default(),
            rx_queue: VecDeque::with_capacity(4096),
            sink,
            muted: false,
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        if muted && !self.muted {
            let _ = self.sink.flush();
        }
        self.muted = muted;
    }

    pub fn set_sink(&mut self, mut sink: Box<dyn Write + Send>) {
        let _ = self.sink.flush();
        let _ = sink.flush();
        self.sink = sink;
    }

    pub fn replace_sink(&mut self, sink: Box<dyn Write + Send>) -> Box<dyn Write + Send> {
        let _ = self.sink.flush();
        std::mem::replace(&mut self.sink, sink)
    }

    pub fn push_rx(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let avail = MAX_RX_QUEUE_BYTES.saturating_sub(self.rx_queue.len());
        if avail == 0 {
            return;
        }
        let take = bytes.len().min(avail);
        self.rx_queue.extend(&bytes[..take]);
        self.state.ris |= INT_RX | INT_RT;
    }

    pub fn irq_pending(&self) -> bool {
        (self.state.ris & self.state.imsc) != 0
    }

    pub fn rx_len(&self) -> usize {
        self.rx_queue.len()
    }

    pub fn rx_irq_enabled(&self) -> bool {
        (self.state.imsc & (INT_RX | INT_RT)) != 0
    }

    pub fn snapshot(&self) -> Pl011State {
        self.state
    }

    pub fn restore(&mut self, mut state: Pl011State) {
        if self.rx_queue.is_empty() {
            state.ris &= !(INT_RX | INT_RT);
        }
        self.state = state;
    }

    pub fn flush_tx(&mut self) {
        let _ = self.sink.flush();
    }
}

impl MmioDevice for Pl011 {
    fn read(&mut self, offset: u64, _size: usize) -> u64 {
        let val = match offset {
            UARTDR => {
                let byte = self.rx_queue.pop_front().unwrap_or(0) as u32;
                if self.rx_queue.is_empty() {
                    self.state.ris &= !(INT_RX | INT_RT);
                }
                byte
            }
            UARTRSR_ECR => 0,
            UARTFR => {
                let mut fr = FR_TXFE;
                if self.rx_queue.is_empty() {
                    fr |= FR_RXFE;
                }
                fr
            }
            UARTILPR => self.state.ilpr,
            UARTIBRD => self.state.ibrd,
            UARTFBRD => self.state.fbrd,
            UARTLCR_H => self.state.lcr_h,
            UARTCR => self.state.cr,
            UARTIFLS => self.state.ifls,
            UARTIMSC => self.state.imsc,
            UARTRIS => self.state.ris,
            UARTMIS => self.state.ris & self.state.imsc,
            UARTDMACR => self.state.dmacr,
            // ARM AMBA PL011 r1p4 Peripheral ID + PrimeCell ID
            0xFE0 => 0x11,
            0xFE4 => 0x10,
            0xFE8 => 0x14,
            0xFEC => 0x00,
            0xFF0 => 0x0D,
            0xFF4 => 0xF0,
            0xFF8 => 0x05,
            0xFFC => 0xB1,
            _ => 0,
        };
        val as u64
    }

    fn write(&mut self, offset: u64, _size: usize, value: u64) {
        let v = value as u32;
        match offset {
            UARTDR => {
                let byte = (v & 0xff) as u8;
                if !self.muted {
                    let _ = self.sink.write_all(&[byte]);
                    if byte == b'\n' {
                        let _ = self.sink.flush();
                    }
                }
                if (self.state.imsc & INT_TX) != 0 {
                    self.state.ris |= INT_TX;
                }
            }
            UARTRSR_ECR => {}
            UARTILPR => self.state.ilpr = v,
            UARTIBRD => self.state.ibrd = v & 0xffff,
            UARTFBRD => self.state.fbrd = v & 0x3f,
            UARTLCR_H => self.state.lcr_h = v,
            UARTCR => self.state.cr = v,
            UARTIFLS => self.state.ifls = v,
            UARTIMSC => {
                let newly_enabled_tx = ((self.state.imsc ^ v) & v & INT_TX) != 0;
                self.state.imsc = v;
                if newly_enabled_tx {
                    self.state.ris |= INT_TX;
                }
            }
            UARTICR => {
                self.state.ris &= !(v & 0x7ff);
                // Re-assert RX timeout interrupt if unread RX bytes remain so Linux drains FIFO.
                if !self.rx_queue.is_empty() {
                    self.state.ris |= INT_RT;
                }
            }
            UARTDMACR => self.state.dmacr = v,
            _ => {}
        }
    }
}
