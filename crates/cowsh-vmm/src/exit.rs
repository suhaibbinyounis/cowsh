use std::io;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use cowsh_hv::{Gic, Reg, Vcpu, VcpuExit, ffi, sys_reg};

use crate::devices::DeviceBus;
use crate::host_ticks;
use crate::memory::GuestMemory;
use crate::protocol::ExitPacket;

const EC_WFX: u8 = 0x01;
const EC_HVC64: u8 = 0x16;
const EC_MSR_MRS: u8 = 0x18;
const EC_DABORT_LOWER: u8 = 0x24;
const EC_DABORT_SAME: u8 = 0x25;
const ESR_EC_SHIFT: u32 = 26;
const ESR_ISV: u64 = 1 << 24;

const SMCCC_VERSION: u64 = 0x8000_0000;
const SMCCC_ARCH_FEATURES: u64 = 0x8000_0001;
const PSCI_VERSION: u64 = 0x8400_0000;
const PSCI_CPU_SUSPEND_32: u64 = 0x8400_0001;
const PSCI_CPU_SUSPEND_64: u64 = 0xc400_0001;
const PSCI_CPU_OFF: u64 = 0x8400_0002;
const PSCI_CPU_ON_32: u64 = 0x8400_0003;
const PSCI_CPU_ON_64: u64 = 0xc400_0003;
const PSCI_AFFINITY_INFO_32: u64 = 0x8400_0004;
const PSCI_AFFINITY_INFO_64: u64 = 0xc400_0004;
const PSCI_MIGRATE_INFO_TYPE: u64 = 0x8400_0006;
const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;
const PSCI_FEATURES: u64 = 0x8400_000a;
const PSCI_NOT_SUPPORTED: u64 = u64::MAX;
const PSCI_INVALID_PARAMETERS: u64 = (-2i64) as u64;

const VTIMER_PPI_BIT: u64 = 1 << 27;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MmioAccess {
    pub address: u64,
    pub width: usize,
    pub target_register: u8,
    pub is_write: bool,
    pub sign_extend: bool,
    pub sf: bool,
}

