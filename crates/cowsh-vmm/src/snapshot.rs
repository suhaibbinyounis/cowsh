use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cowsh_hv::{GP_REGS_ALL, Gic, GicParams, HvError, Reg, SimdFpReg, Vcpu, gic_icc_reg, sys_reg};
use serde::{Deserialize, Serialize};

use crate::devices::pl011::Pl011State;
use crate::devices::virtio_blk::VirtioBlkSnapshot;
use crate::devices::virtio_fs::VirtioFsSnapshot;
use crate::devices::virtio_net::VirtioNetSnapshot;
use crate::devices::virtio_queue::VirtqueueState;
use crate::devices::virtio_snd::VirtioSndSnapshot;
use crate::devices::virtio_vsock::VirtioVsockSnapshot;
use crate::ext4::validate_disk_size;
use crate::layout::{HOST_PAGE_SIZE, RAM_BASE};
use crate::memory::GuestMemory;
use crate::protocol::{MAILBOX_PAGE_SIZE, crc32};
use crate::sha256::{Sha256, sha256_hex, sha256_reader_hex};

const RENAME_SWAP: libc::c_uint = 0x0000_0002;
const RENAME_EXCL: libc::c_uint = 0x0000_0004;

unsafe extern "C" {
    fn renamex_np(
        from: *const libc::c_char,
        to: *const libc::c_char,
        flags: libc::c_uint,
    ) -> libc::c_int;
}

pub const SNAPSHOT_FORMAT_VERSION: u32 = 7;
pub const DEVICE_LAYOUT_VERSION: u32 = 4;
pub const HOST_OS_MINIMUM: &str = "15.0";
pub const GIC_VERSION: u32 = 3;
pub const DEFAULT_VCPU_COUNT: u32 = 1;
pub const MAX_VCPU_COUNT: u32 = 8;

const STATE_MAGIC: &[u8; 8] = b"COWSHST7";
const STATE_VERSION: u32 = SNAPSHOT_FORMAT_VERSION;
const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
const MINCORE_TOUCHED_MASK: u8 = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20;
static ZERO_HOST_PAGE: [u8; HOST_PAGE_SIZE] = [0u8; HOST_PAGE_SIZE];
static STAGING_NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotGicCompat {
    pub distributor_size: usize,
    pub redistributor_size: usize,
    pub spi_base: u32,
    pub spi_count: u32,
    pub vtimer_intid: u32,
}

