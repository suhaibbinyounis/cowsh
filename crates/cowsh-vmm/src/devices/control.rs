use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use crate::devices::pl011::Pl011;
use crate::protocol::{
    EXIT_MAGIC, ExitPacket, FREEZE_MAGIC, MAILBOX_EXIT_DOORBELL, MAILBOX_MAGIC, VSOCK_MAGIC,
};

#[derive(Default)]
struct ControlEvents {
    buf: Vec<u8>,
    freeze_requested: bool,
    vsock_ready: bool,
    mailbox_active: bool,
    mailbox_ipa: Option<u64>,
    mailbox_exit_signaled: bool,
    exit_code: Option<i32>,
}

struct ControlSink {
    events: Arc<Mutex<ControlEvents>>,
}

impl Write for ControlSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut guard = self.events.lock().unwrap();
        guard.buf.extend_from_slice(data);

        if guard.mailbox_active
            && data == [MAILBOX_EXIT_DOORBELL]
            && !guard.buf.ends_with(&EXIT_MAGIC[..6])
        {
            guard.mailbox_exit_signaled = true;
            guard.buf.clear();
        } else if guard.buf.ends_with(FREEZE_MAGIC) {
            let prefix_len = guard.buf.len() - FREEZE_MAGIC.len();
            let vsock_ready = rfind_subslice(&guard.buf[..prefix_len], VSOCK_MAGIC).is_some();
            let mailbox_ipa =
                rfind_subslice(&guard.buf[..prefix_len], MAILBOX_MAGIC).and_then(|pos| {
                    let ipa_start = pos + MAILBOX_MAGIC.len();
                    if ipa_start + 8 <= prefix_len {
                        let ipa_bytes: [u8; 8] =
                            guard.buf[ipa_start..ipa_start + 8].try_into().unwrap();
                        Some(u64::from_le_bytes(ipa_bytes))
                    } else {
                        None
                    }
                });
            if vsock_ready {
                guard.vsock_ready = true;
            }
            if let Some(ipa) = mailbox_ipa {
                guard.mailbox_ipa = Some(ipa);
            }
            guard.freeze_requested = true;
            guard.buf.clear();
        } else {
            while let Some(pos) = find_subslice(&guard.buf, EXIT_MAGIC) {
                if guard.buf.len() < pos + ExitPacket::SIZE {
                    break;
                }
                let slice: [u8; ExitPacket::SIZE] =
                    guard.buf[pos..pos + ExitPacket::SIZE].try_into().unwrap();
                if let Ok(pkt) = ExitPacket::decode(&slice) {
                    guard.exit_code = Some(pkt.exit_code);
                    guard.buf.drain(..pos + ExitPacket::SIZE);
                    break;
                }
                // Advance past corrupt magic so a subsequent valid ExitPacket is still decoded.
                guard.buf.drain(..pos + 1);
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

    pub fn vsock_ready(&self) -> bool {
        self.events.lock().unwrap().vsock_ready
    }

    pub fn mailbox_ipa(&self) -> Option<u64> {
        self.events.lock().unwrap().mailbox_ipa
    }

    pub fn set_mailbox_active(&self, active: bool) {
        self.events.lock().unwrap().mailbox_active = active;
    }

    pub fn exit_signaled(&self) -> bool {
        let guard = self.events.lock().unwrap();
        guard.exit_code.is_some() || guard.mailbox_exit_signaled
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.events.lock().unwrap().exit_code
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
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

    #[test]
    fn parses_optional_mailbox_ipa_before_freeze() {
        let mut ctl = ControlUart::new();
        let ipa: u64 = 0x4123_4000;
        for &b in MAILBOX_MAGIC {
            ctl.uart.write(0x000, 4, u64::from(b));
        }
        for b in ipa.to_le_bytes() {
            ctl.uart.write(0x000, 4, u64::from(b));
        }
        for &b in VSOCK_MAGIC {
            ctl.uart.write(0x000, 4, u64::from(b));
        }
        for &b in FREEZE_MAGIC {
            ctl.uart.write(0x000, 4, u64::from(b));
        }
        assert!(ctl.take_freeze_requested());
        assert_eq!(ctl.mailbox_ipa(), Some(ipa));
        assert!(ctl.vsock_ready());
    }

    #[test]
    fn skips_corrupt_exit_magic_and_ignores_embedded_doorbell() {
        let mut ctl = ControlUart::new();
        ctl.set_mailbox_active(true);

        // Multi-byte write containing 'E' must not trigger mailbox exit doorbell.
        ctl.uart.write(0x000, 4, b'C' as u64);
        ctl.uart.write(0x000, 4, b'O' as u64);
        ctl.uart.write(0x000, 4, b'W' as u64);
        ctl.uart.write(0x000, 4, b'S' as u64);
        ctl.uart.write(0x000, 4, b'H' as u64);
        ctl.uart.write(0x000, 4, b'E' as u64);
        assert!(!ctl.exit_signaled());

        // Corrupt packet followed by a valid ExitPacket must still yield exit code.
        let mut stream = Vec::new();
        stream.extend_from_slice(EXIT_MAGIC);
        stream.extend_from_slice(&[0u8; ExitPacket::SIZE - EXIT_MAGIC.len()]);
        stream.extend_from_slice(&ExitPacket { exit_code: 19 }.encode());
        for b in stream {
            ctl.uart.write(0x000, 4, u64::from(b));
        }
        assert_eq!(ctl.exit_code(), Some(19));

        // Standalone 'E' byte after clearing triggers mailbox exit doorbell.
        let ctl2 = ControlUart::new();
        ctl2.set_mailbox_active(true);
        let mut sink = ControlSink {
            events: Arc::clone(&ctl2.events),
        };
        sink.write_all(b"HELLO").unwrap();
        assert!(!ctl2.exit_signaled());
        sink.write_all(b"E").unwrap();
        assert!(ctl2.exit_signaled());
    }
}
