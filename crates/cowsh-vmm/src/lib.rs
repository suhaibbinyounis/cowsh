pub mod devices;
pub mod exit;
pub mod layout;
pub mod loader;
pub mod memory;
pub mod protocol;
pub mod sha256;
pub mod snapshot;

use std::io::{self, Write};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex,
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cowsh_fdt::machine::{MachineFdtConfig, build_machine_fdt};
use cowsh_hv::{Gic, MemoryFlags, Reg, Vcpu, VcpuExit, Vm, VmConfig, gic_icc_reg, sys_reg};

use crate::devices::DeviceBus;
use crate::exit::{RunExit, handle_exit};
use crate::layout::{GICD_BASE, GICR_BASE, RAM_BASE};
use crate::loader::{LoadedImage, load_linux_and_fdt};
use crate::memory::GuestMemory;
use crate::protocol::{WakeMode, WakePacket};
use crate::sha256::sha256_hex;
use crate::snapshot::{
    FreezeMetadata, IfExists, SnapshotGicCompat, SnapshotLock, SnapshotManifest, SnapshotState,
    VcpuSnapshot, open_snapshot_for_thaw, open_snapshot_unlocked, write_snapshot_locked,
};

const MAX_UART_RX_QUEUE_BYTES: usize = 4096;
const STDIN_CHANNEL_SLOTS: usize = 64;

const DEFAULT_BOOTARGS: &str =
    "console=ttyAMA0 earlycon=pl011,0x09000000 quiet loglevel=1 panic=-1 rdinit=/init";

const SAFE_FORWARDED_ENV: &[&str] = &["TERM", "COLORTERM", "LANG", "LC_ALL", "TZ"];

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
}

pub fn host_ticks() -> u64 {
    unsafe { mach_absolute_time() }
}

pub struct RunIo {
    pub stdout: Box<dyn Write + Send>,
    pub enable_stdin: bool,
    pub timeout: Option<Duration>,
}

impl Default for RunIo {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            enable_stdin: true,
            timeout: None,
        }
    }
}

/// One Hypervisor.framework VM. Drop order is intentional: vCPU and mapped memory are
/// released before the process-global VM handle.
struct Machine {
    vcpu: Vcpu,
    gic: Gic,
    devices: DeviceBus,
    memory: GuestMemory,
    _vm: Vm,
}

impl Machine {
    fn new(
        memory: GuestMemory,
        params: cowsh_hv::GicParams,
        stdout: Box<dyn Write + Send>,
    ) -> io::Result<Self> {
        let config = VmConfig::new().map_err(io::Error::other)?;
        let vm = Vm::new(Some(&config)).map_err(io::Error::other)?;
        let gic = vm
            .create_gic(GICD_BASE, GICR_BASE)
            .map_err(io::Error::other)?;
        // Keep the guest RAM mapping alive until after the vCPU has been destroyed.
        unsafe {
            vm.map(
                memory.host_ptr(),
                memory.base_ipa(),
                memory.size(),
                MemoryFlags::RWX,
            )
            .map_err(io::Error::other)?;
        }
        let vcpu = Vcpu::new().map_err(io::Error::other)?;
        let spi_end = params.spi_intid_base.saturating_add(params.spi_intid_count);
        if params.spi_intid_base > crate::layout::UART0_INTID
            || spi_end <= crate::layout::UART1_INTID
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
            devices: DeviceBus::new(stdout),
            memory,
            _vm: vm,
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

    fn restore_state(&mut self, state: &SnapshotState) -> io::Result<()> {
        state
            .vcpu
            .restore_sys_regs(&self.vcpu)
            .map_err(io::Error::other)?;
        self.gic
            .restore_state(&state.gic)
            .map_err(io::Error::other)?;
        state
            .vcpu
            .restore_icc_regs(&self.vcpu, &self.gic)
            .map_err(io::Error::other)?;
        state
            .vcpu
            .restore_core_regs(&self.vcpu)
            .map_err(io::Error::other)?;

        let delta = host_ticks().saturating_sub(state.host_freeze_tick);
        self.vcpu
            .set_vtimer_offset(state.vtimer_offset.saturating_add(delta))
            .map_err(io::Error::other)?;
        self.vcpu
            .set_vtimer_mask(state.vtimer_masked)
            .map_err(io::Error::other)?;
        self.devices.restore_uart_state(state.uart0, state.uart1);
        Ok(())
    }

    fn run(
        &mut self,
        input: Option<&Receiver<Vec<u8>>>,
        deadline: Option<Instant>,
    ) -> io::Result<RunExit> {
        let mut vtimer_pending_eoi = false;
        loop {
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                self.devices.uart0.flush_tx();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "guest execution exceeded configured timeout",
                ));
            }
            if let Some(receiver) = input {
                while self.devices.uart0.rx_len() < MAX_UART_RX_QUEUE_BYTES
                    && (self.devices.uart0.rx_len() == 0 || self.devices.uart0.rx_irq_enabled())
                    && let Ok(bytes) = receiver.try_recv()
                {
                    self.devices.uart0.push_rx(&bytes);
                }
            }
            self.devices
                .sync_irqs(&self.gic)
                .map_err(io::Error::other)?;
            let exit = self.vcpu.run().map_err(io::Error::other)?;
            if let Some(outcome) = handle_exit(
                exit,
                &self.vcpu,
                &self.gic,
                &mut self.devices,
                &mut vtimer_pending_eoi,
            )? {
                self.devices.uart0.flush_tx();
                return Ok(outcome);
            }
            if exit == VcpuExit::Canceled
                && let Some(receiver) = input
            {
                while self.devices.uart0.rx_len() < MAX_UART_RX_QUEUE_BYTES
                    && (self.devices.uart0.rx_len() == 0 || self.devices.uart0.rx_irq_enabled())
                    && let Ok(bytes) = receiver.try_recv()
                {
                    self.devices.uart0.push_rx(&bytes);
                }
            }
            self.devices
                .sync_irqs(&self.gic)
                .map_err(io::Error::other)?;
        }
    }
}