impl From<&GicParams> for SnapshotGicCompat {
    fn from(params: &GicParams) -> Self {
        Self {
            distributor_size: params.distributor_size,
            redistributor_size: params.redistributor_size,
            spi_base: params.spi_intid_base,
            spi_count: params.spi_intid_count,
            vtimer_intid: params.vtimer_intid,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub vmm_version: String,
    pub architecture: String,
    pub host_os_minimum: String,
    pub memory_page_size: u64,
    pub ram_size: u64,
    pub vcpu_count: u32,
    pub gic_version: u32,
    pub device_layout_version: u32,
    pub gic: SnapshotGicCompat,
    pub created_at_unix: u64,
    pub memory_file: String,
    pub memory_sha256: String,
    pub state_file: String,
    pub state_sha256: String,
    pub kernel_sha256: Option<String>,
    pub initramfs_sha256: Option<String>,
    pub kernel_file: Option<String>,
    pub initrd_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IfExists {
    #[default]
    Error,
    Replace,
    KeepExisting,
}

#[derive(Debug, Clone)]
pub struct FreezeMetadata<'a> {
    pub gic: SnapshotGicCompat,
    pub kernel_sha256: Option<String>,
    pub initramfs_sha256: Option<String>,
    pub kernel_file: Option<&'a Path>,
    pub initrd_file: Option<&'a Path>,
    pub disk_file: Option<&'a str>,
    pub disk_sha256: Option<String>,
    pub disk_size: Option<u64>,
    pub if_exists: IfExists,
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
            // Skip legacy CNTP_TVAL_EL0 entries so they cannot clobber CNTP_CVAL_EL0.
            if reg == sys_reg::CNTP_TVAL_EL0 {
                continue;
            }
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
pub struct VcpuSnapshotEntry {
    pub online: bool,
    pub vtimer_offset: u64,
    pub vtimer_masked: bool,
    pub regs: VcpuSnapshot,
}

#[derive(Debug, Clone)]
pub struct SnapshotState {
    pub ram_size: u64,
    pub host_freeze_tick: u64,
    pub mailbox_ipa: Option<u64>,
    pub vcpus: Vec<VcpuSnapshotEntry>,
    pub gic: Vec<u8>,
    pub uart0: Pl011State,
    pub uart1: Pl011State,
    pub vsock: Option<VirtioVsockSnapshot>,
    pub blk: Option<VirtioBlkSnapshot>,
    pub net: Option<VirtioNetSnapshot>,
    pub fs: Option<VirtioFsSnapshot>,
    pub snd: Option<VirtioSndSnapshot>,
}

impl SnapshotState {
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        ram_size: usize,
        host_freeze_tick: u64,
        mailbox_ipa: Option<u64>,
        vcpus: Vec<VcpuSnapshotEntry>,
        gic: Vec<u8>,
        uart0: Pl011State,
        uart1: Pl011State,
        vsock: Option<VirtioVsockSnapshot>,
        blk: Option<VirtioBlkSnapshot>,
        net: Option<VirtioNetSnapshot>,
        fs: Option<VirtioFsSnapshot>,
        snd: Option<VirtioSndSnapshot>,
    ) -> Self {
        Self {
            ram_size: ram_size as u64,
            host_freeze_tick,
            mailbox_ipa,
            vcpus,
            gic,
            uart0,
            uart1,
            vsock,
            blk,
            net,
            fs,
            snd,
        }
    }

    fn encoded_size(&self) -> io::Result<usize> {
        let mut size = 8usize + 4 + 8 * 3 + 4; // header + vcpu_count
        for entry in &self.vcpus {
            let sys_bytes = entry
                .regs
                .sys_regs
                .len()
                .checked_mul(12)
                .ok_or_else(|| invalid("system register table size overflow"))?;
            let icc_bytes = entry
                .regs
                .icc_regs
                .len()
                .checked_mul(12)
                .ok_or_else(|| invalid("GIC ICC register table size overflow"))?;
            let entry_len = (1usize + 8 + 1 + 33 * 8 + 32 * 16 + 8 + 8 + 4 + 4)
                .checked_add(sys_bytes)
                .and_then(|v| v.checked_add(icc_bytes))
                .ok_or_else(|| invalid("vCPU snapshot entry size overflow"))?;
            size = size
                .checked_add(entry_len)
                .ok_or_else(|| invalid("snapshot state size overflow"))?;
        }
        size = size
            .checked_add(4)
            .and_then(|v| v.checked_add(self.gic.len()))
            .and_then(|v| v.checked_add(2 * 9 * 4)) // uart0 + uart1
            .and_then(|v| v.checked_add(1 + if self.vsock.is_some() { 28 + 3 * 31 } else { 0 }))
            .and_then(|v| v.checked_add(1 + if self.blk.is_some() { 28 + 31 } else { 0 }))
            .and_then(|v| {
                v.checked_add(
                    1 + if self.net.is_some() {
                        28 + 2 * 31 + 6
                    } else {
                        0
                    },
                )
            })
            .ok_or_else(|| invalid("snapshot state size overflow"))?;
        if self.fs.is_some() || self.snd.is_some() {
            size = size
                .checked_add(1 + if self.fs.is_some() { 28 + 2 * 31 } else { 0 })
                .and_then(|v| {
                    v.checked_add(if self.snd.is_some() {
                        1 + 28 + 4 * 31
                    } else {
                        0
                    })
                })
                .ok_or_else(|| invalid("snapshot state size overflow"))?;
        }
        size.checked_add(4) // trailing crc32
            .ok_or_else(|| invalid("snapshot state size overflow"))
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let vcpu_count: u32 = self
            .vcpus
            .len()
            .try_into()
            .map_err(|_| invalid("too many vCPUs in snapshot"))?;
        if vcpu_count == 0 || vcpu_count > MAX_VCPU_COUNT {
            return Err(invalid(format!(
                "invalid snapshot vCPU count {vcpu_count} (supported 1..={MAX_VCPU_COUNT})"
            )));
        }
        let expected_size = self.encoded_size()?;
        if expected_size > MAX_STATE_BYTES {
            return Err(invalid("snapshot state exceeds maximum supported size"));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(expected_size).map_err(|_| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "snapshot state allocation failed",
            )
        })?;
        out.extend_from_slice(STATE_MAGIC);
        put_u32(&mut out, STATE_VERSION);
        put_u64(&mut out, self.ram_size);
        put_u64(&mut out, self.host_freeze_tick);
        put_u64(&mut out, self.mailbox_ipa.unwrap_or(0));
        put_u32(&mut out, vcpu_count);
        for entry in &self.vcpus {
            encode_vcpu_entry(&mut out, entry)?;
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
        if let Some(ref vs) = self.vsock {
            out.push(1);
            encode_vsock(&mut out, vs);
        } else {
            out.push(0);
        }
        if let Some(ref blk) = self.blk {
            out.push(1);
            encode_blk(&mut out, blk);
        } else {
            out.push(0);
        }
        if let Some(ref net) = self.net {
            out.push(1);
            encode_net(&mut out, net);
        } else {
            out.push(0);
        }
        if self.fs.is_some() || self.snd.is_some() {
            if let Some(ref fs) = self.fs {
                out.push(1);
                encode_fs(&mut out, fs);
            } else {
                out.push(0);
            }
            if let Some(ref snd) = self.snd {
                out.push(1);
                encode_snd(&mut out, snd);
            }
        }
        let checksum = crc32(&out);
        put_u32(&mut out, checksum);
        if out.len() > MAX_STATE_BYTES {
            return Err(invalid("snapshot state exceeds maximum supported size"));
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 8 + 4 + 8 * 3 + 4 + 4 || bytes.len() > MAX_STATE_BYTES {
            return Err(invalid("invalid snapshot state size"));
        }
        let checksum_at = bytes.len() - 4;
        let expected_crc = u32::from_le_bytes(bytes[checksum_at..].try_into().unwrap());
        if crc32(&bytes[..checksum_at]) != expected_crc {
            return Err(invalid("snapshot state CRC32 mismatch"));
        }
        let mut c = Cursor::new(&bytes[..checksum_at]);
        let magic = c.take(8)?;
        if matches!(
            magic,
            b"COWSHST1" | b"COWSHST2" | b"COWSHST3" | b"COWSHST4" | b"COWSHST5" | b"COWSHST6"
        ) {
            return Err(invalid(
                "outdated snapshot state format; rebuild it with `cowsh freeze <name> --force`",
            ));
        }
        if magic != STATE_MAGIC {
            return Err(invalid("snapshot state magic mismatch"));
        }
        let version = c.u32()?;
        if version != STATE_VERSION {
            return Err(invalid(format!(
                "unsupported snapshot state version {version} (expected {STATE_VERSION})"
            )));
        }
        let ram_size = c.u64()?;
        let host_freeze_tick = c.u64()?;
        let mailbox_raw = c.u64()?;
        let mailbox_ipa = if mailbox_raw == 0 {
            None
        } else {
            let aligned = mailbox_raw.is_multiple_of(MAILBOX_PAGE_SIZE as u64);
            let in_bounds = ram_size > 0
                && mailbox_raw >= RAM_BASE
                && RAM_BASE
                    .checked_add(ram_size)
                    .and_then(|ram_end| {
                        mailbox_raw
                            .checked_add(MAILBOX_PAGE_SIZE as u64)
                            .map(|mb_end| mb_end <= ram_end)
                    })
                    .unwrap_or(false);
            if !aligned || !in_bounds {
                return Err(invalid(
                    "snapshot mailbox IPA is out of bounds or unaligned",
                ));
            }
            Some(mailbox_raw)
        };
        let vcpu_count = c.u32()?;
        if vcpu_count == 0 || vcpu_count > MAX_VCPU_COUNT {
            return Err(invalid(format!(
                "unsupported snapshot vCPU count {vcpu_count} (supported 1..={MAX_VCPU_COUNT})"
            )));
        }
        let mut vcpus = Vec::with_capacity(vcpu_count as usize);
        for _ in 0..vcpu_count {
            vcpus.push(decode_vcpu_entry(&mut c)?);
        }

        let gic_len = c.u32()? as usize;
        let gic = c.take(gic_len)?.to_vec();
        let uart0 = decode_uart(&mut c)?;
        let uart1 = decode_uart(&mut c)?;
        let vsock = match c.u8()? {
            0 => None,
            1 => Some(decode_vsock(&mut c)?),
            _ => return Err(invalid("invalid snapshot vsock presence byte")),
        };
        let blk = match c.u8()? {
            0 => None,
            1 => Some(decode_blk(&mut c)?),
            _ => return Err(invalid("invalid snapshot blk presence byte")),
        };
        let net = match c.u8()? {
            0 => None,
            1 => Some(decode_net(&mut c)?),
            _ => return Err(invalid("invalid snapshot net presence byte")),
        };
        let fs = if c.is_empty() {
            None
        } else {
            match c.u8()? {
                0 => None,
                1 => Some(decode_fs(&mut c)?),
                _ => return Err(invalid("invalid snapshot fs presence byte")),
            }
        };
        let snd = if c.is_empty() {
            None
        } else {
            match c.u8()? {
                0 => None,
                1 => Some(decode_snd(&mut c)?),
                _ => return Err(invalid("invalid snapshot snd presence byte")),
            }
        };
        if !c.is_empty() {
            return Err(invalid("unexpected trailing snapshot state bytes"));
        }
        if ram_size == 0 || !(ram_size as usize).is_multiple_of(HOST_PAGE_SIZE) {
            return Err(invalid("snapshot RAM size is not host-page aligned"));
        }
        Ok(Self {
            ram_size,
            host_freeze_tick,
            mailbox_ipa,
            vcpus,
            gic,
            uart0,
            uart1,
            vsock,
            blk,
            net,
            fs,
            snd,
        })
    }
}

fn encode_vcpu_entry(out: &mut Vec<u8>, entry: &VcpuSnapshotEntry) -> io::Result<()> {
    out.push(u8::from(entry.online));
    put_u64(out, entry.vtimer_offset);
    out.push(u8::from(entry.vtimer_masked));
    for value in entry.regs.gp_regs {
        put_u64(out, value);
    }
    for value in entry.regs.simd_regs {
        out.extend_from_slice(&value.to_le_bytes());
    }
    put_u64(out, entry.regs.fpcr);
    put_u64(out, entry.regs.fpsr);

    put_u32(
        out,
        entry
            .regs
            .sys_regs
            .len()
            .try_into()
            .map_err(|_| invalid("too many system registers"))?,
    );
    for (reg, value) in &entry.regs.sys_regs {
        put_u32(out, u32::from(*reg));
        put_u64(out, *value);
    }

    put_u32(
        out,
        entry
            .regs
            .icc_regs
            .len()
            .try_into()
            .map_err(|_| invalid("too many GIC ICC registers"))?,
    );
    for (reg, value) in &entry.regs.icc_regs {
        put_u32(out, u32::from(*reg));
        put_u64(out, *value);
    }
    Ok(())
}

fn decode_vcpu_entry(c: &mut Cursor<'_>) -> io::Result<VcpuSnapshotEntry> {
    let online = match c.u8()? {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid vcpu online byte")),
    };
    let vtimer_offset = c.u64()?;
    let vtimer_masked = match c.u8()? {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid vtimer mask value")),
    };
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

    static SORTED_SYS_REGS: OnceLock<Vec<u16>> = OnceLock::new();
    let allowed_sys = SORTED_SYS_REGS.get_or_init(|| {
        let mut regs = Vec::with_capacity(sys_reg::MUTABLE_SYS_REGS.len() + 1);
        regs.extend_from_slice(sys_reg::MUTABLE_SYS_REGS);
        regs.push(sys_reg::CNTP_TVAL_EL0);
        regs.sort_unstable();
        regs.dedup();
        regs
    });
    let sys_count = c.u32()? as usize;
    if sys_count > allowed_sys.len() {
        return Err(invalid("snapshot has too many system registers"));
    }
    const _: () = assert!(sys_reg::MUTABLE_SYS_REGS.len() < 256);
    let mut sys_regs = Vec::with_capacity(sys_count);
    let mut seen_sys = [0u64; 4]; // supports up to 256 allowed sys regs
    for _ in 0..sys_count {
        let id = c.u32()?;
        let reg = u16::try_from(id).map_err(|_| invalid("system register ID is out of range"))?;
        let Ok(idx) = allowed_sys.binary_search(&reg) else {
            return Err(invalid(format!(
                "snapshot contains disallowed system register ID 0x{reg:04x}"
            )));
        };
        let bit = 1u64 << (idx & 63);
        if (seen_sys[idx >> 6] & bit) != 0 {
            return Err(invalid(format!(
                "snapshot contains duplicate system register ID 0x{reg:04x}"
            )));
        }
        seen_sys[idx >> 6] |= bit;
        sys_regs.push((reg, c.u64()?));
    }

    static SORTED_ICC_REGS: OnceLock<Vec<u16>> = OnceLock::new();
    let allowed_icc = SORTED_ICC_REGS.get_or_init(|| {
        let mut regs = gic_icc_reg::EL1_ICC_REGS.to_vec();
        regs.sort_unstable();
        regs.dedup();
        regs
    });
    let icc_count = c.u32()? as usize;
    if icc_count > allowed_icc.len() {
        return Err(invalid("snapshot has too many GIC ICC registers"));
    }
    const _: () = assert!(gic_icc_reg::EL1_ICC_REGS.len() <= 64);
    let mut icc_regs = Vec::with_capacity(icc_count);
    let mut seen_icc = 0u64; // supports up to 64 allowed ICC regs
    for _ in 0..icc_count {
        let id = c.u32()?;
        let reg = u16::try_from(id).map_err(|_| invalid("GIC ICC register ID is out of range"))?;
        let Ok(idx) = allowed_icc.binary_search(&reg) else {
            return Err(invalid(format!(
                "snapshot contains disallowed GIC ICC register ID 0x{reg:04x}"
            )));
        };
        let bit = 1u64 << idx;
        if (seen_icc & bit) != 0 {
            return Err(invalid(format!(
                "snapshot contains duplicate GIC ICC register ID 0x{reg:04x}"
            )));
        }
        seen_icc |= bit;
        icc_regs.push((reg, c.u64()?));
    }

    Ok(VcpuSnapshotEntry {
        online,
        vtimer_offset,
        vtimer_masked,
        regs: VcpuSnapshot {
            gp_regs,
            simd_regs,
            fpcr,
            fpsr,
            sys_regs,
            icc_regs,
        },
    })
}

/// Advisory file lock serializing freeze/remove writers against shared snapshot readers.
pub struct SnapshotLock {
    file: File,
}

impl SnapshotLock {
    pub fn acquire_for_dir(dir: &Path) -> io::Result<Self> {
        Self::acquire_exclusive(dir)
    }

    pub fn acquire_exclusive(dir: &Path) -> io::Result<Self> {
        let (parent, snap_name) = split_snapshot_dir(dir)?;
        fs::create_dir_all(parent)?;
        let file = open_lock_file(parent, snap_name, true)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file })
    }

    pub fn acquire_shared(dir: &Path) -> io::Result<Option<Self>> {
        let (parent, snap_name) = split_snapshot_dir(dir)?;
        let file = match open_lock_file(parent, snap_name, true) {
            Ok(f) => f,
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(libc::EROFS) =>
            {
                match open_lock_file(parent, snap_name, false) {
                    Ok(f) => f,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            Err(err) => return Err(err),
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(Self { file }))
    }
}

fn open_lock_file(parent: &Path, snap_name: &str, create: bool) -> io::Result<File> {
    let dir_fd = open_dir_nofollow(parent)?;
    let lock_name = format!(".freeze-{snap_name}.lock");
    let c_name = CString::new(lock_name.as_bytes()).map_err(|e| invalid(e.to_string()))?;
    let fd = unsafe {
        if create {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        } else {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        }
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(invalid(format!(
            "snapshot lock `{lock_name}` is not a regular file"
        )));
    }
    Ok(file)
}

impl Drop for SnapshotLock {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SnapshotOpenTimings {
    pub manifest_ms: f64,
    pub state_ms: f64,
}

/// Validated snapshot handles bound via `dir_fd` + `openat(O_NOFOLLOW)` under `LOCK_SH`.
pub struct OpenedSnapshot {
    pub manifest: SnapshotManifest,
    pub state: SnapshotState,
    pub memory_file: File,
    pub disk_file: Option<File>,
    pub timings: SnapshotOpenTimings,
    _lock: Option<SnapshotLock>,
}

struct StagingDirGuard(PathBuf);

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = remove_path_any(&self.0);
    }
}

fn remove_path_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub enum StagedFreeze<'a> {
    KeptExisting(Box<SnapshotManifest>),
    Active(SnapshotStaging<'a>),
}

/// Exclusive snapshot transaction holding `.freeze-<name>.lock` and a staging directory so
/// disk images (`base.ext4`), `base.mem`, `base.state`, and `manifest.json` publish atomically.
pub struct SnapshotStaging<'a> {
    dir: &'a Path,
    parent: &'a Path,
    staging_dir: PathBuf,
    if_exists: IfExists,
    _guard: StagingDirGuard,
    _lock: SnapshotLock,
}

impl<'a> SnapshotStaging<'a> {
    pub fn begin(
        dir: &'a Path,
        expected_gic: &SnapshotGicCompat,
        if_exists: IfExists,
    ) -> io::Result<StagedFreeze<'a>> {
        let lock = SnapshotLock::acquire_for_dir(dir)?;
        let (parent, snap_name) = split_snapshot_dir(dir)?;
        fs::create_dir_all(parent)?;
        cleanup_stale_transaction_dirs(parent, snap_name)?;

