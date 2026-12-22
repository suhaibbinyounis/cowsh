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
pub const MAX_WAKE_PACKET_SIZE: usize = 4 * 1024 * 1024;
pub const MAX_WAKE_ENV_COUNT: usize = 65_536;
const MAX_STREAM_BUFFER_BYTES: usize = VS_FRAME_HDR_SIZE + VS_FRAME_MAX_PAYLOAD;
pub const VS_FRAME_WAKE: u8 = 1;
pub const VS_FRAME_STDIN: u8 = 2;
pub const VS_FRAME_STDIN_EOF: u8 = 3;
pub const VS_FRAME_SIGNAL: u8 = 4;
pub const VS_FRAME_RESIZE: u8 = 5;
pub const VS_FRAME_STDOUT: u8 = 6;
pub const VS_FRAME_STDERR: u8 = 7;
pub const VS_FRAME_EXIT: u8 = 8;
pub const VS_FRAME_GUI_C2H: u8 = 9;
pub const VS_FRAME_GUI_H2C: u8 = 10;

pub fn encode_vsock_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    assert!(
        payload.len() <= VS_FRAME_MAX_PAYLOAD,
        "vsock frame payload length {} exceeds limit {VS_FRAME_MAX_PAYLOAD}",
        payload.len()
    );
    let mut out = Vec::with_capacity(VS_FRAME_HDR_SIZE + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn parse_vsock_header(bytes: &[u8]) -> io::Result<(u8, usize)> {
    debug_assert!(bytes.len() >= VS_FRAME_HDR_SIZE);
    let kind = bytes[0];
    let payload_len = u32::from_le_bytes(bytes[1..VS_FRAME_HDR_SIZE].try_into().unwrap()) as usize;
    if payload_len > VS_FRAME_MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("vsock frame length {payload_len} exceeds limit"),
        ));
    }
    Ok((kind, payload_len))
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

    fn reset_if_empty(&mut self) {
        if self.offset >= self.buf.len() {
            self.buf.clear();
            self.offset = 0;
        }
    }

    fn append_checked(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.reset_if_empty();
        let avail = self.buf.len().saturating_sub(self.offset);
        if avail
            .checked_add(data.len())
            .is_none_or(|n| n > MAX_STREAM_BUFFER_BYTES)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "vsock stream buffer exceeds maximum frame size",
            ));
        }
        if self.offset >= 4096
            || self
                .buf
                .len()
                .checked_add(data.len())
                .is_none_or(|n| n > MAX_STREAM_BUFFER_BYTES)
        {
            self.buf.drain(..self.offset);
            self.offset = 0;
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

    pub fn push_checked(&mut self, data: &[u8]) -> io::Result<()> {
        self.append_checked(data)
    }

    pub fn push(&mut self, data: &[u8]) {
        self.append_checked(data)
            .expect("vsock stream decoder buffer limit exceeded");
    }

    /// Incrementally feeds incoming bytes into the frame stream and invokes `on_frame`
    /// as soon as each frame completes, so buffered bytes never exceed a single max frame.
    pub fn feed<F>(&mut self, mut data: &[u8], mut on_frame: F) -> io::Result<()>
    where
        F: FnMut(u8, Vec<u8>) -> io::Result<()>,
    {
        while !data.is_empty() {
            self.reset_if_empty();
            let avail = self.buf.len() - self.offset;
            if avail == 0 && data.len() >= VS_FRAME_HDR_SIZE {
                let (kind, payload_len) = parse_vsock_header(data)?;
                let total = VS_FRAME_HDR_SIZE + payload_len;
                if data.len() >= total {
                    let mut payload = Vec::new();
                    payload.try_reserve(payload_len).map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::OutOfMemory,
                            "vsock frame payload allocation failed",
                        )
                    })?;
                    payload.extend_from_slice(&data[VS_FRAME_HDR_SIZE..total]);
                    on_frame(kind, payload)?;
                    data = &data[total..];
                    continue;
                }
            }

            if avail < VS_FRAME_HDR_SIZE {
                let take = (VS_FRAME_HDR_SIZE - avail).min(data.len());
                self.append_checked(&data[..take])?;
                data = &data[take..];
                if self.buf.len() - self.offset < VS_FRAME_HDR_SIZE {
                    break;
                }
            }

            let (_kind, payload_len) = parse_vsock_header(&self.buf[self.offset..])?;
            let total = VS_FRAME_HDR_SIZE + payload_len;
            let avail = self.buf.len() - self.offset;
            if avail < total && !data.is_empty() {
                let take = (total - avail).min(data.len());
                self.append_checked(&data[..take])?;
                data = &data[take..];
            }
            if self.buf.len() - self.offset >= total {
                if let Some((kind, payload)) = self.next_frame()? {
                    on_frame(kind, payload)?;
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    pub fn next_frame(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let avail = self.buf.len().saturating_sub(self.offset);
        if avail < VS_FRAME_HDR_SIZE {
            return Ok(None);
        }
        let (kind, payload_len) = parse_vsock_header(&self.buf[self.offset..])?;
        let total = VS_FRAME_HDR_SIZE + payload_len;
        if avail < total {
            return Ok(None);
        }
        let mut payload = Vec::new();
        payload.try_reserve(payload_len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "vsock frame payload allocation failed",
            )
        })?;
        payload.extend_from_slice(&self.buf[self.offset + VS_FRAME_HDR_SIZE..self.offset + total]);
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
    WarmSetupInteractive = 2,
    WarmSetupExec = 3,
}