pub struct FreezeOptions {
    pub stdout: Box<dyn Write + Send>,
    pub kernel_file: Option<PathBuf>,
    pub initrd_file: Option<PathBuf>,
    pub if_exists: IfExists,
}

impl Default for FreezeOptions {
    fn default() -> Self {
        Self {
            stdout: Box::new(io::stdout()),
            kernel_file: None,
            initrd_file: None,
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
    let _lock = SnapshotLock::acquire_for_dir(snapshot_dir)?;
    let params = Gic::parameters().map_err(io::Error::other)?;
    let gic_compat = SnapshotGicCompat::from(&params);

    if snapshot_dir.exists() {
        match options.if_exists {
            IfExists::Error => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "snapshot {} already exists; remove it (`cowsh snapshot rm ...`) or pass `--force`",
                        snapshot_dir.display()
                    ),
                ));
            }
            IfExists::KeepExisting => {
                let opened = open_snapshot_unlocked(snapshot_dir, Some(&gic_compat))?;
                return Ok(opened.manifest);
            }
            IfExists::Replace => {}
        }
    }

    let kernel_sha256 = Some(sha256_hex(kernel_image));
    let initramfs_sha256 = initrd.map(sha256_hex);

    let (mut machine, loaded) =
        boot_machine_with_params(kernel_image, initrd, ram_size, params, options.stdout)?;
    let debug_boot = std::env::var_os("COWSH_DEBUG").is_some();
    if !debug_boot {
        machine.devices.uart0.set_muted(true);
    }
    machine.boot_linux(loaded.entry_pc, loaded.fdt_ipa)?;
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;
    match machine.run(None, None)? {
        RunExit::Freeze => {
            machine.devices.uart0.set_muted(false);
            let vcpu =
                VcpuSnapshot::capture(&machine.vcpu, &machine.gic).map_err(io::Error::other)?;
            let state = SnapshotState::capture(
                machine.memory.size(),
                host_ticks(),
                machine.vcpu.get_vtimer_offset().map_err(io::Error::other)?,
                machine.vcpu.get_vtimer_mask().map_err(io::Error::other)?,
                vcpu,
                machine.gic.save_state().map_err(io::Error::other)?,
                machine.devices.uart0.snapshot(),
                machine.devices.uart1.uart.snapshot(),
            );
            let meta = FreezeMetadata {
                gic: gic_compat,
                kernel_sha256,
                initramfs_sha256,
                kernel_file: options.kernel_file.as_deref(),
                initrd_file: options.initrd_file.as_deref(),
                if_exists: options.if_exists,
            };
            write_snapshot_locked(snapshot_dir, &machine.memory, &state, &meta)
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
    let (mut machine, loaded) = boot_machine(kernel_image, initrd, ram_size, io_cfg.stdout)?;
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
        match machine.run(None, deadline)? {
            RunExit::Freeze => {
                machine.devices.uart0.set_muted(false);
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
    machine.devices.uart1.uart.push_rx(&wake.encode());
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;

    run_machine_session(&mut machine, io_cfg.enable_stdin, deadline)
}

fn boot_machine(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    stdout: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let params = Gic::parameters().map_err(io::Error::other)?;
    boot_machine_with_params(kernel_image, initrd, ram_size, params, stdout)
}

fn boot_machine_with_params(
    kernel_image: &[u8],
    initrd: Option<&[u8]>,
    ram_size: usize,
    params: cowsh_hv::GicParams,
    stdout: Box<dyn Write + Send>,
) -> io::Result<(Machine, LoadedImage)> {
    let mut memory = GuestMemory::allocate_anonymous(RAM_BASE, ram_size)?;
    let bootargs = std::env::var("COWSH_BOOTARGS").unwrap_or_else(|_| DEFAULT_BOOTARGS.to_owned());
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
                initrd_start,
                initrd_end,
                bootargs: &bootargs,
            })
        },
    )?;
    let machine = Machine::new(memory, params, stdout)?;
    Ok((machine, loaded))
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
    let deadline = io_cfg.timeout.map(|d| Instant::now() + d);
    let params = Gic::parameters().map_err(io::Error::other)?;
    let gic_compat = SnapshotGicCompat::from(&params);
    let (state, memory) = {
        let opened = open_snapshot_for_thaw(snapshot_dir, Some(&gic_compat))?;
        let memory = GuestMemory::map_cow_fd(
            RAM_BASE,
            &opened.memory_file,
            opened.manifest.ram_size as usize,
        )?;
        // Release LOCK_SH once base.mem is mmap'd MAP_PRIVATE onto the validated file descriptor.
        (opened.state, memory)
    };

    let mut machine = Machine::new(memory, params, io_cfg.stdout)?;
    machine.restore_state(&state)?;
    machine.devices.uart1.uart.push_rx(&wake.encode());
    machine
        .devices
        .force_sync_irqs(&machine.gic)
        .map_err(io::Error::other)?;

    run_machine_session(&mut machine, io_cfg.enable_stdin, deadline)
}