        let dir_exists = match fs::symlink_metadata(dir) {
            Ok(_) => true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        if dir_exists {
            match if_exists {
                IfExists::Error => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "snapshot {} already exists; remove it (`cowsh snapshot rm {snap_name}`) or pass `--force`",
                            dir.display()
                        ),
                    ));
                }
                IfExists::KeepExisting => {
                    let opened = open_snapshot_unlocked(dir, Some(expected_gic))?;
                    return Ok(StagedFreeze::KeptExisting(Box::new(opened.manifest)));
                }
                IfExists::Replace => {}
            }
        }

        let staging_dir = unique_sibling_dir(parent, snap_name, "staging");
        fs::create_dir(&staging_dir)?;
        Ok(StagedFreeze::Active(Self {
            dir,
            parent,
            staging_dir: staging_dir.clone(),
            if_exists,
            _guard: StagingDirGuard(staging_dir),
            _lock: lock,
        }))
    }

    pub fn staging_dir(&self) -> &Path {
        &self.staging_dir
    }

    pub fn commit(
        self,
        memory: &GuestMemory,
        state: &SnapshotState,
        meta: &FreezeMetadata<'_>,
    ) -> io::Result<SnapshotManifest> {
        write_into_staging_and_publish(
            &self.staging_dir,
            self.dir,
            self.parent,
            self.if_exists,
            memory,
            state,
            meta,
        )
    }
}

pub fn write_snapshot(
    dir: &Path,
    memory: &GuestMemory,
    state: &SnapshotState,
    meta: &FreezeMetadata<'_>,
) -> io::Result<SnapshotManifest> {
    match SnapshotStaging::begin(dir, &meta.gic, meta.if_exists)? {
        StagedFreeze::KeptExisting(manifest) => Ok(*manifest),
        StagedFreeze::Active(staging) => staging.commit(memory, state, meta),
    }
}

fn write_into_staging_and_publish(
    staging_dir: &Path,
    dir: &Path,
    parent: &Path,
    if_exists: IfExists,
    memory: &GuestMemory,
    state: &SnapshotState,
    meta: &FreezeMetadata<'_>,
) -> io::Result<SnapshotManifest> {
    if state.ram_size != memory.size() as u64 {
        return Err(invalid(
            "snapshot state RAM size does not match guest memory",
        ));
    }

    let memory_path = staging_dir.join("base.mem");
    let state_path = staging_dir.join("base.state");
    let manifest_path = staging_dir.join("manifest.json");

    let mut mem_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&memory_path)?;
    let memory_sha256 = write_sparse_and_hash(&mut mem_file, memory)?;
    mem_file.sync_all()?;
    drop(mem_file);

    let state_bytes = state.encode()?;
    let state_sha256 = sha256_hex(&state_bytes);
    let mut state_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&state_path)?;
    state_file.write_all(&state_bytes)?;
    state_file.sync_all()?;
    drop(state_file);

    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let manifest = SnapshotManifest {
        format_version: STATE_VERSION,
        vmm_version: env!("CARGO_PKG_VERSION").to_owned(),
        architecture: "aarch64-apple-darwin".to_owned(),
        host_os_minimum: HOST_OS_MINIMUM.to_owned(),
        memory_page_size: HOST_PAGE_SIZE as u64,
        ram_size: memory.size() as u64,
        vcpu_count: state.vcpus.len() as u32,
        gic_version: GIC_VERSION,
        device_layout_version: DEVICE_LAYOUT_VERSION,
        gic: meta.gic,
        created_at_unix,
        memory_file: "base.mem".to_owned(),
        memory_sha256,
        state_file: "base.state".to_owned(),
        state_sha256,
        kernel_sha256: meta.kernel_sha256.clone(),
        initramfs_sha256: meta.initramfs_sha256.clone(),
        kernel_file: meta.kernel_file.map(|p| p.to_string_lossy().into_owned()),
        initrd_file: meta.initrd_file.map(|p| p.to_string_lossy().into_owned()),
        disk_file: meta.disk_file.map(str::to_owned),
        disk_sha256: meta.disk_sha256.clone(),
        disk_size: meta.disk_size,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manifest_path)?;
    file.write_all(&json)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);

    // Self-validate via O_DIRECTORY + openat before making the directory visible.
    let _ = open_snapshot_unlocked(staging_dir, Some(&meta.gic))?;
    sync_dir(staging_dir)?;

    atomic_publish_dir(staging_dir, dir, if_exists == IfExists::Replace)?;
    sync_dir(parent)?;
    // If RENAME_SWAP ran, staging_dir now holds the superseded snapshot; StagingDirGuard cleans it up.
    Ok(manifest)
}

