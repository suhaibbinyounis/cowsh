pub mod devices;
pub mod disk;
pub mod exit;
pub mod ext4;
pub mod ext4_diff;
pub mod gui_proto;
pub mod layout;
pub mod loader;
pub mod memory;
pub mod protocol;
pub mod sha256;
pub mod snapshot;

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cowsh_fdt::machine::{MachineFdtConfig, VirtioMmioSlot, build_machine_fdt};
use cowsh_hv::{
    Gic, MemoryFlags, Reg, Vcpu, VcpuExit, VcpuHandle, Vm, VmConfig, gic_icc_reg, sys_reg,
};

pub use crate::devices::net_nat::{NetAllowRule, NetPolicy};
pub use crate::devices::virtio_fs::SharedDir;

use crate::devices::DeviceBus;
use crate::disk::{clone_disk_for_run, clone_or_copy_to_staging};
use crate::exit::{PsciHandler, RunExit, WfiWake, handle_exit};
use crate::ext4::{create_ext4_image, validate_disk_size};
use crate::layout::{
    GICD_BASE, GICR_BASE, RAM_BASE, UART0_BASE, UART0_SIZE, UART1_BASE, UART1_SIZE,
    VIRTIO_BLK_BASE, VIRTIO_BLK_SIZE, VIRTIO_BLK_SPI, VIRTIO_FS_BASE, VIRTIO_FS_SIZE,
    VIRTIO_FS_SPI, VIRTIO_NET_BASE, VIRTIO_NET_SIZE, VIRTIO_NET_SPI, VIRTIO_SND_BASE,
    VIRTIO_SND_INTID, VIRTIO_SND_SIZE, VIRTIO_SND_SPI, VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_SIZE,
    VIRTIO_VSOCK_SPI, VSOCK_CONTROL_PORT,
};
use crate::loader::{LoadedImage, load_linux_and_fdt};
use crate::memory::GuestMemory;
use crate::protocol::{
    ExitPacket, MAILBOX_DOORBELL, MAILBOX_MAX_WAKE_BYTES, MAILBOX_PAGE_SIZE, MAILBOX_WAKE_OFFSET,
    MAX_WAKE_PACKET_SIZE, VS_FRAME_GUI_H2C, VS_FRAME_MAX_PAYLOAD, VS_FRAME_RESIZE, VS_FRAME_SIGNAL,
    VS_FRAME_STDIN, VS_FRAME_STDIN_EOF, VS_FRAME_WAKE, WakeMode, WakePacket,
};
use crate::sha256::{sha256_file_hex, sha256_hex};
use crate::snapshot::{
    FreezeMetadata, IfExists, MAX_VCPU_COUNT, OpenedSnapshot, SnapshotGicCompat, SnapshotManifest,
    SnapshotStaging, SnapshotState, StagedFreeze, VcpuSnapshot, VcpuSnapshotEntry,
    open_snapshot_for_thaw_opts, verify_snapshot_digests,
};

const MAX_UART_RX_QUEUE_BYTES: usize = 4096;
const STDIN_CHANNEL_SLOTS: usize = 256;

const DEFAULT_BOOTARGS: &str =
    "console=ttyAMA0 earlycon=pl011,0x09000000 quiet loglevel=1 panic=-1 rdinit=/init";

const SAFE_FORWARDED_ENV: &[&str] = &["TERM", "COLORTERM", "LANG", "LC_ALL", "TZ"];

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

pub fn host_ticks() -> u64 {
    unsafe { mach_absolute_time() }
}

pub fn ticks_to_ms(ticks: u64) -> f64 {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    let &(numer, denom) = TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        let rc = unsafe { mach_timebase_info(&raw mut info) };
        if rc == 0 && info.denom != 0 {
            (info.numer, info.denom)
        } else {
            (1, 1)
        }
    });
    (ticks as f64) * (numer as f64 / denom as f64) / 1_000_000.0
}

/// Bidirectional bridge between a host GUI frontend and a running VM's `virtio-vsock` stream.
pub struct GuiVmmBridge {
    /// Guest -> Host encoded `GuiC2h` frames pushed by `VirtioVsock`.
    pub c2h_tx: mpsc::Sender<Vec<u8>>,
    /// Host -> Guest encoded `GuiH2c` frames drained by the VMM I/O pump.
    pub h2c_rx: Receiver<Vec<u8>>,
    /// Non-blocking pipe read-end signaled whenever a frame is pushed into `h2c_rx`.
    pub h2c_notify_fd: Arc<OwnedFd>,
}

pub struct RunIo {
    pub stdout: Box<dyn Write + Send>,
    pub stderr: Box<dyn Write + Send>,
    pub enable_stdin: bool,
    pub stdin_fd: Option<RawFd>,
    pub cancel_fds: Vec<RawFd>,
    pub signal_fd: Option<RawFd>,
    pub resize_fd: Option<RawFd>,
    pub gui_bridge: Option<GuiVmmBridge>,
    pub cold_disk: Option<PathBuf>,
    pub shared_dir: Option<SharedDir>,
    pub disk_tmp_dir: Option<PathBuf>,
    pub keep_disk: bool,
    pub timeout: Option<Duration>,
    pub trace_startup: Option<Instant>,
}

impl Default for RunIo {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            stderr: Box::new(io::stderr()),
            enable_stdin: true,
            stdin_fd: None,
            cancel_fds: Vec::new(),
            signal_fd: None,
            resize_fd: None,
            gui_bridge: None,
            cold_disk: None,
            shared_dir: None,
            disk_tmp_dir: None,
            keep_disk: false,
            timeout: None,
            trace_startup: None,
        }
    }
}

enum GuestEvent {
    Stdin(Vec<u8>),
    StdinEof,
    Signal(i32),
    Resize { rows: u16, cols: u16 },
    GuiH2c(Vec<u8>),
}

#[derive(Default)]
struct StartupTrace {
    cli_ms: f64,
    gic_params_ms: f64,
    snapshot_open_ms: f64,
    snapshot_manifest_ms: f64,
    snapshot_state_ms: f64,
    mmap_cow_ms: f64,
    vm_gic_create_ms: f64,
    hv_vm_map_ms: f64,
    vcpu_create_ms: f64,
    restore_sys_regs_ms: f64,
    restore_gic_ms: f64,
    restore_icc_ms: f64,
    restore_core_ms: f64,
    restore_vtimer_uart_ms: f64,
    vcpu_run_ms: f64,
    time_to_exit_pkt_ms: Option<f64>,
    teardown_ms: f64,
    total_ms: f64,
    exits_total: u64,
    exits_mmio: u64,
    exits_hvc: u64,
    exits_msr: u64,
    exits_wfx: u64,
    exits_vtimer: u64,
    exits_canceled: u64,
}

impl StartupTrace {
    fn format_report(&self, kind: &str) -> String {
        let mut out = String::with_capacity(640);
        let (minflt, majflt, maxrss_mb) = read_self_rusage();
        let _ = writeln!(out, "[cowsh --trace-startup ({kind})]");
        let _ = writeln!(out, "  cli_startup:         {:7.3} ms", self.cli_ms);
        let _ = writeln!(out, "  gic_params:          {:7.3} ms", self.gic_params_ms);
        let _ = writeln!(
            out,
            "  snapshot_open:       {:7.3} ms  (lock+manifest={:.3}, sha256+decode={:.3})",
            self.snapshot_open_ms, self.snapshot_manifest_ms, self.snapshot_state_ms
        );
        let _ = writeln!(out, "  mmap_cow_fd:         {:7.3} ms", self.mmap_cow_ms);
        let _ = writeln!(
            out,
            "  vm_setup:            {:7.3} ms  (vm+gic={:.3}, hv_vm_map={:.3}, vcpu_create={:.3})",
            self.vm_gic_create_ms + self.hv_vm_map_ms + self.vcpu_create_ms,
            self.vm_gic_create_ms,
            self.hv_vm_map_ms,
            self.vcpu_create_ms
        );
        let _ = writeln!(
            out,
            "  state_restore:       {:7.3} ms  (sys={:.3}, gic={:.3}, icc={:.3}, core={:.3}, timer+uart={:.3})",
            self.restore_sys_regs_ms
                + self.restore_gic_ms
                + self.restore_icc_ms
                + self.restore_core_ms
                + self.restore_vtimer_uart_ms,
            self.restore_sys_regs_ms,
            self.restore_gic_ms,
            self.restore_icc_ms,
            self.restore_core_ms,
            self.restore_vtimer_uart_ms
        );
        let _ = writeln!(
            out,
            "  vcpu_run:            {:7.3} ms  (to_exit_pkt={:.3}, exits={}, mmio={}, hvc={}, msr={}, wfx={}, vtimer={}, canceled={})",
            self.vcpu_run_ms,
            self.time_to_exit_pkt_ms.unwrap_or(self.vcpu_run_ms),
            self.exits_total,
            self.exits_mmio,
            self.exits_hvc,
            self.exits_msr,
            self.exits_wfx,
            self.exits_vtimer,
            self.exits_canceled
        );
        let _ = writeln!(out, "  vm_teardown:         {:7.3} ms", self.teardown_ms);
        let _ = writeln!(out, "  total_in_process:    {:7.3} ms", self.total_ms);
        let _ = writeln!(
            out,
            "  rusage:              minflt={minflt}, majflt={majflt}, maxrss={maxrss_mb:.2} MiB"
        );
        out
    }
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn read_self_rusage() -> (i64, i64, f64) {
    let mut ru = unsafe { std::mem::zeroed::<libc::rusage>() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    if rc != 0 {
        return (0, 0, 0.0);
    }
    (
        ru.ru_minflt as i64,
        ru.ru_majflt as i64,
        (ru.ru_maxrss as f64) / (1024.0 * 1024.0),
    )
}

pub fn validate_vcpu_count(vcpu_count: u32, params: &cowsh_hv::GicParams) -> io::Result<u32> {
    if params.redistributor_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Hypervisor.framework reported zero GIC redistributor size",
        ));
    }
    let max_hv = Vm::max_vcpu_count().map_err(io::Error::other)?;
    let max_gicr = u32::try_from(params.redistributor_region_size / params.redistributor_size)
        .unwrap_or(MAX_VCPU_COUNT);
    if max_hv == 0 || max_gicr == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "host reports zero available vCPUs or GIC redistributors",
        ));
    }
    let max_allowed = MAX_VCPU_COUNT.min(max_hv).min(max_gicr);
    if vcpu_count == 0 || vcpu_count > max_allowed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported vCPU count {vcpu_count} (host supports 1..={max_allowed})"),
        ));
    }
    Ok(vcpu_count)
}