impl WakeMode {
    pub fn from_u8(v: u8) -> io::Result<Self> {
        match v {
            0 => Ok(Self::Interactive),
            1 => Ok(Self::Exec),
            2 => Ok(Self::WarmSetupInteractive),
            3 => Ok(Self::WarmSetupExec),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown wake mode {v}"),
            )),
        }
    }

    pub const fn is_warm_setup(self) -> bool {
        matches!(self, Self::WarmSetupInteractive | Self::WarmSetupExec)
    }

    pub const fn is_interactive(self) -> bool {
        matches!(self, Self::Interactive | Self::WarmSetupInteractive)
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
    pub net: bool,
    pub gui: bool,
    pub rows: u16,
    pub cols: u16,
    pub command: String,
    pub env: Vec<String>,
}

const WAKE_MODE_NET_BIT: u8 = 0x80;
const WAKE_MODE_GUI_BIT: u8 = 0x40;

impl WakePacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(128 + self.command.len());
        payload.extend_from_slice(&self.entropy);
        payload.extend_from_slice(&self.unix_sec.to_le_bytes());
        payload.extend_from_slice(&self.unix_nsec.to_le_bytes());
        let mode_byte = (self.mode as u8)
            | if self.net { WAKE_MODE_NET_BIT } else { 0 }
            | if self.gui { WAKE_MODE_GUI_BIT } else { 0 };
        payload.push(mode_byte);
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
        if payload_len > MAX_WAKE_PACKET_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("WakePacket payload length {payload_len} exceeds limit"),
            ));
        }
        let payload_end = 12usize.checked_add(payload_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "WakePacket length overflow")
        })?;
        let expected_total = payload_end.checked_add(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "WakePacket length overflow")
        })?;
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
            u32::from_le_bytes(bytes[payload_end..expected_total].try_into().unwrap());
        let actual_crc = crc32(&bytes[..payload_end]);
        if expected_crc != actual_crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket CRC32 mismatch",
            ));
        }

        let p = &bytes[12..payload_end];
        let mut cursor = 0usize;
        let read_exact = |c: &mut usize, n: usize| -> io::Result<&[u8]> {
            let end = c.checked_add(n).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "WakePacket offset overflow")
            })?;
            if end > p.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "WakePacket truncated payload",
                ));
            }
            let slice = &p[*c..end];
            *c = end;
            Ok(slice)
        };

        let mut entropy = [0u8; 64];
        entropy.copy_from_slice(read_exact(&mut cursor, 64)?);
        let unix_sec = i64::from_le_bytes(read_exact(&mut cursor, 8)?.try_into().unwrap());
        let unix_nsec = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap());
        if unix_nsec >= 1_000_000_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket unix_nsec out of range",
            ));
        }
        let mode_byte = read_exact(&mut cursor, 1)?[0];
        let net = (mode_byte & WAKE_MODE_NET_BIT) != 0;
        let gui = (mode_byte & WAKE_MODE_GUI_BIT) != 0;
        let mode = WakeMode::from_u8(mode_byte & !(WAKE_MODE_NET_BIT | WAKE_MODE_GUI_BIT))?;
        let rows = u16::from_le_bytes(read_exact(&mut cursor, 2)?.try_into().unwrap());
        let cols = u16::from_le_bytes(read_exact(&mut cursor, 2)?.try_into().unwrap());

        let cmd_len = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
        let cmd_slice = read_exact(&mut cursor, cmd_len)?;
        let mut cmd_buf = Vec::new();
        cmd_buf.try_reserve(cmd_slice.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "WakePacket command allocation failed",
            )
        })?;
        cmd_buf.extend_from_slice(cmd_slice);
        let command = String::from_utf8(cmd_buf)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let env_count =
            u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
        let remaining = p.len().saturating_sub(cursor);
        if env_count > MAX_WAKE_ENV_COUNT || env_count > remaining / 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket env_count exceeds limit",
            ));
        }
        let mut env = Vec::new();
        env.try_reserve(env_count).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "WakePacket env allocation failed",
            )
        })?;
        for _ in 0..env_count {
            let len = u32::from_le_bytes(read_exact(&mut cursor, 4)?.try_into().unwrap()) as usize;
            let entry_slice = read_exact(&mut cursor, len)?;
            let mut entry_buf = Vec::new();
            entry_buf.try_reserve(entry_slice.len()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::OutOfMemory,
                    "WakePacket env entry allocation failed",
                )
            })?;
            entry_buf.extend_from_slice(entry_slice);
            let s = String::from_utf8(entry_buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            env.push(s);
        }
        if cursor != p.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WakePacket has unexpected trailing bytes",
            ));
        }

        Ok(Self {
            entropy,
            unix_sec,
            unix_nsec,
            mode,
            net,
            gui,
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
            net: true,
            gui: true,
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

    #[test]
    fn vsock_stream_decoder_feed_handles_max_frame_boundary_and_arbitrary_splits() {
        // 1. Nearly full max frame (~4 MiB) + completing byte coalesced with a 64 KiB next frame
        //    must decode cleanly even though chunk1 + chunk2 exceeds VS_FRAME_HDR_SIZE + VS_FRAME_MAX_PAYLOAD.
        let p1 = vec![0xA5u8; VS_FRAME_MAX_PAYLOAD];
        let p2 = vec![0x5Au8; 64 * 1024];
        let mut stream = encode_vsock_frame(VS_FRAME_STDOUT, &p1);
        stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_STDERR, &p2));
        stream.extend_from_slice(&encode_vsock_frame(VS_FRAME_EXIT, &0i32.to_le_bytes()));

        let frame1_total = VS_FRAME_HDR_SIZE + VS_FRAME_MAX_PAYLOAD;
        let split1 = frame1_total - 1;
        let split2 = split1 + 64 * 1024;
        let mut dec = VsockStreamDecoder::new();
        let mut got = Vec::new();

        dec.feed(&stream[..split1], |k, v| {
            got.push((k, v));
            Ok(())
        })
        .unwrap();
        assert!(got.is_empty());
        assert!(dec.buf.len() <= frame1_total);

        dec.feed(&stream[split1..split2], |k, v| {
            got.push((k, v));
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, VS_FRAME_STDOUT);
        assert_eq!(got[0].1.len(), VS_FRAME_MAX_PAYLOAD);
        assert!(dec.buf.len() <= frame1_total);

        dec.feed(&stream[split2..], |k, v| {
            got.push((k, v));
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1], (VS_FRAME_STDERR, p2));
        assert_eq!(got[2], (VS_FRAME_EXIT, 0i32.to_le_bytes().to_vec()));
        assert_eq!(dec.buf.len(), 0);

        // 2. Two 3 MiB frames coalesced in a single feed() call (> 4 MiB total) must also decode.
        let half_big = vec![0x3Cu8; 3 * 1024 * 1024];
        let mut multi_big = encode_vsock_frame(VS_FRAME_STDOUT, &half_big);
        multi_big.extend_from_slice(&encode_vsock_frame(VS_FRAME_STDERR, &half_big));
        let mut dec2 = VsockStreamDecoder::new();
        let mut got2 = Vec::new();
        dec2.feed(&multi_big, |k, v| {
            got2.push((k, v.len()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            got2,
            vec![
                (VS_FRAME_STDOUT, 3 * 1024 * 1024),
                (VS_FRAME_STDERR, 3 * 1024 * 1024)
            ]
        );
        assert_eq!(dec2.buf.len(), 0);

        // 3. Arbitrary small/unaligned chunk boundaries (1..61 byte steps) preserve every frame.
        let mixed = [
            encode_vsock_frame(VS_FRAME_STDOUT, b"alpha"),
            encode_vsock_frame(VS_FRAME_STDERR, b""),
            encode_vsock_frame(VS_FRAME_STDOUT, b"beta-gamma-delta"),
            encode_vsock_frame(VS_FRAME_EXIT, &9i32.to_le_bytes()),
        ]
        .concat();
        for step in [1usize, 2, 3, 5, 7, 13, 61] {
            let mut dec_s = VsockStreamDecoder::new();
            let mut out_s = Vec::new();
            for chunk in mixed.chunks(step) {
                dec_s
                    .feed(chunk, |k, v| {
                        out_s.push((k, v));
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!(out_s.len(), 4);
            assert_eq!(out_s[0], (VS_FRAME_STDOUT, b"alpha".to_vec()));
            assert_eq!(out_s[1], (VS_FRAME_STDERR, Vec::new()));
            assert_eq!(out_s[2], (VS_FRAME_STDOUT, b"beta-gamma-delta".to_vec()));
            assert_eq!(out_s[3], (VS_FRAME_EXIT, 9i32.to_le_bytes().to_vec()));
        }

        // 4. Header advertising > VS_FRAME_MAX_PAYLOAD is rejected immediately at byte 5.
        let mut bogus_hdr = [0u8; VS_FRAME_HDR_SIZE + 8];
        bogus_hdr[0] = VS_FRAME_STDOUT;
        bogus_hdr[1..5].copy_from_slice(&((VS_FRAME_MAX_PAYLOAD + 1) as u32).to_le_bytes());
        let mut dec_bad = VsockStreamDecoder::new();
        let err = dec_bad.feed(&bogus_hdr, |_, _| Ok(())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(dec_bad.buf.len() <= VS_FRAME_HDR_SIZE);
    }

    #[test]
    fn wake_packet_rejects_bad_nsec_trailing_bytes_and_bogus_env_count() {
        let base = WakePacket {
            entropy: [0u8; 64],
            unix_sec: 100,
            unix_nsec: 0,
            mode: WakeMode::Exec,
            net: false,
            gui: false,
            rows: 24,
            cols: 80,
            command: "true".into(),
            env: Vec::new(),
        };

        let mut bad_nsec = base.clone();
        bad_nsec.unix_nsec = 1_000_000_000;
        assert!(WakePacket::decode(&bad_nsec.encode()).is_err());

        // Append trailing byte inside payload and recompute length + CRC32.
        let mut encoded = base.encode();
        let payload_len = u32::from_le_bytes(encoded[8..12].try_into().unwrap()) + 1;
        encoded[8..12].copy_from_slice(&payload_len.to_le_bytes());
        let crc_pos = encoded.len() - 4;
        encoded.insert(crc_pos, 0xaa);
        let crc = crc32(&encoded[..encoded.len() - 4]);
        let end = encoded.len() - 4;
        encoded[end..].copy_from_slice(&crc.to_le_bytes());
        assert!(WakePacket::decode(&encoded).is_err());

        // Inflate env_count beyond remaining payload bytes.
        let mut bad_env = base.encode();
        let env_count_off = bad_env.len() - 8;
        bad_env[env_count_off..env_count_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let crc = crc32(&bad_env[..bad_env.len() - 4]);
        let end = bad_env.len() - 4;
        bad_env[end..].copy_from_slice(&crc.to_le_bytes());
        assert!(WakePacket::decode(&bad_env).is_err());
    }
}
