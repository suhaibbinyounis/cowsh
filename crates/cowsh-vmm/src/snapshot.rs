use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cowsh_hv::{GP_REGS_ALL, Gic, HvError, Reg, SimdFpReg, Vcpu, gic_icc_reg, sys_reg};
use serde::{Deserialize, Serialize};

use crate::devices::pl011::Pl011State;
use crate::layout::HOST_PAGE_SIZE;
use crate::memory::GuestMemory;
use crate::protocol::crc32;

const STATE_MAGIC: &[u8; 8] = b"COWSHST2";
const STATE_VERSION: u32 = 2;
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub architecture: String,
    pub ram_size: u64,
    pub created_at_unix: u64,
    pub memory_file: String,
    pub state_file: String,
    pub kernel_file: Option<String>,
    pub initrd_file: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VcpuSnapshot {
    pub gp_regs: [u64; 33],
    pub simd_regs: [u128; 32],
    pub fpcr: u64,
    pub fpsr: u64,
    pub sys_regs: Vec<(u16, u64)>,
    pub icc_regs: Vec<(u16, u64)>,
}

impl VcpuSnapshot {
    pub fn capture(vcpu: &Vcpu, gic: &Gic) -> Result<Self, HvError> {
        let mut gp_regs = [0u64; 33];
        for (dst, reg) in gp_regs.iter_mut().zip(GP_REGS_ALL) {
            *dst = vcpu.get_reg(reg)?;
        }
        let mut simd_regs = [0u128; 32];
        for (dst, reg) in simd_regs.iter_mut().zip(SimdFpReg::ALL) {
            *dst = vcpu.get_simd_fp_reg(reg)?;
        }
        let fpcr = vcpu.get_reg(Reg::Fpcr)?;
        let fpsr = vcpu.get_reg(Reg::Fpsr)?;

        let mut sys_regs = Vec::with_capacity(sys_reg::MUTABLE_SYS_REGS.len());
        for &reg in sys_reg::MUTABLE_SYS_REGS {
            match vcpu.get_sys_reg(reg) {
                Ok(value) => sys_regs.push((reg, value)),
                Err(error) if is_optional_reg_error(&error) => {}
                Err(error) => return Err(error),
            }
        }

        let mut icc_regs = Vec::with_capacity(gic_icc_reg::EL1_ICC_REGS.len());
        for &reg in gic_icc_reg::EL1_ICC_REGS {
            match gic.get_icc_reg(vcpu, reg) {
                Ok(value) => icc_regs.push((reg, value)),
                Err(error) if is_optional_reg_error(&error) => {}
                Err(error) => return Err(error),
            }
        }

        Ok(Self {
            gp_regs,
            simd_regs,
            fpcr,
            fpsr,
            sys_regs,
            icc_regs,
        })
    }