fn validate_machine_layout(
    ram_base: u64,
    ram_size: usize,
    vcpu_count: u32,
    params: &cowsh_hv::GicParams,
) -> io::Result<()> {
    let spi_end = params
        .spi_intid_base
        .checked_add(params.spi_intid_count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "GIC SPI range overflow"))?;
    if params.spi_intid_base > crate::layout::UART0_INTID
        || spi_end <= VIRTIO_SND_INTID
        || params.vtimer_intid != u32::from(cowsh_hv::ffi::HV_GIC_INT_EL1_VIRTUAL_TIMER)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Hypervisor.framework reported an incompatible GIC interrupt layout",
        ));
    }
    if params.distributor_size == 0 || params.redistributor_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Hypervisor.framework reported zero GIC region size",
        ));
    }
    if params.distributor_alignment > 0
        && !(GICD_BASE as usize).is_multiple_of(params.distributor_alignment)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GICD base address violates host alignment requirement",
        ));
    }
    if params.redistributor_alignment > 0
        && !(GICR_BASE as usize).is_multiple_of(params.redistributor_alignment)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GICR base address violates host alignment requirement",
        ));
    }
    let gicr_size = (params.redistributor_size as u64)
        .checked_mul(u64::from(vcpu_count))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "GICR region size overflow"))?;
    let regions: [(&str, u64, u64); 10] = [
        ("RAM", ram_base, ram_size as u64),
        ("GICD", GICD_BASE, params.distributor_size as u64),
        ("GICR", GICR_BASE, gicr_size),
        ("UART0", UART0_BASE, UART0_SIZE),
        ("UART1", UART1_BASE, UART1_SIZE),
        ("VIRTIO_VSOCK", VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_SIZE),
        ("VIRTIO_BLK", VIRTIO_BLK_BASE, VIRTIO_BLK_SIZE),
        ("VIRTIO_NET", VIRTIO_NET_BASE, VIRTIO_NET_SIZE),
        ("VIRTIO_FS", VIRTIO_FS_BASE, VIRTIO_FS_SIZE),
        ("VIRTIO_SND", VIRTIO_SND_BASE, VIRTIO_SND_SIZE),
    ];
    let mut bounds = [(0u64, 0u64); 10];
    for (idx, (name, base, size)) in regions.iter().enumerate() {
        let end = base.checked_add(*size).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("guest IPA range overflow for {name}"),
            )
        })?;
        if *size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("guest IPA region {name} has zero size"),
            ));
        }
        bounds[idx] = (*base, end);
    }
    for i in 0..regions.len() {
        for j in (i + 1)..regions.len() {
            let (a_start, a_end) = bounds[i];
            let (b_start, b_end) = bounds[j];
            if a_start < b_end && b_start < a_end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "guest IPA regions {} and {} overlap",
                        regions[i].0, regions[j].0
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuPowerState {
    Off,
    Starting { entry_ipa: u64, context_id: u64 },
    On,
}

enum WakeAction {
    Stopped,
    ResumeOnline,
    Boot { entry_ipa: u64, context_id: u64 },
}

struct PsciSlot {
    state: Mutex<CpuPowerState>,
    cvar: Condvar,
}

struct PsciState {
    slots: Vec<PsciSlot>,
    ram_base: u64,
    ram_size: u64,
}

impl PsciState {
    fn new(vcpu_count: u32, ram_base: u64, ram_size: u64) -> Self {
        let slots = (0..vcpu_count)
            .map(|idx| PsciSlot {
                state: Mutex::new(if idx == 0 {
                    CpuPowerState::On
                } else {
                    CpuPowerState::Off
                }),
                cvar: Condvar::new(),
            })
            .collect();
        Self {
            slots,
            ram_base,
            ram_size,
        }
    }

    fn take_starting(&self, cpu_index: usize) -> Option<(u64, u64)> {
        let slot = self.slots.get(cpu_index)?;
        let mut guard = slot.state.lock().unwrap();
        if let CpuPowerState::Starting {
            entry_ipa,
            context_id,
        } = *guard
        {
            *guard = CpuPowerState::On;
            Some((entry_ipa, context_id))
        } else {
            None
        }
    }

    fn set_online(&self, cpu_index: usize, online: bool) {
        if let Some(slot) = self.slots.get(cpu_index) {
            *slot.state.lock().unwrap() = if online || cpu_index == 0 {
                CpuPowerState::On
            } else {
                CpuPowerState::Off
            };
            slot.cvar.notify_all();
        }
    }

    fn is_online(&self, cpu_index: usize) -> bool {
        self.slots.get(cpu_index).is_some_and(|slot| {
            matches!(
                *slot.state.lock().unwrap(),
                CpuPowerState::On | CpuPowerState::Starting { .. }
            )
        })
    }

    fn wake_all(&self) {
        for slot in &self.slots {
            let _g = slot.state.lock().unwrap();
            slot.cvar.notify_all();
        }
    }

    fn wait_until_on(&self, cpu_index: usize, stop_flag: &AtomicBool) -> WakeAction {
        let slot = &self.slots[cpu_index];
        let mut guard = slot.state.lock().unwrap();
        loop {
            if stop_flag.load(Ordering::Acquire) {
                return WakeAction::Stopped;
            }
            match *guard {
                CpuPowerState::Off => {
                    guard = slot.cvar.wait(guard).unwrap();
                }
                CpuPowerState::Starting {
                    entry_ipa,
                    context_id,
                } => {
                    *guard = CpuPowerState::On;
                    return WakeAction::Boot {
                        entry_ipa,
                        context_id,
                    };
                }
                CpuPowerState::On => return WakeAction::ResumeOnline,
            }
        }
    }
}

impl PsciHandler for PsciState {
    fn cpu_on(&self, target_cpu: u64, entry_ipa: u64, context_id: u64) -> u64 {
        let Ok(idx) = usize::try_from(target_cpu) else {
            return (-2i64) as u64; // INVALID_PARAMETERS
        };
        let Some(slot) = self.slots.get(idx) else {
            return (-2i64) as u64;
        };
        let valid_entry = entry_ipa.is_multiple_of(4)
            && entry_ipa >= self.ram_base
            && self
                .ram_base
                .checked_add(self.ram_size)
                .and_then(|ram_end| entry_ipa.checked_add(4).map(|end| end <= ram_end))
                .unwrap_or(false);
        if !valid_entry {
            return (-9i64) as u64; // INVALID_ADDRESS
        }
        let mut guard = slot.state.lock().unwrap();
        match *guard {
            CpuPowerState::Off => {
                *guard = CpuPowerState::Starting {
                    entry_ipa,
                    context_id,
                };
                slot.cvar.notify_all();
                0
            }
            CpuPowerState::Starting { .. } | CpuPowerState::On => (-4i64) as u64, // ALREADY_ON
        }
    }

    fn cpu_off(&self, current_cpu: u32) -> (u64, bool) {
        if current_cpu == 0 {
            return ((-3i64) as u64, false); // DENIED
        }
        if let Some(slot) = self.slots.get(current_cpu as usize) {
            *slot.state.lock().unwrap() = CpuPowerState::Off;
            slot.cvar.notify_all();
        }
        (0, true)
    }

    fn affinity_info(&self, target_cpu: u64) -> u64 {
        let Ok(idx) = usize::try_from(target_cpu) else {
            return (-2i64) as u64;
        };
        let Some(slot) = self.slots.get(idx) else {
            return (-2i64) as u64;
        };
        match *slot.state.lock().unwrap() {
            CpuPowerState::Off => 1,
            CpuPowerState::Starting { .. } | CpuPowerState::On => 0,
        }
    }
}

struct SharedRunOutcome {
    first: Mutex<Option<io::Result<RunExit>>>,
}

impl SharedRunOutcome {
    fn new() -> Self {
        Self {
            first: Mutex::new(None),
        }
    }

    fn record_stop(
        &self,
        res: io::Result<RunExit>,
        stop_flag: &AtomicBool,
        psci: &PsciState,
        wfi_wake: &WfiWake,
        handles: &[VcpuHandle],
    ) {
        {
            let mut guard = self.first.lock().unwrap();
            if guard.is_none() {
                *guard = Some(res);
            }
        }
        stop_flag.store(true, Ordering::Release);
        psci.wake_all();
        wfi_wake.notify();
        let _ = VcpuHandle::request_exit_many(handles);
    }

    fn take(&self) -> Option<io::Result<RunExit>> {
        self.first.lock().unwrap().take()
    }
}

enum WorkerCmd {
    SetBootVtimer(u64),
    RestoreSysRegs(VcpuSnapshotEntry),
    RestorePostGic {
        entry: VcpuSnapshotEntry,
        vtimer_offset: u64,
    },
    StartRun {
        mailbox_ipa: Option<u64>,
        warm_setup_active: bool,
        vtimer_offset_override: Option<u64>,
        stop_flag: Arc<AtomicBool>,
        outcome: Arc<SharedRunOutcome>,
        all_handles: Arc<Vec<VcpuHandle>>,
        wfi_wake: Arc<WfiWake>,
    },
    CaptureSnapshot,
    Shutdown,
}

enum WorkerReply {
    Ack,
    Captured(Box<VcpuSnapshotEntry>),
}

struct SecondaryVcpuHandle {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    reply_rx: Receiver<io::Result<WorkerReply>>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for SecondaryVcpuHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn set_sys_reg_optional(vcpu: &Vcpu, reg: u16, value: u64) -> Result<(), cowsh_hv::HvError> {
    match vcpu.set_sys_reg(reg, value) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.code(),
                Some(cowsh_hv::error::HV_UNSUPPORTED | cowsh_hv::error::HV_BAD_ARGUMENT)
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn apply_secondary_boot_state(
    vcpu: &Vcpu,
    gic: &Gic,
    cpu_index: u32,
    reset_sctlr: u64,
    entry_ipa: u64,
    context_id: u64,
) -> Result<(), cowsh_hv::HvError> {
    vcpu.set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000 | u64::from(cpu_index))?;
    vcpu.set_sys_reg(sys_reg::SCTLR_EL1, reset_sctlr)?;
    for &reg in &[
        sys_reg::ACTLR_EL1,
        sys_reg::CPACR_EL1,
        sys_reg::SMPRI_EL1,
        sys_reg::SMCR_EL1,
        sys_reg::TTBR0_EL1,
        sys_reg::TTBR1_EL1,
        sys_reg::TCR_EL1,
        sys_reg::APIAKEYLO_EL1,
        sys_reg::APIAKEYHI_EL1,
        sys_reg::APIBKEYLO_EL1,
        sys_reg::APIBKEYHI_EL1,
        sys_reg::APDAKEYLO_EL1,
        sys_reg::APDAKEYHI_EL1,
        sys_reg::APDBKEYLO_EL1,
        sys_reg::APDBKEYHI_EL1,
        sys_reg::APGAKEYLO_EL1,
        sys_reg::APGAKEYHI_EL1,
        sys_reg::SPSR_EL1,
        sys_reg::ELR_EL1,
        sys_reg::SP_EL0,
        sys_reg::SP_EL1,
        sys_reg::AFSR0_EL1,
        sys_reg::AFSR1_EL1,
        sys_reg::ESR_EL1,
        sys_reg::FAR_EL1,
        sys_reg::PAR_EL1,
        sys_reg::MAIR_EL1,
        sys_reg::AMAIR_EL1,
        sys_reg::VBAR_EL1,
        sys_reg::CONTEXTIDR_EL1,
        sys_reg::TPIDR_EL1,
        sys_reg::SCXTNUM_EL1,
        sys_reg::CNTKCTL_EL1,
        sys_reg::CSSELR_EL1,
        sys_reg::TPIDR_EL0,
        sys_reg::TPIDRRO_EL0,
        sys_reg::TPIDR2_EL0,
        sys_reg::SCXTNUM_EL0,
        sys_reg::CNTV_CTL_EL0,
        sys_reg::CNTV_CVAL_EL0,
        sys_reg::CNTP_CTL_EL0,
        sys_reg::CNTP_CVAL_EL0,
    ] {
        set_sys_reg_optional(vcpu, reg, 0)?;
    }
    for &reg in sys_reg::MUTABLE_SYS_REGS {
        if (0x8004..=0x807f).contains(&reg) {
            set_sys_reg_optional(vcpu, reg, 0)?;
        }
    }
    vcpu.set_vtimer_mask(false)?;
    for gpr in 1..=30u8 {
        if let Some(reg) = Reg::from_gpr_index(gpr) {
            vcpu.set_reg(reg, 0)?;
        }
    }
    vcpu.set_reg(Reg::Fpcr, 0)?;
    vcpu.set_reg(Reg::Fpsr, 0)?;
    vcpu.set_reg(Reg::X0, context_id)?;
    vcpu.set_reg(Reg::Pc, entry_ipa)?;
    vcpu.set_reg(Reg::Cpsr, 0x3c5)?;
    gic.set_icc_reg(vcpu, gic_icc_reg::SRE_EL1, 1)?;
    gic.set_icc_reg(vcpu, gic_icc_reg::PMR_EL1, 0xff)?;
    gic.set_icc_reg(vcpu, gic_icc_reg::IGRPEN1_EL1, 1)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn spawn_secondary_vcpu(
    cpu_index: u32,
    gic: Arc<Gic>,
    devices: Arc<Mutex<DeviceBus>>,
    memory: Arc<GuestMemory>,
    psci: Arc<PsciState>,
) -> io::Result<(SecondaryVcpuHandle, VcpuHandle)> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
    let (reply_tx, reply_rx) = mpsc::channel::<io::Result<WorkerReply>>();
    let (init_tx, init_rx) = mpsc::sync_channel::<io::Result<VcpuHandle>>(1);

    let join = thread::Builder::new()
        .name(format!("cowsh-vcpu-{cpu_index}"))
        .spawn(move || {
            let (mut vcpu, reset_sctlr) = match Vcpu::new().and_then(|v| {
                v.set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000 | u64::from(cpu_index))?;
                let sctlr = v.get_sys_reg(sys_reg::SCTLR_EL1).unwrap_or(0x30d0_0800)
                    & !((1 << 0) | (1 << 2) | (1 << 12) | (1 << 19) | (1 << 24) | (1 << 25));
                Ok((v, sctlr))
            }) {
                Ok(pair) => {
                    let h = pair.0.handle();
                    if init_tx.send(Ok(h)).is_err() {
                        return;
                    }
                    pair
                }
                Err(err) => {
                    let _ = init_tx.send(Err(io::Error::other(err)));
                    return;
                }
            };

            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    WorkerCmd::SetBootVtimer(offset) => {
                        let res = vcpu
                            .set_vtimer_offset(offset)
                            .map(|()| WorkerReply::Ack)
                            .map_err(io::Error::other);
                        let _ = reply_tx.send(res);
                    }
                    WorkerCmd::RestoreSysRegs(entry) => {
                        let res = entry
                            .regs
                            .restore_sys_regs(&vcpu)
                            .and_then(|()| {
                                vcpu.set_sys_reg(
                                    sys_reg::MPIDR_EL1,
                                    0x8000_0000 | u64::from(cpu_index),
                                )
                            })
                            .map(|()| WorkerReply::Ack)
                            .map_err(io::Error::other);
                        let _ = reply_tx.send(res);
                    }
                    WorkerCmd::RestorePostGic {
                        entry,
                        vtimer_offset,
                    } => {
                        let res = (|| {
                            entry.regs.restore_icc_regs(&vcpu, &gic)?;
                            entry.regs.restore_core_regs(&vcpu)?;
                            vcpu.set_vtimer_offset(vtimer_offset)?;
                            vcpu.set_vtimer_mask(entry.vtimer_masked)?;
                            Ok::<WorkerReply, cowsh_hv::HvError>(WorkerReply::Ack)
                        })()
                        .map_err(io::Error::other);
                        psci.set_online(cpu_index as usize, entry.online);
                        let _ = reply_tx.send(res);
                    }
                    WorkerCmd::StartRun {
                        mailbox_ipa,
                        warm_setup_active,
                        vtimer_offset_override,
                        stop_flag,
                        outcome,
                        all_handles,
                        wfi_wake,
                    } => {
                        if let Some(off) = vtimer_offset_override
                            && let Err(err) = vcpu.set_vtimer_offset(off)
                        {
                            outcome.record_stop(
                                Err(io::Error::other(err)),
                                &stop_flag,
                                &psci,
                                &wfi_wake,
                                &all_handles,
                            );
                            let _ = reply_tx.send(Ok(WorkerReply::Ack));
                            continue;
                        }
                        let mut vtimer_pending_eoi = false;
                        let mut consecutive_wfi = 0u32;
                        'outer: loop {
                            match psci.wait_until_on(cpu_index as usize, &stop_flag) {
                                WakeAction::Stopped => break 'outer,
                                WakeAction::ResumeOnline => {}
                                WakeAction::Boot {
                                    entry_ipa,
                                    context_id,
                                } => {
                                    if let Err(err) = apply_secondary_boot_state(
                                        &vcpu,
                                        &gic,
                                        cpu_index,
                                        reset_sctlr,
                                        entry_ipa,
                                        context_id,
                                    ) {
                                        outcome.record_stop(
                                            Err(io::Error::other(err)),
                                            &stop_flag,
                                            &psci,
                                            &wfi_wake,
                                            &all_handles,
                                        );
                                        break 'outer;
                                    }
                                }
                            }
                            loop {
                                if stop_flag.load(Ordering::Acquire) {
                                    break 'outer;
                                }
                                let exit = match vcpu.run() {
                                    Ok(e) => e,
                                    Err(err) => {
                                        outcome.record_stop(
                                            Err(io::Error::other(err)),
                                            &stop_flag,
                                            &psci,
                                            &wfi_wake,
                                            &all_handles,
                                        );
                                        break 'outer;
                                    }
                                };
                                if stop_flag.load(Ordering::Acquire) {
                                    break 'outer;
                                }
                                match handle_exit(
                                    exit,
                                    cpu_index,
                                    true,
                                    &vcpu,
                                    &gic,
                                    &devices,
                                    &memory,
                                    mailbox_ipa,
                                    &mut vtimer_pending_eoi,
                                    &mut consecutive_wfi,
                                    warm_setup_active,
                                    &*psci,
                                    &wfi_wake,
                                ) {
                                    Ok(None) => {}
                                    Ok(Some(RunExit::CpuOff)) => {
                                        let off_res = (|| {
                                            vcpu.set_sys_reg(sys_reg::CNTV_CTL_EL0, 0)?;
                                            set_sys_reg_optional(&vcpu, sys_reg::CNTP_CTL_EL0, 0)?;
                                            vcpu.set_vtimer_mask(false)?;
                                            Ok::<(), cowsh_hv::HvError>(())
                                        })();
                                        if let Err(err) = off_res {
                                            outcome.record_stop(
                                                Err(io::Error::other(err)),
                                                &stop_flag,
                                                &psci,
                                                &wfi_wake,
                                                &all_handles,
                                            );
                                            break 'outer;
                                        }
                                        vtimer_pending_eoi = false;
                                        consecutive_wfi = 0;
                                        break;
                                    }
                                    Ok(Some(res)) => {
                                        outcome.record_stop(
                                            Ok(res),
                                            &stop_flag,
                                            &psci,
                                            &wfi_wake,
                                            &all_handles,
                                        );
                                        break 'outer;
                                    }
                                    Err(err) => {
                                        outcome.record_stop(
                                            Err(err),
                                            &stop_flag,
                                            &psci,
                                            &wfi_wake,
                                            &all_handles,
                                        );
                                        break 'outer;
                                    }
                                }
                            }
                        }
                        let _ = reply_tx.send(Ok(WorkerReply::Ack));
                    }
                    WorkerCmd::CaptureSnapshot => {
                        let res = (|| {
                            if let Some((entry_ipa, context_id)) =
                                psci.take_starting(cpu_index as usize)
                            {
                                apply_secondary_boot_state(
                                    &vcpu,
                                    &gic,
                                    cpu_index,
                                    reset_sctlr,
                                    entry_ipa,
                                    context_id,
                                )?;
                            }
                            let regs = VcpuSnapshot::capture(&vcpu, &gic)?;
                            let vtimer_offset = vcpu.get_vtimer_offset()?;
                            let vtimer_masked = vcpu.get_vtimer_mask()?;
                            Ok::<WorkerReply, cowsh_hv::HvError>(WorkerReply::Captured(Box::new(
                                VcpuSnapshotEntry {
                                    online: psci.is_online(cpu_index as usize),
                                    vtimer_offset,
                                    vtimer_masked,
                                    regs,
                                },
                            )))
                        })()
                        .map_err(io::Error::other);
                        let _ = reply_tx.send(res);
                    }
                    WorkerCmd::Shutdown => break,
                }
            }
        })?;

    let vcpu_handle = init_rx
        .recv()
        .map_err(|_| io::Error::other("secondary vCPU thread failed during startup"))??;
    Ok((
        SecondaryVcpuHandle {
            cmd_tx,
            reply_rx,
            handle: Some(join),
        },
        vcpu_handle,
    ))
}

