use std::io;

pub const FREEZE_MAGIC: &[u8; 8] = b"COWSHFRZ";
pub const VSOCK_MAGIC: &[u8; 8] = b"COWSHVS1";
pub const MAILBOX_MAGIC: &[u8; 8] = b"COWSHMB1";
pub const MAILBOX_DOORBELL: u8 = b'M';
pub const MAILBOX_EXIT_DOORBELL: u8 = b'E';
pub const MAILBOX_WAKE_OFFSET: usize = 64;
pub const MAILBOX_PAGE_SIZE: usize = 4096;
pub const MAILBOX_MAX_WAKE_BYTES: usize = MAILBOX_PAGE_SIZE - MAILBOX_WAKE_OFFSET;
pub const WAKE_MAGIC: &[u8; 8] = b"COWSHWK1";
pub const EXIT_MAGIC: &[u8; 8] = b"COWSHEX1";

pub const VS_FRAME_HDR_SIZE: usize = 5;
pub const VS_FRAME_MAX_PAYLOAD: usize = 4 * 1024 * 1024;
pub const VS_FRAME_WAKE: u8 = 1;
pub const VS_FRAME_STDIN: u8 = 2;
pub const VS_FRAME_STDIN_EOF: u8 = 3;
pub const VS_FRAME_SIGNAL: u8 = 4;
pub const VS_FRAME_RESIZE: u8 = 5;
pub const VS_FRAME_STDOUT: u8 = 6;
pub const VS_FRAME_STDERR: u8 = 7;
pub const VS_FRAME_EXIT: u8 = 8;

pub fn encode_vsock_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(VS_FRAME_HDR_SIZE + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[derive(Default)]
pub struct VsockStreamDecoder {
    buf: Vec<u8>,
    offset: usize,
}

impl VsockStreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, data: &[u8]) {
        if !data.is_empty() {
            if self.offset == self.buf.len() {
                self.buf.clear();
                self.offset = 0;
            }
            self.buf.extend_from_slice(data);
        }
    }

    pub fn try_push(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.offset == self.buf.len() {
            self.buf.clear();
            self.offset = 0;
        }
        let max_buf = VS_FRAME_HDR_SIZE + VS_FRAME_MAX_PAYLOAD;
        let current = self.buf.len().saturating_sub(self.offset);
        if current.checked_add(data.len()).is_none_or(|n| n > max_buf) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "vsock inbound stream buffer exceeds maximum frame size",
            ));
        }
        self.buf.try_reserve(data.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "vsock stream buffer allocation failed",
            )
        })?;
        self.buf.extend_from_slice(data);
        Ok(())
    }

    pub fn next_frame(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let avail = self.buf.len().saturating_sub(self.offset);
        if avail < VS_FRAME_HDR_SIZE {
            return Ok(None);
        }
        let kind = self.buf[self.offset];
        let payload_len = u32::from_le_bytes(
            self.buf[self.offset + 1..self.offset + VS_FRAME_HDR_SIZE]
                .try_into()
                .unwrap(),
        ) as usize;
        if payload_len > VS_FRAME_MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("vsock frame length {payload_len} exceeds limit"),
            ));
        }
        let total = VS_FRAME_HDR_SIZE + payload_len;
        if avail < total {
            return Ok(None);
        }
        let payload = self.buf[self.offset + VS_FRAME_HDR_SIZE..self.offset + total].to_vec();
        self.offset += total;
        if self.offset == self.buf.len() {
            self.buf.clear();
            self.offset = 0;
        } else if self.offset >= 4096 {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
        Ok(Some((kind, payload)))
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeMode {
    Interactive = 0,
    Exec = 1,
}

impl WakeMode {
    pub fn from_u8(v: u8) -> io::Result<Self> {
        match v {
            0 => Ok(Self::Interactive),
            1 => Ok(Self::Exec),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown wake mode {v}"),
            )),
        }
    }
}

