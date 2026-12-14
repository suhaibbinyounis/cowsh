pub mod devices;
pub mod disk;
pub mod exit;
pub mod ext4;
pub mod layout;
pub mod loader;
pub mod memory;
pub mod protocol;
pub mod sha256;
pub mod snapshot;

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cowsh_fdt::machine::{MachineFdtConfig, VirtioMmioSlot, build_machine_fdt};
use cowsh_hv::{Gic, MemoryFlags, Reg, Vcpu, VcpuExit, Vm, VmConfig, gic_icc_reg, sys_reg};

use crate::devices::DeviceBus;
use crate::disk::{clone_disk_for_run, clone_or_copy_to_staging};
use crate::exit::{RunExit, handle_exit};
use crate::ext4::{create_ext4_image, validate_disk_size};
use crate::layout::{
    GICD_BASE, GICR_BASE, RAM_BASE, VIRTIO_BLK_BASE, VIRTIO_BLK_INTID, VIRTIO_BLK_SIZE,
    VIRTIO_BLK_SPI, VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_SIZE, VIRTIO_VSOCK_SPI, VSOCK_CONTROL_PORT,
};
use crate::loader::{LoadedImage, load_linux_and_fdt};
use crate::memory::GuestMemory;
use crate::protocol::{
    ExitPacket, MAILBOX_DOORBELL, MAILBOX_MAX_WAKE_BYTES, MAILBOX_PAGE_SIZE, MAILBOX_WAKE_OFFSET,
    VS_FRAME_RESIZE, VS_FRAME_SIGNAL, VS_FRAME_STDIN, VS_FRAME_STDIN_EOF, VS_FRAME_WAKE, WakeMode,
    WakePacket,
};
use crate::sha256::{sha256_file_hex, sha256_hex};
use crate::snapshot::{
    FreezeMetadata, IfExists, SnapshotGicCompat, SnapshotManifest, SnapshotStaging, SnapshotState,
    StagedFreeze, VcpuSnapshot, open_snapshot_for_thaw,
};

const MAX_UART_RX_QUEUE_BYTES: usize = 4096;
const STDIN_CHANNEL_SLOTS: usize = 64;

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

pub struct RunIo {
    pub stdout: Box<dyn Write + Send>,
    pub stderr: Box<dyn Write + Send>,
    pub enable_stdin: bool,
    pub stdin_fd: Option<RawFd>,
    pub cancel_fds: Vec<RawFd>,
    pub signal_fd: Option<RawFd>,
    pub resize_fd: Option<RawFd>,
    pub cold_disk: Option<PathBuf>,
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
            cold_disk: None,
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

/// One Hypervisor.framework VM. Drop order is intentional: destroy the vCPU, destroy the
/// process-global VM (which removes its guest mappings), then unmap the host RAM backing.
struct Machine {
    vcpu: Vcpu,
    gic: Gic,
    devices: DeviceBus,
    mailbox_ipa: Option<u64>,
    _vm: Vm,
    // The VM's mapping must be destroyed before `GuestMemory` unmaps its host pages.
    memory: GuestMemory,
}

impl Machine {
    fn new(
        memory: GuestMemory,
        params: cowsh_hv::GicParams,
        uart_stdout: Box<dyn Write + Send>,
        vsock_stdout: Box<dyn Write + Send>,
        vsock_stderr: Box<dyn Write + Send>,
    ) -> io::Result<Self> {
        Self::new_traced(
            memory,
            params,
            uart_stdout,
            vsock_stdout,
            vsock_stderr,
            None,
        )
    }