/// Atomically publishes a staged directory at `dest` without leaving an empty/missing window.
/// When `replace` is true and `dest` exists, macOS `RENAME_SWAP` exchanges them in one syscall
/// so `staged` receives the old directory for deferred cleanup.
pub fn atomic_publish_dir(staged: &Path, dest: &Path, replace: bool) -> io::Result<()> {
    let c_staged = path_to_cstring(staged)?;
    let c_dest = path_to_cstring(dest)?;

    let excl_rc = unsafe { renamex_np(c_staged.as_ptr(), c_dest.as_ptr(), RENAME_EXCL) };
    if excl_rc == 0 {
        return Ok(());
    }
    let excl_err = io::Error::last_os_error();
    if excl_err.kind() != io::ErrorKind::AlreadyExists || !replace {
        return Err(excl_err);
    }

    let swap_rc = unsafe { renamex_np(c_staged.as_ptr(), c_dest.as_ptr(), RENAME_SWAP) };
    if swap_rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Atomically unpublishes and removes a snapshot directory under its exclusive advisory lock.
pub fn remove_snapshot_dir(dir: &Path) -> io::Result<()> {
    let _lock = SnapshotLock::acquire_exclusive(dir)?;
    let (parent, snap_name) = split_snapshot_dir(dir)?;
    cleanup_stale_transaction_dirs(parent, snap_name)?;
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("snapshot {} does not exist", dir.display()),
            ));
        }
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        fs::remove_file(dir)?;
        sync_dir(parent)?;
        return Ok(());
    }
    let trash_dir = unique_sibling_dir(parent, snap_name, "trash");
    fs::rename(dir, &trash_dir)?;
    sync_dir(parent)?;
    fs::remove_dir_all(&trash_dir)
}

/// Writes guest RAM sparsely (skipping zero 16 KB host pages) and computes SHA-256 in a single
/// pass. Uses `mincore(2)` on anonymous VM allocations so untouched pages stay un-faulted.
fn write_sparse_and_hash(file: &mut File, memory: &GuestMemory) -> io::Result<String> {
    let bytes = memory.as_slice();
    let total = bytes.len();
    let page_count = total.div_ceil(HOST_PAGE_SIZE);
    let mut incore = if memory.is_anonymous() {
        let mut vec = vec![0u8; page_count];
        let rc = unsafe { libc::mincore(memory.host_ptr().cast(), total, vec.as_mut_ptr().cast()) };
        if rc == 0 { Some(vec) } else { None }
    } else {
        None
    };

    let mut hasher = Sha256::new();
    let mut offset = 0usize;
    let mut page_idx = 0usize;
    while offset < total {
        // Find start of next non-zero 16 KB page, hashing skipped holes using static ZERO_HOST_PAGE.
        while offset < total {
            let end = (offset + HOST_PAGE_SIZE).min(total);
            let page_len = end - offset;
            if !page_is_zero(&bytes[offset..end], incore.as_deref(), page_idx) {
                break;
            }
            hasher.update(&ZERO_HOST_PAGE[..page_len]);
            offset = end;
            page_idx += 1;
        }
        if offset >= total {
            break;
        }
        // Coalesce contiguous non-zero pages into one write_all and one SHA-256 update.
        let run_start = offset;
        while offset < total {
            let end = (offset + HOST_PAGE_SIZE).min(total);
            if page_is_zero(&bytes[offset..end], incore.as_deref(), page_idx) {
                break;
            }
            offset = end;
            page_idx += 1;
        }
        let chunk = &bytes[run_start..offset];
        hasher.update(chunk);
        file.seek(SeekFrom::Start(run_start as u64))?;
        file.write_all(chunk)?;
    }
    let _ = &mut incore;
    file.set_len(total as u64)?;
    Ok(hasher.finalize_hex())
}

fn page_is_zero(slice: &[u8], incore: Option<&[u8]>, page_idx: usize) -> bool {
    if let Some(flags) = incore
        && let Some(&flag) = flags.get(page_idx)
        && (flag & MINCORE_TOUCHED_MASK) == 0
    {
        return true;
    }
    is_all_zero(slice)
}

fn is_all_zero(slice: &[u8]) -> bool {
    let (prefix, middle, suffix) = unsafe { slice.align_to::<u128>() };
    prefix.iter().all(|&b| b == 0)
        && middle.iter().all(|&w| w == 0)
        && suffix.iter().all(|&b| b == 0)
}

pub fn read_snapshot(dir: &Path) -> io::Result<(SnapshotManifest, SnapshotState)> {
    read_snapshot_with_gic(dir, None)
}

pub fn read_snapshot_with_gic(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
) -> io::Result<(SnapshotManifest, SnapshotState)> {
    let opened = open_snapshot_for_thaw(dir, expected_gic)?;
    Ok((opened.manifest, opened.state))
}

/// Acquires `LOCK_SH`, opens `dir` via `O_DIRECTORY | O_NOFOLLOW`, opens `manifest.json`,
/// `base.state`, and `base.mem` from that directory fd with `O_NOFOLLOW`, validates state and
/// compatibility, and keeps `memory_file` open so `mmap` uses the exact validated descriptor.
pub fn open_snapshot_for_thaw(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
) -> io::Result<OpenedSnapshot> {
    open_snapshot_for_thaw_opts(dir, expected_gic, true)
}

/// Opens a snapshot for thaw, optionally skipping the redundant SHA-256 hash over `base.state`
/// (e.g. for pool workers launched by a coordinator that already validated the snapshot).
/// Manifest compatibility, `O_NOFOLLOW`, file sizes, and `base.state` CRC-32 are always verified.
pub fn open_snapshot_for_thaw_opts(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
    verify_state_sha256: bool,
) -> io::Result<OpenedSnapshot> {
    let lock = SnapshotLock::acquire_shared(dir)?;
    let mut opened = open_snapshot_unlocked_opts(dir, expected_gic, verify_state_sha256)?;
    opened._lock = lock;
    Ok(opened)
}

pub(crate) fn open_snapshot_unlocked(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
) -> io::Result<OpenedSnapshot> {
    open_snapshot_unlocked_opts(dir, expected_gic, true)
}

fn open_snapshot_unlocked_opts(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
    verify_state_sha256: bool,
) -> io::Result<OpenedSnapshot> {
    let t0 = Instant::now();
    let dir_fd = open_dir_nofollow(dir)?;
    let manifest_bytes = read_bounded_at(&dir_fd, "manifest.json", 256 * 1024)?;
    let manifest: SnapshotManifest = match serde_json::from_slice(&manifest_bytes) {
        Ok(m) => m,
        Err(err) => {
            if let Ok(raw_value) = serde_json::from_slice::<serde_json::Value>(&manifest_bytes)
                && let Some(version) = raw_value.get("format_version").and_then(|v| v.as_u64())
                && version != u64::from(STATE_VERSION)
            {
                return Err(invalid(format!(
                    "unsupported snapshot format version {version} (expected {STATE_VERSION}); rebuild with `cowsh freeze <name> --force`"
                )));
            }
            return Err(invalid(format!("invalid manifest: {err}")));
        }
    };

    validate_manifest_compat(&manifest, expected_gic)?;
    let manifest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t_state = Instant::now();
    let state_bytes = read_bounded_at(&dir_fd, &manifest.state_file, MAX_STATE_BYTES)?;
    if verify_state_sha256 {
        let actual_state_sha = sha256_hex(&state_bytes);
        if !actual_state_sha.eq_ignore_ascii_case(&manifest.state_sha256) {
            return Err(invalid(format!(
                "snapshot state SHA-256 mismatch (expected {}, got {actual_state_sha})",
                manifest.state_sha256
            )));
        }
    }

    let state = SnapshotState::decode(&state_bytes)?;
    if state.ram_size != manifest.ram_size {
        return Err(invalid("manifest and state RAM sizes differ"));
    }
    if state.vcpus.len() != manifest.vcpu_count as usize {
        return Err(invalid("manifest and state vCPU counts differ"));
    }

    let memory_file = openat_regular_file(&dir_fd, &manifest.memory_file)?;
    let memory_meta = memory_file.metadata()?;
    if memory_meta.len() != manifest.ram_size {
        return Err(invalid(format!(
            "snapshot RAM file has length {}, expected {}",
            memory_meta.len(),
            manifest.ram_size
        )));
    }
    let disk_file = match (&manifest.disk_file, manifest.disk_size) {
        (Some(name), Some(expected_len)) => {
            if state.blk.is_none() {
                return Err(invalid(
                    "snapshot manifest specifies base.ext4 but state has no virtio-blk state",
                ));
            }
            let f = openat_regular_file(&dir_fd, name)?;
            let meta = f.metadata()?;
            if meta.len() != expected_len {
                return Err(invalid(format!(
                    "snapshot disk file has length {}, expected {expected_len}",
                    meta.len()
                )));
            }
            Some(f)
        }
        (None, None) => {
            if state.blk.is_some() {
                return Err(invalid(
                    "snapshot state contains virtio-blk state without manifest disk entry",
                ));
            }
            None
        }
        _ => return Err(invalid("inconsistent snapshot manifest disk metadata")),
    };
    let state_ms = t_state.elapsed().as_secs_f64() * 1000.0;
    Ok(OpenedSnapshot {
        manifest,
        state,
        memory_file,
        disk_file,
        timings: SnapshotOpenTimings {
            manifest_ms,
            state_ms,
        },
        _lock: None,
    })
}