struct RunStopGuard<'a> {
    workers: &'a [SecondaryVcpuHandle],
    stop_flag: &'a AtomicBool,
    psci: &'a PsciState,
    wfi_wake: &'a WfiWake,
    handles: &'a [VcpuHandle],
    started: Vec<bool>,
    acked: Vec<bool>,
    active: bool,
}

impl RunStopGuard<'_> {
    fn stop_and_wait(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let has_pending = self
            .started
            .iter()
            .zip(self.acked.iter())
            .any(|(&s, &a)| s && !a);
        if !has_pending {
            return Ok(());
        }
        self.stop_flag.store(true, Ordering::Release);
        self.psci.wake_all();
        self.wfi_wake.notify();
        let _ = VcpuHandle::request_exit_many(self.handles);
        let mut first_err: Option<io::Error> = None;
        for (idx, w) in self.workers.iter().enumerate() {
            if !self.started[idx] || self.acked[idx] {
                continue;
            }
            self.acked[idx] = true;
            let res = w
                .reply_rx
                .recv()
                .map_err(|_| io::Error::other("secondary vCPU thread terminated unexpectedly"))
                .and_then(|inner| inner)
                .and_then(|reply| match reply {
                    WorkerReply::Ack => Ok(()),
                    WorkerReply::Captured(_) => {
                        Err(io::Error::other("unexpected capture reply from worker"))
                    }
                });
            if let Err(err) = res
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl Drop for RunStopGuard<'_> {
    fn drop(&mut self) {
        let _ = self.stop_and_wait();
    }
}

/// One Hypervisor.framework VM. Drop order is intentional: destroy vCPU 0, join secondary
/// vCPU threads (destroying their vCPUs), destroy the process-global VM (unmapping guest RAM),
/// then drop `Arc<GuestMemory>` so `munmap` runs strictly after `hv_vm_destroy`.
struct Machine {
    vcpu: Vcpu,
    vcpu_handles: Vec<VcpuHandle>,
    workers: Vec<SecondaryVcpuHandle>,
    gic: Arc<Gic>,
    devices: Arc<Mutex<DeviceBus>>,
    mailbox_ipa: Option<u64>,
    psci: Arc<PsciState>,
    wfi_wake: Arc<WfiWake>,
    _vm: Vm,
    memory: Arc<GuestMemory>,
}

impl Machine {
    fn new(
        memory: GuestMemory,
        params: cowsh_hv::GicParams,
        vcpu_count: u32,
        uart_stdout: Box<dyn Write + Send>,
        vsock_stdout: Box<dyn Write + Send>,
        vsock_stderr: Box<dyn Write + Send>,
    ) -> io::Result<Self> {
        Self::new_traced(
            memory,
            params,
            vcpu_count,
            uart_stdout,
            vsock_stdout,
            vsock_stderr,
            None,
        )
    }

    fn new_traced(
        memory: GuestMemory,
        params: cowsh_hv::GicParams,
        vcpu_count: u32,
        uart_stdout: Box<dyn Write + Send>,
        vsock_stdout: Box<dyn Write + Send>,
        vsock_stderr: Box<dyn Write + Send>,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<Self> {
        let vcpu_count = validate_vcpu_count(vcpu_count, &params)?;
        validate_machine_layout(memory.base_ipa(), memory.size(), vcpu_count, &params)?;
        let memory = Arc::new(memory);
        let t_vm = trace.as_ref().map(|_| Instant::now());
        let config = VmConfig::new().map_err(io::Error::other)?;
        let vm = Vm::new(Some(&config)).map_err(io::Error::other)?;
        let gic = Arc::new(
            vm.create_gic(GICD_BASE, GICR_BASE)
                .map_err(io::Error::other)?,
        );
        if let Some(ref mut tr) = trace
            && let Some(t) = t_vm
        {
            tr.vm_gic_create_ms = elapsed_ms(t);
        }
        // The Machine field order keeps this host mapping alive until after `hv_vm_destroy`.
        let t_map = trace.as_ref().map(|_| Instant::now());
        unsafe {
            vm.map(
                memory.host_ptr(),
                memory.base_ipa(),
                memory.size(),
                MemoryFlags::RWX,
            )
            .map_err(io::Error::other)?;
        }
        if let Some(ref mut tr) = trace
            && let Some(t) = t_map
        {
            tr.hv_vm_map_ms = elapsed_ms(t);
        }

        let devices = Arc::new(Mutex::new(DeviceBus::new(
            uart_stdout,
            vsock_stdout,
            vsock_stderr,
        )));
        let psci = Arc::new(PsciState::new(
            vcpu_count,
            memory.base_ipa(),
            memory.size() as u64,
        ));

        let t_vcpu = trace.as_ref().map(|_| Instant::now());
        let vcpu = Vcpu::new().map_err(io::Error::other)?;
        vcpu.set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000)
            .map_err(io::Error::other)?;
        let mut vcpu_handles = Vec::with_capacity(vcpu_count as usize);
        vcpu_handles.push(vcpu.handle());
        let mut workers = Vec::with_capacity((vcpu_count - 1) as usize);
        for cpu_idx in 1..vcpu_count {
            let (worker, handle) = spawn_secondary_vcpu(
                cpu_idx,
                Arc::clone(&gic),
                Arc::clone(&devices),
                Arc::clone(&memory),
                Arc::clone(&psci),
            )?;
            vcpu_handles.push(handle);
            workers.push(worker);
        }
        if let Some(ref mut tr) = trace
            && let Some(t) = t_vcpu
        {
            tr.vcpu_create_ms = elapsed_ms(t);
        }

        Ok(Self {
            vcpu,
            vcpu_handles,
            workers,
            gic,
            devices,
            mailbox_ipa: None,
            psci,
            wfi_wake: Arc::new(WfiWake::new()),
            _vm: vm,
            memory,
        })
    }

    fn vcpu_count(&self) -> u32 {
        (self.workers.len() + 1) as u32
    }

    fn wait_workers_ack_count(&self, count: usize) -> io::Result<()> {
        let mut first_err: Option<io::Error> = None;
        for w in &self.workers[..count] {
            let res = w
                .reply_rx
                .recv()
                .map_err(|_| io::Error::other("secondary vCPU thread terminated unexpectedly"))
                .and_then(|inner| inner)
                .and_then(|reply| match reply {
                    WorkerReply::Ack => Ok(()),
                    WorkerReply::Captured(_) => {
                        Err(io::Error::other("unexpected capture reply from worker"))
                    }
                });
            if let Err(err) = res
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn wait_workers_ack(&self) -> io::Result<()> {
        self.wait_workers_ack_count(self.workers.len())
    }

    fn boot_linux(&self, entry_pc: u64, fdt_ipa: u64) -> io::Result<()> {
        self.vcpu
            .set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000)
            .map_err(io::Error::other)?;
        self.vcpu
            .set_reg(Reg::X0, fdt_ipa)
            .map_err(io::Error::other)?;
        self.vcpu.set_reg(Reg::X1, 0).map_err(io::Error::other)?;
        self.vcpu.set_reg(Reg::X2, 0).map_err(io::Error::other)?;
        self.vcpu.set_reg(Reg::X3, 0).map_err(io::Error::other)?;
        self.vcpu
            .set_reg(Reg::Pc, entry_pc)
            .map_err(io::Error::other)?;
        self.vcpu
            .set_reg(Reg::Cpsr, 0x3c5)
            .map_err(io::Error::other)?;

        // Enable the guest's EL1 GIC system-register interface. Apple owns the GIC
        // emulation and keeps the shared distributor/redistributor state internally.
        self.gic
            .set_icc_reg(&self.vcpu, gic_icc_reg::SRE_EL1, 1)
            .map_err(io::Error::other)?;
        self.gic
            .set_icc_reg(&self.vcpu, gic_icc_reg::PMR_EL1, 0xff)
            .map_err(io::Error::other)?;
        self.gic
            .set_icc_reg(&self.vcpu, gic_icc_reg::IGRPEN1_EL1, 1)
            .map_err(io::Error::other)?;

        let boot_vtimer = self.vcpu.get_vtimer_offset().map_err(io::Error::other)?;
        for (sent, w) in self.workers.iter().enumerate() {
            if w.cmd_tx
                .send(WorkerCmd::SetBootVtimer(boot_vtimer))
                .is_err()
            {
                let _ = self.wait_workers_ack_count(sent);
                return Err(io::Error::other("secondary vCPU channel closed"));
            }
        }
        self.wait_workers_ack()?;
        Ok(())
    }

    fn restore_state(
        &mut self,
        state: &SnapshotState,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<()> {
        if state.vcpus.len() != self.vcpu_count() as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "snapshot contains {} vCPUs, machine has {}",
                    state.vcpus.len(),
                    self.vcpu_count()
                ),
            ));
        }

        let t_sys = trace.as_ref().map(|_| Instant::now());
        for (sent, (w, entry)) in self.workers.iter().zip(state.vcpus[1..].iter()).enumerate() {
            if w.cmd_tx
                .send(WorkerCmd::RestoreSysRegs(entry.clone()))
                .is_err()
            {
                let _ = self.wait_workers_ack_count(sent);
                return Err(io::Error::other("secondary vCPU channel closed"));
            }
        }
        let sys0_res = state.vcpus[0]
            .regs
            .restore_sys_regs(&self.vcpu)
            .and_then(|()| self.vcpu.set_sys_reg(sys_reg::MPIDR_EL1, 0x8000_0000))
            .map_err(io::Error::other);
        let ack_res = self.wait_workers_ack();
        sys0_res?;
        ack_res?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_sys
        {
            tr.restore_sys_regs_ms = elapsed_ms(t);
        }

        let t_gic = trace.as_ref().map(|_| Instant::now());
        self.gic
            .restore_state(&state.gic)
            .map_err(io::Error::other)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_gic
        {
            tr.restore_gic_ms = elapsed_ms(t);
        }

        let delta = host_ticks().wrapping_sub(state.host_freeze_tick);
        let t_icc = trace.as_ref().map(|_| Instant::now());
        for (sent_post, (w, entry)) in self.workers.iter().zip(state.vcpus[1..].iter()).enumerate()
        {
            if w.cmd_tx
                .send(WorkerCmd::RestorePostGic {
                    vtimer_offset: entry.vtimer_offset.wrapping_add(delta),
                    entry: entry.clone(),
                })
                .is_err()
            {
                let _ = self.wait_workers_ack_count(sent_post);
                return Err(io::Error::other("secondary vCPU channel closed"));
            }
        }
        let icc0_res = state.vcpus[0]
            .regs
            .restore_icc_regs(&self.vcpu, &self.gic)
            .map_err(io::Error::other);
        if let Some(ref mut tr) = trace
            && let Some(t) = t_icc
        {
            tr.restore_icc_ms = elapsed_ms(t);
        }

        let t_core = trace.as_ref().map(|_| Instant::now());
        let core0_res = if icc0_res.is_ok() {
            state.vcpus[0]
                .regs
                .restore_core_regs(&self.vcpu)
                .map_err(io::Error::other)
        } else {
            Ok(())
        };
        let post_ack_res = self.wait_workers_ack();
        icc0_res?;
        core0_res?;
        post_ack_res?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_core
        {
            tr.restore_core_ms = elapsed_ms(t);
        }

        self.vcpu
            .set_vtimer_offset(state.vcpus[0].vtimer_offset.wrapping_add(delta))
            .map_err(io::Error::other)?;
        self.vcpu
            .set_vtimer_mask(state.vcpus[0].vtimer_masked)
            .map_err(io::Error::other)?;
        self.devices.lock().unwrap().restore_state(
            state.uart0,
            state.uart1,
            state.vsock.as_ref(),
            state.blk.as_ref(),
            state.net.as_ref(),
            state.fs.as_ref(),
            state.snd.as_ref(),
        );
        self.mailbox_ipa = validated_mailbox_ipa(&self.memory, state.mailbox_ipa);
        Ok(())
    }

    fn capture_vcpu_snapshots(&self) -> io::Result<Vec<VcpuSnapshotEntry>> {
        for (sent, w) in self.workers.iter().enumerate() {
            if w.cmd_tx.send(WorkerCmd::CaptureSnapshot).is_err() {
                for done in &self.workers[..sent] {
                    let _ = done.reply_rx.recv();
                }
                return Err(io::Error::other("secondary vCPU channel closed"));
            }
        }
        let primary_res = (|| {
            let regs0 = VcpuSnapshot::capture(&self.vcpu, &self.gic).map_err(io::Error::other)?;
            let off0 = self.vcpu.get_vtimer_offset().map_err(io::Error::other)?;
            let mask0 = self.vcpu.get_vtimer_mask().map_err(io::Error::other)?;
            Ok::<VcpuSnapshotEntry, io::Error>(VcpuSnapshotEntry {
                online: true,
                vtimer_offset: off0,
                vtimer_masked: mask0,
                regs: regs0,
            })
        })();
        let mut entries = Vec::with_capacity(self.workers.len() + 1);
        let mut first_err: Option<io::Error> = None;
        match primary_res {
            Ok(entry0) => entries.push(entry0),
            Err(err) => first_err = Some(err),
        }
        for w in &self.workers {
            let res = w
                .reply_rx
                .recv()
                .map_err(|_| io::Error::other("secondary vCPU thread terminated unexpectedly"))
                .and_then(|inner| inner)
                .and_then(|reply| match reply {
                    WorkerReply::Captured(entry) => Ok(*entry),
                    WorkerReply::Ack => {
                        Err(io::Error::other("unexpected ack reply during snapshot"))
                    }
                });
            match res {
                Ok(entry) if first_err.is_none() => entries.push(entry),
                Ok(_) => {}
                Err(err) if first_err.is_none() => first_err = Some(err),
                Err(_) => {}
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(entries)
    }

    fn drain_guest_events_locked(
        dev: &mut DeviceBus,
        rx: Option<&Receiver<GuestEvent>>,
        vsock_active: bool,
    ) -> bool {
        let Some(receiver) = rx else {
            return false;
        };
        if vsock_active {
            while dev.vsock.outbound_len() < 256 * 1024
                && let Ok(ev) = receiver.try_recv()
            {
                match ev {
                    GuestEvent::Stdin(bytes) => {
                        dev.vsock.send_frame(VS_FRAME_STDIN, &bytes);
                    }
                    GuestEvent::StdinEof => {
                        dev.vsock.send_frame(VS_FRAME_STDIN_EOF, &[]);
                    }
                    GuestEvent::Signal(sig) => {
                        dev.vsock.send_frame(VS_FRAME_SIGNAL, &sig.to_le_bytes());
                    }
                    GuestEvent::Resize { rows, cols } => {
                        let mut buf = [0u8; 4];
                        buf[0..2].copy_from_slice(&rows.to_le_bytes());
                        buf[2..4].copy_from_slice(&cols.to_le_bytes());
                        dev.vsock.send_frame(VS_FRAME_RESIZE, &buf);
                    }
                    GuestEvent::GuiH2c(bytes) => {
                        dev.vsock.send_frame(VS_FRAME_GUI_H2C, &bytes);
                    }
                }
            }
            dev.vsock.outbound_len() >= 256 * 1024
        } else {
            while dev.uart0.rx_len() < MAX_UART_RX_QUEUE_BYTES
                && (dev.uart0.rx_len() == 0 || dev.uart0.rx_irq_enabled())
                && let Ok(ev) = receiver.try_recv()
            {
                match ev {
                    GuestEvent::Stdin(bytes) => dev.uart0.push_rx(&bytes),
                    GuestEvent::StdinEof => dev.uart0.push_rx(&[0x04, 0x04]),
                    GuestEvent::Signal(_) | GuestEvent::Resize { .. } | GuestEvent::GuiH2c(_) => {}
                }
            }
            dev.uart0.rx_len() >= MAX_UART_RX_QUEUE_BYTES
                || (dev.uart0.rx_len() > 0 && !dev.uart0.rx_irq_enabled())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        input: Option<&Receiver<GuestEvent>>,
        io_pending: Option<&AtomicBool>,
        vsock_active: bool,
        warm_setup_active: bool,
        worker_vtimers: Option<&[u64]>,
        deadline: Option<Instant>,
        canceled: Option<&AtomicBool>,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<RunExit> {
        let t_run = trace.as_ref().map(|_| Instant::now());
        let mut vtimer_pending_eoi = false;
        let mut consecutive_wfi = 0u32;
        let is_smp = !self.workers.is_empty();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let shared_outcome = Arc::new(SharedRunOutcome::new());
        let all_handles = Arc::new(self.vcpu_handles.clone());

        if let Some(offsets) = worker_vtimers {
            let Some(&boot_off) = offsets.first() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "worker vtimer offset list is empty",
                ));
            };
            if offsets.len() != self.vcpu_count() as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "worker vtimer offset count {} does not match vCPU count {}",
                        offsets.len(),
                        self.vcpu_count()
                    ),
                ));
            }
            self.vcpu
                .set_vtimer_offset(boot_off)
                .map_err(io::Error::other)?;
        }

        let worker_count = self.workers.len();
        let mut stop_guard = RunStopGuard {
            workers: &self.workers,
            stop_flag: &stop_flag,
            psci: &self.psci,
            wfi_wake: &self.wfi_wake,
            handles: &self.vcpu_handles,
            started: vec![false; worker_count],
            acked: vec![false; worker_count],
            active: worker_count > 0,
        };

        for (slot, w) in self.workers.iter().enumerate() {
            let offset_override = worker_vtimers.and_then(|v| v.get(slot + 1).copied());
            w.cmd_tx
                .send(WorkerCmd::StartRun {
                    mailbox_ipa: self.mailbox_ipa,
                    warm_setup_active,
                    vtimer_offset_override: offset_override,
                    stop_flag: Arc::clone(&stop_flag),
                    outcome: Arc::clone(&shared_outcome),
                    all_handles: Arc::clone(&all_handles),
                    wfi_wake: Arc::clone(&self.wfi_wake),
                })
                .map_err(|_| io::Error::other("secondary vCPU channel closed"))?;
            stop_guard.started[slot] = true;
        }

        let mut local_result: Option<io::Result<RunExit>> = None;
        let mut need_io_drain = true;
        loop {
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                local_result = Some(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "guest execution exceeded configured timeout",
                )));
                break;
            }
            if canceled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                local_result = Some(Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "guest execution canceled after its client or coordinator disconnected",
                )));
                break;
            }
            if need_io_drain || io_pending.is_some_and(|p| p.swap(false, Ordering::AcqRel)) {
                let mut dev = self.devices.lock().unwrap();
                let backpressured = Self::drain_guest_events_locked(&mut dev, input, vsock_active);
                dev.process_virtio(&self.memory)?;
                dev.sync_irqs(&self.gic).map_err(io::Error::other)?;
                need_io_drain = backpressured;
            }
            let exit = match self.vcpu.run() {
                Ok(e) => e,
                Err(err) => {
                    local_result = Some(Err(io::Error::other(err)));
                    break;
                }
            };
            if let Some(ref mut tr) = trace {
                tr.exits_total += 1;
                match exit {
                    VcpuExit::Exception { syndrome, .. } => match ((syndrome >> 26) & 0x3f) as u8 {
                        0x24 | 0x25 => tr.exits_mmio += 1,
                        0x16 => tr.exits_hvc += 1,
                        0x18 => tr.exits_msr += 1,
                        0x01 => tr.exits_wfx += 1,
                        _ => {}
                    },
                    VcpuExit::VtimerActivated => tr.exits_vtimer += 1,
                    VcpuExit::Canceled => tr.exits_canceled += 1,
                    VcpuExit::Unknown(_) => {}
                }
            }
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            match handle_exit(
                exit,
                0,
                is_smp,
                &self.vcpu,
                &self.gic,
                &self.devices,
                &self.memory,
                self.mailbox_ipa,
                &mut vtimer_pending_eoi,
                &mut consecutive_wfi,
                warm_setup_active,
                &*self.psci,
                &self.wfi_wake,
            ) {
                Ok(None) => {}
                Ok(Some(outcome)) => {
                    shared_outcome.record_stop(
                        Ok(outcome),
                        &stop_flag,
                        &self.psci,
                        &self.wfi_wake,
                        &all_handles,
                    );
                    local_result = Some(Ok(outcome));
                    break;
                }
                Err(err) => {
                    let msg = err.to_string();
                    shared_outcome.record_stop(
                        Err(err),
                        &stop_flag,
                        &self.psci,
                        &self.wfi_wake,
                        &all_handles,
                    );
                    local_result = Some(Err(io::Error::other(msg)));
                    break;
                }
            }
            if let Some(ref mut tr) = trace
                && tr.time_to_exit_pkt_ms.is_none()
            {
                let dev = self.devices.lock().unwrap();
                if (dev.uart1.exit_signaled() || dev.vsock.exit_code().is_some())
                    && let Some(t) = t_run
                {
                    tr.time_to_exit_pkt_ms = Some(elapsed_ms(t));
                }
            }
            if exit == VcpuExit::Canceled {
                need_io_drain = true;
            }
        }

        let stop_res = stop_guard.stop_and_wait();
        drop(stop_guard);
        stop_res?;

        {
            let mut dev = self.devices.lock().unwrap();
            dev.uart0.flush_tx();
            dev.vsock.flush_outputs();
        }
        if let Some(ref mut tr) = trace
            && let Some(t) = t_run
        {
            tr.vcpu_run_ms = elapsed_ms(t);
        }

        if let Some(res) = shared_outcome.take() {
            res
        } else if let Some(res) = local_result {
            res
        } else {
            Err(io::Error::other(
                "vCPU execution ended without an exit reason",
            ))
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum FreezeDisk {
    #[default]
    None,
    File(PathBuf),
    CreateMb(u64),
}

pub struct WarmFreezeSetup {
    pub wake: WakePacket,
    pub io: RunIo,
    pub publish: Vec<(u16, u16)>,
    pub net_policy: NetPolicy,
}

pub struct FreezeOptions {
    pub stdout: Box<dyn Write + Send>,
    pub kernel_file: Option<PathBuf>,
    pub initrd_file: Option<PathBuf>,
    pub disk: FreezeDisk,
    pub vcpu_count: u32,
    pub if_exists: IfExists,
    pub warm_setup: Option<WarmFreezeSetup>,
}

impl Default for FreezeOptions {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            kernel_file: None,
            initrd_file: None,
            disk: FreezeDisk::None,
            vcpu_count: 1,
            if_exists: IfExists::Error,
            warm_setup: None,
        }
    }
}