    fn new_traced(
        memory: GuestMemory,
        params: cowsh_hv::GicParams,
        uart_stdout: Box<dyn Write + Send>,
        vsock_stdout: Box<dyn Write + Send>,
        vsock_stderr: Box<dyn Write + Send>,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<Self> {
        let t_vm = trace.as_ref().map(|_| Instant::now());
        let config = VmConfig::new().map_err(io::Error::other)?;
        let vm = Vm::new(Some(&config)).map_err(io::Error::other)?;
        let gic = vm
            .create_gic(GICD_BASE, GICR_BASE)
            .map_err(io::Error::other)?;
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
        let t_vcpu = trace.as_ref().map(|_| Instant::now());
        let vcpu = Vcpu::new().map_err(io::Error::other)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_vcpu
        {
            tr.vcpu_create_ms = elapsed_ms(t);
        }
        let spi_end = params.spi_intid_base.saturating_add(params.spi_intid_count);
        if params.spi_intid_base > crate::layout::UART0_INTID
            || spi_end <= VIRTIO_BLK_INTID
            || params.vtimer_intid == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Hypervisor.framework reported an incompatible GIC interrupt layout",
            ));
        }
        Ok(Self {
            vcpu,
            gic,
            devices: DeviceBus::new(uart_stdout, vsock_stdout, vsock_stderr),
            mailbox_ipa: None,
            _vm: vm,
            memory,
        })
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
        Ok(())
    }

    fn restore_state(
        &mut self,
        state: &SnapshotState,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<()> {
        let t_sys = trace.as_ref().map(|_| Instant::now());
        state
            .vcpu
            .restore_sys_regs(&self.vcpu)
            .map_err(io::Error::other)?;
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

        let t_icc = trace.as_ref().map(|_| Instant::now());
        state
            .vcpu
            .restore_icc_regs(&self.vcpu, &self.gic)
            .map_err(io::Error::other)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_icc
        {
            tr.restore_icc_ms = elapsed_ms(t);
        }

        let t_core = trace.as_ref().map(|_| Instant::now());
        state
            .vcpu
            .restore_core_regs(&self.vcpu)
            .map_err(io::Error::other)?;
        if let Some(ref mut tr) = trace
            && let Some(t) = t_core
        {
            tr.restore_core_ms = elapsed_ms(t);
        }

        let delta = host_ticks().saturating_sub(state.host_freeze_tick);
        self.vcpu
            .set_vtimer_offset(state.vtimer_offset.saturating_add(delta))
            .map_err(io::Error::other)?;
        self.vcpu
            .set_vtimer_mask(state.vtimer_masked)
            .map_err(io::Error::other)?;
        self.devices.restore_state(
            state.uart0,
            state.uart1,
            state.vsock.as_ref(),
            state.blk.as_ref(),
        );
        self.mailbox_ipa = validated_mailbox_ipa(&self.memory, state.mailbox_ipa);
        Ok(())
    }

    fn drain_guest_events(&mut self, rx: Option<&Receiver<GuestEvent>>, vsock_active: bool) {
        let Some(receiver) = rx else {
            return;
        };
        if vsock_active {
            while self.devices.vsock.outbound_len() < 256 * 1024
                && let Ok(ev) = receiver.try_recv()
            {
                match ev {
                    GuestEvent::Stdin(bytes) => {
                        self.devices.vsock.send_frame(VS_FRAME_STDIN, &bytes);
                    }
                    GuestEvent::StdinEof => {
                        self.devices.vsock.send_frame(VS_FRAME_STDIN_EOF, &[]);
                    }
                    GuestEvent::Signal(sig) => {
                        self.devices
                            .vsock
                            .send_frame(VS_FRAME_SIGNAL, &sig.to_le_bytes());
                    }
                    GuestEvent::Resize { rows, cols } => {
                        let mut buf = [0u8; 4];
                        buf[0..2].copy_from_slice(&rows.to_le_bytes());
                        buf[2..4].copy_from_slice(&cols.to_le_bytes());
                        self.devices.vsock.send_frame(VS_FRAME_RESIZE, &buf);
                    }
                }
            }
        } else {
            while self.devices.uart0.rx_len() < MAX_UART_RX_QUEUE_BYTES
                && (self.devices.uart0.rx_len() == 0 || self.devices.uart0.rx_irq_enabled())
                && let Ok(ev) = receiver.try_recv()
            {
                match ev {
                    GuestEvent::Stdin(bytes) => self.devices.uart0.push_rx(&bytes),
                    GuestEvent::StdinEof => self.devices.uart0.push_rx(&[0x04, 0x04]),
                    GuestEvent::Signal(_) | GuestEvent::Resize { .. } => {}
                }
            }
        }
    }

    fn run(
        &mut self,
        input: Option<&Receiver<GuestEvent>>,
        vsock_active: bool,
        deadline: Option<Instant>,
        canceled: Option<&AtomicBool>,
        mut trace: Option<&mut StartupTrace>,
    ) -> io::Result<RunExit> {
        let t_run = trace.as_ref().map(|_| Instant::now());
        let mut vtimer_pending_eoi = false;
        loop {
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                self.devices.uart0.flush_tx();
                self.devices.vsock.flush_outputs();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "guest execution exceeded configured timeout",
                ));
            }
            if canceled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                self.devices.uart0.flush_tx();
                self.devices.vsock.flush_outputs();
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "guest execution canceled after its client or coordinator disconnected",
                ));
            }
            self.drain_guest_events(input, vsock_active);
            self.devices.process_virtio(&mut self.memory)?;
            self.devices
                .sync_irqs(&self.gic)
                .map_err(io::Error::other)?;
            let exit = self.vcpu.run().map_err(io::Error::other)?;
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
            if let Some(outcome) = handle_exit(
                exit,
                &self.vcpu,
                &self.gic,
                &mut self.devices,
                &mut self.memory,
                self.mailbox_ipa,
                &mut vtimer_pending_eoi,
            )? {
                self.devices.uart0.flush_tx();
                self.devices.vsock.flush_outputs();
                if let Some(ref mut tr) = trace
                    && let Some(t) = t_run
                {
                    tr.vcpu_run_ms = elapsed_ms(t);
                }
                return Ok(outcome);
            }
            if let Some(ref mut tr) = trace
                && tr.time_to_exit_pkt_ms.is_none()
                && (self.devices.uart1.exit_signaled() || self.devices.vsock.exit_code().is_some())
                && let Some(t) = t_run
            {
                tr.time_to_exit_pkt_ms = Some(elapsed_ms(t));
            }
            if exit == VcpuExit::Canceled {
                self.drain_guest_events(input, vsock_active);
                self.devices.process_virtio(&mut self.memory)?;
            }
            self.devices
                .sync_irqs(&self.gic)
                .map_err(io::Error::other)?;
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