/// Validates manifest metadata plus full SHA-256 digests of `base.state`, `base.mem`, and optional `base.ext4`.
pub fn verify_snapshot(
    dir: &Path,
    expected_gic: Option<&SnapshotGicCompat>,
) -> io::Result<SnapshotManifest> {
    let mut opened = open_snapshot_for_thaw(dir, expected_gic)?;
    verify_snapshot_digests(&mut opened)?;
    Ok(opened.manifest)
}

pub(crate) fn verify_snapshot_digests(opened: &mut OpenedSnapshot) -> io::Result<()> {
    opened.memory_file.seek(SeekFrom::Start(0))?;
    let actual_mem_sha = sha256_reader_hex(&mut opened.memory_file)?;
    opened.memory_file.seek(SeekFrom::Start(0))?;
    if !actual_mem_sha.eq_ignore_ascii_case(&opened.manifest.memory_sha256) {
        return Err(invalid(format!(
            "snapshot memory SHA-256 mismatch (expected {}, got {actual_mem_sha})",
            opened.manifest.memory_sha256
        )));
    }
    if let (Some(disk_file), Some(expected_disk_sha)) = (
        opened.disk_file.as_mut(),
        opened.manifest.disk_sha256.as_deref(),
    ) {
        disk_file.seek(SeekFrom::Start(0))?;
        let actual_disk_sha = sha256_reader_hex(disk_file)?;
        disk_file.seek(SeekFrom::Start(0))?;
        if !actual_disk_sha.eq_ignore_ascii_case(expected_disk_sha) {
            return Err(invalid(format!(
                "snapshot disk SHA-256 mismatch (expected {expected_disk_sha}, got {actual_disk_sha})"
            )));
        }
    }
    Ok(())
}

fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    let c_dir = path_to_cstring(dir)?;
    let fd = unsafe {
        libc::open(
            c_dir.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn openat_regular_file(dir_fd: &File, name: &str) -> io::Result<File> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(invalid(format!("invalid snapshot component `{name}`")));
    }
    let c_name = CString::new(name).map_err(|e| invalid(e.to_string()))?;
    let fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(invalid(format!(
            "snapshot component `{name}` is not a regular file"
        )));
    }
    Ok(file)
}

fn read_bounded_at(dir_fd: &File, name: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut file = openat_regular_file(dir_fd, name)?;
    let len = file.metadata()?.len();
    if len > max_bytes as u64 {
        return Err(invalid(format!(
            "snapshot component `{name}` exceeds maximum supported size ({max_bytes} bytes)"
        )));
    }
    let mut out = vec![0u8; len as usize];
    file.read_exact(&mut out)?;
    Ok(out)
}

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))
}

pub fn validate_manifest_compat(
    manifest: &SnapshotManifest,
    expected_gic: Option<&SnapshotGicCompat>,
) -> io::Result<()> {
    if manifest.format_version != STATE_VERSION {
        return Err(invalid(format!(
            "unsupported snapshot format version {} (expected {STATE_VERSION}); rebuild with `cowsh freeze <name> --force`",
            manifest.format_version
        )));
    }
    let current_vmm = env!("CARGO_PKG_VERSION");
    if !vmm_versions_compatible(&manifest.vmm_version, current_vmm) {
        return Err(invalid(format!(
            "snapshot was created by cowsh {} (current VMM is {current_vmm}); rebuild with `cowsh freeze <name> --force`",
            manifest.vmm_version
        )));
    }
    if manifest.architecture != "aarch64-apple-darwin" {
        return Err(invalid(format!(
            "snapshot was created for `{}` (host is `aarch64-apple-darwin`)",
            manifest.architecture
        )));
    }
    if manifest.host_os_minimum != HOST_OS_MINIMUM {
        return Err(invalid(format!(
            "snapshot targets host OS `>= {}` (expected `>= {HOST_OS_MINIMUM}`)",
            manifest.host_os_minimum
        )));
    }
    let min_os = parse_major_minor(&manifest.host_os_minimum)
        .ok_or_else(|| invalid("snapshot manifest contains invalid host_os_minimum"))?;
    if let Some(host_os) = read_macos_version()
        && host_os < min_os
    {
        return Err(invalid(format!(
            "snapshot requires macOS >= {} (running macOS {}.{})",
            manifest.host_os_minimum, host_os.0, host_os.1
        )));
    }
    if manifest.memory_page_size != HOST_PAGE_SIZE as u64 {
        return Err(invalid(format!(
            "snapshot host page size {} does not match runtime page size {HOST_PAGE_SIZE}",
            manifest.memory_page_size
        )));
    }
    if manifest.vcpu_count == 0 || manifest.vcpu_count > MAX_VCPU_COUNT {
        return Err(invalid(format!(
            "snapshot vCPU count {} is unsupported (supported 1..={MAX_VCPU_COUNT})",
            manifest.vcpu_count
        )));
    }
    if manifest.gic_version != GIC_VERSION {
        return Err(invalid(format!(
            "snapshot GIC version {} is unsupported (expected GICv{GIC_VERSION})",
            manifest.gic_version
        )));
    }
    if manifest.device_layout_version != DEVICE_LAYOUT_VERSION {
        return Err(invalid(format!(
            "snapshot device layout version {} is incompatible with runtime layout {DEVICE_LAYOUT_VERSION}; rebuild with `cowsh freeze <name> --force`",
            manifest.device_layout_version
        )));
    }
    if manifest.memory_file != "base.mem" || manifest.state_file != "base.state" {
        return Err(invalid(
            "snapshot manifest contains an unsupported data file name",
        ));
    }
    if !is_sha256_hex(&manifest.memory_sha256) || !is_sha256_hex(&manifest.state_sha256) {
        return Err(invalid(
            "snapshot manifest contains malformed SHA-256 digest",
        ));
    }
    if let Some(ref k) = manifest.kernel_sha256
        && !is_sha256_hex(k)
    {
        return Err(invalid(
            "snapshot manifest contains malformed kernel SHA-256",
        ));
    }
    if let Some(ref i) = manifest.initramfs_sha256
        && !is_sha256_hex(i)
    {
        return Err(invalid(
            "snapshot manifest contains malformed initramfs SHA-256",
        ));
    }
    match (
        manifest.disk_file.as_deref(),
        manifest.disk_sha256.as_deref(),
        manifest.disk_size,
    ) {
        (None, None, None) => {}
        (Some("base.ext4"), Some(sha), Some(size))
            if is_sha256_hex(sha) && validate_disk_size(size).is_ok() => {}
        _ => {
            return Err(invalid("snapshot manifest contains invalid disk metadata"));
        }
    }
    if let Some(host_gic) = expected_gic
        && manifest.gic != *host_gic
    {
        return Err(invalid(
            "snapshot GIC topology differs from host Hypervisor.framework parameters; rebuild with `cowsh freeze <name> --force`",
        ));
    }
    Ok(())
}