/// Boots an ARM64 Linux kernel until `/init` emits the freeze marker, then writes a
/// complete RAM and machine-state snapshot to `snapshot_dir`.
pub fn boot_and_freeze(
    snapshot_dir: &Path,
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
) -> io::Result<()> {
    boot_and_freeze_with_options(
        snapshot_dir,
        kernel_image,
        initrd,
        ram_size,
        FreezeOptions::default(),
    )?;
    Ok(())
}

pub fn boot_and_freeze_with_io(
    snapshot_dir: &Path,
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    stdout: Box<dyn Write + Send>,
) -> io::Result<()> {
    boot_and_freeze_with_options(
        snapshot_dir,
        kernel_image,
        initrd,
        ram_size,
        FreezeOptions {
            stdout,
            ..Default::default()
        },
    )?;
    Ok(())
}

pub fn boot_and_freeze_with_options(
    snapshot_dir: &Path,
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    options: FreezeOptions,
) -> io::Result<SnapshotManifest> {
    let params = Gic::parameters().map_err(io::Error::other)?;
    let vcpu_count = validate_vcpu_count(options.vcpu_count, &params)?;
    let gic_compat = SnapshotGicCompat::from(&params);
    let staging = match SnapshotStaging::begin(snapshot_dir, &gic_compat, options.if_exists)? {
        StagedFreeze::KeptExisting(manifest) => return Ok(*manifest),
        StagedFreeze::Active(staging) => staging,
    };

    let staged_disk_path = staging.staging_dir().join("base.ext4");
    let staged_disk = match &options.disk {
        FreezeDisk::None => None,
        FreezeDisk::File(src) => {
            let len = clone_or_copy_to_staging(src, &staged_disk_path)?;
            Some((staged_disk_path.clone(), len))
        }
        FreezeDisk::CreateMb(mb) => {
            let len = mb.checked_mul(1024 * 1024).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--disk-size overflow")
            })?;
            create_ext4_image(&staged_disk_path, len)?;
            Some((staged_disk_path.clone(), len))
        }
    };

    let kernel_sha256 = Some(sha256_hex(kernel_image));
    let initramfs_sha256 = initrd.map(sha256_hex);

    let (mut machine, loaded) = boot_machine_with_params(
        kernel_image,
        initrd,
        ram_size,
        vcpu_count,
        params,
        staged_disk.is_some(),
        true,
        true,
        options.stdout,
        Box::new(io::sink()),
        Box::new(io::sink()),
    )?;
    {
        let mut dev = machine.devices.lock().unwrap();
        dev.fs.advertise_idle();
        dev.snd.advertise_idle();
    }
    if let Some((ref disk_path, disk_len)) = staged_disk {
        let disk_file = OpenOptions::new().read(true).write(true).open(disk_path)?;
        machine
            .devices
            .lock()
            .unwrap()
            .blk
            .attach_disk(disk_file, disk_len, false);
    }
    let debug_boot = std::env::var_os("COWSH_DEBUG").is_some();
    if !debug_boot {
        machine.devices.lock().unwrap().uart0.set_muted(true);
    }
    machine.boot_linux(loaded.entry_pc, loaded.fdt_ipa)?;
    machine
        .devices
        .lock()
        .unwrap()
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;
    match machine.run(None, None, false, false, None, None, None, None)? {
        RunExit::Freeze => {
            if let Some(warm_setup) = options.warm_setup {
                run_warm_setup_until_freeze(&mut machine, warm_setup, None)?;
            }
            capture_and_commit_snapshot(
                &mut machine,
                staged_disk.as_ref().map(|(p, len)| (p.as_path(), *len)),
                staging,
                gic_compat,
                kernel_sha256,
                initramfs_sha256,
                options.kernel_file.as_deref(),
                options.initrd_file.as_deref(),
                options.if_exists,
            )
        }
        RunExit::Shutdown(code) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("guest powered off before freeze (exit code {code})"),
        )),
        RunExit::Reset | RunExit::CpuOff => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "guest requested reset before freeze",
        )),
    }
}

struct SnapshotDiskCleanup(Option<PathBuf>);

impl Drop for SnapshotDiskCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Thaws `base_snapshot_dir`, executes `warm_setup` inside the live guest until the command or
/// interactive session exits cleanly, and atomically freezes the resulting RAM and disk state to
/// `target_snapshot_dir` (leaving background processes alive in `base.mem`).
pub fn freeze_from_snapshot(
    base_snapshot_dir: &Path,
    target_snapshot_dir: &Path,
    warm_setup: WarmFreezeSetup,
    if_exists: IfExists,
) -> io::Result<SnapshotManifest> {
    if if_exists == IfExists::Error && fs::symlink_metadata(target_snapshot_dir).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "snapshot {} already exists; remove it or pass `--force`",
                target_snapshot_dir.display()
            ),
        ));
    }
    let params = Gic::parameters().map_err(io::Error::other)?;
    let gic_compat = SnapshotGicCompat::from(&params);
    if if_exists == IfExists::KeepExisting
        && fs::symlink_metadata(target_snapshot_dir).is_ok()
        && let StagedFreeze::KeptExisting(manifest) =
            SnapshotStaging::begin(target_snapshot_dir, &gic_compat, if_exists)?
    {
        return Ok(*manifest);
    }

    let tmp_dir = default_disk_tmp_dir(target_snapshot_dir);
    let mut opened = open_snapshot_for_thaw_opts(base_snapshot_dir, Some(&gic_compat), true)?;
    verify_snapshot_digests(&mut opened)?;
    let mut vm = PrewarmedVm::prepare_from_opened(
        opened,
        base_snapshot_dir,
        params,
        Some(&tmp_dir),
        true,
        None,
    )?;
    let mut disk_cleanup = SnapshotDiskCleanup(vm.preserved_disk_path.clone());
    let disk_len = vm.manifest.disk_size;

    let delta = host_ticks().wrapping_sub(vm.host_freeze_tick);
    let rebased_vtimers: Vec<u64> = vm
        .saved_vtimer_offsets
        .iter()
        .map(|off| off.wrapping_add(delta))
        .collect();

    if let Err(err) =
        run_warm_setup_until_freeze(&mut vm.machine, warm_setup, Some(&rebased_vtimers))
    {
        if disk_cleanup.0.is_some()
            && let Err(flush_err) = vm.machine.devices.lock().unwrap().blk.detach_and_flush()
        {
            eprintln!("cowsh: failed to flush temporary disk on warm setup error: {flush_err}");
        }
        return Err(err);
    }

    let staging = match SnapshotStaging::begin(target_snapshot_dir, &gic_compat, if_exists)? {
        StagedFreeze::KeptExisting(manifest) => return Ok(*manifest),
        StagedFreeze::Active(staging) => staging,
    };

    vm.machine.devices.lock().unwrap().blk.flush_backing()?;
    let staged_disk = if let Some(tmp_disk_path) = disk_cleanup.0.as_deref() {
        let dest = staging.staging_dir().join("base.ext4");
        if fs::rename(tmp_disk_path, &dest).is_ok() {
            // Now owned by staging_dir's StagingDirGuard.
            let _ = disk_cleanup.0.take();
        } else {
            let _ = clone_or_copy_to_staging(tmp_disk_path, &dest)?;
            if let Some(old_path) = disk_cleanup.0.take() {
                let _ = fs::remove_file(old_path);
            }
        }
        let len = match disk_len {
            Some(l) => l,
            None => fs::metadata(&dest)?.len(),
        };
        Some((dest, len))
    } else {
        None
    };

    capture_and_commit_snapshot(
        &mut vm.machine,
        staged_disk.as_ref().map(|(p, len)| (p.as_path(), *len)),
        staging,
        gic_compat,
        vm.manifest.kernel_sha256.clone(),
        vm.manifest.initramfs_sha256.clone(),
        vm.manifest.kernel_file.as_deref().map(Path::new),
        vm.manifest.initrd_file.as_deref().map(Path::new),
        if_exists,
    )
}

