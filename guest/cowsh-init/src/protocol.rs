use std::io::{self, Read, Write};

pub const FREEZE_MAGIC: &[u8; 8] = b"COWSHFRZ";
pub const VSOCK_MAGIC: &[u8; 8] = b"COWSHVS1";
pub const VSOCK_CONTROL_PORT: u32 = 1024;
pub const MAILBOX_MAGIC: &[u8; 8] = b"COWSHMB1";
pub const MAILBOX_DOORBELL: u8 = b'M';
pub const MAILBOX_EXIT_DOORBELL: u8 = b'E';
pub const MAILBOX_WAKE_OFFSET: usize = 64;
const WAKE_MAGIC: &[u8; 8] = b"COWSHWK1";
const EXIT_MAGIC: &[u8; 8] = b"COWSHEX1";
const MAX_PACKET_SIZE: usize = 4 * 1024 * 1024;

pub const VS_FRAME_HDR_SIZE: usize = 5;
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

pub const WAKE_MODE_NET_BIT: u8 = 0x80;
pub const WAKE_MODE_GUI_BIT: u8 = 0x40;

#[derive(Debug)]
pub struct WakePacket {
    pub entropy: [u8; 64],
    pub unix_sec: i64,
    pub unix_nsec: u32,
    pub mode: u8,
    pub net: bool,
    pub gui: bool,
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
        let mode_byte = c.u8()?;
        let net = (mode_byte & WAKE_MODE_NET_BIT) != 0;
        let gui = (mode_byte & WAKE_MODE_GUI_BIT) != 0;
        let mode = mode_byte & 0x3f;
        if mode > 3 {
            return Err(invalid("unknown wake mode"));
        }
        let rows = c.u16()?;
        let cols = c.u16()?;
        let command = c.string()?;
        let env_count = c.u32()? as usize;
        let max_env = (c.remaining() / 4).min(65_536);
        if env_count > max_env {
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
            net,
            gui,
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

pub fn write_vsock_frame_fd(fd: libc::c_int, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_PACKET_SIZE {
        return Err(invalid("vsock frame payload exceeds maximum size"));
    }
    let mut hdr = [0u8; VS_FRAME_HDR_SIZE];
    hdr[0] = kind;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_le_bytes());

    let mut hdr_off = 0usize;
    let mut pay_off = 0usize;
    while hdr_off < hdr.len() || pay_off < payload.len() {
        let mut iov = [
            libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            },
            libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            },
        ];
        let mut iovcnt = 0;
        if hdr_off < hdr.len() {
            iov[iovcnt] = libc::iovec {
                iov_base: hdr[hdr_off..].as_ptr() as *mut libc::c_void,
                iov_len: hdr.len() - hdr_off,
            };
            iovcnt += 1;
        }
        if pay_off < payload.len() {
            iov[iovcnt] = libc::iovec {
                iov_base: payload[pay_off..].as_ptr() as *mut libc::c_void,
                iov_len: payload.len() - pay_off,
            };
            iovcnt += 1;
        }
        let rc = unsafe { libc::writev(fd, iov.as_ptr(), iovcnt as libc::c_int) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                wait_fd_writable(fd, 5_000)?;
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "vsock writev returned 0",
            ));
        }
        let mut written = rc as usize;
        if hdr_off < hdr.len() {
            let take = written.min(hdr.len() - hdr_off);
            hdr_off += take;
            written -= take;
        }
        if written > 0 && pay_off < payload.len() {
            let take = written.min(payload.len() - pay_off);
            pay_off += take;
        }
    }
    Ok(())
}

fn wait_fd_writable(fd: libc::c_int, timeout_ms: libc::c_int) -> io::Result<()> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    loop {
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                && pfd.revents & libc::POLLOUT == 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "vsock peer closed while waiting for write readiness",
                ));
            }
            return Ok(());
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for vsock write readiness",
            ));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

pub fn read_vsock_frame_blocking(fd: libc::c_int) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; VS_FRAME_HDR_SIZE];
    read_exact_fd(fd, &mut hdr)?;
    let kind = hdr[0];
    let len = u32::from_le_bytes(hdr[1..5].try_into().unwrap()) as usize;
    if len > MAX_PACKET_SIZE {
        return Err(invalid("vsock frame exceeds maximum payload size"));
    }
    let mut payload = Vec::new();
    payload
        .try_reserve(len)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "vsock OOM"))?;
    payload.resize(len, 0);
    read_exact_fd(fd, &mut payload)?;
    Ok((kind, payload))
}