pub fn load_vcpu_state(path: &Path) -> io::Result<SnapshotState> {
    let c_path = path_to_cstring(path)?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(invalid("snapshot state path is not a regular file"));
    }
    let len = meta.len();
    if len > MAX_STATE_BYTES as u64 {
        return Err(invalid("snapshot state exceeds maximum supported size"));
    }
    let mut bytes = Vec::new();
    bytes.try_reserve(len as usize).map_err(|_| {
        io::Error::new(
            io::ErrorKind::OutOfMemory,
            "snapshot state buffer allocation failed",
        )
    })?;
    file.take(MAX_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STATE_BYTES {
        return Err(invalid("snapshot state exceeds maximum supported size"));
    }
    SnapshotState::decode(&bytes)
}

fn split_snapshot_dir(dir: &Path) -> io::Result<(&Path, &str)> {
    let parent = match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let snap_name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.starts_with('.'))
        .ok_or_else(|| invalid("invalid snapshot directory name"))?;
    Ok((parent, snap_name))
}

fn unique_sibling_dir(parent: &Path, snap_name: &str, role: &str) -> PathBuf {
    let nonce = STAGING_NONCE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".{role}-{snap_name}-{}-{nonce}",
        std::process::id()
    ))
}

fn is_pid_nonce_suffix(suffix: &str) -> bool {
    let Some((pid, nonce)) = suffix.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !nonce.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && nonce.bytes().all(|b| b.is_ascii_digit())
}

fn cleanup_stale_transaction_dirs(parent: &Path, snap_name: &str) -> io::Result<()> {
    let staging_prefix = format!(".staging-{snap_name}-");
    let trash_prefix = format!(".trash-{snap_name}-");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let suffix = name
            .strip_prefix(&staging_prefix)
            .or_else(|| name.strip_prefix(&trash_prefix));
        if suffix.is_some_and(is_pid_nonce_suffix) && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn sync_dir(path: &Path) -> io::Result<()> {
    let dir_file = open_dir_nofollow(path)?;
    match dir_file.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) => Ok(()),
        Err(err) => Err(err),
    }
}

fn parse_numeric_part(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn parse_major_minor(v: &str) -> Option<(u64, u64)> {
    let mut parts = v.split('.');
    let major = parse_numeric_part(parts.next()?)?;
    let minor = parts.next().and_then(parse_numeric_part).unwrap_or(0);
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor))
}

fn read_macos_version() -> Option<(u64, u64)> {
    static MACOS_VERSION: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    *MACOS_VERSION.get_or_init(|| {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || len == 0 {
            return None;
        }
        let end = buf[..len].iter().position(|&b| b == 0).unwrap_or(len);
        let s = std::str::from_utf8(&buf[..end]).ok()?.trim();
        let mut parts = s.split('.');
        let major = parse_numeric_part(parts.next()?)?;
        let minor = parts.next().and_then(parse_numeric_part).unwrap_or(0);
        Some((major, minor))
    })
}