#[allow(clippy::too_many_arguments)]
fn capture_and_commit_snapshot(
    machine: &mut Machine,
    staged_disk: Option<(&Path, u64)>,
    staging: SnapshotStaging<'_>,
    gic_compat: SnapshotGicCompat,
    kernel_sha256: Option<String>,
    initramfs_sha256: Option<String>,
    kernel_file: Option<&Path>,
    initrd_file: Option<&Path>,
    if_exists: IfExists,
) -> io::Result<SnapshotManifest> {
    let vcpus = machine.capture_vcpu_snapshots()?;
    let gic_state = machine.gic.save_state().map_err(io::Error::other)?;
    let (mailbox_ipa, uart0, uart1, vsock, blk, net, fs, snd) = {
        let mut dev = machine.devices.lock().unwrap();
        dev.uart0.set_muted(false);
        dev.blk.flush_backing()?;
        dev.net.set_notify_fd(None);
        dev.net.disable_nat();
        dev.snd.set_notify_fd(None);
        let mailbox_ipa =
            validated_mailbox_ipa(&machine.memory, dev.uart1.mailbox_ipa()).or(machine.mailbox_ipa);
        let vsock = (dev.uart1.vsock_ready() || dev.vsock.is_ready()).then(|| dev.vsock.snapshot());
        let blk = dev.blk.is_attached().then(|| dev.blk.snapshot());
        let net = dev.net.is_ready().then(|| dev.net.snapshot());
        let fs = dev.fs.is_ready().then(|| dev.fs.snapshot());
        let snd = dev.snd.is_ready().then(|| dev.snd.snapshot());
        dev.blk.detach_and_flush()?;
        dev.fs.detach();
        dev.snd.detach();
        (
            mailbox_ipa,
            dev.uart0.snapshot(),
            dev.uart1.uart.snapshot(),
            vsock,
            blk,
            net,
            fs,
            snd,
        )
    };
    let state = SnapshotState::capture(
        machine.memory.size(),
        host_ticks(),
        mailbox_ipa,
        vcpus,
        gic_state,
        uart0,
        uart1,
        vsock,
        blk,
        net,
        fs,
        snd,
    );
    let (disk_file, disk_sha256, disk_size) = if let Some((disk_path, disk_len)) = staged_disk {
        (
            Some("base.ext4"),
            Some(sha256_file_hex(disk_path)?),
            Some(disk_len),
        )
    } else {
        (None, None, None)
    };
    let meta = FreezeMetadata {
        gic: gic_compat,
        kernel_sha256,
        initramfs_sha256,
        kernel_file,
        initrd_file,
        disk_file,
        disk_sha256,
        disk_size,
        if_exists,
    };
    staging.commit(&machine.memory, &state, &meta)
}

fn run_warm_setup_until_freeze(
    machine: &mut Machine,
    setup: WarmFreezeSetup,
    worker_vtimers: Option<&[u64]>,
) -> io::Result<()> {
    {
        let dev = machine.devices.lock().unwrap();
        if !dev.uart1.vsock_ready() && !dev.vsock.is_ready() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "warm snapshot setup requires virtio-vsock guest support",
            ));
        }
    }
    if !setup.wake.mode.is_warm_setup() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "warm snapshot setup requires a WarmSetup WakeMode",
        ));
    }
    let WarmFreezeSetup {
        wake,
        io: io_cfg,
        publish,
        net_policy,
    } = setup;
    let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
    let net_active = wake.net || !publish.is_empty() || net_policy.is_restricted();
    {
        let mut dev = machine.devices.lock().unwrap();
        dev.vsock.set_sinks(io_cfg.stdout, io_cfg.stderr);
        if net_active {
            dev.net.enable_nat_with_policy(&publish, net_policy)?;
        }
    }
    inject_wake_packet_with_port(machine, &wake, true, 50_001)?;
    {
        let mut dev = machine.devices.lock().unwrap();
        dev.process_virtio(&machine.memory)?;
        dev.force_sync_irqs(&machine.gic)
            .map_err(io::Error::other)?;
    }

    let outcome = run_machine_session_internal(
        machine,
        true,
        true,
        net_active,
        worker_vtimers,
        io_cfg.enable_stdin,
        io_cfg.stdin_fd,
        io_cfg.cancel_fds,
        io_cfg.signal_fd,
        io_cfg.resize_fd,
        None,
        deadline,
        None,
    );
    {
        let mut dev = machine.devices.lock().unwrap();
        dev.net.set_notify_fd(None);
        dev.net.disable_nat();
        dev.vsock
            .set_sinks(Box::new(io::sink()), Box::new(io::sink()));
    }
    match outcome? {
        RunExit::Freeze => Ok(()),
        RunExit::Shutdown(code) => Err(io::Error::other(format!(
            "warm setup exited with status {code}"
        ))),
        RunExit::Reset | RunExit::CpuOff => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "guest requested reset during warm setup",
        )),
    }
}

/// Cold boots Linux, waits for the guest-ready marker, then runs a command in that live VM.
pub fn cold_boot_and_run(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    wake: WakePacket,
) -> io::Result<i32> {
    cold_boot_and_run_with_io(kernel_image, initrd, ram_size, wake, RunIo::default())
}

pub fn cold_boot_and_run_with_io(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    wake: WakePacket,
    io_cfg: RunIo,
) -> io::Result<i32> {
    cold_boot_and_run_with_cpus(kernel_image, initrd, ram_size, 1, wake, io_cfg)
}

pub fn cold_boot_and_run_with_cpus(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    vcpu_count: u32,
    wake: WakePacket,
    io_cfg: RunIo,
) -> io::Result<i32> {
    cold_boot_and_run_with_options(
        kernel_image,
        initrd,
        ram_size,
        vcpu_count,
        wake,
        io_cfg,
        &[],
    )
}

pub fn cold_boot_and_run_with_options(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    vcpu_count: u32,
    wake: WakePacket,
    io_cfg: RunIo,
    publish: &[(u16, u16)],
) -> io::Result<i32> {
    cold_boot_and_run_with_net_policy(
        kernel_image,
        initrd,
        ram_size,
        vcpu_count,
        wake,
        io_cfg,
        publish,
        NetPolicy::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn cold_boot_and_run_with_net_policy(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    vcpu_count: u32,
    wake: WakePacket,
    io_cfg: RunIo,
    publish: &[(u16, u16)],
    net_policy: NetPolicy,
) -> io::Result<i32> {
    let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
    let cold_disk = if let Some(ref disk_path) = io_cfg.cold_disk {
        let c_path = std::ffi::CString::new(disk_path.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let raw_fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(raw_fd) };
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cold disk {} is not a regular file", disk_path.display()),
            ));
        }
        let len = meta.len();
        validate_disk_size(len)?;
        Some((file, len))
    } else {
        None
    };
    let attach_snd = wake.gui || io_cfg.gui_bridge.is_some();
    let (mut machine, loaded) = boot_machine(
        kernel_image,
        initrd,
        ram_size,
        vcpu_count,
        cold_disk.is_some(),
        io_cfg.shared_dir.is_some(),
        attach_snd,
        io_cfg.stdout,
        Box::new(io::sink()),
        io_cfg.stderr,
    )?;
    if attach_snd {
        machine.devices.lock().unwrap().snd.advertise_idle();
    }
    if let Some((disk_file, disk_len)) = cold_disk {
        machine
            .devices
            .lock()
            .unwrap()
            .blk
            .attach_disk(disk_file, disk_len, false);
    }
    if let Some(ref shared) = io_cfg.shared_dir {
        machine.devices.lock().unwrap().fs.attach_dir(shared)?;
    }
    let debug_boot = std::env::var_os("COWSH_DEBUG").is_some();
    if !debug_boot {
        machine.devices.lock().unwrap().uart0.set_muted(true);
    }
    machine.boot_linux(loaded.entry_pc, loaded.fdt_ipa)?;
    machine
        .devices
        .lock()
        .unwrap()
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;
    {
        let _watchdog = RunWatchdog::start(&machine.vcpu_handles, &machine.wfi_wake, deadline)?;
        match machine.run(None, None, false, false, None, deadline, None, None)? {
            RunExit::Freeze => {
                let mut dev = machine.devices.lock().unwrap();
                dev.uart0.set_muted(false);
                machine.mailbox_ipa =
                    validated_mailbox_ipa(&machine.memory, dev.uart1.mailbox_ipa());
                if dev.uart1.vsock_ready() {
                    let stdout_sink = dev.uart0.replace_sink(Box::new(io::sink()));
                    dev.vsock.set_stdout(stdout_sink);
                }
            }
            RunExit::Shutdown(code) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("guest powered off before ready (exit code {code})"),
                ));
            }
            RunExit::Reset | RunExit::CpuOff => {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "guest requested reset before ready",
                ));
            }
        }
    }
    let vsock_active = machine.devices.lock().unwrap().uart1.vsock_ready();
    let net_active = wake.net || !publish.is_empty() || net_policy.is_restricted();
    if net_active {
        machine
            .devices
            .lock()
            .unwrap()
            .net
            .enable_nat_with_policy(publish, net_policy)?;
    }
    let gui_h2c = if let Some(bridge) = io_cfg.gui_bridge {
        if !vsock_active {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "--gui requires virtio-vsock guest support",
            ));
        }
        let mut dev = machine.devices.lock().unwrap();
        dev.vsock.set_gui_sink(Some(bridge.c2h_tx));
        dev.snd.enable_audio();
        Some((bridge.h2c_rx, bridge.h2c_notify_fd))
    } else {
        None
    };
    inject_wake_packet(&mut machine, &wake, vsock_active)?;
    {
        let mut dev = machine.devices.lock().unwrap();
        if vsock_active {
            dev.process_virtio(&machine.memory)?;
        }
        dev.force_sync_irqs(&machine.gic)
            .map_err(io::Error::other)?;
    }

    let run_res = run_machine_session(
        &mut machine,
        vsock_active,
        net_active,
        None,
        io_cfg.enable_stdin,
        io_cfg.stdin_fd,
        io_cfg.cancel_fds,
        io_cfg.signal_fd,
        io_cfg.resize_fd,
        gui_h2c,
        deadline,
        None,
    );
    let flush_res = {
        let mut dev = machine.devices.lock().unwrap();
        dev.vsock.set_gui_sink(None);
        dev.snd.set_notify_fd(None);
        dev.snd.detach();
        let res = dev.blk.detach_and_flush();
        dev.fs.detach();
        res
    };
    let code = match run_res {
        Ok(c) => {
            flush_res?;
            c
        }
        Err(err) => {
            if let Err(flush_err) = flush_res {
                eprintln!("cowsh: failed to flush cold disk on error path: {flush_err}");
            }
            return Err(err);
        }
    };
    Ok(code)
}

#[allow(clippy::too_many_arguments)]
fn boot_machine(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    vcpu_count: u32,
    attach_blk: bool,
    attach_fs: bool,
    attach_snd: bool,
    uart_stdout: Box<dyn Write + Send>,
    vsock_stdout: Box<dyn Write + Send>,
    vsock_stderr: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let params = Gic::parameters().map_err(io::Error::other)?;
    boot_machine_with_params(
        kernel_image,
        initrd,
        ram_size,
        vcpu_count,
        params,
        attach_blk,
        attach_fs,
        attach_snd,
        uart_stdout,
        vsock_stdout,
        vsock_stderr,
    )
}

#[allow(clippy::too_many_arguments)]
fn boot_machine_with_params(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    vcpu_count: u32,
    params: cowsh_hv::GicParams,
    attach_blk: bool,
    attach_fs: bool,
    attach_snd: bool,
    uart_stdout: Box<dyn Write + Send>,
    vsock_stdout: Box<dyn Write + Send>,
    vsock_stderr: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let vcpu_count = validate_vcpu_count(vcpu_count, &params)?;
    let mut memory = GuestMemory::allocate_anonymous(RAM_BASE, ram_size)?;
    let bootargs = std::env::var("COWSH_BOOTARGS").unwrap_or_else(|_| DEFAULT_BOOTARGS.to_owned());
    let mut active_slots = vec![
        VirtioMmioSlot {
            base: VIRTIO_VSOCK_BASE,
            size: VIRTIO_VSOCK_SIZE,
            spi: VIRTIO_VSOCK_SPI,
        },
        VirtioMmioSlot {
            base: VIRTIO_NET_BASE,
            size: VIRTIO_NET_SIZE,
            spi: VIRTIO_NET_SPI,
        },
    ];
    if attach_blk {
        active_slots.push(VirtioMmioSlot {
            base: VIRTIO_BLK_BASE,
            size: VIRTIO_BLK_SIZE,
            spi: VIRTIO_BLK_SPI,
        });
    }
    if attach_fs {
        active_slots.push(VirtioMmioSlot {
            base: VIRTIO_FS_BASE,
            size: VIRTIO_FS_SIZE,
            spi: VIRTIO_FS_SPI,
        });
    }
    if attach_snd {
        active_slots.push(VirtioMmioSlot {
            base: VIRTIO_SND_BASE,
            size: VIRTIO_SND_SIZE,
            spi: VIRTIO_SND_SPI,
        });
    }
    let loaded = load_linux_and_fdt(
        &mut memory,
        kernel_image,
        initrd,
        |initrd_range, _fdt_ipa| {
            let (initrd_start, initrd_end) =
                initrd_range.map_or((None, None), |(s, e)| (Some(s), Some(e)));
            build_machine_fdt(&MachineFdtConfig {
                ram_base: RAM_BASE,
                ram_size: ram_size as u64,
                vcpu_count,
                gicd_base: GICD_BASE,
                gicd_size: params.distributor_size as u64,
                gicr_base: GICR_BASE,
                gicr_size: (params.redistributor_size as u64) * u64::from(vcpu_count),
                uart0_base: crate::layout::UART0_BASE,
                uart0_spi: crate::layout::UART0_SPI,
                uart1_base: crate::layout::UART1_BASE,
                uart1_spi: crate::layout::UART1_SPI,
                virtio_mmio: &active_slots,
                initrd_start,
                initrd_end,
                bootargs: &bootargs,
            })
        },
    )?;
    let machine = Machine::new(
        memory,
        params,
        vcpu_count,
        uart_stdout,
        vsock_stdout,
        vsock_stderr,
    )?;
    Ok((machine, loaded))
}

fn default_disk_tmp_dir(snapshot_dir: &Path) -> PathBuf {
    if snapshot_dir
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|name| name == std::ffi::OsStr::new("snapshots"))
        && let Some(home) = snapshot_dir.parent().and_then(Path::parent)
    {
        return home.join("tmp");
    }
    std::env::temp_dir()
}