impl MmioAccess {
    pub fn decode(syndrome: u64, address: u64) -> io::Result<Self> {
        if syndrome & ESR_ISV == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "MMIO abort at 0x{address:x} has ISV=0; instruction emulation is unsupported"
                ),
            ));
        }
        let sas = ((syndrome >> 22) & 0x3) as u32;
        Ok(Self {
            address,
            width: 1usize << sas,
            target_register: ((syndrome >> 16) & 0x1f) as u8,
            is_write: syndrome & (1 << 6) != 0,
            sign_extend: syndrome & (1 << 21) != 0,
            sf: syndrome & (1 << 15) != 0,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunExit {
    Freeze,
    Shutdown(i32),
    Reset,
    CpuOff,
}

pub trait PsciHandler {
    fn cpu_on(&self, target_cpu: u64, entry_ipa: u64, context_id: u64) -> u64;
    fn cpu_off(&self, current_cpu: u32) -> (u64, bool);
    fn affinity_info(&self, target_cpu: u64) -> u64;
}

/// Event-driven wakeup primitive for WFI waits so external I/O, network packets,
/// timeouts, and cancellation wake halted vCPUs immediately without sleeping 200us.
pub struct WfiWake {
    epoch: Mutex<u64>,
    cvar: Condvar,
}

impl Default for WfiWake {
    fn default() -> Self {
        Self::new()
    }
}

impl WfiWake {
    pub fn new() -> Self {
        Self {
            epoch: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    pub fn epoch(&self) -> u64 {
        *self.epoch.lock().unwrap()
    }

    pub fn notify(&self) {
        let mut g = self.epoch.lock().unwrap();
        *g = g.wrapping_add(1);
        self.cvar.notify_all();
    }

    pub fn wait_timeout(&self, seen_epoch: u64, dur: Duration) {
        let g = self.epoch.lock().unwrap();
        if *g == seen_epoch {
            let _ = self.cvar.wait_timeout(g, dur);
        }
    }
}

/// Handles one Hypervisor.framework exit. Returns `Some` when guest execution or this vCPU ended.
#[allow(clippy::too_many_arguments)]
pub fn handle_exit(
    exit: VcpuExit,
    cpu_index: u32,
    is_smp: bool,
    vcpu: &Vcpu,
    gic: &Gic,
    devices: &Mutex<DeviceBus>,
    memory: &GuestMemory,
    mailbox_ipa: Option<u64>,
    vtimer_pending_eoi: &mut bool,
    consecutive_wfi: &mut u32,
    warm_setup_active: bool,
    psci: &dyn PsciHandler,
    wfi_wake: &WfiWake,
) -> io::Result<Option<RunExit>> {
    if *vtimer_pending_eoi {
        maybe_unmask_vtimer(vcpu, gic, vtimer_pending_eoi)?;
    }

    let is_wfi_exit = matches!(
        exit,
        VcpuExit::Exception { syndrome, .. }
            if ((syndrome >> ESR_EC_SHIFT) & 0x3f) as u8 == EC_WFX && (syndrome & 1) == 0
    );
    if !is_wfi_exit {
        *consecutive_wfi = 0;
    }

    match exit {
        VcpuExit::Exception {
            syndrome,
            physical_address,
            ..
        } => {
            let ec = ((syndrome >> ESR_EC_SHIFT) & 0x3f) as u8;
            match ec {
                EC_DABORT_LOWER | EC_DABORT_SAME => {
                    let access = MmioAccess::decode(syndrome, physical_address)?;
                    let mut dev = devices.lock().unwrap();
                    emulate_mmio(access, vcpu, &mut dev)?;
                    advance_pc(vcpu, "MMIO")?;
                    if access.is_write {
                        dev.process_virtio(memory)?;
                    }
                    dev.sync_irqs(gic).map_err(io::Error::other)?;
                    if dev.uart1.take_freeze_requested() {
                        dev.vsock.flush_outputs();
                        if let Err(err) = dev.blk.flush_backing() {
                            eprintln!("cowsh: virtio-blk flush error on freeze: {err}");
                            return Err(err);
                        }
                        return Ok(Some(RunExit::Freeze));
                    }
                    if let Some(code) = dev.vsock.exit_code() {
                        dev.vsock.flush_outputs();
                        if let Err(err) = dev.blk.flush_backing() {
                            eprintln!("cowsh: virtio-blk flush error on shutdown: {err}");
                            return Err(err);
                        }
                        if warm_setup_active && code == 0 {
                            dev.vsock.clear_exit_code();
                        } else {
                            return Ok(Some(RunExit::Shutdown(code)));
                        }
                    }
                    if dev.uart1.exit_signaled() {
                        dev.uart0.set_muted(true);
                    }
                }
                EC_HVC64 => {
                    let function_id = vcpu.get_reg(Reg::X0).map_err(io::Error::other)?;
                    match function_id {
                        SMCCC_VERSION => vcpu
                            .set_reg(Reg::X0, 0x0001_0001)
                            .map_err(io::Error::other)?,
                        SMCCC_ARCH_FEATURES => vcpu
                            .set_reg(Reg::X0, PSCI_NOT_SUPPORTED)
                            .map_err(io::Error::other)?,
                        PSCI_VERSION => vcpu
                            .set_reg(Reg::X0, 0x0001_0000)
                            .map_err(io::Error::other)?,
                        PSCI_CPU_SUSPEND_32 | PSCI_CPU_SUSPEND_64 => {
                            vcpu.set_reg(Reg::X0, 0).map_err(io::Error::other)?
                        }
                        PSCI_CPU_OFF => {
                            let (ret, parked) = psci.cpu_off(cpu_index);
                            vcpu.set_reg(Reg::X0, ret).map_err(io::Error::other)?;
                            if parked {
                                return Ok(Some(RunExit::CpuOff));
                            }
                        }
                        PSCI_CPU_ON_32 | PSCI_CPU_ON_64 => {
                            let is_32 = function_id == PSCI_CPU_ON_32;
                            let mask = if is_32 { 0xffff_ffff } else { u64::MAX };
                            let target = vcpu.get_reg(Reg::X1).map_err(io::Error::other)? & mask;
                            let entry = vcpu.get_reg(Reg::X2).map_err(io::Error::other)? & mask;
                            let ctx = vcpu.get_reg(Reg::X3).map_err(io::Error::other)? & mask;
                            let ret = psci.cpu_on(target, entry, ctx);
                            vcpu.set_reg(Reg::X0, ret).map_err(io::Error::other)?;
                        }
                        PSCI_AFFINITY_INFO_32 | PSCI_AFFINITY_INFO_64 => {
                            let is_32 = function_id == PSCI_AFFINITY_INFO_32;
                            let mask = if is_32 { 0xffff_ffff } else { u64::MAX };
                            let target = vcpu.get_reg(Reg::X1).map_err(io::Error::other)? & mask;
                            let lowest_affinity_level =
                                vcpu.get_reg(Reg::X2).map_err(io::Error::other)? & mask;
                            let ret = if lowest_affinity_level != 0 {
                                PSCI_INVALID_PARAMETERS
                            } else {
                                psci.affinity_info(target)
                            };
                            vcpu.set_reg(Reg::X0, ret).map_err(io::Error::other)?;
                        }
                        PSCI_MIGRATE_INFO_TYPE => {
                            vcpu.set_reg(Reg::X0, 2).map_err(io::Error::other)?
                        }
                        PSCI_FEATURES => {
                            let feature = vcpu.get_reg(Reg::X1).map_err(io::Error::other)?;
                            let result = if matches!(
                                feature,
                                SMCCC_VERSION
                                    | PSCI_VERSION
                                    | PSCI_SYSTEM_OFF
                                    | PSCI_SYSTEM_RESET
                                    | PSCI_FEATURES
                                    | PSCI_CPU_SUSPEND_32
                                    | PSCI_CPU_SUSPEND_64
                                    | PSCI_CPU_OFF
                                    | PSCI_CPU_ON_32
                                    | PSCI_CPU_ON_64
                                    | PSCI_AFFINITY_INFO_32
                                    | PSCI_AFFINITY_INFO_64
                                    | PSCI_MIGRATE_INFO_TYPE
                            ) {
                                0
                            } else {
                                PSCI_NOT_SUPPORTED
                            };
                            vcpu.set_reg(Reg::X0, result).map_err(io::Error::other)?;
                        }
                        PSCI_SYSTEM_OFF => {
                            let mut dev = devices.lock().unwrap();
                            dev.process_virtio(memory)?;
                            dev.vsock.flush_outputs();
                            if let Err(err) = dev.blk.flush_backing() {
                                eprintln!("cowsh: virtio-blk flush error on system off: {err}");
                                return Err(err);
                            }
                            let code = dev
                                .vsock
                                .exit_code()
                                .or_else(|| dev.uart1.exit_code())
                                .or_else(|| {
                                    mailbox_ipa.and_then(|ipa| read_mailbox_exit(memory, ipa))
                                })
                                .ok_or_else(|| {
                                    io::Error::new(
                                        io::ErrorKind::UnexpectedEof,
                                        "guest powered off without sending an ExitPacket",
                                    )
                                })?;
                            return Ok(Some(RunExit::Shutdown(code)));
                        }
                        PSCI_SYSTEM_RESET => return Ok(Some(RunExit::Reset)),
                        _ => vcpu
                            .set_reg(Reg::X0, PSCI_NOT_SUPPORTED)
                            .map_err(io::Error::other)?,
                    }
                }
                EC_MSR_MRS => {
                    let is_read = (syndrome & 1) != 0;
                    if is_read {
                        let rt = ((syndrome >> 5) & 0x1f) as u8;
                        if let Some(reg) = Reg::from_gpr_index(rt) {
                            vcpu.set_reg(reg, 0).map_err(io::Error::other)?;
                        }
                    }
                    advance_pc(vcpu, "MSR/MRS")?;
                }
                EC_WFX => {
                    advance_pc(vcpu, "WFI/WFE")?;
                    let is_wfe = (syndrome & 1) != 0;
                    if !is_wfe {
                        let seen_epoch = wfi_wake.epoch();
                        let irq_pending = devices.lock().unwrap().any_irq_pending();
                        if !irq_pending {
                            *consecutive_wfi = consecutive_wfi.saturating_add(1);
                            wait_for_wfi_or_timer(
                                vcpu,
                                gic,
                                wfi_wake,
                                seen_epoch,
                                is_smp,
                                *consecutive_wfi,
                            );
                        } else {
                            *consecutive_wfi = 0;
                        }
                    }
                }
                other => {
                    let pc = vcpu.get_reg(Reg::Pc).unwrap_or(0);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "unhandled guest exception EC=0x{other:02x} at PC=0x{pc:x}, ESR=0x{syndrome:x}, FAR=0x{physical_address:x}"
                        ),
                    ));
                }
            }
        }
        VcpuExit::VtimerActivated => {
            gic.set_redistributor_reg(
                vcpu,
                ffi::HV_GIC_REDISTRIBUTOR_REG_GICR_ISPENDR0,
                VTIMER_PPI_BIT,
            )
            .map_err(io::Error::other)?;
            *vtimer_pending_eoi = true;
        }
        VcpuExit::Canceled => {}
        VcpuExit::Unknown(reason) => {
            return Err(io::Error::other(format!(
                "unknown Hypervisor.framework vCPU exit reason {reason}"
            )));
        }
    }
    Ok(None)
}

fn maybe_unmask_vtimer(vcpu: &Vcpu, gic: &Gic, vtimer_pending_eoi: &mut bool) -> io::Result<()> {
    let pending = gic
        .get_redistributor_reg(vcpu, ffi::HV_GIC_REDISTRIBUTOR_REG_GICR_ISPENDR0)
        .map_err(io::Error::other)?;
    let active = gic
        .get_redistributor_reg(vcpu, ffi::HV_GIC_REDISTRIBUTOR_REG_GICR_ISACTIVER0)
        .map_err(io::Error::other)?;
    if ((pending | active) & VTIMER_PPI_BIT) == 0 {
        vcpu.set_vtimer_mask(false).map_err(io::Error::other)?;
        *vtimer_pending_eoi = false;
    }
    Ok(())
}

/// Computes the maximum WFI sleep cap in nanoseconds.
///
/// - On 1-vCPU guests (`!is_smp`), no cross-vCPU SGIs exist and all external I/O
///   wakes `WfiWake` immediately, so we can sleep directly to the guest timer
///   deadline (capped at 50 ms) or 10 ms when the timer is disabled.
/// - On SMP guests (`is_smp`), we start at 250 us (zero IPI latency impact while
///   active) and ramp smoothly up to 10 ms across consecutive idle WFIs so idle
///   4-vCPU GUI/IDE snapshots cut VM exits by ~40x.
pub(crate) fn wfi_wait_cap_ns(is_smp: bool, consecutive_wfi: u32, timer_armed: bool) -> u64 {
    if !is_smp {
        return if timer_armed { 50_000_000 } else { 10_000_000 };
    }
    match consecutive_wfi {
        0..=2 => {
            if timer_armed {
                250_000
            } else {
                200_000
            }
        }
        3..=5 => 1_000_000,
        6..=9 => 4_000_000,
        _ => 10_000_000,
    }
}

fn wait_for_wfi_or_timer(
    vcpu: &Vcpu,
    gic: &Gic,
    wfi_wake: &WfiWake,
    seen_epoch: u64,
    is_smp: bool,
    consecutive_wfi: u32,
) {
    let pend = gic
        .get_redistributor_reg(vcpu, ffi::HV_GIC_REDISTRIBUTOR_REG_GICR_ISPENDR0)
        .unwrap_or(0);
    let en = gic
        .get_redistributor_reg(vcpu, ffi::HV_GIC_REDISTRIBUTOR_REG_GICR_ISENABLER0)
        .unwrap_or(0);
    if (pend & en) != 0 {
        return;
    }
    let ctl = vcpu.get_sys_reg(sys_reg::CNTV_CTL_EL0).unwrap_or(0);
    if (ctl & 0x3) == 0x1 {
        let cval = vcpu.get_sys_reg(sys_reg::CNTV_CVAL_EL0).unwrap_or(0);
        let offset = vcpu.get_vtimer_offset().unwrap_or(0);
        let guest_now = host_ticks().wrapping_sub(offset);
        let delta = cval.wrapping_sub(guest_now) as i64;
        if delta <= 0 {
            return;
        }
        static CACHED_CNTFRQ: OnceLock<u64> = OnceLock::new();
        let freq = *CACHED_CNTFRQ.get_or_init(|| {
            vcpu.get_sys_reg(sys_reg::CNTFRQ_EL0)
                .unwrap_or(24_000_000)
                .max(1)
        });
        let remaining_ns = (delta as u64 as u128).saturating_mul(1_000_000_000) / (freq as u128);
        let cap_ns = u128::from(wfi_wait_cap_ns(is_smp, consecutive_wfi, true));
        let wait = Duration::from_nanos(remaining_ns.min(cap_ns) as u64);
        if !wait.is_zero() {
            wfi_wake.wait_timeout(seen_epoch, wait);
        }
    } else {
        let cap_ns = wfi_wait_cap_ns(is_smp, consecutive_wfi, false);
        wfi_wake.wait_timeout(seen_epoch, Duration::from_nanos(cap_ns));
    }
}

fn advance_pc(vcpu: &Vcpu, context: &str) -> io::Result<()> {
    let pc = vcpu.get_reg(Reg::Pc).map_err(io::Error::other)?;
    let next = pc.checked_add(4).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("guest PC overflow after {context}"),
        )
    })?;
    vcpu.set_reg(Reg::Pc, next).map_err(io::Error::other)
}