fn run_machine_session(
    machine: &mut Machine,
    enable_stdin: bool,
    deadline: Option<Instant>,
) -> io::Result<i32> {
    let _watchdog = RunWatchdog::start(&machine.vcpu, deadline)?;
    let mut pump = if enable_stdin {
        Some(StdinPump::start(&machine.vcpu)?)
    } else {
        None
    };
    let rx = pump.as_ref().and_then(|p| p.receiver.as_ref());
    let outcome = machine.run(rx, deadline);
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
    receiver: Option<Receiver<Vec<u8>>>,
    shutdown_wr: RawFd,
    handle: Option<JoinHandle<()>>,
}

impl StdinPump {
    fn start(vcpu: &Vcpu) -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let shutdown_rd = fds[0];
        let shutdown_wr = fds[1];
        let (sender, receiver) = mpsc::sync_channel(STDIN_CHANNEL_SLOTS);
        let vcpu_handle = vcpu.handle();
        let handle = thread::Builder::new()
            .name("cowsh-stdin".to_owned())
            .spawn(move || {
                stdin_pump_loop(sender, vcpu_handle, shutdown_rd);
                unsafe {
                    libc::close(shutdown_rd);
                }
            })?;
        Ok(Self {
            receiver: Some(receiver),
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

fn stdin_pump_loop(sender: SyncSender<Vec<u8>>, vcpu: cowsh_hv::VcpuHandle, shutdown_rd: RawFd) {
    let mut buffer = [0u8; 4096];
    let mut pollfds = [
        libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: shutdown_rd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        pollfds[0].revents = 0;
        pollfds[1].revents = 0;
        let result = unsafe { libc::poll(pollfds.as_mut_ptr(), 2, -1) };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pollfds[1].revents != 0 {
            break;
        }
        if pollfds[0].revents & (libc::POLLIN | libc::POLLHUP) == 0 {
            continue;
        }
        let read =
            unsafe { libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read > 0 {
            if sender.send(buffer[..read as usize].to_vec()).is_err() {
                break;
            }
            let _ = vcpu.request_exit();
        } else if read == 0 {
            // Send two VEOF (0x04) bytes so both empty and non-newline-terminated
            // canonical serial inputs flush cleanly to EOF.
            if sender.send(vec![0x04, 0x04]).is_ok() {
                let _ = vcpu.request_exit();
            }
            break;
        } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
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
    let env = SAFE_FORWARDED_ENV
        .iter()
        .filter_map(|&key| std::env::var(key).ok().map(|val| format!("{key}={val}")))
        .collect();
    Ok(WakePacket {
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