/// A restored Hypervisor.framework VM parked cleanly at the snapshot point, waiting for
/// dispatch-time vtimer synchronization, wake injection, and execution.
///
/// Because `Hypervisor.framework` scopes `hv_vm_create` to a host process, only one
/// `PrewarmedVm` (or active VM) may exist in a given process at any time.
/// Holds the Hypervisor `Machine` after guest execution finishes so callers (such as
/// pool workers) can deliver the exit status to the client before paying `hv_vm_destroy`
/// and `munmap` teardown latency.
pub struct FinishedVm {
    _machine: Machine,
}

pub struct PrewarmedVm {
    machine: Machine,
    manifest: SnapshotManifest,
    saved_vtimer_offsets: Vec<u64>,
    host_freeze_tick: u64,
    vsock_active: bool,
    preserved_disk_path: Option<PathBuf>,
    trace: Option<StartupTrace>,
}

impl PrewarmedVm {
    /// Opens `snapshot_dir`, creates the CoW memory mapping and Hypervisor VM/GIC/vCPU,
    /// and restores architectural state without entering `hv_vcpu_run`.
    pub fn prepare(snapshot_dir: &Path, trace_startup: Option<Instant>) -> io::Result<Self> {
        Self::prepare_with_disk(snapshot_dir, trace_startup, None, false)
    }

    /// Opens `snapshot_dir`, creates private CoW memory and optional APFS `clonefile(2)` disk
    /// mappings, creates the Hypervisor VM/GIC/vCPU, and restores architectural state.
    pub fn prepare_with_disk(
        snapshot_dir: &Path,
        trace_startup: Option<Instant>,
        disk_tmp_dir: Option<&Path>,
        keep_disk: bool,
    ) -> io::Result<Self> {
        Self::prepare_with_options(snapshot_dir, trace_startup, disk_tmp_dir, keep_disk, true)
    }

    /// Opens `snapshot_dir` with explicit control over whether `base.state` SHA-256 is re-hashed.
    /// Pool workers pass `verify_state_sha256 = false` because the coordinator already validated
    /// the snapshot and `SnapshotState::decode` always verifies the trailing CRC-32.
    pub fn prepare_with_options(
        snapshot_dir: &Path,
        trace_startup: Option<Instant>,
        disk_tmp_dir: Option<&Path>,
        keep_disk: bool,
        verify_state_sha256: bool,
    ) -> io::Result<Self> {
        let mut trace = trace_startup.map(|t0| StartupTrace {
            cli_ms: elapsed_ms(t0),
            ..StartupTrace::default()
        });

        let t_gic = trace.as_ref().map(|_| Instant::now());
        let params = Gic::parameters().map_err(io::Error::other)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_gic
        {
            tr.gic_params_ms = elapsed_ms(t);
        }

        let gic_compat = SnapshotGicCompat::from(&params);
        let t_open = trace.as_ref().map(|_| Instant::now());
        let opened =
            open_snapshot_for_thaw_opts(snapshot_dir, Some(&gic_compat), verify_state_sha256)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_open
        {
            tr.snapshot_open_ms = elapsed_ms(t);
            tr.snapshot_manifest_ms = opened.timings.manifest_ms;
            tr.snapshot_state_ms = opened.timings.state_ms;
        }
        Self::prepare_from_opened(opened, snapshot_dir, params, disk_tmp_dir, keep_disk, trace)
    }

    fn prepare_from_opened(
        opened: OpenedSnapshot,
        snapshot_dir: &Path,
        params: cowsh_hv::GicParams,
        disk_tmp_dir: Option<&Path>,
        keep_disk: bool,
        mut trace: Option<StartupTrace>,
    ) -> io::Result<Self> {
        let (manifest, state, memory, cloned_disk) = {
            let t_mmap = trace.as_ref().map(|_| Instant::now());
            let memory = GuestMemory::map_cow_fd(
                RAM_BASE,
                &opened.memory_file,
                opened.manifest.ram_size as usize,
            )?;
            let cloned_disk = if let Some(ref src_disk) = opened.disk_file {
                let tmp_dir = disk_tmp_dir
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| default_disk_tmp_dir(snapshot_dir));
                Some(clone_disk_for_run(src_disk, &tmp_dir, keep_disk)?)
            } else {
                None
            };
            if let Some(ref mut tr) = trace
                && let Some(t) = t_mmap
            {
                tr.mmap_cow_ms = elapsed_ms(t);
            }
            // Release LOCK_SH once base.mem is mmap'd and base.ext4 is cloned via fclonefileat.
            (opened.manifest, opened.state, memory, cloned_disk)
        };

        let mut disk_cleanup =
            SnapshotDiskCleanup(cloned_disk.as_ref().and_then(|d| d.preserved_path.clone()));
        let mut machine = Machine::new_traced(
            memory,
            params,
            manifest.vcpu_count,
            Box::new(io::sink()),
            Box::new(io::sink()),
            Box::new(io::sink()),
            trace.as_mut(),
        )?;
        if let Some(disk) = cloned_disk {
            let mut dev = machine.devices.lock().unwrap();
            dev.blk.attach_disk(disk.file, disk.len, false);
            dev.blk.set_ephemeral(!keep_disk);
        }
        machine.restore_state(&state, trace.as_mut())?;
        let saved_vtimer_offsets = state.vcpus.iter().map(|v| v.vtimer_offset).collect();

        Ok(Self {
            machine,
            manifest,
            saved_vtimer_offsets,
            host_freeze_tick: state.host_freeze_tick,
            vsock_active: state.vsock.is_some(),
            preserved_disk_path: disk_cleanup.0.take(),
            trace,
        })
    }

    pub fn manifest(&self) -> &SnapshotManifest {
        &self.manifest
    }

    pub fn vsock_active(&self) -> bool {
        self.vsock_active
    }

    pub fn preserved_disk_path(&self) -> Option<&Path> {
        self.preserved_disk_path.as_deref()
    }

    /// Re-synchronizes virtual timer drift relative to dispatch time, injects `wake`,
    /// binds I/O, runs the guest to shutdown/timeout, and optionally formats a startup trace.
    pub fn run_traced(
        self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
    ) -> io::Result<(i32, Option<String>)> {
        self.run_traced_with_net(wake, io_cfg, trace_kind, &[])
    }

    /// Like `run_traced`, but returns a `FinishedVm` handle instead of dropping the
    /// Hypervisor VM before returning, allowing pool workers to flush `RESP_EXIT` first.
    pub fn run_traced_deferred_drop(
        self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
    ) -> io::Result<(i32, Option<String>, FinishedVm)> {
        self.run_traced_inner(wake, io_cfg, trace_kind, &[], NetPolicy::default(), true)
            .map(|(code, report, finished)| {
                (
                    code,
                    report,
                    finished.expect("deferred drop returns FinishedVm"),
                )
            })
    }

    pub fn run_traced_with_net(
        self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
        publish: &[(u16, u16)],
    ) -> io::Result<(i32, Option<String>)> {
        self.run_traced_with_net_policy(wake, io_cfg, trace_kind, publish, NetPolicy::default())
    }

    pub fn run_traced_with_net_policy(
        self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
        publish: &[(u16, u16)],
        net_policy: NetPolicy,
    ) -> io::Result<(i32, Option<String>)> {
        self.run_traced_inner(wake, io_cfg, trace_kind, publish, net_policy, false)
            .map(|(code, report, _)| (code, report))
    }

    fn run_traced_inner(
        mut self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
        publish: &[(u16, u16)],
        net_policy: NetPolicy,
        defer_drop: bool,
    ) -> io::Result<(i32, Option<String>, Option<FinishedVm>)> {
        let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
        let net_active = wake.net || !publish.is_empty() || net_policy.is_restricted();
        if self.trace.is_none()
            && let Some(t0) = io_cfg.trace_startup
        {
            self.trace = Some(StartupTrace {
                cli_ms: elapsed_ms(t0),
                ..StartupTrace::default()
            });
        }
        let gui_h2c = if let Some(bridge) = io_cfg.gui_bridge {
            if !self.vsock_active {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "snapshot does not have virtio-vsock enabled; re-freeze it with `cowsh freeze --force` or pass `--cold`",
                ));
            }
            let mut dev = self.machine.devices.lock().unwrap();
            dev.vsock.set_gui_sink(Some(bridge.c2h_tx));
            dev.snd.enable_audio();
            Some((bridge.h2c_rx, bridge.h2c_notify_fd))
        } else {
            None
        };
        {
            let mut dev = self.machine.devices.lock().unwrap();
            if self.vsock_active {
                dev.vsock.set_sinks(io_cfg.stdout, io_cfg.stderr);
            } else {
                dev.uart0.set_sink(io_cfg.stdout);
            }
            if net_active {
                dev.net.enable_nat_with_policy(publish, net_policy)?;
            } else {
                dev.net.disable_nat();
            }
            if let Some(ref shared) = io_cfg.shared_dir {
                if !dev.fs.is_ready() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "snapshot does not have virtio-fs enabled; re-freeze it with `cowsh freeze --force` or pass `--cold`",
                    ));
                }
                dev.fs.attach_dir(shared)?;
            }
        }

        let t_wake = self.trace.as_ref().map(|_| Instant::now());
        // Always recompute vtimer offset at dispatch time rather than prepare time so an idle
        // dwell in a warm pool does not advance guest virtual time or trigger watchdog stalls.
        let delta = host_ticks().wrapping_sub(self.host_freeze_tick);
        let worker_vtimers: Vec<u64> = self
            .saved_vtimer_offsets
            .iter()
            .map(|off| off.wrapping_add(delta))
            .collect();
        inject_wake_packet(&mut self.machine, &wake, self.vsock_active)?;
        {
            let mut dev = self.machine.devices.lock().unwrap();
            if self.vsock_active {
                dev.process_virtio(&self.machine.memory)?;
            }
            dev.force_sync_irqs(&self.machine.gic)
                .map_err(io::Error::other)?;
        }
        if let Some(ref mut tr) = self.trace
            && let Some(t) = t_wake
        {
            tr.restore_vtimer_uart_ms = elapsed_ms(t);
        }

        let run_res = run_machine_session(
            &mut self.machine,
            self.vsock_active,
            net_active,
            Some(&worker_vtimers),
            io_cfg.enable_stdin,
            io_cfg.stdin_fd,
            io_cfg.cancel_fds,
            io_cfg.signal_fd,
            io_cfg.resize_fd,
            gui_h2c,
            deadline,
            self.trace.as_mut(),
        );
        let t_drop = self.trace.as_ref().map(|_| Instant::now());
        let flush_res = {
            let mut dev = self.machine.devices.lock().unwrap();
            // Detach stdout/stderr sinks so client FDs are flushed and closed before
            // any deferred VM teardown.
            if self.vsock_active {
                dev.vsock
                    .set_sinks(Box::new(io::sink()), Box::new(io::sink()));
            } else {
                dev.uart0.set_sink(Box::new(io::sink()));
            }
            dev.vsock.set_gui_sink(None);
            dev.snd.set_notify_fd(None);
            dev.snd.detach();
            let res = if self.preserved_disk_path.is_some() {
                dev.blk.detach_and_flush()
            } else {
                Ok(())
            };
            dev.fs.detach();
            res
        };
        let code = match run_res {
            Ok(c) => {
                if let Err(err) = flush_res {
                    eprintln!("cowsh: failed to flush preserved disk: {err}");
                    return Err(err);
                }
                c
            }
            Err(err) => {
                if let Err(flush_err) = flush_res {
                    eprintln!("cowsh: failed to flush preserved disk on error path: {flush_err}");
                }
                return Err(err);
            }
        };
        let deferred = if defer_drop {
            Some(FinishedVm {
                _machine: self.machine,
            })
        } else {
            drop(self.machine);
            None
        };
        let report = self.trace.take().map(|mut tr| {
            if let Some(t) = t_drop {
                tr.teardown_ms = elapsed_ms(t);
            }
            if let Some(t0) = io_cfg.trace_startup {
                tr.total_ms = elapsed_ms(t0);
            }
            tr.format_report(trace_kind)
        });
        Ok((code, report, deferred))
    }
}

/// Restores a frozen machine as a private CoW mapping, injects the wake packet, and
/// returns the exact process exit status reported by the guest init process.
pub fn thaw_and_run(snapshot_dir: &Path, wake: WakePacket) -> io::Result<i32> {
    thaw_and_run_with_io(snapshot_dir, wake, RunIo::default())
}

pub fn thaw_and_run_with_io(
    snapshot_dir: &Path,
    wake: WakePacket,
    io_cfg: RunIo,
) -> io::Result<i32> {
    thaw_and_run_with_disk_outcome(snapshot_dir, wake, io_cfg).map(|(code, _)| code)
}

pub fn thaw_and_run_with_disk_outcome(
    snapshot_dir: &Path,
    wake: WakePacket,
    io_cfg: RunIo,
) -> io::Result<(i32, Option<PathBuf>)> {
    thaw_and_run_with_net(snapshot_dir, wake, io_cfg, &[])
}

pub fn thaw_and_run_with_net(
    snapshot_dir: &Path,
    wake: WakePacket,
    io_cfg: RunIo,
    publish: &[(u16, u16)],
) -> io::Result<(i32, Option<PathBuf>)> {
    thaw_and_run_with_net_policy(snapshot_dir, wake, io_cfg, publish, NetPolicy::default())
}

pub fn thaw_and_run_with_net_policy(
    snapshot_dir: &Path,
    wake: WakePacket,
    io_cfg: RunIo,
    publish: &[(u16, u16)],
    net_policy: NetPolicy,
) -> io::Result<(i32, Option<PathBuf>)> {
    let vm = PrewarmedVm::prepare_with_disk(
        snapshot_dir,
        io_cfg.trace_startup,
        io_cfg.disk_tmp_dir.as_deref(),
        io_cfg.keep_disk,
    )?;
    let preserved = vm.preserved_disk_path().map(Path::to_path_buf);
    let (code, trace_report) =
        vm.run_traced_with_net_policy(wake, io_cfg, "thaw", publish, net_policy)?;
    if let Some(report) = trace_report {
        eprint!("{report}");
    }
    Ok((code, preserved))
}

fn validated_mailbox_ipa(memory: &GuestMemory, raw_ipa: Option<u64>) -> Option<u64> {
    let ipa = raw_ipa?;
    let base = memory.base_ipa();
    let end = base.saturating_add(memory.size() as u64);
    if ipa != 0
        && ipa.is_multiple_of(MAILBOX_PAGE_SIZE as u64)
        && ipa >= base
        && ipa
            .checked_add(MAILBOX_PAGE_SIZE as u64)
            .is_some_and(|e| e <= end)
    {
        Some(ipa)
    } else {
        None
    }
}

fn inject_wake_packet(
    machine: &mut Machine,
    wake: &WakePacket,
    vsock_active: bool,
) -> io::Result<()> {
    inject_wake_packet_with_port(machine, wake, vsock_active, 50_000)
}

