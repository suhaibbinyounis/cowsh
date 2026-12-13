use std::io::{self, Read, Write};

pub const FREEZE_MAGIC: &[u8; 8] = b"COWSHFRZ";
pub const MAILBOX_MAGIC: &[u8; 8] = b"COWSHMB1";
pub const MAILBOX_DOORBELL: u8 = b'M';
pub const MAILBOX_EXIT_DOORBELL: u8 = b'E';
pub const MAILBOX_WAKE_OFFSET: usize = 64;
const WAKE_MAGIC: &[u8; 8] = b"COWSHWK1";
const EXIT_MAGIC: &[u8; 8] = b"COWSHEX1";
const MAX_PACKET_SIZE: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub struct WakePacket {
    pub entropy: [u8; 64],
    pub unix_sec: i64,
    pub unix_nsec: u32,
    pub mode: u8,
    pub rows: u16,
    pub cols: u16,
    pub command: String,
    pub env: Vec<String>,
}

impl WakePacket {
    pub fn read_from_with_first(reader: &mut impl Read, first: u8) -> io::Result<Self> {
        let mut header = [0u8; 12];
        header[0] = first;
        reader.read_exact(&mut header[1..])?;
        if &header[..8] != WAKE_MAGIC {
            return Err(invalid("wake packet magic mismatch"));
        }
        let payload_len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if payload_len > MAX_PACKET_SIZE {
            return Err(invalid("wake packet exceeds size limit"));
        }
        let mut body_and_crc = vec![0u8; payload_len + 4];
        reader.read_exact(&mut body_and_crc)?;
        let mut full = Vec::with_capacity(12 + body_and_crc.len());
        full.extend_from_slice(&header);
        full.extend_from_slice(&body_and_crc);
        Self::decode_slice(&full)
    }

    pub fn decode_slice(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 16 {
            return Err(invalid("wake packet shorter than header"));
        }
        if &bytes[..8] != WAKE_MAGIC {
            return Err(invalid("wake packet magic mismatch"));
        }
        let payload_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if payload_len > MAX_PACKET_SIZE {
            return Err(invalid("wake packet exceeds size limit"));
        }
        let total = 12usize
            .checked_add(payload_len)
            .and_then(|v| v.checked_add(4))
            .ok_or_else(|| invalid("wake packet length overflow"))?;
        if bytes.len() < total {
            return Err(invalid("truncated wake packet"));
        }
        let full = &bytes[..total];
        let crc_at = total - 4;
        let expected = u32::from_le_bytes(full[crc_at..].try_into().unwrap());
        if crc32(&full[..crc_at]) != expected {
            return Err(invalid("wake packet CRC32 mismatch"));
        }
        let mut c = Cursor::new(&full[12..crc_at]);
        let mut entropy = [0u8; 64];
        entropy.copy_from_slice(c.take(64)?);
        let unix_sec = c.i64()?;
        let unix_nsec = c.u32()?;
        if unix_nsec >= 1_000_000_000 {
            return Err(invalid("wake packet nanoseconds out of range"));
        }
        let mode = c.u8()?;
        if mode > 1 {
            return Err(invalid("unknown wake mode"));
        }
        let rows = c.u16()?;
        let cols = c.u16()?;
        let command = c.string()?;
        let env_count = c.u32()? as usize;
        if env_count > 65_536 {
            return Err(invalid("wake packet has too many environment entries"));
        }
        let mut env = Vec::with_capacity(env_count);
        for _ in 0..env_count {
            env.push(c.string()?);
        }
        if !c.is_empty() {
            return Err(invalid("wake packet has trailing data"));
        }
        Ok(Self {
            entropy,
            unix_sec,
            unix_nsec,
            mode,
            rows,
            cols,
            command,
            env,
        })
    }
}

pub fn encode_exit(code: i32) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(EXIT_MAGIC);
    bytes[8..12].copy_from_slice(&code.to_le_bytes());
    let checksum = crc32(&bytes[..12]);
    bytes[12..].copy_from_slice(&checksum.to_le_bytes());
    bytes
}

pub fn write_exit(writer: &mut impl Write, code: i32) -> io::Result<()> {
    let bytes = encode_exit(code);
    writer.write_all(&bytes)?;
    writer.flush()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or_else(|| invalid("wake packet offset overflow"))?;
        if end > self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated wake packet",
            ));
        }
        let part = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(part)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> io::Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn string(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}