fn read_exact_fd(fd: libc::c_int, mut dst: &mut [u8]) -> io::Result<()> {
    while !dst.is_empty() {
        let rc = unsafe { libc::read(fd, dst.as_mut_ptr().cast(), dst.len()) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF on vsock control stream",
            ));
        }
        dst = &mut dst[rc as usize..];
    }
    Ok(())
}

fn parse_vsock_header(bytes: &[u8]) -> io::Result<(u8, usize)> {
    debug_assert!(bytes.len() >= VS_FRAME_HDR_SIZE);
    let kind = bytes[0];
    let payload_len = u32::from_le_bytes(bytes[1..5].try_into().unwrap()) as usize;
    if payload_len > MAX_PACKET_SIZE {
        return Err(invalid("vsock frame exceeds maximum payload size"));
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
        if self.offset >= 4096 {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
        self.buf
            .try_reserve(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "vsock buffer OOM"))?;
        self.buf.extend_from_slice(data);
        Ok(())
    }

    /// Incrementally feeds incoming bytes into the frame stream and invokes `on_frame`
    /// as each frame completes, keeping buffered bytes bounded to a single max frame.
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
                    payload
                        .try_reserve(payload_len)
                        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "vsock OOM"))?;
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
        let frame_len = VS_FRAME_HDR_SIZE + payload_len;
        if avail < frame_len {
            return Ok(None);
        }
        let start = self.offset + VS_FRAME_HDR_SIZE;
        let mut payload = Vec::new();
        payload
            .try_reserve(payload_len)
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "vsock OOM"))?;
        payload.extend_from_slice(&self.buf[start..start + payload_len]);
        self.offset += frame_len;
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
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(VS_FRAME_HDR_SIZE + payload.len());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn guest_vsock_decoder_feed_bounds_buffer_at_max_frame() {
        let max_payload = vec![0x7au8; MAX_PACKET_SIZE];
        let mut stream = encode_frame(VS_FRAME_STDIN, &max_payload);
        stream.extend_from_slice(&encode_frame(VS_FRAME_STDIN_EOF, &[]));
        let split1 = VS_FRAME_HDR_SIZE + MAX_PACKET_SIZE - 2;
        let frame1_total = VS_FRAME_HDR_SIZE + MAX_PACKET_SIZE;

        let mut dec = VsockStreamDecoder::new();
        let mut got = Vec::new();
        dec.feed(&stream[..split1], |k, p| {
            got.push((k, p.len()));
            Ok(())
        })
        .unwrap();
        assert!(got.is_empty());
        assert!(dec.buf.len() <= frame1_total);

        dec.feed(&stream[split1..], |k, p| {
            got.push((k, p.len()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            got,
            vec![(VS_FRAME_STDIN, MAX_PACKET_SIZE), (VS_FRAME_STDIN_EOF, 0)]
        );
        assert_eq!(dec.buf.len(), 0);
    }

    #[test]
    fn write_vsock_frame_fd_rejects_oversized_payload() {
        let huge = vec![0u8; MAX_PACKET_SIZE + 1];
        let err = write_vsock_frame_fd(-1, VS_FRAME_STDOUT, &huge).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn wake_packet_rejects_env_count_exceeding_remaining_bytes() {
        let mut body = Vec::new();
        body.extend_from_slice(&[0u8; 64]); // entropy
        body.extend_from_slice(&0i64.to_le_bytes()); // unix_sec
        body.extend_from_slice(&0u32.to_le_bytes()); // unix_nsec
        body.push(1u8); // mode = exec
        body.extend_from_slice(&24u16.to_le_bytes()); // rows
        body.extend_from_slice(&80u16.to_le_bytes()); // cols
        body.extend_from_slice(&2u32.to_le_bytes()); // cmd len
        body.extend_from_slice(b"id");
        body.extend_from_slice(&100u32.to_le_bytes()); // env_count = 100 with 0 bytes left
        let mut full = Vec::new();
        full.extend_from_slice(WAKE_MAGIC);
        full.extend_from_slice(&(body.len() as u32).to_le_bytes());
        full.extend_from_slice(&body);
        let c = crc32(&full);
        full.extend_from_slice(&c.to_le_bytes());
        let err = WakePacket::decode_slice(&full).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