/// Binary packet injected into PL011-1 RX FIFO on thaw before `hv_vcpu_run`.
///
/// Wire format (little-endian):
/// - `magic`: `[u8; 8] = b"COWSHWK1"`
/// - `payload_len`: `u32` (byte length of fields following `payload_len` up to `crc32`)
/// - `entropy`: `[u8; 64]`
/// - `unix_sec`: `i64`
/// - `unix_nsec`: `u32`
/// - `mode`: `u8` (`0` = interactive, `1` = exec)
/// - `rows`: `u16`
/// - `cols`: `u16`
/// - `cmd_len`: `u32`, followed by `cmd_bytes`
/// - `env_count`: `u32`, followed by `(len: u32, bytes)` entries (`KEY=VALUE`)
/// - `crc32`: `u32` (CRC-32 over `magic..end of payload`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakePacket {
    pub entropy: [u8; 64],
    pub unix_sec: i64,
    pub unix_nsec: u32,
    pub mode: WakeMode,
    pub rows: u16,
    pub cols: u16,
    pub command: String,
    pub env: Vec<String>,
}

impl WakePacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(128 + self.command.len());
        payload.extend_from_slice(&self.entropy);
        payload.extend_from_slice(&self.unix_sec.to_le_bytes());
        payload.extend_from_slice(&self.unix_nsec.to_le_bytes());
        payload.push(self.mode as u8);
        payload.extend_from_slice(&self.rows.to_le_bytes());
        payload.extend_from_slice(&self.cols.to_le_bytes());

        let cmd_bytes = self.command.as_bytes();
        payload.extend_from_slice(&(cmd_bytes.len() as u32).to_le_bytes());
        payload.extend_from_slice(cmd_bytes);

        payload.extend_from_slice(&(self.env.len() as u32).to_le_bytes());
        for entry in &self.env {
            let b = entry.as_bytes();
            payload.extend_from_slice(&(b.len() as u32).to_le_bytes());
            payload.extend_from_slice(b);
        }

        let mut out = Vec::with_capacity(16 + payload.len());
        out.extend_from_slice(WAKE_MAGIC);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 16 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "WakePacket shorter than header",
            ));
        }
        if &bytes[0..8] != WAKE_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket invalid magic",
            ));
        }
        let payload_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let expected_total = 12 + payload_len + 4;
        if bytes.len() != expected_total {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "WakePacket length mismatch: got {}, expected {expected_total}",
                    bytes.len()
                ),
            ));
        }
        let expected_crc =
            u32::from_le_bytes(bytes[12 + payload_len..expected_total].try_into().unwrap());
        let actual_crc = crc32(&bytes[..12 + payload_len]);
        if expected_crc != actual_crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket CRC32 mismatch",
            ));
        }

        let p = &bytes[12..12 + payload_len];
        let mut cursor = 0usize;
        let read_exact = |c: &mut usize, n: usize| -> io::Result<&[u8]> {
            if *c + n > p.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "WakePacket truncated payload",
                ));
            }
            let slice = &p[*c..*c + n];
            *c += n;
            Ok(slice)
        };

        let mut entropy = [0u8; 64];
        entropy.copy_from_slice(read_exact(&mut cursor, 64)?);
        let unix_sec = i64::from_le_bytes(read_exact(&mut cursor, 8)?.try_into().unwrap());
        let unix_nsec = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap());
        let mode = WakeMode::from_u8(read_exact(&mut cursor, 1)?[0])?;
        let rows = u16::from_le_bytes(read_exact(&mut cursor, 2)?.try_into().unwrap());
        let cols = u16::from_le_bytes(read_exact(&mut cursor, 2)?.try_into().unwrap());

        let cmd_len = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
        let command = String::from_utf8(read_exact(&mut cursor, cmd_len)?.to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let env_count =
            u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
        let mut env = Vec::with_capacity(env_count);
        for _ in 0..env_count {
            let len = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
            let s = String::from_utf8(read_exact(&mut cursor, len)?.to_vec())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            env.push(s);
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

/// Fixed 16-byte packet sent from guest `cowsh-init` back to host on `/dev/ttyAMA1` before poweroff.
///
/// Layout: `magic[8] ("COWSHEX1") + exit_code(i32 LE) + crc32(u32 LE)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitPacket {
    pub exit_code: i32,
}

impl ExitPacket {
    pub const SIZE: usize = 16;

    pub fn encode(self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..8].copy_from_slice(EXIT_MAGIC);
        out[8..12].copy_from_slice(&self.exit_code.to_le_bytes());
        let crc = crc32(&out[0..12]);
        out[12..16].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; Self::SIZE]) -> io::Result<Self> {
        if &bytes[0..8] != EXIT_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ExitPacket invalid magic",
            ));
        }
        let expected_crc = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        let actual_crc = crc32(&bytes[0..12]);
        if expected_crc != actual_crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ExitPacket CRC32 mismatch",
            ));
        }
        let exit_code = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
        Ok(Self { exit_code })
    }
}