/// Allows patch-level VMM upgrades (same `major.minor`) to keep using existing snapshots
/// whenever `format_version`, `device_layout_version`, and GIC topology remain compatible.
fn vmm_versions_compatible(snapshot_ver: &str, current_ver: &str) -> bool {
    if snapshot_ver == current_ver {
        return true;
    }
    let parse_semver = |v: &str| -> Option<(u64, u64, u64)> {
        let core = v.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parse_numeric_part(parts.next()?)?;
        let minor = parse_numeric_part(parts.next()?)?;
        let patch = parse_numeric_part(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some((major, minor, patch))
    };
    match (parse_semver(snapshot_ver), parse_semver(current_ver)) {
        (Some((maj_a, min_a, _)), Some((maj_b, min_b, _))) => maj_a == maj_b && min_a == min_b,
        _ => false,
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn encode_uart(out: &mut Vec<u8>, s: Pl011State) {
    for v in [
        s.ilpr, s.ibrd, s.fbrd, s.lcr_h, s.cr, s.ifls, s.imsc, s.ris, s.dmacr,
    ] {
        put_u32(out, v);
    }
}

fn encode_virtqueue(out: &mut Vec<u8>, q: VirtqueueState) {
    out.extend_from_slice(&q.num.to_le_bytes());
    out.push(u8::from(q.ready));
    put_u64(out, q.desc_addr);
    put_u64(out, q.driver_addr);
    put_u64(out, q.device_addr);
    out.extend_from_slice(&q.last_avail_idx.to_le_bytes());
    out.extend_from_slice(&q.used_idx.to_le_bytes());
}

fn decode_virtqueue(c: &mut Cursor<'_>) -> io::Result<VirtqueueState> {
    let num = u16::from_le_bytes(c.take(2)?.try_into().unwrap());
    let ready = match c.u8()? {
        0 => false,
        1 => true,
        _ => return Err(invalid("invalid snapshot virtqueue ready flag")),
    };
    let desc_addr = c.u64()?;
    let driver_addr = c.u64()?;
    let device_addr = c.u64()?;
    let last_avail_idx = u16::from_le_bytes(c.take(2)?.try_into().unwrap());
    let used_idx = u16::from_le_bytes(c.take(2)?.try_into().unwrap());
    Ok(VirtqueueState {
        num,
        ready,
        desc_addr,
        driver_addr,
        device_addr,
        last_avail_idx,
        used_idx,
    })
}

fn encode_vsock(out: &mut Vec<u8>, vs: &VirtioVsockSnapshot) {
    put_u32(out, vs.device_features_sel);
    put_u64(out, vs.driver_features);
    put_u32(out, vs.driver_features_sel);
    put_u32(out, vs.queue_sel);
    put_u32(out, vs.interrupt_status);
    put_u32(out, vs.status);
    for &q in &vs.queues {
        encode_virtqueue(out, q);
    }
}

fn encode_blk(out: &mut Vec<u8>, blk: &VirtioBlkSnapshot) {
    put_u32(out, blk.device_features_sel);
    put_u64(out, blk.driver_features);
    put_u32(out, blk.driver_features_sel);
    put_u32(out, blk.queue_sel);
    put_u32(out, blk.interrupt_status);
    put_u32(out, blk.status);
    encode_virtqueue(out, blk.queue);
}

fn encode_net(out: &mut Vec<u8>, net: &VirtioNetSnapshot) {
    put_u32(out, net.device_features_sel);
    put_u64(out, net.driver_features);
    put_u32(out, net.driver_features_sel);
    put_u32(out, net.queue_sel);
    put_u32(out, net.interrupt_status);
    put_u32(out, net.status);
    for &q in &net.queues {
        encode_virtqueue(out, q);
    }
    out.extend_from_slice(&net.mac);
}

fn encode_fs(out: &mut Vec<u8>, fs: &VirtioFsSnapshot) {
    put_u32(out, fs.device_features_sel);
    put_u64(out, fs.driver_features);
    put_u32(out, fs.driver_features_sel);
    put_u32(out, fs.queue_sel);
    put_u32(out, fs.interrupt_status);
    put_u32(out, fs.status);
    for &q in &fs.queues {
        encode_virtqueue(out, q);
    }
}

fn encode_snd(out: &mut Vec<u8>, snd: &VirtioSndSnapshot) {
    put_u32(out, snd.device_features_sel);
    put_u64(out, snd.driver_features);
    put_u32(out, snd.driver_features_sel);
    put_u32(out, snd.queue_sel);
    put_u32(out, snd.interrupt_status);
    put_u32(out, snd.status);
    for &q in &snd.queues {
        encode_virtqueue(out, q);
    }
}

fn decode_vsock(c: &mut Cursor<'_>) -> io::Result<VirtioVsockSnapshot> {
    let device_features_sel = c.u32()?;
    let driver_features = c.u64()?;
    let driver_features_sel = c.u32()?;
    let queue_sel = c.u32()?;
    let interrupt_status = c.u32()?;
    let status = c.u32()?;
    let mut queues = [VirtqueueState::default(); 3];
    for q in &mut queues {
        *q = decode_virtqueue(c)?;
    }
    Ok(VirtioVsockSnapshot {
        device_features_sel,
        driver_features,
        driver_features_sel,
        queue_sel,
        interrupt_status,
        status,
        queues,
    })
}

fn decode_blk(c: &mut Cursor<'_>) -> io::Result<VirtioBlkSnapshot> {
    let device_features_sel = c.u32()?;
    let driver_features = c.u64()?;
    let driver_features_sel = c.u32()?;
    let queue_sel = c.u32()?;
    let interrupt_status = c.u32()?;
    let status = c.u32()?;
    let queue = decode_virtqueue(c)?;
    Ok(VirtioBlkSnapshot {
        device_features_sel,
        driver_features,
        driver_features_sel,
        queue_sel,
        interrupt_status,
        status,
        queue,
    })
}

fn decode_net(c: &mut Cursor<'_>) -> io::Result<VirtioNetSnapshot> {
    let device_features_sel = c.u32()?;
    let driver_features = c.u64()?;
    let driver_features_sel = c.u32()?;
    let queue_sel = c.u32()?;
    let interrupt_status = c.u32()?;
    let status = c.u32()?;
    let mut queues = [VirtqueueState::default(); 2];
    for q in &mut queues {
        *q = decode_virtqueue(c)?;
    }
    let mac: [u8; 6] = c.take(6)?.try_into().unwrap();
    Ok(VirtioNetSnapshot {
        device_features_sel,
        driver_features,
        driver_features_sel,
        queue_sel,
        interrupt_status,
        status,
        queues,
        mac,
    })
}

fn decode_fs(c: &mut Cursor<'_>) -> io::Result<VirtioFsSnapshot> {
    let device_features_sel = c.u32()?;
    let driver_features = c.u64()?;
    let driver_features_sel = c.u32()?;
    let queue_sel = c.u32()?;
    let interrupt_status = c.u32()?;
    let status = c.u32()?;
    let mut queues = [VirtqueueState::default(); 2];
    for q in &mut queues {
        *q = decode_virtqueue(c)?;
    }
    Ok(VirtioFsSnapshot {
        device_features_sel,
        driver_features,
        driver_features_sel,
        queue_sel,
        interrupt_status,
        status,
        queues,
    })
}

fn decode_snd(c: &mut Cursor<'_>) -> io::Result<VirtioSndSnapshot> {
    let device_features_sel = c.u32()?;
    let driver_features = c.u64()?;
    let driver_features_sel = c.u32()?;
    let queue_sel = c.u32()?;
    let interrupt_status = c.u32()?;
    let status = c.u32()?;
    let mut queues = [VirtqueueState::default(); 4];
    for q in &mut queues {
        *q = decode_virtqueue(c)?;
    }
    Ok(VirtioSndSnapshot {
        device_features_sel,
        driver_features,
        driver_features_sel,
        queue_sel,
        interrupt_status,
        status,
        queues,
    })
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
    use crate::layout::RAM_BASE;

    fn test_gic() -> SnapshotGicCompat {
        SnapshotGicCompat {
            distributor_size: 65536,
            redistributor_size: 131072,
            spi_base: 32,
            spi_count: 64,
            vtimer_intid: 27,
        }
    }

    fn dummy_state(ram_size: usize) -> SnapshotState {
        dummy_smp_state(ram_size, 1)
    }

    fn dummy_smp_state(ram_size: usize, cpus: usize) -> SnapshotState {
        let uart = Pl011State::default();
        let vcpus = (0..cpus)
            .map(|idx| VcpuSnapshotEntry {
                online: idx == 0,
                vtimer_offset: 56 + idx as u64,
                vtimer_masked: false,
                regs: VcpuSnapshot {
                    gp_regs: [idx as u64; 33],
                    simd_regs: [0; 32],
                    fpcr: 0,
                    fpsr: 0,
                    sys_regs: vec![(sys_reg::SCTLR_EL1, 2 + idx as u64)],
                    icc_regs: vec![(gic_icc_reg::PMR_EL1, 4 + idx as u64)],
                },
            })
            .collect();
        SnapshotState::capture(
            ram_size,
            1234,
            None,
            vcpus,
            vec![0xAA, 0xBB],
            uart,
            uart,
            Some(VirtioVsockSnapshot {
                device_features_sel: 1,
                driver_features: 1u64 << 32,
                driver_features_sel: 1,
                queue_sel: 0,
                interrupt_status: 0,
                status: 0xf,
                queues: [VirtqueueState {
                    num: 128,
                    ready: true,
                    desc_addr: RAM_BASE + 0x1000,
                    driver_addr: RAM_BASE + 0x2000,
                    device_addr: RAM_BASE + 0x3000,
                    last_avail_idx: 3,
                    used_idx: 1,
                }; 3],
            }),
            None,
            None,
            None,
            None,
        )
    }

    #[test]
    fn smp_snapshot_state_roundtrip() {
        let state = dummy_smp_state(HOST_PAGE_SIZE * 4, 4);
        let encoded = state.encode().unwrap();
        let decoded = SnapshotState::decode(&encoded).unwrap();
        assert_eq!(decoded.vcpus.len(), 4);
        assert!(decoded.vcpus[0].online);
        assert!(!decoded.vcpus[3].online);
        assert_eq!(decoded.vcpus[2].vtimer_offset, 58);
        assert_eq!(decoded.vcpus[2].regs.gp_regs[0], 2);
    }

    #[test]
    fn sparse_write_preserves_logical_size_and_content() {
        let dir = std::env::temp_dir().join(format!("cowsh-sparse-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.mem");
        let size = HOST_PAGE_SIZE * 6;
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, size).unwrap();
        mem.as_mut_slice()[HOST_PAGE_SIZE + 17] = 0xAB;
        mem.as_mut_slice()[HOST_PAGE_SIZE * 4 + 100] = 0xCD;
        let expected_sha = sha256_hex(mem.as_slice());
        let actual_sha = {
            let mut f = File::create(&path).unwrap();
            write_sparse_and_hash(&mut f, &mem).unwrap()
        };
        assert_eq!(actual_sha, expected_sha);
        let read_back = fs::read(&path).unwrap();
        assert_eq!(read_back, mem.as_slice());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transactional_write_verify_and_compat_checks() {
        let root = std::env::temp_dir().join(format!("cowsh-snap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let snap_dir = root.join("demo");
        let stale_staging = root.join(".staging-demo-999999-1");
        let sibling_staging = root.join(".staging-demo-sub-999999-1");
        fs::create_dir(&stale_staging).unwrap();
        fs::create_dir(&sibling_staging).unwrap();
        fs::write(stale_staging.join("partial.mem"), b"partial").unwrap();
        let ram_size = HOST_PAGE_SIZE * 4;
        let mut mem = GuestMemory::allocate_anonymous(RAM_BASE, ram_size).unwrap();
        mem.as_mut_slice()[HOST_PAGE_SIZE + 5] = 0x5A;
        let state = dummy_state(ram_size);
        let gic = test_gic();
        let meta = FreezeMetadata {
            gic,
            kernel_sha256: Some(sha256_hex(b"fake-kernel")),
            initramfs_sha256: Some(sha256_hex(b"fake-initrd")),
            kernel_file: None,
            initrd_file: None,
            disk_file: None,
            disk_sha256: None,
            disk_size: None,
            if_exists: IfExists::Error,
        };
        let replace_meta_template = meta.clone();

        let manifest = write_snapshot(&snap_dir, &mem, &state, &meta).unwrap();
        assert!(!stale_staging.exists(), "stale staging directory survived");
        assert!(
            sibling_staging.exists(),
            "unrelated sibling staging directory was deleted"
        );
        assert_eq!(manifest.format_version, SNAPSHOT_FORMAT_VERSION);
        assert_eq!(manifest.vmm_version, env!("CARGO_PKG_VERSION"));
        verify_snapshot(&snap_dir, Some(&gic)).unwrap();

        // Duplicate write without Replace leaves snapshot intact and fails with AlreadyExists.
        let err = write_snapshot(&snap_dir, &mem, &state, &meta).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);

        // Incompatible GIC topology is rejected cleanly.
        let mut other_gic = gic;
        other_gic.distributor_size += 4096;
        assert!(read_snapshot_with_gic(&snap_dir, Some(&other_gic)).is_err());

        // Patch-level VMM bump in the same major.minor series remains compatible.
        let mut patch_manifest = manifest.clone();
        let mut parts = env!("CARGO_PKG_VERSION").split('.');
        let major = parts.next().unwrap();
        let minor = parts.next().unwrap();
        patch_manifest.vmm_version = format!("{major}.{minor}.99");
        assert!(validate_manifest_compat(&patch_manifest, Some(&gic)).is_ok());

        // Incompatible major/minor VMM version in manifest is rejected cleanly.
        let mut tampered_manifest = manifest.clone();
        tampered_manifest.vmm_version = "0.0.1".to_owned();
        assert!(validate_manifest_compat(&tampered_manifest, Some(&gic)).is_err());

        // Corrupting base.mem is caught by verify_snapshot.
        let mem_path = snap_dir.join("base.mem");
        let mut file = OpenOptions::new().write(true).open(&mem_path).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&[0xFF]).unwrap();
        drop(file);
        assert!(verify_snapshot(&snap_dir, Some(&gic)).is_err());

        // Replace overwrites atomically with fresh valid data.
        let replace_meta = FreezeMetadata {
            if_exists: IfExists::Replace,
            ..replace_meta_template
        };
        write_snapshot(&snap_dir, &mem, &state, &replace_meta).unwrap();
        verify_snapshot(&snap_dir, Some(&gic)).unwrap();

        let stale_trash = root.join(".trash-demo-999999-2");
        fs::create_dir(&stale_trash).unwrap();
        fs::write(stale_trash.join("old-base.mem"), b"old snapshot").unwrap();
        remove_snapshot_dir(&snap_dir).unwrap();
        assert!(!stale_trash.exists(), "stale trash directory survived");
        assert!(
            !snap_dir.exists(),
            "snapshot removal left the published directory"
        );

        // Simulate legacy format_version 2 manifest (without new compatibility fields).
        let legacy_dir = root.join("legacy-v2");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(
            legacy_dir.join("manifest.json"),
            r#"{"format_version":2,"architecture":"aarch64-apple-darwin"}"#,
        )
        .unwrap();
        let legacy_err = read_snapshot(&legacy_dir).unwrap_err().to_string();
        assert!(legacy_err.contains("format version 2"), "{legacy_err}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_symlinks_in_snapshot_dir_and_files() {
        let root = std::env::temp_dir().join(format!("cowsh-symlink-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let snap_dir = root.join("demo");
        let ram_size = HOST_PAGE_SIZE * 4;
        let mem = GuestMemory::allocate_anonymous(RAM_BASE, ram_size).unwrap();
        let state = dummy_state(ram_size);
        let gic = test_gic();
        let meta = FreezeMetadata {
            gic,
            kernel_sha256: None,
            initramfs_sha256: None,
            kernel_file: None,
            initrd_file: None,
            disk_file: None,
            disk_sha256: None,
            disk_size: None,
            if_exists: IfExists::Error,
        };
        write_snapshot(&snap_dir, &mem, &state, &meta).unwrap();

        // 1. Symlinked snapshot directory basename must be rejected by O_NOFOLLOW.
        let link_dir = root.join("demo-link");
        std::os::unix::fs::symlink(&snap_dir, &link_dir).unwrap();
        assert!(open_snapshot_for_thaw(&link_dir, Some(&gic)).is_err());

        // 2. Symlinked base.mem component inside snapshot directory must be rejected.
        let real_mem = root.join("real.mem");
        fs::rename(snap_dir.join("base.mem"), &real_mem).unwrap();
        std::os::unix::fs::symlink(&real_mem, snap_dir.join("base.mem")).unwrap();
        assert!(open_snapshot_for_thaw(&snap_dir, Some(&gic)).is_err());

        // Restore real file and replace manifest.json with symlink -> must also fail.
        fs::remove_file(snap_dir.join("base.mem")).unwrap();
        fs::rename(&real_mem, snap_dir.join("base.mem")).unwrap();
        let real_manifest = root.join("real.manifest.json");
        fs::rename(snap_dir.join("manifest.json"), &real_manifest).unwrap();
        std::os::unix::fs::symlink(&real_manifest, snap_dir.join("manifest.json")).unwrap();
        assert!(open_snapshot_for_thaw(&snap_dir, Some(&gic)).is_err());

        // Restore manifest.json and write a snapshot with base.ext4, then symlink base.ext4 -> must fail.
        fs::remove_file(snap_dir.join("manifest.json")).unwrap();
        fs::rename(&real_manifest, snap_dir.join("manifest.json")).unwrap();
        let disk_snap_dir = root.join("demo-blk");
        let blk_size = 1024 * 1024u64;
        let staging = match SnapshotStaging::begin(&disk_snap_dir, &gic, IfExists::Error).unwrap() {
            StagedFreeze::Active(s) => s,
            StagedFreeze::KeptExisting(_) => unreachable!(),
        };
        let staged_blk = staging.staging_dir().join("base.ext4");
        crate::ext4::create_ext4_image(&staged_blk, blk_size).unwrap();
        let disk_sha = sha256_reader_hex(&mut File::open(&staged_blk).unwrap()).unwrap();
        let meta_with_disk = FreezeMetadata {
            gic,
            kernel_sha256: None,
            initramfs_sha256: None,
            kernel_file: None,
            initrd_file: None,
            disk_file: Some("base.ext4"),
            disk_sha256: Some(disk_sha),
            disk_size: Some(blk_size),
            if_exists: IfExists::Error,
        };
        let mut state_with_blk = state;
        state_with_blk.blk = Some(crate::devices::virtio_blk::VirtioBlk::new().snapshot());
        staging
            .commit(&mem, &state_with_blk, &meta_with_disk)
            .unwrap();
        let real_blk = root.join("real.ext4");
        fs::rename(disk_snap_dir.join("base.ext4"), &real_blk).unwrap();
        std::os::unix::fs::symlink(&real_blk, disk_snap_dir.join("base.ext4")).unwrap();
        assert!(open_snapshot_for_thaw(&disk_snap_dir, Some(&gic)).is_err());
        assert!(verify_snapshot(&disk_snap_dir, Some(&gic)).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_replace_and_readers_have_no_gap_or_cow_leak() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::thread;

        let root = std::env::temp_dir().join(format!("cowsh-race-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let snap_dir = root.join("live");
        let ram_size = HOST_PAGE_SIZE * 4;
        let gic = test_gic();
        let state = dummy_state(ram_size);

        let mut mem_a = GuestMemory::allocate_anonymous(RAM_BASE, ram_size).unwrap();
        mem_a.as_mut_slice()[HOST_PAGE_SIZE + 5] = 0x11;
        let sha_a = sha256_hex(mem_a.as_slice());

        let mut mem_b = GuestMemory::allocate_anonymous(RAM_BASE, ram_size).unwrap();
        mem_b.as_mut_slice()[HOST_PAGE_SIZE + 5] = 0x22;
        let sha_b = sha256_hex(mem_b.as_slice());

        let meta_replace = FreezeMetadata {
            gic,
            kernel_sha256: None,
            initramfs_sha256: None,
            kernel_file: None,
            initrd_file: None,
            disk_file: None,
            disk_sha256: None,
            disk_size: None,
            if_exists: IfExists::Replace,
        };
        write_snapshot(&snap_dir, &mem_a, &state, &meta_replace).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let snap_dir = snap_dir.clone();
                let stop = Arc::clone(&stop);
                let sha_a = sha_a.clone();
                let sha_b = sha_b.clone();
                thread::spawn(move || {
                    let mut observed = 0usize;
                    while !stop.load(Ordering::Relaxed) || observed < 10 {
                        let opened = open_snapshot_for_thaw(&snap_dir, Some(&gic))
                            .expect("concurrent reader observed snapshot gap or error");
                        let mut cow = GuestMemory::map_cow_fd(
                            RAM_BASE,
                            &opened.memory_file,
                            opened.manifest.ram_size as usize,
                        )
                        .expect("map_cow_fd failed");
                        let expected_marker = if opened.manifest.memory_sha256 == sha_a {
                            0x11u8
                        } else if opened.manifest.memory_sha256 == sha_b {
                            0x22u8
                        } else {
                            panic!("unexpected memory digest {}", opened.manifest.memory_sha256);
                        };
                        let expected_sha = opened.manifest.memory_sha256.clone();
                        let mut f = opened.memory_file;
                        f.seek(SeekFrom::Start(0)).unwrap();
                        assert_eq!(sha256_reader_hex(&mut f).unwrap(), expected_sha);
                        // Mutate CoW page locally; backing snapshot must stay untouched.
                        assert_eq!(cow.as_slice()[HOST_PAGE_SIZE + 5], expected_marker);
                        cow.as_mut_slice()[HOST_PAGE_SIZE + 5] = 0x99;
                        observed += 1;
                    }
                })
            })
            .collect();

        for i in 0..16 {
            let mem = if i % 2 == 0 { &mem_b } else { &mem_a };
            write_snapshot(&snap_dir, mem, &state, &meta_replace).unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.join().expect("reader thread panicked");
        }
        verify_snapshot(&snap_dir, Some(&gic)).unwrap();

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_disallowed_or_duplicate_register_ids_and_bad_semver() {
        let mut bad_sys = dummy_state(HOST_PAGE_SIZE * 4);
        bad_sys.vcpus[0].regs.sys_regs = vec![(0xdead, 1)];
        let encoded = bad_sys.encode().unwrap();
        assert!(SnapshotState::decode(&encoded).is_err());

        let mut dup_icc = dummy_state(HOST_PAGE_SIZE * 4);
        dup_icc.vcpus[0].regs.icc_regs = vec![(gic_icc_reg::PMR_EL1, 1), (gic_icc_reg::PMR_EL1, 2)];
        let encoded_dup = dup_icc.encode().unwrap();
        assert!(SnapshotState::decode(&encoded_dup).is_err());

        assert!(vmm_versions_compatible("0.5.0", "0.5.9"));
        assert!(!vmm_versions_compatible("0.5.abc", "0.5.0"));
        assert!(!vmm_versions_compatible("0.5.0.1", "0.5.0"));
    }
}
