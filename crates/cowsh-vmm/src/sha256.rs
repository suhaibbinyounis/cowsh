use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

const DIGEST_LEN: usize = 32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CcSha256Ctx {
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u32; 16],
}

unsafe extern "C" {
    fn CC_SHA256_Init(c: *mut CcSha256Ctx) -> libc::c_int;
    fn CC_SHA256_Update(c: *mut CcSha256Ctx, data: *const libc::c_void, len: u32) -> libc::c_int;
    fn CC_SHA256_Final(md: *mut u8, c: *mut CcSha256Ctx) -> libc::c_int;
}

/// Hardware-accelerated streaming SHA-256 hasher backed by macOS CommonCrypto.
pub struct Sha256 {
    ctx: CcSha256Ctx,
}

impl Sha256 {
    pub fn new() -> Self {
        let mut ctx = CcSha256Ctx::default();
        unsafe {
            CC_SHA256_Init(&mut ctx);
        }
        Self { ctx }
    }

    pub fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(u32::MAX as usize) {
            unsafe {
                CC_SHA256_Update(&mut self.ctx, chunk.as_ptr().cast(), chunk.len() as u32);
            }
        }
    }

    pub fn finalize(mut self) -> [u8; DIGEST_LEN] {
        let mut digest = [0u8; DIGEST_LEN];
        unsafe {
            CC_SHA256_Final(digest.as_mut_ptr(), &mut self.ctx);
        }
        digest
    }

    pub fn finalize_hex(self) -> String {
        to_hex(&self.finalize())
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; DIGEST_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

pub fn sha256_hex(data: &[u8]) -> String {
    to_hex(&sha256_bytes(data))
}

pub fn sha256_file_hex(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    sha256_reader_hex(&mut file)
}

pub fn sha256_reader_hex<R: Read>(reader: &mut R) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let read = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize_hex())
}

fn to_hex(bytes: &[u8; DIGEST_LEN]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn matches_nist_sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn streams_file_digest_accurately() {
        let path = std::env::temp_dir().join(format!("cowsh-sha-{}", std::process::id()));
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(b"ab").unwrap();
            f.write_all(b"c").unwrap();
        }
        assert_eq!(
            sha256_file_hex(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&path);
    }
}