const fn generate_crc32_table() -> [[u32; 256]; 8] {
    let mut table = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[0][i] = crc;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut idx = 0usize;
        while idx < 256 {
            let prev = table[t - 1][idx];
            table[t][idx] = (prev >> 8) ^ table[0][(prev & 0xff) as usize];
            idx += 1;
        }
        t += 1;
    }
    table
}

static CRC32_TABLES: [[u32; 256]; 8] = generate_crc32_table();

/// Standard IEEE 802.3 CRC-32 checksum using compile-time slice-by-8 tables.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    let (chunks, remainder) = data.as_chunks::<8>();
    for chunk in chunks {
        crc ^= u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let upper = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC32_TABLES[7][(crc & 0xff) as usize]
            ^ CRC32_TABLES[6][((crc >> 8) & 0xff) as usize]
            ^ CRC32_TABLES[5][((crc >> 16) & 0xff) as usize]
            ^ CRC32_TABLES[4][((crc >> 24) & 0xff) as usize]
            ^ CRC32_TABLES[3][(upper & 0xff) as usize]
            ^ CRC32_TABLES[2][((upper >> 8) & 0xff) as usize]
            ^ CRC32_TABLES[1][((upper >> 16) & 0xff) as usize]
            ^ CRC32_TABLES[0][((upper >> 24) & 0xff) as usize];
    }
    for &b in remainder {
        crc = (crc >> 8) ^ CRC32_TABLES[0][((crc ^ u32::from(b)) & 0xff) as usize];
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_packet_roundtrip() {
        let mut entropy = [0u8; 64];
        for (i, b) in entropy.iter_mut().enumerate() {
            *b = (i * 7 + 3) as u8;
        }
        let pkt = WakePacket {
            entropy,
            unix_sec: 1_797_000_000,
            unix_nsec: 123_456_789,
            mode: WakeMode::Exec,
            rows: 40,
            cols: 120,
            command: "uname -a".into(),
            env: vec!["TERM=xterm-256color".into(), "FOO=bar".into()],
        };
        let encoded = pkt.encode();
        let decoded = WakePacket::decode(&encoded).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn exit_packet_roundtrip() {
        let pkt = ExitPacket { exit_code: 42 };
        let bytes = pkt.encode();
        assert_eq!(ExitPacket::decode(&bytes).unwrap(), pkt);
    }

    #[test]
    fn vsock_stream_decoder_handles_coalesced_and_split_frames() {
        let mut enc = encode_vsock_frame(VS_FRAME_STDOUT, b"hello ");
        enc.extend_from_slice(&encode_vsock_frame(VS_FRAME_STDERR, b"warn\n"));
        enc.extend_from_slice(&encode_vsock_frame(VS_FRAME_EXIT, &7i32.to_le_bytes()));

        let mut dec = VsockStreamDecoder::new();
        for chunk in enc.chunks(3) {
            dec.push(chunk);
        }
        assert_eq!(
            dec.next_frame().unwrap(),
            Some((VS_FRAME_STDOUT, b"hello ".to_vec()))
        );
        assert_eq!(
            dec.next_frame().unwrap(),
            Some((VS_FRAME_STDERR, b"warn\n".to_vec()))
        );
        assert_eq!(
            dec.next_frame().unwrap(),
            Some((VS_FRAME_EXIT, 7i32.to_le_bytes().to_vec()))
        );
        assert_eq!(dec.next_frame().unwrap(), None);
    }
}