pub struct FreezeOptions {
    pub stdout: Box<dyn Write + Send>,
    pub kernel_file: Option<PathBuf>,
    pub initrd_file: Option<PathBuf>,
    pub disk: FreezeDisk,
    pub if_exists: IfExists,
}

impl Default for FreezeOptions {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            kernel_file: None,
            initrd_file: None,
            disk: FreezeDisk::None,
            if_exists: IfExists::Error,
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
        params,
        staged_disk.is_some(),
        options.stdout,
        Box::new(io::sink()),
        Box::new(io::sink()),
    )?;
    if let Some((ref disk_path, disk_len)) = staged_disk {
        let disk_file = OpenOptions::new().read(true).write(true).open(disk_path)?;
        machine.devices.blk.attach_disk(disk_file, disk_len, false);
    }
    let debug_boot = std::env::var_os("COWSH_DEBUG").is_some();
    if !debug_boot {
        machine.devices.uart0.set_muted(true);
    }
    machine.boot_linux(loaded.entry_pc, loaded.fdt_ipa)?;
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;
    match machine.run(None, false, None, None, None)? {
        RunExit::Freeze => {
            machine.devices.uart0.set_muted(false);
            machine.devices.blk.flush_backing()?;
            let vcpu =
                VcpuSnapshot::capture(&machine.vcpu, &machine.gic).map_err(io::Error::other)?;
            let mailbox_ipa =
                validated_mailbox_ipa(&machine.memory, machine.devices.uart1.mailbox_ipa());
            let vsock = machine
                .devices
                .uart1
                .vsock_ready()
                .then(|| machine.devices.vsock.snapshot());
            let blk = machine
                .devices
                .blk
                .is_attached()
                .then(|| machine.devices.blk.snapshot());
            machine.devices.blk.detach_and_flush()?;
            let state = SnapshotState::capture(
                machine.memory.size(),
                host_ticks(),
                machine.vcpu.get_vtimer_offset().map_err(io::Error::other)?,
                machine.vcpu.get_vtimer_mask().map_err(io::Error::other)?,
                mailbox_ipa,
                vcpu,
                machine.gic.save_state().map_err(io::Error::other)?,
                machine.devices.uart0.snapshot(),
                machine.devices.uart1.uart.snapshot(),
                vsock,
                blk,
            );
            let (disk_file, disk_sha256, disk_size) =
                if let Some((ref disk_path, disk_len)) = staged_disk {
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
                kernel_file: options.kernel_file.as_deref(),
                initrd_file: options.initrd_file.as_deref(),
                disk_file,
                disk_sha256,
                disk_size,
                if_exists: options.if_exists,
            };
            staging.commit(&machine.memory, &state, &meta)
        }
        RunExit::Shutdown(code) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("guest powered off before freeze (exit code {code})"),
        )),
        RunExit::Reset => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "guest requested reset before freeze",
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
    let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
    let cold_disk = if let Some(ref disk_path) = io_cfg.cold_disk {
        let file = OpenOptions::new().read(true).write(true).open(disk_path)?;
        let len = file.metadata()?.len();
        validate_disk_size(len)?;
        Some((file, len))
    } else {
        None
    };
    let (mut machine, loaded) = boot_machine(
        kernel_image,
        initrd,
        ram_size,
        cold_disk.is_some(),
        io_cfg.stdout,
        Box::new(io::sink()),
        io_cfg.stderr,
    )?;
    if let Some((disk_file, disk_len)) = cold_disk {
        machine.devices.blk.attach_disk(disk_file, disk_len, false);
    }
    let debug_boot = std::env::var_os("COWSH_DEBUG").is_some();
    if !debug_boot {
        machine.devices.uart0.set_muted(true);
    }
    machine.boot_linux(loaded.entry_pc, loaded.fdt_ipa)?;
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;
    {
        let _watchdog = RunWatchdog::start(&machine.vcpu, deadline)?;
        match machine.run(None, false, deadline, None, None)? {
            RunExit::Freeze => {
                machine.devices.uart0.set_muted(false);
                machine.mailbox_ipa =
                    validated_mailbox_ipa(&machine.memory, machine.devices.uart1.mailbox_ipa());
                if machine.devices.uart1.vsock_ready() {
                    let stdout_sink = machine.devices.uart0.replace_sink(Box::new(io::sink()));
                    machine.devices.vsock.set_stdout(stdout_sink);
                }
            }
            RunExit::Shutdown(code) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("guest powered off before ready (exit code {code})"),
                ));
            }
            RunExit::Reset => {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "guest requested reset before ready",
                ));
            }
        }
    }
    let vsock_active = machine.devices.uart1.vsock_ready();
    inject_wake_packet(&mut machine, &wake, vsock_active)?;
    if vsock_active {
        machine.devices.process_virtio(&mut machine.memory)?;
    }
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;

    let code = run_machine_session(
        &mut machine,
        vsock_active,
        io_cfg.enable_stdin,
        io_cfg.stdin_fd,
        io_cfg.cancel_fds,
        io_cfg.signal_fd,
        io_cfg.resize_fd,
        deadline,
        None,
    )?;
    machine.devices.blk.detach_and_flush()?;
    Ok(code)
}