fn emulate_mmio(access: MmioAccess, vcpu: &Vcpu, devices: &mut DeviceBus) -> io::Result<()> {
    let end_addr = access
        .width
        .checked_sub(1)
        .and_then(|d| access.address.checked_add(d as u64))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid MMIO access bounds"))?;
    let reg = Reg::from_gpr_index(access.target_register);
    if access.is_write {
        let value = match reg {
            Some(r) => vcpu.get_reg(r).map_err(io::Error::other)?,
            None => 0, // XZR
        };
        let mask = match access.width {
            1 => 0xff,
            2 => 0xffff,
            4 => 0xffff_ffff,
            8 => u64::MAX,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid MMIO store width",
                ));
            }
        };
        if !devices.try_write(access.address, access.width, value & mask) {
            let pc = vcpu.get_reg(Reg::Pc).unwrap_or(0);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unmapped or boundary-crossing guest MMIO at 0x{:x}..=0x{end_addr:x}, PC=0x{pc:x}, width={}, write=true",
                    access.address, access.width
                ),
            ));
        }
    } else {
        let Some(value) = devices.try_read(access.address, access.width) else {
            let pc = vcpu.get_reg(Reg::Pc).unwrap_or(0);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unmapped or boundary-crossing guest MMIO at 0x{:x}..=0x{end_addr:x}, PC=0x{pc:x}, width={}, write=false",
                    access.address, access.width
                ),
            ));
        };
        if let Some(reg) = reg {
            let mut value = if access.sign_extend && access.width < 8 {
                let shift = 64 - access.width * 8;
                (((value << shift) as i64) >> shift) as u64
            } else if access.width < 8 {
                value & ((1u64 << (access.width * 8)) - 1)
            } else {
                value
            };
            if !access.sf {
                value &= 0xffff_ffff;
            }
            vcpu.set_reg(reg, value).map_err(io::Error::other)?;
        }
    }
    Ok(())
}