fn inject_wake_packet_with_port(
    machine: &mut Machine,
    wake: &WakePacket,
    vsock_active: bool,
    host_port: u32,
) -> io::Result<()> {
    let encoded = wake.encode();
    if encoded.len().saturating_sub(16) > MAX_WAKE_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "WakePacket payload exceeds maximum supported size ({MAX_WAKE_PACKET_SIZE} bytes)"
            ),
        ));
    }
    let mut dev = machine.devices.lock().unwrap();
    if vsock_active {
        if encoded.len() > VS_FRAME_MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "encoded WakePacket ({} bytes) exceeds virtio-vsock frame limit ({VS_FRAME_MAX_PAYLOAD} bytes)",
                    encoded.len()
                ),
            ));
        }
        dev.vsock.start_session(host_port, VSOCK_CONTROL_PORT);
        dev.vsock.send_frame(VS_FRAME_WAKE, &encoded);
        return Ok(());
    }
    if let Some(ipa) = machine.mailbox_ipa
        && encoded.len() <= MAILBOX_MAX_WAKE_BYTES
    {
        machine
            .memory
            .write_dma_at_ipa(ipa, &[0u8; ExitPacket::SIZE])?;
        machine
            .memory
            .write_dma_at_ipa(ipa + MAILBOX_WAKE_OFFSET as u64, &encoded)?;
        dev.uart1.set_mailbox_active(true);
        dev.uart1.uart.push_rx(&[MAILBOX_DOORBELL]);
    } else {
        if encoded.len() > crate::devices::pl011::MAX_RX_QUEUE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "encoded WakePacket ({} bytes) exceeds PL011 RX queue limit ({} bytes)",
                    encoded.len(),
                    crate::devices::pl011::MAX_RX_QUEUE_BYTES
                ),
            ));
        }
        dev.uart1.set_mailbox_active(false);
        dev.uart1.uart.push_rx(&encoded);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_machine_session(
    machine: &mut Machine,
    vsock_active: bool,
    net_active: bool,
    worker_vtimers: Option<&[u64]>,
    enable_stdin: bool,
    stdin_fd: Option<RawFd>,
    cancel_fds: Vec<RawFd>,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    gui_h2c: Option<(Receiver<Vec<u8>>, Arc<OwnedFd>)>,
    deadline: Option<Instant>,
    trace: Option<&mut StartupTrace>,
) -> io::Result<i32> {
    match run_machine_session_internal(
        machine,
        vsock_active,
        false,
        net_active,
        worker_vtimers,
        enable_stdin,
        stdin_fd,
        cancel_fds,
        signal_fd,
        resize_fd,
        gui_h2c,
        deadline,
        trace,
    )? {
        RunExit::Shutdown(code) => Ok(code),
        RunExit::Freeze => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "guest unexpectedly requested another freeze",
        )),
        RunExit::Reset | RunExit::CpuOff => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "guest requested reset",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_machine_session_internal(
    machine: &mut Machine,
    vsock_active: bool,
    warm_setup_active: bool,
    net_active: bool,
    worker_vtimers: Option<&[u64]>,
    enable_stdin: bool,
    stdin_fd: Option<RawFd>,
    cancel_fds: Vec<RawFd>,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    gui_h2c: Option<(Receiver<Vec<u8>>, Arc<OwnedFd>)>,
    deadline: Option<Instant>,
    trace: Option<&mut StartupTrace>,
) -> io::Result<RunExit> {
    let _watchdog = RunWatchdog::start(&machine.vcpu_handles, &machine.wfi_wake, deadline)?;
    let mut net_pump = if net_active {
        Some(NetPump::start(
            &machine.vcpu_handles,
            Arc::clone(&machine.gic),
            Arc::clone(&machine.devices),
            Arc::clone(&machine.memory),
            Arc::clone(&machine.wfi_wake),
        )?)
    } else {
        None
    };
    let snd_active = gui_h2c.is_some();
    let mut snd_pump = if snd_active {
        Some(SndPump::start(
            &machine.vcpu_handles,
            Arc::clone(&machine.gic),
            Arc::clone(&machine.devices),
            Arc::clone(&machine.memory),
            Arc::clone(&machine.wfi_wake),
        )?)
    } else {
        None
    };
    let canceled = Arc::new(AtomicBool::new(false));
    let io_pending = Arc::new(AtomicBool::new(false));
    let has_cancel_fds = !cancel_fds.is_empty();
    let mut pump = if enable_stdin
        || has_cancel_fds
        || signal_fd.is_some()
        || resize_fd.is_some()
        || gui_h2c.is_some()
    {
        Some(StdinPump::start(
            &machine.vcpu_handles,
            enable_stdin.then(|| stdin_fd.unwrap_or(libc::STDIN_FILENO)),
            cancel_fds,
            signal_fd,
            resize_fd,
            gui_h2c,
            Arc::clone(&canceled),
            Arc::clone(&io_pending),
            Arc::clone(&machine.wfi_wake),
        )?)
    } else {
        None
    };
    let rx = pump.as_ref().and_then(|p| p.receiver.as_ref());
    let outcome = machine.run(
        rx,
        pump.as_ref().map(|_| io_pending.as_ref()),
        vsock_active,
        warm_setup_active,
        worker_vtimers,
        deadline,
        has_cancel_fds.then_some(canceled.as_ref()),
        trace,
    );
    if let Some(ref mut p) = pump {
        p.stop_and_join();
    }
    if let Some(ref mut sp) = snd_pump {
        sp.stop_and_join();
    }
    if let Some(ref mut np) = net_pump {
        np.stop_and_join();
    }
    outcome
}

struct NetPump {
    devices: Arc<Mutex<DeviceBus>>,
    shutdown_wr: RawFd,
    notify_wr: RawFd,
    handle: Option<JoinHandle<()>>,
}