    pub fn restore_sys_regs(&self, vcpu: &Vcpu) -> Result<(), HvError> {
        for &(reg, value) in &self.sys_regs {
            match vcpu.set_sys_reg(reg, value) {
                Ok(()) => {}
                Err(error) if is_optional_reg_error(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn restore_icc_regs(&self, vcpu: &Vcpu, gic: &Gic) -> Result<(), HvError> {
        for &(reg, value) in &self.icc_regs {
            match gic.set_icc_reg(vcpu, reg, value) {
                Ok(()) => {}
                Err(error) if is_optional_reg_error(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn restore_core_regs(&self, vcpu: &Vcpu) -> Result<(), HvError> {
        for (value, reg) in self.simd_regs.iter().copied().zip(SimdFpReg::ALL) {
            vcpu.set_simd_fp_reg(reg, value)?;
        }
        vcpu.set_reg(Reg::Fpcr, self.fpcr)?;
        vcpu.set_reg(Reg::Fpsr, self.fpsr)?;
        for (i, reg) in GP_REGS_ALL.iter().copied().enumerate() {
            if reg != Reg::Pc {
                vcpu.set_reg(reg, self.gp_regs[i])?;
            }
        }
        let pc_index = GP_REGS_ALL.iter().position(|r| *r == Reg::Pc).unwrap();
        vcpu.set_reg(Reg::Pc, self.gp_regs[pc_index])
    }
}

fn is_optional_reg_error(error: &HvError) -> bool {
    matches!(
        error.code(),
        Some(cowsh_hv::error::HV_UNSUPPORTED | cowsh_hv::error::HV_BAD_ARGUMENT)
    )
}

#[derive(Debug, Clone)]
pub struct SnapshotState {
    pub ram_size: u64,
    pub host_freeze_tick: u64,
    pub vtimer_offset: u64,
    pub vtimer_masked: bool,
    pub vcpu: VcpuSnapshot,
    pub gic: Vec<u8>,
    pub uart0: Pl011State,
    pub uart1: Pl011State,
}

impl SnapshotState {
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        ram_size: usize,
        host_freeze_tick: u64,
        vtimer_offset: u64,
        vtimer_masked: bool,
        vcpu: VcpuSnapshot,
        gic: Vec<u8>,
        uart0: Pl011State,
        uart1: Pl011State,
    ) -> Self {
        Self {
            ram_size: ram_size as u64,
            host_freeze_tick,
            vtimer_offset,
            vtimer_masked,
            vcpu,
            gic,
            uart0,
            uart1,
        }
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(8192 + self.gic.len());
        out.extend_from_slice(STATE_MAGIC);
        put_u32(&mut out, STATE_VERSION);
        put_u64(&mut out, self.ram_size);
        put_u64(&mut out, self.host_freeze_tick);
        put_u64(&mut out, self.vtimer_offset);
        out.push(u8::from(self.vtimer_masked));
        put_u32(&mut out, 1); // vCPU count
        for value in self.vcpu.gp_regs {
            put_u64(&mut out, value);
        }
        for value in self.vcpu.simd_regs {
            out.extend_from_slice(&value.to_le_bytes());
        }
        put_u64(&mut out, self.vcpu.fpcr);
        put_u64(&mut out, self.vcpu.fpsr);

        put_u32(
            &mut out,
            self.vcpu
                .sys_regs
                .len()
                .try_into()
                .map_err(|_| invalid("too many system registers"))?,
        );
        for (reg, value) in &self.vcpu.sys_regs {
            put_u32(&mut out, u32::from(*reg));
            put_u64(&mut out, *value);
        }

        put_u32(
            &mut out,
            self.vcpu
                .icc_regs
                .len()
                .try_into()
                .map_err(|_| invalid("too many GIC ICC registers"))?,
        );
        for (reg, value) in &self.vcpu.icc_regs {
            put_u32(&mut out, u32::from(*reg));
            put_u64(&mut out, *value);
        }

        put_u32(
            &mut out,
            self.gic
                .len()
                .try_into()
                .map_err(|_| invalid("GIC state exceeds format limit"))?,
        );
        out.extend_from_slice(&self.gic);
        encode_uart(&mut out, self.uart0);
        encode_uart(&mut out, self.uart1);
        let checksum = crc32(&out);
        put_u32(&mut out, checksum);
        if out.len() > MAX_STATE_BYTES {
            return Err(invalid("snapshot state exceeds maximum supported size"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 8 + 4 + 8 * 3 + 1 + 4 + 4 || bytes.len() > MAX_STATE_BYTES {
            return Err(invalid("invalid snapshot state size"));
        }
        let checksum_at = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(bytes[checksum_at..].try_into().unwrap());
        if crc32(&bytes[..checksum_at]) != expected_crc {
            return Err(invalid("snapshot state CRC32 mismatch"));
        }
        let mut c = Cursor::new(&bytes[..checksum_at]);
        if c.take(8)? != STATE_MAGIC {
            return Err(invalid("snapshot state magic mismatch"));
        }
        if c.u32()? != STATE_VERSION {
            return Err(invalid("unsupported snapshot state version"));
        }
        let ram_size = c.u64()?;
        let host_freeze_tick = c.u64()?;
        let vtimer_offset = c.u64()?;
        let vtimer_masked = match c.u8()? {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid vtimer mask value")),
        };
        if c.u32()? != 1 {
            return Err(invalid("only single-vCPU snapshots are supported"));
        }
        let mut gp_regs = [0u64; 33];
        for v in &mut gp_regs {
            *v = c.u64()?;
        }
        let mut simd_regs = [0u128; 32];
        for v in &mut simd_regs {
            *v = u128::from_le_bytes(c.take(16)?.try_into().unwrap());
        }
        let fpcr = c.u64()?;
        let fpsr = c.u64()?;

        let sys_count = c.u32()? as usize;
        if sys_count > 4096 {
            return Err(invalid("snapshot has too many system registers"));
        }
        let mut sys_regs = Vec::with_capacity(sys_count);
        for _ in 0..sys_count {
            let id = c.u32()?;
            let reg =
                u16::try_from(id).map_err(|_| invalid("system register ID is out of range"))?;
            sys_regs.push((reg, c.u64()?));
        }

        let icc_count = c.u32()? as usize;
        if icc_count > 256 {
            return Err(invalid("snapshot has too many GIC ICC registers"));
        }
        let mut icc_regs = Vec::with_capacity(icc_count);
        for _ in 0..icc_count {
            let id = c.u32()?;
            let reg =
                u16::try_from(id).map_err(|_| invalid("GIC ICC register ID is out of range"))?;
            icc_regs.push((reg, c.u64()?));
        }

        let gic_len = c.u32()? as usize;
        let gic = c.take(gic_len)?.to_vec();
        let uart0 = decode_uart(&mut c)?;
        let uart1 = decode_uart(&mut c)?;
        if !c.is_empty() {
            return Err(invalid("unexpected trailing snapshot state bytes"));
        }
        if ram_size == 0 || !(ram_size as usize).is_multiple_of(HOST_PAGE_SIZE) {
            return Err(invalid("snapshot RAM size is not host-page aligned"));
        }
        Ok(Self {
            ram_size,
            host_freeze_tick,
            vtimer_offset,
            vtimer_masked,
            vcpu: VcpuSnapshot {
                gp_regs,
                simd_regs,
                fpcr,
                fpsr,
                sys_regs,
                icc_regs,
            },
            gic,
            uart0,
            uart1,
        })
    }
}

pub fn write_snapshot(
    dir: &Path,
    memory: &GuestMemory,
    state: &SnapshotState,
    kernel_file: Option<&Path>,
    initrd_file: Option<&Path>,
) -> io::Result<SnapshotManifest> {
    if state.ram_size != memory.size() as u64 {
        return Err(invalid(
            "snapshot state RAM size does not match guest memory",
        ));
    }
    fs::create_dir_all(dir)?;
    let memory_tmp = temp_path(dir, "base.mem");
    let state_tmp = temp_path(dir, "base.state");
    let manifest_tmp = temp_path(dir, "manifest.json");
    let memory_path = dir.join("base.mem");
    let state_path = dir.join("base.state");
    let manifest_path = dir.join("manifest.json");
    if manifest_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "snapshot {} already exists; remove it before freezing again",
                dir.display()
            ),
        ));
    }
    let result = (|| {
        let mut mem_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&memory_tmp)?;
        write_sparse_pages(&mut mem_file, memory.as_slice())?;
        mem_file.sync_all()?;
        drop(mem_file);
        fs::rename(&memory_tmp, &memory_path)?;

        let mut state_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&state_tmp)?;
        state_file.write_all(&state.encode()?)?;
        state_file.sync_all()?;
        drop(state_file);
        fs::rename(&state_tmp, &state_path)?;

        let created_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let manifest = SnapshotManifest {
            format_version: STATE_VERSION,
            architecture: "aarch64-apple-darwin".to_owned(),
            ram_size: memory.size() as u64,
            created_at_unix,
            memory_file: "base.mem".to_owned(),
            state_file: "base.state".to_owned(),
            kernel_file: kernel_file.map(|p| p.to_string_lossy().into_owned()),
            initrd_file: initrd_file.map(|p| p.to_string_lossy().into_owned()),
        };
        let json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest_tmp)?;
        file.write_all(&json)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&manifest_tmp, &manifest_path)?;
        if let Ok(dir_file) = File::open(dir) {
            let _ = dir_file.sync_all();
        }
        Ok(manifest)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&memory_tmp);
        let _ = fs::remove_file(&state_tmp);
        let _ = fs::remove_file(&manifest_tmp);
    }
    result
}

/// Writes guest RAM as a sparse APFS file by skipping all-zero 16 KB host pages.
fn write_sparse_pages(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0usize;
    let total = bytes.len();
    while offset < total {
        // Find start of next non-zero 16 KB page.
        while offset < total {
            let end = (offset + HOST_PAGE_SIZE).min(total);
            if !is_all_zero(&bytes[offset..end]) {
                break;
            }
            offset = end;
        }
        if offset >= total {
            break;
        }
        // Coalesce contiguous non-zero pages into one write_all call.
        let run_start = offset;
        while offset < total {
            let end = (offset + HOST_PAGE_SIZE).min(total);
            if is_all_zero(&bytes[offset..end]) {
                break;
            }
            offset = end;
        }
        file.seek(SeekFrom::Start(run_start as u64))?;
        file.write_all(&bytes[run_start..offset])?;
    }
    file.set_len(total as u64)?;
    Ok(())
}

fn is_all_zero(slice: &[u8]) -> bool {
    let (prefix, middle, suffix) = unsafe { slice.align_to::<u128>() };
    prefix.iter().all(|&b| b == 0)
        && middle.iter().all(|&w| w == 0)
        && suffix.iter().all(|&b| b == 0)
}

pub fn read_snapshot(dir: &Path) -> io::Result<(SnapshotManifest, SnapshotState)> {
    let manifest_bytes = fs::read(dir.join("manifest.json"))?;
    let manifest: SnapshotManifest =
        serde_json::from_slice(&manifest_bytes).map_err(io::Error::other)?;
    if manifest.format_version != STATE_VERSION {
        return Err(invalid("unsupported snapshot manifest version"));
    }
    if manifest.architecture != "aarch64-apple-darwin" {
        return Err(invalid("snapshot was created for a different architecture"));
    }
    if manifest.memory_file != "base.mem" || manifest.state_file != "base.state" {
        return Err(invalid(
            "snapshot manifest contains an unsupported data file name",
        ));
    }
    let state_bytes = fs::read(dir.join(&manifest.state_file))?;
    let state = SnapshotState::decode(&state_bytes)?;
    if state.ram_size != manifest.ram_size {
        return Err(invalid("manifest and state RAM sizes differ"));
    }
    let memory_meta = fs::metadata(dir.join(&manifest.memory_file))?;
    if memory_meta.len() != manifest.ram_size {
        return Err(invalid("snapshot RAM file has incorrect length"));
    }
    Ok((manifest, state))
}

pub fn load_vcpu_state(path: &Path) -> io::Result<SnapshotState> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_STATE_BYTES as u64 {
        return Err(invalid("snapshot state exceeds maximum supported size"));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.read_to_end(&mut bytes)?;
    SnapshotState::decode(&bytes)
}

fn encode_uart(out: &mut Vec<u8>, s: Pl011State) {
    for v in [
        s.ilpr, s.ibrd, s.fbrd, s.lcr_h, s.cr, s.ifls, s.imsc, s.ris, s.dmacr,
    ] {
        put_u32(out, v);
    }
}

fn decode_uart(c: &mut Cursor<'_>) -> io::Result<Pl011State> {
    Ok(Pl011State {
        ilpr: c.u32()?,
        ibrd: c.u32()?,
        fbrd: c.u32()?,
        lcr_h: c.u32()?,
        cr: c.u32()?,
        ifls: c.u32()?,
        imsc: c.u32()?,
        ris: c.u32()?,
        dmacr: c.u32()?,
    })
}

fn temp_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(".{name}.{}.tmp", std::process::id()))
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(n)
            .ok_or_else(|| invalid("snapshot state offset overflow"))?;
        if end > self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated snapshot state",
            ));
        }
        let v = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(v)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_write_preserves_logical_size_and_content() {
        let dir = std::env::temp_dir().join(format!("cowsh-sparse-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.mem");
        let mut buf = vec![0u8; HOST_PAGE_SIZE * 6];
        buf[HOST_PAGE_SIZE + 17] = 0xAB;
        buf[HOST_PAGE_SIZE * 4 + 100] = 0xCD;
        {
            let mut f = File::create(&path).unwrap();
            write_sparse_pages(&mut f, &buf).unwrap();
        }
        let read_back = fs::read(&path).unwrap();
        assert_eq!(read_back, buf);
        let _ = fs::remove_dir_all(&dir);
    }
}
