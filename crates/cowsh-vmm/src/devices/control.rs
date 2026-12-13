use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use crate::devices::pl011::Pl011;
use crate::protocol::{EXIT_MAGIC, ExitPacket, FREEZE_MAGIC};

#[derive(Default)]
struct ControlEvents {
    buf: Vec<u8>,
    freeze_requested: bool,
    exit_code: Option<i32>,
}

struct ControlSink {
    events: Arc<Mutex<ControlEvents>>,
}

impl Write for ControlSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut guard = self.events.lock().unwrap();
        guard.buf.extend_from_slice(data);

        if guard.buf.ends_with(FREEZE_MAGIC) {
            guard.freeze_requested = true;
            guard.buf.clear();
        } else if let Some(pos) = find_subslice(&guard.buf, EXIT_MAGIC)
            && guard.buf.len() >= pos + ExitPacket::SIZE
        {
            let slice: [u8; ExitPacket::SIZE] =
                guard.buf[pos..pos + ExitPacket::SIZE].try_into().unwrap();
            if let Ok(pkt) = ExitPacket::decode(&slice) {
                guard.exit_code = Some(pkt.exit_code);
                guard.buf.drain(..pos + ExitPacket::SIZE);
            }
        }

        if guard.buf.len() > 4096 {
            let drain_to = guard.buf.len() - 64;
            guard.buf.drain(..drain_to);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct ControlUart {
    pub uart: Pl011,
    events: Arc<Mutex<ControlEvents>>,
}

impl Default for ControlUart {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlUart {
    pub fn new() -> Self {
        let events = Arc::new(Mutex::new(ControlEvents::default()));
        let sink = Box::new(ControlSink {
            events: Arc::clone(&events),
        });
        Self {
            uart: Pl011::new(sink),
            events,
        }
    }

    pub fn take_freeze_requested(&self) -> bool {
        let mut guard = self.events.lock().unwrap();
        let flag = guard.freeze_requested;
        guard.freeze_requested = false;
        flag
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.events.lock().unwrap().exit_code
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::MmioDevice;

    #[test]
    fn detects_freeze_and_exit_packets() {
        let mut ctl = ControlUart::new();
        for &b in FREEZE_MAGIC {
            ctl.uart.write(0x000, 4, b as u64);
        }
        assert!(ctl.take_freeze_requested());
        assert!(!ctl.take_freeze_requested());

        let pkt = ExitPacket { exit_code: 7 }.encode();
        for &b in &pkt {
            ctl.uart.write(0x000, 4, b as u64);
        }
        assert_eq!(ctl.exit_code(), Some(7));
    }
}