impl NetPump {
    fn start(
        vcpus: &[VcpuHandle],
        gic: Arc<Gic>,
        devices: Arc<Mutex<DeviceBus>>,
        memory: Arc<GuestMemory>,
        wfi_wake: Arc<WfiWake>,
    ) -> io::Result<Self> {
        let mut shutdown = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(shutdown.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut notify = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(notify.as_mut_ptr()) } != 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(shutdown[0]);
                libc::close(shutdown[1]);
            }
            return Err(err);
        }
        for fd in [shutdown[0], shutdown[1], notify[0], notify[1]] {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        for fd in [notify[0], notify[1]] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags >= 0 {
                unsafe {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }

        let shutdown_rd = shutdown[0];
        let shutdown_wr = shutdown[1];
        let notify_rd = notify[0];
        let notify_wr = notify[1];
        devices.lock().unwrap().net.set_notify_fd(Some(notify_wr));

        let vcpu_handles = vcpus.to_vec();
        let dev_ref = Arc::clone(&devices);
        let handle = match thread::Builder::new()
            .name("cowsh-net-poll".to_owned())
            .spawn(move || {
                net_poll_loop(
                    shutdown_rd,
                    notify_rd,
                    vcpu_handles,
                    gic,
                    dev_ref,
                    memory,
                    wfi_wake,
                );
                unsafe {
                    libc::close(shutdown_rd);
                    libc::close(notify_rd);
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                devices.lock().unwrap().net.set_notify_fd(None);
                unsafe {
                    libc::close(shutdown_rd);
                    libc::close(shutdown_wr);
                    libc::close(notify_rd);
                    libc::close(notify_wr);
                }
                return Err(err);
            }
        };
        Ok(Self {
            devices,
            shutdown_wr,
            notify_wr,
            handle: Some(handle),
        })
    }

    fn stop_and_join(&mut self) {
        self.devices.lock().unwrap().net.set_notify_fd(None);
        if self.shutdown_wr >= 0 {
            let byte = [1u8];
            unsafe {
                let _ = libc::write(self.shutdown_wr, byte.as_ptr().cast(), 1);
                libc::close(self.shutdown_wr);
            }
            self.shutdown_wr = -1;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if self.notify_wr >= 0 {
            unsafe {
                libc::close(self.notify_wr);
            }
            self.notify_wr = -1;
        }
    }
}

impl Drop for NetPump {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn net_poll_loop(
    shutdown_rd: RawFd,
    notify_rd: RawFd,
    vcpus: Vec<VcpuHandle>,
    gic: Arc<Gic>,
    devices: Arc<Mutex<DeviceBus>>,
    memory: Arc<GuestMemory>,
    wfi_wake: Arc<WfiWake>,
) {
    let mut pollfds = Vec::with_capacity(64);
    let mut trash = [0u8; 64];
    loop {
        pollfds.clear();
        pollfds.push(libc::pollfd {
            fd: shutdown_rd,
            events: libc::POLLIN,
            revents: 0,
        });
        pollfds.push(libc::pollfd {
            fd: notify_rd,
            events: libc::POLLIN,
            revents: 0,
        });
        {
            let dev = devices.lock().unwrap();
            dev.net.push_poll_fds(&mut pollfds);
        }
        // When no host sockets are open, block longer (500ms) since guest TX wakes notify_rd immediately.
        let poll_timeout_ms = if pollfds.len() <= 2 { 500 } else { 20 };
        let rc = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                poll_timeout_ms,
            )
        };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pollfds[0].revents != 0 {
            break;
        }
        if pollfds[1].revents != 0 {
            loop {
                let n = unsafe { libc::read(notify_rd, trash.as_mut_ptr().cast(), trash.len()) };
                if n <= 0 {
                    break;
                }
            }
        }
        let mut fatal = false;
        let should_wake = {
            let mut dev = devices.lock().unwrap();
            if let Err(err) = dev.net.poll_backend(&memory) {
                eprintln!("cowsh: virtio-net backend poll error: {err}");
                fatal = true;
            }
            if let Err(err) = dev.sync_irqs(&gic) {
                eprintln!("cowsh: virtio-net IRQ sync error: {err}");
                fatal = true;
            }
            dev.net.irq_pending()
        };
        if should_wake {
            wfi_wake.notify();
            let _ = VcpuHandle::request_exit_many(&vcpus);
        }
        if fatal {
            break;
        }
    }
}

struct SndPump {
    devices: Arc<Mutex<DeviceBus>>,
    shutdown_wr: RawFd,
    notify_wr: RawFd,
    handle: Option<JoinHandle<()>>,
}

impl SndPump {
    fn start(
        vcpus: &[VcpuHandle],
        gic: Arc<Gic>,
        devices: Arc<Mutex<DeviceBus>>,
        memory: Arc<GuestMemory>,
        wfi_wake: Arc<WfiWake>,
    ) -> io::Result<Self> {
        let mut shutdown = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(shutdown.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut notify = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(notify.as_mut_ptr()) } != 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(shutdown[0]);
                libc::close(shutdown[1]);
            }
            return Err(err);
        }
        for fd in [shutdown[0], shutdown[1], notify[0], notify[1]] {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        for fd in [notify[0], notify[1]] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags >= 0 {
                unsafe {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }

        let shutdown_rd = shutdown[0];
        let shutdown_wr = shutdown[1];
        let notify_rd = notify[0];
        let notify_wr = notify[1];
        devices.lock().unwrap().snd.set_notify_fd(Some(notify_wr));

        let vcpu_handles = vcpus.to_vec();
        let dev_ref = Arc::clone(&devices);
        let handle = match thread::Builder::new()
            .name("cowsh-snd-poll".to_owned())
            .spawn(move || {
                snd_poll_loop(
                    shutdown_rd,
                    notify_rd,
                    vcpu_handles,
                    gic,
                    dev_ref,
                    memory,
                    wfi_wake,
                );
                unsafe {
                    libc::close(shutdown_rd);
                    libc::close(notify_rd);
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                devices.lock().unwrap().snd.set_notify_fd(None);
                unsafe {
                    libc::close(shutdown_rd);
                    libc::close(shutdown_wr);
                    libc::close(notify_rd);
                    libc::close(notify_wr);
                }
                return Err(err);
            }
        };
        Ok(Self {
            devices,
            shutdown_wr,
            notify_wr,
            handle: Some(handle),
        })
    }

    fn stop_and_join(&mut self) {
        {
            let mut dev = self.devices.lock().unwrap();
            dev.snd.set_notify_fd(None);
            dev.snd.detach();
        }
        if self.shutdown_wr >= 0 {
            let byte = [1u8];
            unsafe {
                let _ = libc::write(self.shutdown_wr, byte.as_ptr().cast(), 1);
                libc::close(self.shutdown_wr);
            }
            self.shutdown_wr = -1;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if self.notify_wr >= 0 {
            unsafe {
                libc::close(self.notify_wr);
            }
            self.notify_wr = -1;
        }
    }
}

impl Drop for SndPump {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn snd_poll_loop(
    shutdown_rd: RawFd,
    notify_rd: RawFd,
    vcpus: Vec<VcpuHandle>,
    gic: Arc<Gic>,
    devices: Arc<Mutex<DeviceBus>>,
    memory: Arc<GuestMemory>,
    wfi_wake: Arc<WfiWake>,
) {
    let mut pollfds = [
        libc::pollfd {
            fd: shutdown_rd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: notify_rd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut trash = [0u8; 64];
    loop {
        pollfds[0].revents = 0;
        pollfds[1].revents = 0;
        // Block indefinitely when no audio buffers are in flight; audio completions wake notify_rd immediately.
        let poll_timeout_ms = if devices.lock().unwrap().snd.has_in_flight_tx() {
            50
        } else {
            -1
        };
        let rc = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                poll_timeout_ms,
            )
        };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pollfds[0].revents != 0 {
            break;
        }
        if pollfds[1].revents != 0 {
            loop {
                let n = unsafe { libc::read(notify_rd, trash.as_mut_ptr().cast(), trash.len()) };
                if n <= 0 {
                    break;
                }
            }
        }
        let mut fatal = false;
        let should_wake = {
            let mut dev = devices.lock().unwrap();
            if let Err(err) = dev.snd.poll_completions(&memory) {
                eprintln!("cowsh: virtio-snd completion poll error: {err}");
                fatal = true;
            }
            if let Err(err) = dev.sync_irqs(&gic) {
                eprintln!("cowsh: virtio-snd IRQ sync error: {err}");
                fatal = true;
            }
            dev.snd.irq_pending()
        };
        if should_wake {
            wfi_wake.notify();
            let _ = VcpuHandle::request_exit_many(&vcpus);
        }
        if fatal {
            break;
        }
    }
}

struct RunWatchdog {
    state: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl RunWatchdog {
    fn start(
        vcpus: &[VcpuHandle],
        wfi_wake: &Arc<WfiWake>,
        deadline: Option<Instant>,
    ) -> io::Result<Option<Self>> {
        let Some(deadline) = deadline else {
            return Ok(None);
        };
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_state = Arc::clone(&state);
        let handles = vcpus.to_vec();
        let wake = Arc::clone(wfi_wake);
        let handle = thread::Builder::new()
            .name("cowsh-watchdog".to_owned())
            .spawn(move || {
                let (lock, cvar) = &*worker_state;
                let mut done = lock.lock().unwrap();
                while !*done {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (guard, _) = cvar.wait_timeout(done, deadline - now).unwrap();
                    done = guard;
                }
                while !*done {
                    wake.notify();
                    let _ = VcpuHandle::request_exit_many(&handles);
                    let (guard, _) = cvar.wait_timeout(done, Duration::from_millis(2)).unwrap();
                    done = guard;
                }
            })?;
        Ok(Some(Self {
            state,
            handle: Some(handle),
        }))
    }
}

impl Drop for RunWatchdog {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct StdinPump {
    receiver: Option<Receiver<GuestEvent>>,
    shutdown_wr: RawFd,
    handle: Option<JoinHandle<()>>,
}

impl StdinPump {
    #[allow(clippy::too_many_arguments)]
    fn start(
        vcpus: &[VcpuHandle],
        stdin_fd: Option<RawFd>,
        cancel_fds: Vec<RawFd>,
        signal_fd: Option<RawFd>,
        resize_fd: Option<RawFd>,
        gui_h2c: Option<(Receiver<Vec<u8>>, Arc<OwnedFd>)>,
        canceled: Arc<AtomicBool>,
        io_pending: Arc<AtomicBool>,
        wfi_wake: Arc<WfiWake>,
    ) -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        let shutdown_rd = fds[0];
        let shutdown_wr = fds[1];
        let (sender, receiver) = if stdin_fd.is_some()
            || signal_fd.is_some()
            || resize_fd.is_some()
            || gui_h2c.is_some()
        {
            let (s, r) = mpsc::sync_channel(STDIN_CHANNEL_SLOTS);
            (Some(s), Some(r))
        } else {
            (None, None)
        };
        let vcpu_handles = vcpus.to_vec();
        let handle = match thread::Builder::new()
            .name("cowsh-io-watch".to_owned())
            .spawn(move || {
                stdin_and_cancel_loop(
                    stdin_fd,
                    signal_fd,
                    resize_fd,
                    gui_h2c,
                    cancel_fds,
                    canceled,
                    io_pending,
                    wfi_wake,
                    sender,
                    vcpu_handles,
                    shutdown_rd,
                );
                unsafe {
                    libc::close(shutdown_rd);
                }
            }) {
            Ok(handle) => handle,
            Err(err) => {
                unsafe {
                    libc::close(shutdown_rd);
                    libc::close(shutdown_wr);
                }
                return Err(err);
            }
        };
        Ok(Self {
            receiver,
            shutdown_wr,
            handle: Some(handle),
        })
    }

    fn stop_and_join(&mut self) {
        // Disconnect receiver before joining so any blocked bounded `send()` unblocks immediately.
        drop(self.receiver.take());
        if self.shutdown_wr >= 0 {
            let byte = [1u8];
            unsafe {
                let _ = libc::write(self.shutdown_wr, byte.as_ptr().cast(), 1);
                libc::close(self.shutdown_wr);
            }
            self.shutdown_wr = -1;
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StdinPump {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

#[allow(clippy::too_many_arguments)]
fn stdin_and_cancel_loop(
    stdin_fd: Option<RawFd>,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    gui_h2c: Option<(Receiver<Vec<u8>>, Arc<OwnedFd>)>,
    cancel_fds: Vec<RawFd>,
    canceled: Arc<AtomicBool>,
    io_pending: Arc<AtomicBool>,
    wfi_wake: Arc<WfiWake>,
    sender: Option<SyncSender<GuestEvent>>,
    vcpus: Vec<VcpuHandle>,
    shutdown_rd: RawFd,
) {
    let Some(&primary_vcpu) = vcpus.first() else {
        return;
    };
    let mut buffer = [0u8; 4096];
    let mut sig_acc = [0u8; 4];
    let mut sig_acc_len = 0usize;
    let mut win_acc = [0u8; 4];
    let mut win_acc_len = 0usize;
    let mut pending_events: VecDeque<GuestEvent> = VecDeque::new();
    let mut gui_rx_has_backlog = false;
    let (gui_rx, gui_notify_fd) = match gui_h2c {
        Some((rx, fd)) => (Some(rx), Some(fd)),
        None => (None, None),
    };
    let gui_notify_raw = gui_notify_fd.as_ref().map(|fd| fd.as_raw_fd());

    let try_forward = |ev: GuestEvent,
                       tx_opt: &Option<SyncSender<GuestEvent>>,
                       pending: &mut VecDeque<GuestEvent>,
                       forwarded: &mut bool|
     -> bool {
        let Some(tx) = tx_opt else {
            return true;
        };
        if pending.is_empty() {
            match tx.try_send(ev) {
                Ok(()) => {
                    *forwarded = true;
                    true
                }
                Err(mpsc::TrySendError::Full(ev)) => {
                    pending.push_back(ev);
                    true
                }
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            }
        } else {
            pending.push_back(ev);
            true
        }
    };

    let mut pollfds = Vec::with_capacity(5 + cancel_fds.len());
    pollfds.push(libc::pollfd {
        fd: shutdown_rd,
        events: libc::POLLIN,
        revents: 0,
    });
    for fd_opt in [stdin_fd, signal_fd, resize_fd, gui_notify_raw] {
        pollfds.push(libc::pollfd {
            fd: fd_opt.unwrap_or(-1),
            events: if fd_opt.is_some() { libc::POLLIN } else { 0 },
            revents: 0,
        });
    }
    let cancel_start = 5;
    for fd in cancel_fds {
        pollfds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    loop {
        let mut forwarded_any = false;
        if let Some(ref tx) = sender {
            while let Some(ev) = pending_events.pop_front() {
                match tx.try_send(ev) {
                    Ok(()) => forwarded_any = true,
                    Err(mpsc::TrySendError::Full(ev)) => {
                        pending_events.push_front(ev);
                        break;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => return,
                }
            }
        } else {
            pending_events.clear();
        }
        if pending_events.is_empty()
            && gui_rx_has_backlog
            && let Some(ref rx) = gui_rx
        {
            gui_rx_has_backlog = false;
            loop {
                match rx.try_recv() {
                    Ok(frame) => {
                        if !try_forward(
                            GuestEvent::GuiH2c(frame),
                            &sender,
                            &mut pending_events,
                            &mut forwarded_any,
                        ) {
                            return;
                        }
                        if !pending_events.is_empty() {
                            gui_rx_has_backlog = true;
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        pollfds[4].fd = -1;
                        pollfds[4].events = 0;
                        break;
                    }
                }
            }
        }
        if forwarded_any {
            io_pending.store(true, Ordering::Release);
            wfi_wake.notify();
            let _ = primary_vcpu.request_exit();
        }

        let backpressured = !pending_events.is_empty() || gui_rx_has_backlog;
        for p in &mut pollfds[1..5] {
            p.events = if p.fd >= 0 && !backpressured {
                libc::POLLIN
            } else {
                0
            };
        }
        for p in &mut pollfds {
            p.revents = 0;
        }
        let poll_timeout_ms = if backpressured { 10 } else { -1 };
        let result = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                poll_timeout_ms,
            )
        };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pollfds[0].revents != 0 {
            break;
        }
        if pollfds[cancel_start..].iter().any(|p| {
            p.fd >= 0
                && p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        }) {
            canceled.store(true, Ordering::SeqCst);
            let mut wake = [libc::pollfd {
                fd: shutdown_rd,
                events: libc::POLLIN,
                revents: 0,
            }];
            loop {
                wfi_wake.notify();
                let _ = VcpuHandle::request_exit_many(&vcpus);
                wake[0].revents = 0;
                if unsafe { libc::poll(&raw mut wake[0], 1, 2) } > 0 && wake[0].revents != 0 {
                    break;
                }
            }
            break;
        }

        let mut wake_guest = false;
        if pollfds[2].fd >= 0
            && pollfds[2].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0
        {
            if pollfds[2].revents & libc::POLLNVAL != 0
                || (pollfds[2].revents & libc::POLLERR != 0
                    && pollfds[2].revents & libc::POLLIN == 0)
            {
                pollfds[2].fd = -1;
                pollfds[2].events = 0;
            } else {
                let mut tmp = [0u8; 64];
                let n = unsafe { libc::read(pollfds[2].fd, tmp.as_mut_ptr().cast(), tmp.len()) };
                if n > 0 {
                    for &b in &tmp[..n as usize] {
                        sig_acc[sig_acc_len] = b;
                        sig_acc_len += 1;
                        if sig_acc_len == 4 {
                            sig_acc_len = 0;
                            let sig = i32::from_le_bytes(sig_acc);
                            if !try_forward(
                                GuestEvent::Signal(sig),
                                &sender,
                                &mut pending_events,
                                &mut wake_guest,
                            ) {
                                return;
                            }
                        }
                    }
                } else if n == 0 {
                    pollfds[2].fd = -1;
                    pollfds[2].events = 0;
                } else {
                    let kind = io::Error::last_os_error().kind();
                    if !matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                        pollfds[2].fd = -1;
                        pollfds[2].events = 0;
                    }
                }
            }
        }
        if pollfds[3].fd >= 0
            && pollfds[3].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0
        {
            if pollfds[3].revents & libc::POLLNVAL != 0
                || (pollfds[3].revents & libc::POLLERR != 0
                    && pollfds[3].revents & libc::POLLIN == 0)
            {
                pollfds[3].fd = -1;
                pollfds[3].events = 0;
            } else {
                let mut tmp = [0u8; 64];
                let n = unsafe { libc::read(pollfds[3].fd, tmp.as_mut_ptr().cast(), tmp.len()) };
                if n > 0 {
                    for &b in &tmp[..n as usize] {
                        win_acc[win_acc_len] = b;
                        win_acc_len += 1;
                        if win_acc_len == 4 {
                            win_acc_len = 0;
                            let rows = u16::from_le_bytes([win_acc[0], win_acc[1]]);
                            let cols = u16::from_le_bytes([win_acc[2], win_acc[3]]);
                            if !try_forward(
                                GuestEvent::Resize { rows, cols },
                                &sender,
                                &mut pending_events,
                                &mut wake_guest,
                            ) {
                                return;
                            }
                        }
                    }
                } else if n == 0 {
                    pollfds[3].fd = -1;
                    pollfds[3].events = 0;
                } else {
                    let kind = io::Error::last_os_error().kind();
                    if !matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                        pollfds[3].fd = -1;
                        pollfds[3].events = 0;
                    }
                }
            }
        }
        if pollfds[4].fd >= 0
            && pollfds[4].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0
        {
            let mut close_gui =
                pollfds[4].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
            if pollfds[4].revents & libc::POLLNVAL == 0 {
                let mut tmp = [0u8; 64];
                loop {
                    let n =
                        unsafe { libc::read(pollfds[4].fd, tmp.as_mut_ptr().cast(), tmp.len()) };
                    if n > 0 {
                        continue;
                    }
                    if n == 0 {
                        close_gui = true;
                        break;
                    }
                    let kind = io::Error::last_os_error().kind();
                    if kind == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if kind != io::ErrorKind::WouldBlock {
                        close_gui = true;
                    }
                    break;
                }
            }
            if let Some(ref rx) = gui_rx {
                loop {
                    match rx.try_recv() {
                        Ok(frame) => {
                            if !try_forward(
                                GuestEvent::GuiH2c(frame),
                                &sender,
                                &mut pending_events,
                                &mut wake_guest,
                            ) {
                                return;
                            }
                            if !pending_events.is_empty() {
                                gui_rx_has_backlog = true;
                                break;
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            close_gui = true;
                            break;
                        }
                    }
                }
            }
            if close_gui {
                pollfds[4].fd = -1;
                pollfds[4].events = 0;
            }
        }
        if pollfds[1].fd >= 0
            && pollfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                != 0
        {
            if pollfds[1].revents & libc::POLLNVAL != 0
                || (pollfds[1].revents & libc::POLLERR != 0
                    && pollfds[1].revents & libc::POLLIN == 0)
            {
                pollfds[1].fd = -1;
                pollfds[1].events = 0;
            } else {
                let sfd = pollfds[1].fd;
                let read = unsafe { libc::read(sfd, buffer.as_mut_ptr().cast(), buffer.len()) };
                if read > 0 {
                    if !try_forward(
                        GuestEvent::Stdin(buffer[..read as usize].to_vec()),
                        &sender,
                        &mut pending_events,
                        &mut wake_guest,
                    ) {
                        break;
                    }
                } else if read == 0 {
                    if !try_forward(
                        GuestEvent::StdinEof,
                        &sender,
                        &mut pending_events,
                        &mut wake_guest,
                    ) {
                        break;
                    }
                    pollfds[1].fd = -1;
                    pollfds[1].events = 0;
                } else {
                    let kind = io::Error::last_os_error().kind();
                    if !matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                        pollfds[1].fd = -1;
                        pollfds[1].events = 0;
                    }
                }
            }
        }
        if wake_guest {
            io_pending.store(true, Ordering::Release);
            wfi_wake.notify();
            let _ = primary_vcpu.request_exit();
        }
        if pending_events.is_empty()
            && !gui_rx_has_backlog
            && pollfds[1..5].iter().all(|p| p.fd < 0)
            && pollfds[cancel_start..].iter().all(|p| p.fd < 0)
        {
            break;
        }
    }
}

pub fn current_unix_time() -> io::Result<(i64, u32)> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((ts.tv_sec, ts.tv_nsec as u32))
}

pub fn collect_safe_env() -> Vec<String> {
    SAFE_FORWARDED_ENV
        .iter()
        .filter_map(|&key| std::env::var(key).ok().map(|val| format!("{key}={val}")))
        .collect()
}

pub fn make_wake_packet(
    mode: WakeMode,
    command: String,
    rows: u16,
    cols: u16,
) -> io::Result<WakePacket> {
    make_wake_packet_with_flags(mode, false, false, command, rows, cols)
}

pub fn make_wake_packet_with_net(
    mode: WakeMode,
    net: bool,
    command: String,
    rows: u16,
    cols: u16,
) -> io::Result<WakePacket> {
    make_wake_packet_with_flags(mode, net, false, command, rows, cols)
}

pub fn make_wake_packet_with_flags(
    mode: WakeMode,
    net: bool,
    gui: bool,
    command: String,
    rows: u16,
    cols: u16,
) -> io::Result<WakePacket> {
    let mut entropy = [0u8; 64];
    let rc = unsafe { libc::getentropy(entropy.as_mut_ptr().cast(), entropy.len()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let (unix_sec, unix_nsec) = current_unix_time()?;
    Ok(WakePacket {
        entropy,
        unix_sec,
        unix_nsec,
        mode,
        net,
        gui,
        rows,
        cols,
        command,
        env: collect_safe_env(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psci_validates_entry_alignment_and_ram_bounds_and_completes_starting() {
        let psci = PsciState::new(2, RAM_BASE, 0x10_0000);
        assert_eq!(psci.cpu_on(1, RAM_BASE + 2, 0x55), (-9i64) as u64);
        assert_eq!(psci.cpu_on(1, RAM_BASE - 0x1000, 0x55), (-9i64) as u64);
        assert_eq!(psci.cpu_on(1, RAM_BASE + 0x10_0000, 0x55), (-9i64) as u64);
        assert_eq!(psci.cpu_on(1, RAM_BASE + 0x1000, 0x55), 0);
        assert_eq!(psci.take_starting(1), Some((RAM_BASE + 0x1000, 0x55)));
        assert_eq!(psci.take_starting(1), None);
        assert!(psci.is_online(1));
    }

    #[test]
    fn validate_machine_layout_rejects_bad_vtimer_and_overlap() {
        let good = cowsh_hv::GicParams {
            distributor_size: 0x1_0000,
            distributor_alignment: 0x1_0000,
            redistributor_region_size: 0x20_0000,
            redistributor_size: 0x2_0000,
            redistributor_alignment: 0x1_0000,
            spi_intid_base: 32,
            spi_intid_count: 64,
            vtimer_intid: 27,
        };
        assert!(validate_machine_layout(RAM_BASE, 128 * 1024 * 1024, 4, &good).is_ok());

        let bad_vtimer = cowsh_hv::GicParams {
            vtimer_intid: 26,
            ..good
        };
        assert!(validate_machine_layout(RAM_BASE, 128 * 1024 * 1024, 1, &bad_vtimer).is_err());

        assert!(validate_machine_layout(GICD_BASE, 0x4000, 1, &good).is_err());
    }
}