fn read_mailbox_exit(memory: &GuestMemory, mailbox_ipa: u64) -> Option<i32> {
    let mut buf = [0u8; ExitPacket::SIZE];
    memory.read_at_ipa(mailbox_ipa, &mut buf).ok()?;
    ExitPacket::decode(&buf).ok().map(|pkt| pkt.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mmio_without_isv() {
        let err = MmioAccess::decode(0, crate::layout::UART0_BASE).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("ISV=0"));
    }

    #[test]
    fn decodes_valid_mmio_syndrome() {
        // ISV=1 (bit 24), SAS=2 (4 bytes, bits 23:22=10), SRT=3 (bits 20:16), SF=1 (bit 15), WNR=1 (bit 6)
        let syndrome = (1u64 << 24) | (2u64 << 22) | (3u64 << 16) | (1u64 << 15) | (1u64 << 6);
        let access = MmioAccess::decode(syndrome, crate::layout::UART0_BASE).unwrap();
        assert_eq!(access.width, 4);
        assert_eq!(access.target_register, 3);
        assert!(access.is_write);
        assert!(access.sf);

        let syndrome_32 = (1u64 << 24) | (1u64 << 21) | (2u64 << 16);
        let access_32 = MmioAccess::decode(syndrome_32, crate::layout::UART0_BASE).unwrap();
        assert!(access_32.sign_extend);
        assert!(!access_32.sf);
    }

    #[test]
    fn wfi_wait_cap_scales_for_uniprocessor_and_smp() {
        assert_eq!(wfi_wait_cap_ns(false, 1, true), 50_000_000);
        assert_eq!(wfi_wait_cap_ns(false, 1, false), 10_000_000);
        assert_eq!(wfi_wait_cap_ns(true, 1, true), 250_000);
        assert_eq!(wfi_wait_cap_ns(true, 1, false), 200_000);
        assert_eq!(wfi_wait_cap_ns(true, 4, true), 1_000_000);
        assert_eq!(wfi_wait_cap_ns(true, 7, true), 4_000_000);
        assert_eq!(wfi_wait_cap_ns(true, 12, true), 10_000_000);
    }
}