fn boot_machine(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    attach_blk: bool,
    uart_stdout: Box<dyn Write + Send>,
    vsock_stdout: Box<dyn Write + Send>,
    vsock_stderr: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let params = Gic::parameters().map_err(io::Error::other)?;
    boot_machine_with_params(
        kernel_image,
        initrd,
        ram_size,
        params,
        attach_blk,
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
    params: cowsh_hv::GicParams,
    attach_blk: bool,
    uart_stdout: Box<dyn Write + Send>,
    vsock_stdout: Box<dyn Write + Send>,
    vsock_stderr: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let mut memory = GuestMemory::allocate_anonymous(RAM_BASE, ram_size)?;
    let bootargs = std::env::var("COWSH_BOOTARGS").unwrap_or_else(|_| DEFAULT_BOOTARGS.to_owned());
    let virtio_slots = [
        VirtioMmioSlot {
            base: VIRTIO_VSOCK_BASE,
            size: VIRTIO_VSOCK_SIZE,
            spi: VIRTIO_VSOCK_SPI,
        },
        VirtioMmioSlot {
            base: VIRTIO_BLK_BASE,
            size: VIRTIO_BLK_SIZE,
            spi: VIRTIO_BLK_SPI,
        },
    ];
    let active_slots = if attach_blk {
        &virtio_slots[..]
    } else {
        &virtio_slots[..1]
    };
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
                gicd_base: GICD_BASE,
                gicd_size: params.distributor_size as u64,
                gicr_base: GICR_BASE,
                gicr_size: params.redistributor_size as u64,
                uart0_base: crate::layout::UART0_BASE,
                uart0_spi: crate::layout::UART0_SPI,
                uart1_base: crate::layout::UART1_BASE,
                uart1_spi: crate::layout::UART1_SPI,
                virtio_mmio: active_slots,
                initrd_start,
                initrd_end,
                bootargs: &bootargs,
            })
        },
    )?;
    let machine = Machine::new(memory, params, uart_stdout, vsock_stdout, vsock_stderr)?;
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
pub struct PrewarmedVm {
    machine: Machine,
    manifest: SnapshotManifest,
    saved_vtimer_offset: u64,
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
        let (manifest, state, memory, cloned_disk) = {
            let t_open = trace.as_ref().map(|_| Instant::now());
            let opened = open_snapshot_for_thaw(snapshot_dir, Some(&gic_compat))?;
            if let Some(ref mut tr) = trace
                && let Some(t) = t_open
            {
                tr.snapshot_open_ms = elapsed_ms(t);
                tr.snapshot_manifest_ms = opened.timings.manifest_ms;
                tr.snapshot_state_ms = opened.timings.state_ms;
            }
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

        let mut machine = Machine::new_traced(
            memory,
            params,
            Box::new(io::sink()),
            Box::new(io::sink()),
            Box::new(io::sink()),
            trace.as_mut(),
        )?;
        let preserved_disk_path = if let Some(disk) = cloned_disk {
            machine.devices.blk.attach_disk(disk.file, disk.len, false);
            disk.preserved_path
        } else {
            None
        };
        machine.restore_state(&state, trace.as_mut())?;

        Ok(Self {
            machine,
            manifest,
            saved_vtimer_offset: state.vtimer_offset,
            host_freeze_tick: state.host_freeze_tick,
            vsock_active: state.vsock.is_some(),
            preserved_disk_path,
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
        mut self,
        wake: WakePacket,
        io_cfg: RunIo,
        trace_kind: &str,
    ) -> io::Result<(i32, Option<String>)> {
        let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
        if self.trace.is_none()
            && let Some(t0) = io_cfg.trace_startup
        {
            self.trace = Some(StartupTrace {
                cli_ms: elapsed_ms(t0),
                ..StartupTrace::default()
            });
        }
        if self.vsock_active {
            self.machine
                .devices
                .vsock
                .set_sinks(io_cfg.stdout, io_cfg.stderr);
        } else {
            self.machine.devices.uart0.set_sink(io_cfg.stdout);
        }

        let t_wake = self.trace.as_ref().map(|_| Instant::now());
        // Always recompute vtimer offset at dispatch time rather than prepare time so an idle
        // dwell in a warm pool does not advance guest virtual time or trigger watchdog stalls.
        let delta = host_ticks().saturating_sub(self.host_freeze_tick);
        self.machine
            .vcpu
            .set_vtimer_offset(self.saved_vtimer_offset.saturating_add(delta))
            .map_err(io::Error::other)?;
        inject_wake_packet(&mut self.machine, &wake, self.vsock_active)?;
        if self.vsock_active {
            self.machine
                .devices
                .process_virtio(&mut self.machine.memory)?;
        }
        self.machine
            .devices
            .force_sync_irqs(&self.machine.gic)
            .map_err(io::Error::other)?;
        if let Some(ref mut tr) = self.trace
            && let Some(t) = t_wake
        {
            tr.restore_vtimer_uart_ms = elapsed_ms(t);
        }

        let code = run_machine_session(
            &mut self.machine,
            self.vsock_active,
            io_cfg.enable_stdin,
            io_cfg.stdin_fd,
            io_cfg.cancel_fds,
            io_cfg.signal_fd,
            io_cfg.resize_fd,
            deadline,
            self.trace.as_mut(),
        )?;
        let t_drop = self.trace.as_ref().map(|_| Instant::now());
        if self.preserved_disk_path.is_some() {
            let _ = self.machine.devices.blk.detach_and_flush();
        }
        drop(self.machine);
        let report = self.trace.take().map(|mut tr| {
            if let Some(t) = t_drop {
                tr.teardown_ms = elapsed_ms(t);
            }
            if let Some(t0) = io_cfg.trace_startup {
                tr.total_ms = elapsed_ms(t0);
            }
            tr.format_report(trace_kind)
        });
        Ok((code, report))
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
    let vm = PrewarmedVm::prepare_with_disk(
        snapshot_dir,
        io_cfg.trace_startup,
        io_cfg.disk_tmp_dir.as_deref(),
        io_cfg.keep_disk,
    )?;
    let preserved = vm.preserved_disk_path().map(Path::to_path_buf);
    let (code, trace_report) = vm.run_traced(wake, io_cfg, "thaw")?;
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
    let encoded = wake.encode();
    if vsock_active {
        machine
            .devices
            .vsock
            .start_session(50_000, VSOCK_CONTROL_PORT);
        machine.devices.vsock.send_frame(VS_FRAME_WAKE, &encoded);
        return Ok(());
    }
    if let Some(ipa) = machine.mailbox_ipa
        && encoded.len() <= MAILBOX_MAX_WAKE_BYTES
    {
        machine.memory.write_at_ipa(ipa, &[0u8; ExitPacket::SIZE])?;
        machine
            .memory
            .write_at_ipa(ipa + MAILBOX_WAKE_OFFSET as u64, &encoded)?;
        machine.devices.uart1.set_mailbox_active(true);
        machine.devices.uart1.uart.push_rx(&[MAILBOX_DOORBELL]);
    } else {
        machine.devices.uart1.set_mailbox_active(false);
        machine.devices.uart1.uart.push_rx(&encoded);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_machine_session(
    machine: &mut Machine,
    vsock_active: bool,
    enable_stdin: bool,
    stdin_fd: Option<RawFd>,
    cancel_fds: Vec<RawFd>,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    deadline: Option<Instant>,
    trace: Option<&mut StartupTrace>,
) -> io::Result<i32> {
    let _watchdog = RunWatchdog::start(&machine.vcpu, deadline)?;
    let canceled = Arc::new(AtomicBool::new(false));
    let has_cancel_fds = !cancel_fds.is_empty();
    let mut pump = if enable_stdin || has_cancel_fds || signal_fd.is_some() || resize_fd.is_some() {
        Some(StdinPump::start(
            &machine.vcpu,
            enable_stdin.then(|| stdin_fd.unwrap_or(libc::STDIN_FILENO)),
            cancel_fds,
            signal_fd,
            resize_fd,
            Arc::clone(&canceled),
        )?)
    } else {
        None
    };
    let rx = pump.as_ref().and_then(|p| p.receiver.as_ref());
    let outcome = machine.run(
        rx,
        vsock_active,
        deadline,
        has_cancel_fds.then_some(canceled.as_ref()),
        trace,
    );
    if let Some(ref mut p) = pump {
        p.stop_and_join();
    }
    match outcome? {
        RunExit::Shutdown(code) => Ok(code),
        RunExit::Freeze => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "guest unexpectedly requested another freeze",
        )),
        RunExit::Reset => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "guest requested reset",
        )),
    }
}

struct RunWatchdog {
    state: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl RunWatchdog {
    fn start(vcpu: &Vcpu, deadline: Option<Instant>) -> io::Result<Option<Self>> {
        let Some(deadline) = deadline else {
            return Ok(None);
        };
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_state = Arc::clone(&state);
        let vcpu_handle = vcpu.handle();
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
                    let _ = vcpu_handle.request_exit();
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
    fn start(
        vcpu: &Vcpu,
        stdin_fd: Option<RawFd>,
        cancel_fds: Vec<RawFd>,
        signal_fd: Option<RawFd>,
        resize_fd: Option<RawFd>,
        canceled: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let shutdown_rd = fds[0];
        let shutdown_wr = fds[1];
        let (sender, receiver) = if stdin_fd.is_some() || signal_fd.is_some() || resize_fd.is_some()
        {
            let (s, r) = mpsc::sync_channel(STDIN_CHANNEL_SLOTS);
            (Some(s), Some(r))
        } else {
            (None, None)
        };
        let vcpu_handle = vcpu.handle();
        let handle = match thread::Builder::new()
            .name("cowsh-io-watch".to_owned())
            .spawn(move || {
                stdin_and_cancel_loop(
                    stdin_fd,
                    signal_fd,
                    resize_fd,
                    cancel_fds,
                    canceled,
                    sender,
                    vcpu_handle,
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
    cancel_fds: Vec<RawFd>,
    canceled: Arc<AtomicBool>,
    sender: Option<SyncSender<GuestEvent>>,
    vcpu: cowsh_hv::VcpuHandle,
    shutdown_rd: RawFd,
) {
    let mut buffer = [0u8; 4096];
    let mut sig_acc = [0u8; 4];
    let mut sig_acc_len = 0usize;
    let mut win_acc = [0u8; 4];
    let mut win_acc_len = 0usize;

    let mut pollfds = Vec::with_capacity(4 + cancel_fds.len());
    pollfds.push(libc::pollfd {
        fd: shutdown_rd,
        events: libc::POLLIN,
        revents: 0,
    });
    for fd_opt in [stdin_fd, signal_fd, resize_fd] {
        pollfds.push(libc::pollfd {
            fd: fd_opt.unwrap_or(-1),
            events: if fd_opt.is_some() { libc::POLLIN } else { 0 },
            revents: 0,
        });
    }
    let cancel_start = 4;
    for fd in cancel_fds {
        pollfds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    loop {
        for p in &mut pollfds {
            p.revents = 0;
        }
        let result = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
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
                let _ = vcpu.request_exit();
                wake[0].revents = 0;
                if unsafe { libc::poll(&raw mut wake[0], 1, 2) } > 0 && wake[0].revents != 0 {
                    break;
                }
            }
            break;
        }
        if pollfds[2].fd >= 0 && pollfds[2].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let mut tmp = [0u8; 64];
            let n = unsafe { libc::read(pollfds[2].fd, tmp.as_mut_ptr().cast(), tmp.len()) };
            if n > 0 {
                for &b in &tmp[..n as usize] {
                    sig_acc[sig_acc_len] = b;
                    sig_acc_len += 1;
                    if sig_acc_len == 4 {
                        sig_acc_len = 0;
                        let sig = i32::from_le_bytes(sig_acc);
                        if let Some(ref tx) = sender
                            && tx.send(GuestEvent::Signal(sig)).is_err()
                        {
                            return;
                        }
                        let _ = vcpu.request_exit();
                    }
                }
            } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                pollfds[2].fd = -1;
                pollfds[2].events = 0;
            }
        }
        if pollfds[3].fd >= 0 && pollfds[3].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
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
                        if let Some(ref tx) = sender
                            && tx.send(GuestEvent::Resize { rows, cols }).is_err()
                        {
                            return;
                        }
                        let _ = vcpu.request_exit();
                    }
                }
            } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                pollfds[3].fd = -1;
                pollfds[3].events = 0;
            }
        }
        if pollfds[1].fd >= 0 && pollfds[1].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let sfd = pollfds[1].fd;
            let read = unsafe { libc::read(sfd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                if let Some(ref tx) = sender
                    && tx
                        .send(GuestEvent::Stdin(buffer[..read as usize].to_vec()))
                        .is_err()
                {
                    break;
                }
                let _ = vcpu.request_exit();
            } else if read == 0 {
                if let Some(ref tx) = sender
                    && tx.send(GuestEvent::StdinEof).is_ok()
                {
                    let _ = vcpu.request_exit();
                }
                pollfds[1].fd = -1;
                pollfds[1].events = 0;
            } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                pollfds[1].fd = -1;
                pollfds[1].events = 0;
            }
        }
        if pollfds[1..].iter().all(|p| p.events == 0) {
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
        rows,
        cols,
        command,
        env: collect_safe_env(),
    })
}
