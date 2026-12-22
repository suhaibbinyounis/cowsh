mod protocol;
mod wayland;

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering, fence};
use std::time::{Duration, Instant};

use protocol::{
    FREEZE_MAGIC, MAILBOX_DOORBELL, MAILBOX_EXIT_DOORBELL, MAILBOX_MAGIC, MAILBOX_WAKE_OFFSET,
    VS_FRAME_EXIT, VS_FRAME_GUI_H2C, VS_FRAME_RESIZE, VS_FRAME_SIGNAL, VS_FRAME_STDERR,
    VS_FRAME_STDIN, VS_FRAME_STDIN_EOF, VS_FRAME_STDOUT, VS_FRAME_WAKE, VSOCK_CONTROL_PORT,
    VSOCK_MAGIC, VsockStreamDecoder, WakePacket, encode_exit, read_vsock_frame_blocking,
    write_exit, write_vsock_frame_fd,
};

fn main() {
    let mut control = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ttyAMA1")
        .ok();
    let mut vsock_conn: Option<OwnedFd> = None;
    let mut disk_mode = DiskMode::None;
    if let Err(error) = run(&mut control, &mut vsock_conn, &mut disk_mode) {
        let msg = format!("cowsh-init: {error}\n");
        let mut reported = false;
        if let Some(ref conn) = vsock_conn {
            let err_ok =
                write_vsock_frame_fd(conn.as_raw_fd(), VS_FRAME_STDERR, msg.as_bytes()).is_ok();
            let exit_ok =
                write_vsock_frame_fd(conn.as_raw_fd(), VS_FRAME_EXIT, &1i32.to_le_bytes()).is_ok();
            unsafe {
                let _ = libc::shutdown(conn.as_raw_fd(), libc::SHUT_WR);
            }
            if err_ok && exit_ok {
                drain_vsock_until_eof(conn.as_raw_fd());
                reported = true;
            }
        }
        if !reported {
            if let Ok(mut con) = OpenOptions::new().write(true).open("/dev/ttyAMA0") {
                let _ = con.write_all(msg.as_bytes());
                unsafe {
                    let _ = libc::tcdrain(con.as_raw_fd());
                }
            } else {
                eprint!("{msg}");
            }
            if let Some(ctl) = &mut control {
                let _ = write_exit(ctl, 1);
                unsafe {
                    let _ = libc::tcdrain(ctl.as_raw_fd());
                }
            }
        }
        if disk_mode != DiskMode::None {
            teardown_block_disk(disk_mode);
        } else {
            unsafe {
                libc::sync();
            }
        }
        poweroff();
    }
}

fn run(
    control_slot: &mut Option<fs::File>,
    vsock_slot: &mut Option<OwnedFd>,
    disk_mode_slot: &mut DiskMode,
) -> io::Result<()> {
    mount_pseudo_filesystems()?;
    install_busybox_applets()?;

    if control_slot.is_none() {
        *control_slot = Some(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/ttyAMA1")?,
        );
    }
    let control = control_slot
        .as_mut()
        .ok_or_else(|| io::Error::other("control UART missing"))?;
    set_raw_tty(control.as_raw_fd())?;
    let console = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ttyAMA0")?;
    let urandom = OpenOptions::new().write(true).open("/dev/urandom")?;
    let mailbox = GuestMailbox::allocate();
    // Default console tty to non-echoing clean line mode BEFORE freezing so piped
    // stdin on `-c` thaws never races with ECHO/ONLCR and `-c` runs avoid extra syscalls.
    let _ = configure_console_tty_fd(console.as_raw_fd(), 1, 0, 0);
    set_default_hostname();
    bring_up_loopback();
    let disk_mode = setup_block_disk()?;
    *disk_mode_slot = disk_mode;
    let vsock_listener = open_vsock_listener();

    if vsock_listener.is_some() {
        control.write_all(VSOCK_MAGIC)?;
    }
    if let Some(ref mb) = mailbox {
        let mut msg = [0u8; 16];
        msg[..8].copy_from_slice(MAILBOX_MAGIC);
        msg[8..16].copy_from_slice(&mb.ipa.to_le_bytes());
        control.write_all(&msg)?;
    }
    if disk_mode != DiskMode::None {
        unsafe {
            libc::sync();
        }
    }
    let mut console = Some(console);
    if let Some(listener) = vsock_listener {
        // Install SIGCHLD self-pipe once before freezing so thawed runs avoid
        // per-wake pipe2 + fcntl + sigaction syscalls.
        let sigchld = SigchldWatcher::install()?;
        let mut net_was_up = false;
        loop {
            reap_zombies();
            control.write_all(FREEZE_MAGIC)?;
            control.flush()?;

            let conn = accept_vsock(listener.as_raw_fd())?;
            *vsock_slot = Some(conn);
            let conn_fd = vsock_slot.as_ref().unwrap().as_raw_fd();
            let (kind, payload) = read_vsock_frame_blocking(conn_fd)?;
            if kind != VS_FRAME_WAKE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected VS_FRAME_WAKE (1), got frame kind {kind}"),
                ));
            }
            let wake = WakePacket::decode_slice(&payload)?;
            reseed_kernel_rng(&urandom, &wake.entropy)?;
            set_clock(wake.unix_sec, wake.unix_nsec)?;
            if wake.net || net_was_up {
                configure_guest_networking(wake.net, disk_mode)?;
                net_was_up = wake.net;
            }
            let warm_setup = is_warm_setup_mode(wake.mode);
            if !warm_setup {
                console.take();
            }
            let exit_code = run_payload_vsock(&wake, conn_fd, sigchld.rd.as_raw_fd(), disk_mode)?;
            if !warm_setup || exit_code != 0 {
                teardown_block_disk(disk_mode);
                *disk_mode_slot = DiskMode::None;
            }
            write_vsock_frame_fd(conn_fd, VS_FRAME_EXIT, &exit_code.to_le_bytes())?;
            unsafe {
                let _ = libc::shutdown(conn_fd, libc::SHUT_WR);
            }
            drain_vsock_until_eof(conn_fd);
            *vsock_slot = None;
            if !warm_setup || exit_code != 0 {
                drop(listener);
                poweroff();
            }
            if disk_mode != DiskMode::None {
                unsafe {
                    libc::sync();
                }
            }
        }
    }

    let console = console.expect("console open for PL011 fallback");
    control.write_all(FREEZE_MAGIC)?;
    control.flush()?;

    let mut doorbell = [0u8; 1];
    control.read_exact(&mut doorbell)?;
    let (wake, used_mailbox) = if doorbell[0] == MAILBOX_DOORBELL
        && let Some(ref mb) = mailbox
    {
        fence(Ordering::Acquire);
        (WakePacket::decode_slice(mb.wake_slice())?, true)
    } else {
        (
            WakePacket::read_from_with_first(control, doorbell[0])?,
            false,
        )
    };
    reseed_kernel_rng(&urandom, &wake.entropy)?;
    set_clock(wake.unix_sec, wake.unix_nsec)?;
    configure_guest_networking(wake.net, disk_mode)?;
    configure_console_tty_fd(console.as_raw_fd(), wake.mode, wake.rows, wake.cols)?;

    let exit_code = run_payload(&wake, &console, disk_mode)?;
    teardown_block_disk(disk_mode);
    *disk_mode_slot = DiskMode::None;
    unsafe {
        let _ = libc::tcdrain(console.as_raw_fd());
    }
    drop(console);
    if used_mailbox && let Some(ref mb) = mailbox {
        mb.write_exit_packet(encode_exit(exit_code));
        // Signal host control sink with 1 byte so ttyAMA0 is muted before kernel `reboot: Power down`.
        let _ = control.write_all(&[MAILBOX_EXIT_DOORBELL]);
        let _ = control.flush();
    } else {
        write_exit(control, exit_code)?;
        unsafe {
            let _ = libc::tcdrain(control.as_raw_fd());
        }
    }
    poweroff();
}

struct MmapGuard {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Drop for MmapGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let _ = libc::munmap(self.ptr, self.len);
            }
        }
    }
}

struct GuestMailbox {
    ptr: *mut u8,
    size: usize,
    ipa: u64,
}

impl GuestMailbox {
    fn allocate() -> Option<Self> {
        let raw_ps = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if raw_ps != 4096 {
            return None;
        }
        let page_size = (raw_ps as usize).min(4096);
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let mut guard = MmapGuard {
            ptr,
            len: page_size,
        };
        let byte_ptr = ptr.cast::<u8>();
        if unsafe { libc::mlock(ptr, page_size) } != 0 {
            return None;
        }
        unsafe {
            std::ptr::write_volatile(byte_ptr, 0);
        }
        let vaddr = byte_ptr as u64;
        let pagemap_off = (vaddr / page_size as u64).checked_mul(8)?;
        let mut pagemap = fs::File::open("/proc/self/pagemap").ok()?;
        pagemap.seek(SeekFrom::Start(pagemap_off)).ok()?;
        let mut raw = [0u8; 8];
        pagemap.read_exact(&mut raw).ok()?;
        let entry = u64::from_le_bytes(raw);
        let present = (entry >> 63) != 0;
        let pfn = entry & ((1u64 << 55) - 1);
        let ipa = present.then(|| pfn.checked_mul(page_size as u64))??;
        if pfn == 0 || ipa == 0 {
            return None;
        }
        guard.ptr = std::ptr::null_mut();
        Some(Self {
            ptr: byte_ptr,
            size: page_size,
            ipa,
        })
    }

    fn wake_slice(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                self.ptr.add(MAILBOX_WAKE_OFFSET),
                self.size.saturating_sub(MAILBOX_WAKE_OFFSET),
            )
        }
    }

    fn write_exit_packet(&self, bytes: [u8; 16]) {
        unsafe {
            for (i, &b) in bytes.iter().enumerate() {
                std::ptr::write_volatile(self.ptr.add(i), b);
            }
        }
        fence(Ordering::Release);
    }
}

impl Drop for GuestMailbox {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::munmap(self.ptr.cast(), self.size);
        }
    }
}

fn mount_pseudo_filesystems() -> io::Result<()> {
    for (target, kind, flags, data) in [
        ("/proc", "proc", 0, None),
        ("/sys", "sysfs", 0, None),
        ("/dev", "devtmpfs", 0, None),
        (
            "/tmp",
            "tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
            Some("mode=1777"),
        ),
        (
            "/run",
            "tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
            Some("mode=0755"),
        ),
    ] {
        fs::create_dir_all(target)?;
        mount_fs_opts(kind, target, kind, flags, data, true)?;
    }

    let _ = fs::create_dir_all("/dev/pts");
    let _ = mount_fs_opts(
        "devpts",
        "/dev/pts",
        "devpts",
        0,
        Some("gid=5,mode=620,ptmxmode=0666"),
        false,
    );
    let _ = fs::create_dir_all("/dev/shm");
    let _ = mount_fs_opts(
        "tmpfs",
        "/dev/shm",
        "tmpfs",
        libc::MS_NOSUID | libc::MS_NODEV,
        Some("mode=1777"),
        false,
    );

    for (target, link) in [
        ("/proc/self/fd", "/dev/fd"),
        ("/proc/self/fd/0", "/dev/stdin"),
        ("/proc/self/fd/1", "/dev/stdout"),
        ("/proc/self/fd/2", "/dev/stderr"),
    ] {
        if !Path::new(link).exists() {
            let _ = symlink(target, link);
        }
    }
    Ok(())
}

fn mount_fs_flags(
    source: &str,
    target: &str,
    kind: &str,
    flags: libc::c_ulong,
    required: bool,
) -> io::Result<()> {
    mount_fs_opts(source, target, kind, flags, None, required)
}

fn mount_fs_opts(
    source: &str,
    target: &str,
    kind: &str,
    flags: libc::c_ulong,
    data: Option<&str>,
    required: bool,
) -> io::Result<()> {
    let source_c = CString::new(source).unwrap();
    let target_c = CString::new(target).unwrap();
    let kind_c = CString::new(kind).unwrap();
    let data_c = data.map(|d| CString::new(d).unwrap());
    let data_ptr = data_c
        .as_ref()
        .map_or(std::ptr::null(), |c| c.as_ptr().cast::<libc::c_void>());
    let rc = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            kind_c.as_ptr(),
            flags,
            data_ptr,
        )
    };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EBUSY) && required {
            return Err(io::Error::new(
                error.kind(),
                format!("mount {kind} on {target}: {error}"),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskMode {
    None,
    DataMount,
    ChrootRootfs,
}

fn ensure_vda_node() -> io::Result<()> {
    if Path::new("/dev/vda").exists() {
        return Ok(());
    }
    let raw = fs::read_to_string("/sys/block/vda/dev")?;
    let (maj_s, min_s) = raw
        .trim()
        .split_once(':')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid /sys/block/vda/dev"))?;
    let maj: u32 = maj_s
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid vda major"))?;
    let min: u32 = min_s
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid vda minor"))?;
    let dev = libc::makedev(maj, min);
    if unsafe { libc::mknod(c"/dev/vda".as_ptr(), libc::S_IFBLK | 0o600, dev) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    Ok(())
}

fn setup_block_disk() -> io::Result<DiskMode> {
    if !Path::new("/sys/block/vda/size").exists() {
        return Ok(DiskMode::None);
    }
    ensure_vda_node()?;
    fs::create_dir_all("/mnt")?;
    if mount_fs_flags("/dev/vda", "/mnt", "ext4", 0, true).is_err() {
        mount_fs_flags("/dev/vda", "/mnt", "ext2", 0, true)?;
    }

    let has_shell = Path::new("/mnt/bin/sh").exists() || Path::new("/mnt/usr/bin/sh").exists();
    let has_etc = fs::symlink_metadata("/mnt/etc").is_ok_and(|m| m.file_type().is_dir());
    let has_sys_dirs = Path::new("/mnt/usr").is_dir()
        || Path::new("/mnt/lib").is_dir()
        || Path::new("/mnt/sbin").is_dir();
    if has_shell && has_etc && has_sys_dirs {
        for sub in ["/proc", "/sys", "/dev", "/dev/pts", "/dev/shm", "/run"] {
            let dst = format!("/mnt{sub}");
            fs::create_dir_all(&dst)?;
            mount_fs_flags(sub, &dst, "bind", libc::MS_BIND, sub != "/dev/shm")?;
        }
        let mnt_tmp = Path::new("/mnt/tmp");
        if !mnt_tmp.exists() {
            fs::create_dir_all(mnt_tmp)?;
            unsafe {
                let _ = libc::chmod(c"/mnt/tmp".as_ptr(), 0o1777);
            }
        }
        let mnt_hosts = Path::new("/mnt/etc/hosts");
        ensure_hosts_contains_cowsh(mnt_hosts);
        Ok(DiskMode::ChrootRootfs)
    } else {
        if !Path::new("/workspace").exists() {
            let _ = symlink("/mnt", "/workspace");
        }
        Ok(DiskMode::DataMount)
    }
}

const MAX_HOSTS_FILE_BYTES: u64 = 64 * 1024;

fn write_non_symlink_file(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && let Ok(meta) = fs::symlink_metadata(parent)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing to write through symlink dir {}", parent.display()),
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    file.write_all(content)
}

fn ensure_hosts_contains_cowsh(hosts: &Path) {
    let mut existing = Vec::new();
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(hosts)
    {
        Ok(file) => {
            let Ok(meta) = file.metadata() else {
                return;
            };
            if !meta.file_type().is_file() || meta.len() > MAX_HOSTS_FILE_BYTES {
                return;
            }
            if file
                .take(MAX_HOSTS_FILE_BYTES)
                .read_to_end(&mut existing)
                .is_err()
            {
                return;
            }
            if existing.is_empty() {
                let _ =
                    write_non_symlink_file(hosts, b"127.0.0.1 localhost cowsh\n::1 localhost\n");
                return;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let _ = write_non_symlink_file(hosts, b"127.0.0.1 localhost cowsh\n::1 localhost\n");
            return;
        }
        Err(_) => return,
    }
    let text = String::from_utf8_lossy(&existing);
    let has_cowsh = text.lines().any(|line| {
        line.split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .any(|tok| tok == "cowsh")
    });
    if has_cowsh {
        return;
    }
    if !existing.ends_with(b"\n") {
        existing.push(b'\n');
    }
    existing.extend_from_slice(b"127.0.0.1 cowsh\n");
    let _ = write_non_symlink_file(hosts, &existing);
}

fn teardown_block_disk(mode: DiskMode) {
    if mode == DiskMode::None {
        return;
    }
    unsafe {
        libc::sync();
    }
    if mode == DiskMode::ChrootRootfs {
        for sub in [
            "/mnt/run",
            "/mnt/dev/shm",
            "/mnt/dev/pts",
            "/mnt/dev",
            "/mnt/sys",
            "/mnt/proc",
        ] {
            if let Ok(c_path) = CString::new(sub) {
                unsafe {
                    if libc::umount(c_path.as_ptr()) != 0 {
                        let _ = libc::umount2(c_path.as_ptr(), libc::MNT_DETACH);
                    }
                }
            }
        }
    }
    unsafe {
        if libc::umount(c"/mnt".as_ptr()) != 0 {
            let _ = libc::umount2(c"/mnt".as_ptr(), libc::MNT_DETACH);
        }
        libc::sync();
    }
}

fn install_busybox_applets() -> io::Result<()> {
    if Path::new("/bin/uname").exists() {
        return Ok(());
    }
    if Path::new("/bin/busybox").is_file() {
        let status = Command::new("/bin/busybox")
            .args(["--install", "-s"])
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "/bin/busybox --install -s failed with {status}"
            )));
        }
    }
    Ok(())
}

fn set_default_hostname() {
    let name = b"cowsh";
    unsafe {
        let _ = libc::sethostname(name.as_ptr().cast(), name.len());
    }
}

fn set_raw_tty(fd: libc::c_int) -> io::Result<()> {
    let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        libc::cfmakeraw(&mut termios);
    }
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn reseed_kernel_rng(urandom: &fs::File, seed: &[u8; 64]) -> io::Result<()> {
    #[repr(C)]
    struct RandPoolInfo {
        entropy_count: i32,
        buf_size: i32,
        entropy: [u8; 64],
    }
    let info = RandPoolInfo {
        entropy_count: 512,
        buf_size: seed.len() as i32,
        entropy: *seed,
    };
    const RNDADDENTROPY: libc::Ioctl = 0x4008_5203_u32 as libc::Ioctl;
    let rc = unsafe { libc::ioctl(urandom.as_raw_fd(), RNDADDENTROPY, &info) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        return Err(io::Error::new(err.kind(), format!("RNDADDENTROPY: {err}")));
    }
    Ok(())
}

fn set_clock(seconds: i64, nanoseconds: u32) -> io::Result<()> {
    let ts = libc::timespec {
        tv_sec: seconds,
        tv_nsec: nanoseconds as libc::c_long,
    };
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

const fn is_interactive_mode(mode: u8) -> bool {
    matches!(mode, 0 | 2)
}

const fn is_warm_setup_mode(mode: u8) -> bool {
    matches!(mode, 2 | 3)
}

fn reap_zombies() {
    loop {
        let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
    }
}

fn inet_sockaddr(octets: [u8; 4]) -> libc::sockaddr {
    let sin = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(octets),
        },
        sin_zero: [0; 8],
    };
    unsafe { std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(sin) }
}

fn make_ifreq(ifname: &str) -> libc::ifreq {
    let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
    let bytes = ifname.as_bytes();
    let copy_len = bytes.len().min(libc::IFNAMSIZ.saturating_sub(1));
    for (dst, &b) in ifr.ifr_name[..copy_len].iter_mut().zip(&bytes[..copy_len]) {
        *dst = b as libc::c_char;
    }
    ifr
}

fn set_if_up(sock: RawFd, ifname: &str, up: bool) -> io::Result<()> {
    let mut ifr = make_ifreq(ifname);
    if unsafe { libc::ioctl(sock, libc::SIOCGIFFLAGS as _, &raw mut ifr) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = unsafe { ifr.ifr_ifru.ifru_flags };
    let want = if up {
        flags | ((libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short)
    } else {
        flags & !((libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short)
    };
    if want != flags {
        ifr.ifr_ifru.ifru_flags = want;
        if unsafe { libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &raw mut ifr) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn set_if_ipv4(sock: RawFd, ifname: &str, ip: [u8; 4], mask: [u8; 4]) -> io::Result<()> {
    let mut ifr_addr = make_ifreq(ifname);
    ifr_addr.ifr_ifru.ifru_addr = inet_sockaddr(ip);
    if unsafe { libc::ioctl(sock, libc::SIOCSIFADDR as _, &raw mut ifr_addr) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut ifr_mask = make_ifreq(ifname);
    ifr_mask.ifr_ifru.ifru_netmask = inet_sockaddr(mask);
    if unsafe { libc::ioctl(sock, libc::SIOCSIFNETMASK as _, &raw mut ifr_mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn add_default_gateway(sock: RawFd, ifname: &str, gateway: [u8; 4]) -> io::Result<()> {
    let dev_c = std::ffi::CString::new(ifname)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = inet_sockaddr([0, 0, 0, 0]);
    route.rt_genmask = inet_sockaddr([0, 0, 0, 0]);
    route.rt_gateway = inet_sockaddr(gateway);
    route.rt_flags = (libc::RTF_UP | libc::RTF_GATEWAY) as libc::c_ushort;
    route.rt_dev = dev_c.as_ptr().cast_mut();
    if unsafe { libc::ioctl(sock, libc::SIOCADDRT as _, &raw mut route) } < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(err);
        }
    }
    Ok(())
}

fn delete_default_gateway(sock: RawFd, ifname: &str, gateway: [u8; 4]) {
    let Ok(dev_c) = std::ffi::CString::new(ifname) else {
        return;
    };
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = inet_sockaddr([0, 0, 0, 0]);
    route.rt_genmask = inet_sockaddr([0, 0, 0, 0]);
    route.rt_gateway = inet_sockaddr(gateway);
    route.rt_flags = (libc::RTF_UP | libc::RTF_GATEWAY) as libc::c_ushort;
    route.rt_dev = dev_c.as_ptr().cast_mut();
    unsafe {
        let _ = libc::ioctl(sock, libc::SIOCDELRT as _, &raw mut route);
    }
}

fn bring_up_loopback() {
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if sock >= 0 {
        let _guard = unsafe { OwnedFd::from_raw_fd(sock) };
        let _ = set_if_up(sock, "lo", true);
    }
}

fn configure_guest_networking(enable: bool, disk_mode: DiskMode) -> io::Result<()> {
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if sock < 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = unsafe { OwnedFd::from_raw_fd(sock) };
    let resolv_path = if disk_mode == DiskMode::ChrootRootfs {
        Path::new("/mnt/etc/resolv.conf")
    } else {
        Path::new("/etc/resolv.conf")
    };
    if enable {
        if Path::new("/sys/class/net/eth0").exists() {
            set_if_up(sock, "eth0", true)?;
            set_if_ipv4(sock, "eth0", [10, 0, 2, 15], [255, 255, 255, 0])?;
            add_default_gateway(sock, "eth0", [10, 0, 2, 2])?;
            if let Some(parent) = resolv_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            write_non_symlink_file(resolv_path, b"nameserver 10.0.2.3\n")?;
        }
    } else {
        if Path::new("/sys/class/net/eth0").exists() {
            delete_default_gateway(sock, "eth0", [10, 0, 2, 2]);
            let _ = set_if_ipv4(sock, "eth0", [0, 0, 0, 0], [0, 0, 0, 0]);
            let _ = set_if_up(sock, "eth0", false);
        }
        if let Ok(meta) = fs::symlink_metadata(resolv_path)
            && meta.file_type().is_file()
        {
            let _ = fs::remove_file(resolv_path);
        }
    }
    Ok(())
}

fn configure_console_tty_fd(fd: libc::c_int, mode: u8, rows: u16, cols: u16) -> io::Result<()> {
    if is_interactive_mode(mode) {
        let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut termios) } == 0 {
            termios.c_iflag |= libc::ICRNL | libc::IXON;
            termios.c_oflag |= libc::OPOST | libc::ONLCR;
            termios.c_lflag |= libc::ICANON | libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ISIG;
            unsafe {
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &termios);
            }
        }
    } else if rows == 0 && cols == 0 {
        // Pre-freeze setup only: configure clean non-echoing line discipline once.
        let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut termios) } == 0 {
            termios.c_iflag &= !(libc::ICRNL | libc::INLCR | libc::IGNCR | libc::IXON);
            termios.c_oflag &= !(libc::OPOST | libc::ONLCR);
            termios.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ECHOE | libc::ECHOK);
            termios.c_lflag |= libc::ICANON | libc::ISIG;
            unsafe {
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &termios);
            }
        }
    }

    if rows > 0 && cols > 0 && (is_interactive_mode(mode) || rows != 24 || cols != 80) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn shell_program_for(disk_mode: DiskMode, interactive: bool) -> &'static str {
    if disk_mode == DiskMode::ChrootRootfs {
        if interactive {
            for (host_check, guest_path) in [
                ("/mnt/bin/bash", "/bin/bash"),
                ("/mnt/usr/bin/bash", "/usr/bin/bash"),
                ("/mnt/bin/ash", "/bin/ash"),
                ("/mnt/usr/bin/ash", "/usr/bin/ash"),
            ] {
                if Path::new(host_check).exists() {
                    return guest_path;
                }
            }
        }
        if !Path::new("/mnt/bin/sh").exists() && Path::new("/mnt/usr/bin/sh").exists() {
            return "/usr/bin/sh";
        }
    }
    "/bin/sh"
}

unsafe fn prepare_child_session(interactive: bool, chroot_rootfs: bool) -> io::Result<()> {
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    if interactive && unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 1) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if chroot_rootfs {
        if unsafe { libc::chroot(c"/mnt".as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::chdir(c"/root".as_ptr()) } != 0
            && unsafe { libc::chdir(c"/".as_ptr()) } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn apply_command_env(command: &mut Command, wake: &WakePacket, disk_mode: DiskMode, shell: &str) {
    command.env_clear();
    let default_path = if disk_mode == DiskMode::ChrootRootfs {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/games:/usr/games"
    } else {
        "/bin:/sbin:/usr/bin:/usr/sbin"
    };
    command.env("PATH", default_path);
    command.env("HOME", "/root");
    command.env("USER", "root");
    command.env("SHELL", shell);
    command.env("TMPDIR", "/tmp");
    let mut has_term = false;
    let mut has_lang = false;
    let mut has_lc_all = false;
    let mut has_debian_frontend = false;
    for entry in &wake.env {
        if let Some((key, value)) = entry.split_once('=')
            && !matches!(key, "PATH" | "HOME" | "USER" | "SHELL" | "TMPDIR")
            && !key.is_empty()
            && !key.contains('=')
        {
            if key == "TERM" {
                has_term = true;
            } else if key == "DEBIAN_FRONTEND" {
                has_debian_frontend = true;
            } else if disk_mode == DiskMode::ChrootRootfs && matches!(key, "LANG" | "LC_ALL") {
                // Minimal OCI distro images rarely ship host-specific locales (e.g. macOS
                // en_IN.UTF-8), which triggers perl/dpkg locale warnings. Normalize unknown
                // locales to C.UTF-8 while preserving explicit C / POSIX / C.UTF-8 values.
                let safe_locale = if matches!(value, "C" | "POSIX" | "C.UTF-8" | "C.utf8") {
                    value
                } else {
                    "C.UTF-8"
                };
                if key == "LANG" {
                    has_lang = true;
                } else {
                    has_lc_all = true;
                }
                command.env(key, safe_locale);
                continue;
            } else if key == "LANG" {
                has_lang = true;
            } else if key == "LC_ALL" {
                has_lc_all = true;
            }
            command.env(key, value);
        }
    }
    if !has_term {
        command.env("TERM", "xterm-256color");
    }
    if disk_mode == DiskMode::ChrootRootfs {
        if !has_lang {
            command.env("LANG", "C.UTF-8");
        }
        if !has_lc_all {
            command.env("LC_ALL", "C.UTF-8");
        }
        if !is_interactive_mode(wake.mode) && !has_debian_frontend {
            command.env("DEBIAN_FRONTEND", "noninteractive");
        }
    }
}

fn exit_status_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

fn run_payload(wake: &WakePacket, console: &fs::File, disk_mode: DiskMode) -> io::Result<i32> {
    let stdin = console.try_clone()?;
    let stdout = console.try_clone()?;
    let stderr = console.try_clone()?;

    let interactive = is_interactive_mode(wake.mode);
    let shell = shell_program_for(disk_mode, interactive);
    let mut command = Command::new(shell);
    if interactive {
        command.arg("-i");
    } else {
        command.arg("-c").arg(&wake.command);
    }
    command
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    apply_command_env(&mut command, wake, disk_mode, shell);
    let chroot_rootfs = disk_mode == DiskMode::ChrootRootfs;
    unsafe {
        command.pre_exec(move || prepare_child_session(interactive, chroot_rootfs));
    }
    Ok(exit_status_code(command.status()?))
}

static SIGCHLD_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

extern "C" fn sigchld_handler(_: libc::c_int) {
    unsafe {
        let errno_ptr = libc::__errno_location();
        let saved = *errno_ptr;
        let fd = SIGCHLD_PIPE_WR.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = [1u8];
            let _ = libc::write(fd, byte.as_ptr().cast(), 1);
        }
        *errno_ptr = saved;
    }
}

struct SigchldWatcher {
    rd: OwnedFd,
    _wr: OwnedFd,
}

impl SigchldWatcher {
    fn install() -> io::Result<Self> {
        let (rd, wr) = make_pipe_cloexec(true, true)?;
        SIGCHLD_PIPE_WR.store(wr.as_raw_fd(), Ordering::SeqCst);
        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = sigchld_handler as *const () as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
        if unsafe { libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut()) } != 0 {
            SIGCHLD_PIPE_WR.store(-1, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
        Ok(Self { rd, _wr: wr })
    }
}

impl Drop for SigchldWatcher {
    fn drop(&mut self) {
        SIGCHLD_PIPE_WR.store(-1, Ordering::SeqCst);
        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = libc::SIG_DFL;
        unsafe {
            let _ = libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
        }
    }
}

fn open_vsock_listener() -> Option<OwnedFd> {
    let raw = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_port = VSOCK_CONTROL_PORT;
    addr.svm_cid = libc::VMADDR_CID_ANY;
    let bind_rc = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const addr).cast(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    };
    if bind_rc != 0 {
        return None;
    }
    if unsafe { libc::listen(fd.as_raw_fd(), 4) } != 0 {
        return None;
    }
    Some(fd)
}

fn accept_vsock(listener_fd: RawFd) -> io::Result<OwnedFd> {
    loop {
        let mut peer: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        let mut peer_len = std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t;
        let raw = unsafe {
            libc::accept4(
                listener_fd,
                (&raw mut peer).cast(),
                &mut peer_len,
                libc::SOCK_CLOEXEC,
            )
        };
        if raw >= 0 {
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if (peer_len as usize) < std::mem::size_of::<libc::sockaddr_vm>()
                || peer.svm_family != libc::AF_VSOCK as libc::sa_family_t
                || peer.svm_cid != libc::VMADDR_CID_HOST
            {
                // Reject non-host vsock peers immediately and keep waiting.
                continue;
            }
            return Ok(fd);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

fn drain_vsock_until_eof(conn_fd: RawFd) {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut buf = [0u8; 64];
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        let timeout_ms = rem.as_millis().clamp(1, 2000) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: conn_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if prc == 0 {
            break;
        }
        if prc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let rc = unsafe { libc::read(conn_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if rc <= 0 {
            if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
    }
}

fn set_nonblock(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn make_pipe_cloexec(read_nonblock: bool, write_nonblock: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    if read_nonblock {
        set_nonblock(rd.as_raw_fd())?;
    }
    if write_nonblock {
        set_nonblock(wr.as_raw_fd())?;
    }
    Ok((rd, wr))
}

fn set_winsize(fd: RawFd, rows: u16, cols: u16) {
    if rows == 0 || cols == 0 {
        return;
    }
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        let _ = libc::ioctl(fd, libc::TIOCSWINSZ, &ws);
    }
}

fn open_pty_pair(rows: u16, cols: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    let raw_master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if raw_master < 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { OwnedFd::from_raw_fd(raw_master) };
    if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let slave_name_ptr = unsafe { libc::ptsname(master.as_raw_fd()) };
    if slave_name_ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let raw_slave = unsafe {
        libc::open(
            slave_name_ptr,
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if raw_slave < 0 {
        return Err(io::Error::last_os_error());
    }
    let slave = unsafe { OwnedFd::from_raw_fd(raw_slave) };
    set_nonblock(master.as_raw_fd())?;
    set_winsize(master.as_raw_fd(), rows, cols);
    Ok((master, slave))
}

fn run_payload_vsock(
    wake: &WakePacket,
    conn_fd: RawFd,
    sigchld_rd: RawFd,
    disk_mode: DiskMode,
) -> io::Result<i32> {
    drain_nonblock_pipe(sigchld_rd);
    let interactive = is_interactive_mode(wake.mode);
    let warm_setup = is_warm_setup_mode(wake.mode);
    let chroot_rootfs = disk_mode == DiskMode::ChrootRootfs;
    let wayland = if wake.gui {
        Some(wayland::WaylandServer::start(chroot_rootfs)?)
    } else {
        None
    };

    let shell = shell_program_for(disk_mode, interactive);
    let mut command = Command::new(shell);
    if interactive {
        command.arg("-i");
    } else {
        command.arg("-c").arg(&wake.command);
    }
    apply_command_env(&mut command, wake, disk_mode, shell);
    if let Some(ref wl) = wayland {
        command.env("XDG_RUNTIME_DIR", wayland::WAYLAND_RUNTIME_DIR);
        command.env("WAYLAND_DISPLAY", wayland::WAYLAND_SOCKET_NAME);
        command.env("QT_QPA_PLATFORM", "wayland;xcb");
        command.env("GDK_BACKEND", "wayland,x11");
        command.env("SDL_VIDEODRIVER", "wayland,x11");
        command.env("MOZ_ENABLE_WAYLAND", "1");
        command.env("ELECTRON_OZONE_PLATFORM_HINT", "auto");
        command.env("LIBGL_ALWAYS_SOFTWARE", "1");
        command.env("GALLIUM_DRIVER", "llvmpipe");
        command.env("GSK_RENDERER", "cairo");
        command.env("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        if let Some(disp) = wl.x11_display() {
            command.env("DISPLAY", disp);
        }
        if let Some(auth) = wl.x11_auth() {
            command.env("XAUTHORITY", auth);
        }
    }

    if interactive {
        let (master, slave) = open_pty_pair(wake.rows, wake.cols)?;
        let s_in = slave.try_clone()?;
        let s_out = slave.try_clone()?;
        let s_err = slave;
        command
            .stdin(Stdio::from(s_in))
            .stdout(Stdio::from(s_out))
            .stderr(Stdio::from(s_err));
        unsafe {
            command.pre_exec(move || prepare_child_session(true, chroot_rootfs));
        }
        let child = command.spawn()?;
        drop(command);
        let master_fd = master.as_raw_fd();
        pump_vsock_child(
            child,
            conn_fd,
            sigchld_rd,
            None,
            None,
            None,
            Some(master),
            Some(master_fd),
            warm_setup,
            wayland,
        )
    } else {
        let (stdin_rd, stdin_wr) = make_pipe_cloexec(false, true)?;
        let (stdout_rd, stdout_wr) = make_pipe_cloexec(true, false)?;
        let (stderr_rd, stderr_wr) = make_pipe_cloexec(true, false)?;
        command
            .stdin(Stdio::from(stdin_rd))
            .stdout(Stdio::from(stdout_wr))
            .stderr(Stdio::from(stderr_wr));
        unsafe {
            command.pre_exec(move || prepare_child_session(false, chroot_rootfs));
        }
        let child = command.spawn()?;
        drop(command);
        pump_vsock_child(
            child,
            conn_fd,
            sigchld_rd,
            Some(stdin_wr),
            Some(stdout_rd),
            Some(stderr_rd),
            None,
            None,
            warm_setup,
            wayland,
        )
    }
}

const MAX_STDIN_BUF: usize = 1024 * 1024;
const MAX_STDIN_BUF_HARD: usize = 4 * 1024 * 1024;

fn poll_child_and_reap(
    child_pid: libc::pid_t,
    child_status: &mut Option<ExitStatus>,
) -> io::Result<()> {
    loop {
        let mut raw_status: libc::c_int = 0;
        let pid = unsafe { libc::waitpid(-1, &mut raw_status, libc::WNOHANG) };
        if pid == 0 {
            break;
        }
        if pid < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                break;
            }
            return Err(err);
        }
        if pid == child_pid {
            *child_status = Some(ExitStatus::from_raw(raw_status));
        }
        // Other pids are orphaned grandchildren; reaping them here avoids zombie buildup.
    }
    Ok(())
}

fn wait_for_child(child_pid: libc::pid_t) -> io::Result<ExitStatus> {
    loop {
        let mut raw_status: libc::c_int = 0;
        let pid = unsafe { libc::waitpid(child_pid, &mut raw_status, 0) };
        if pid == child_pid {
            return Ok(ExitStatus::from_raw(raw_status));
        }
        if pid < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pump_vsock_child(
    child: Child,
    conn_fd: RawFd,
    sigchld_rd: RawFd,
    mut stdin_wr: Option<OwnedFd>,
    mut stdout_rd: Option<OwnedFd>,
    mut stderr_rd: Option<OwnedFd>,
    mut pty_master: Option<OwnedFd>,
    pty_winsize_fd: Option<RawFd>,
    warm_setup: bool,
    mut wayland: Option<wayland::WaylandServer>,
) -> io::Result<i32> {
    let child_pid = child.id() as libc::pid_t;
    let mut decoder = VsockStreamDecoder::new();
    let mut stdin_buf: VecDeque<u8> = VecDeque::new();
    let mut stdin_eof = false;
    let mut conn_eof = false;
    let mut child_status: Option<ExitStatus> = None;
    poll_child_and_reap(child_pid, &mut child_status)?;

    let mut io_buf = [0u8; 32 * 1024];
    let mut gui_pfds: Vec<libc::pollfd> = Vec::new();
    loop {
        if child_status.is_none() {
            poll_child_and_reap(child_pid, &mut child_status)?;
        }
        let out_closed = stdout_rd.is_none() && pty_master.is_none();
        let err_closed = stderr_rd.is_none();
        if out_closed && err_closed && child_status.is_some() {
            break;
        }

        let stdin_raw = stdin_wr
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .or_else(|| pty_master.as_ref().map(AsRawFd::as_raw_fd));
        let pty_out_raw = pty_master.as_ref().map(AsRawFd::as_raw_fd);
        let stdout_raw = stdout_rd.as_ref().map(AsRawFd::as_raw_fd);
        let stderr_raw = stderr_rd.as_ref().map(AsRawFd::as_raw_fd);
        let stdin_full = stdin_raw.is_some() && stdin_buf.len() >= MAX_STDIN_BUF;

        let base_pfds = [
            libc::pollfd {
                fd: if conn_eof || stdin_full { -1 } else { conn_fd },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sigchld_rd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stdout_raw.or(pty_out_raw).unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stderr_raw.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if !stdin_buf.is_empty() {
                    stdin_raw.unwrap_or(-1)
                } else {
                    -1
                },
                events: libc::POLLOUT,
                revents: 0,
            },
        ];

        let mut poll_timeout_ms = if warm_setup && child_status.is_some() {
            5
        } else {
            -1
        };
        if let Some(wl_timeout) = wayland
            .as_ref()
            .and_then(wayland::WaylandServer::next_poll_timeout_ms)
        {
            poll_timeout_ms = if poll_timeout_ms < 0 {
                wl_timeout
            } else {
                poll_timeout_ms.min(wl_timeout)
            };
        }

        let (conn_revents, sigchld_revents, wl_poll) = if let Some(ref wl) = wayland {
            gui_pfds.clear();
            gui_pfds.extend_from_slice(&base_pfds);
            let wl_indices = wl.register_pollfds(&mut gui_pfds);
            let rc = unsafe {
                libc::poll(
                    gui_pfds.as_mut_ptr(),
                    gui_pfds.len() as libc::nfds_t,
                    poll_timeout_ms,
                )
            };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error());
            }
            (gui_pfds[0].revents, gui_pfds[1].revents, Some(wl_indices))
        } else {
            let mut pfds = base_pfds;
            let rc = unsafe {
                libc::poll(
                    pfds.as_mut_ptr(),
                    pfds.len() as libc::nfds_t,
                    poll_timeout_ms,
                )
            };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error());
            }
            (pfds[0].revents, pfds[1].revents, None)
        };

        if sigchld_revents != 0 {
            drain_nonblock_pipe(sigchld_rd);
            poll_child_and_reap(child_pid, &mut child_status)?;
        }

        if !conn_eof
            && !stdin_full
            && conn_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
        {
            loop {
                if (stdin_wr.is_some() || pty_master.is_some()) && stdin_buf.len() >= MAX_STDIN_BUF
                {
                    break;
                }
                let n = unsafe {
                    libc::recv(
                        conn_fd,
                        io_buf.as_mut_ptr().cast(),
                        io_buf.len(),
                        libc::MSG_DONTWAIT,
                    )
                };
                if n > 0 {
                    decoder.feed(&io_buf[..n as usize], |kind, frame| {
                        match kind {
                            VS_FRAME_STDIN => {
                                if stdin_wr.is_some() || pty_master.is_some() {
                                    if stdin_buf.len().saturating_add(frame.len())
                                        > MAX_STDIN_BUF_HARD
                                    {
                                        return Err(io::Error::new(
                                            io::ErrorKind::InvalidData,
                                            "guest stdin buffer limit exceeded",
                                        ));
                                    }
                                    stdin_buf.try_reserve(frame.len()).map_err(|_| {
                                        io::Error::new(
                                            io::ErrorKind::OutOfMemory,
                                            "guest stdin buffer allocation failed",
                                        )
                                    })?;
                                    stdin_buf.extend(frame);
                                }
                            }
                            VS_FRAME_STDIN_EOF => {
                                stdin_eof = true;
                                if stdin_buf.is_empty() {
                                    stdin_wr.take();
                                }
                            }
                            VS_FRAME_SIGNAL if frame.len() >= 4 => {
                                let sig = i32::from_le_bytes(frame[0..4].try_into().unwrap());
                                if child_status.is_none() && (1..=64).contains(&sig) {
                                    unsafe {
                                        let _ = libc::kill(-child_pid, sig);
                                    }
                                }
                            }
                            VS_FRAME_RESIZE if frame.len() >= 4 => {
                                if let Some(wfd) = pty_winsize_fd {
                                    let rows = u16::from_le_bytes([frame[0], frame[1]]);
                                    let cols = u16::from_le_bytes([frame[2], frame[3]]);
                                    set_winsize(wfd, rows, cols);
                                }
                            }
                            VS_FRAME_GUI_H2C => {
                                if let Some(ref mut wl) = wayland {
                                    wl.handle_h2c_frame(&frame);
                                }
                            }
                            _ => {}
                        }
                        Ok(())
                    })?;
                } else if n == 0 {
                    conn_eof = true;
                    if child_status.is_none() {
                        unsafe {
                            let _ = libc::kill(-child_pid, libc::SIGTERM);
                        }
                    }
                    break;
                } else {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.kind() == io::ErrorKind::WouldBlock {
                        break;
                    }
                    conn_eof = true;
                    if child_status.is_none() {
                        unsafe {
                            let _ = libc::kill(-child_pid, libc::SIGTERM);
                        }
                    }
                    break;
                }
            }
        }

        if let (Some(wl), Some((listener_idx, client_entries, clip_entries))) =
            (wayland.as_mut(), wl_poll)
        {
            wl.service_poll_events(
                &gui_pfds,
                listener_idx,
                &client_entries,
                &clip_entries,
                conn_fd,
            )?;
        }

        if let Some(ref s_fd) = stdin_wr
            .as_ref()
            .map(AsRawFd::as_raw_fd)
            .or_else(|| pty_master.as_ref().map(AsRawFd::as_raw_fd))
            && !stdin_buf.is_empty()
        {
            match write_nonblock_deque(*s_fd, &mut stdin_buf) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {
                    stdin_buf.clear();
                    stdin_wr.take();
                }
                Err(_) => {
                    stdin_buf.clear();
                    stdin_wr.take();
                }
            }
            if stdin_eof && stdin_buf.is_empty() {
                stdin_wr.take();
            }
        } else if stdin_eof && stdin_buf.is_empty() {
            stdin_wr.take();
        }

        if let Some(fd) = stdout_raw {
            if !forward_nonblock_stream(fd, conn_fd, VS_FRAME_STDOUT, &mut io_buf)? {
                stdout_rd.take();
            }
        } else if let Some(fd) = pty_out_raw
            && !forward_nonblock_stream(fd, conn_fd, VS_FRAME_STDOUT, &mut io_buf)?
        {
            pty_master.take();
        }

        if let Some(fd) = stderr_raw
            && !forward_nonblock_stream(fd, conn_fd, VS_FRAME_STDERR, &mut io_buf)?
        {
            stderr_rd.take();
        }
        if warm_setup && child_status.is_some() {
            break;
        }
    }

    let status = match child_status {
        Some(s) => s,
        None => wait_for_child(child_pid)?,
    };
    drop(child);
    Ok(exit_status_code(status))
}

fn drain_nonblock_pipe(fd: RawFd) {
    let mut trash = [0u8; 64];
    loop {
        let rc = unsafe { libc::read(fd, trash.as_mut_ptr().cast(), trash.len()) };
        if rc <= 0 {
            break;
        }
    }
}

fn write_nonblock_deque(fd: RawFd, buf: &mut VecDeque<u8>) -> io::Result<()> {
    while !buf.is_empty() {
        let slice = buf.as_slices().0;
        let rc = unsafe { libc::write(fd, slice.as_ptr().cast(), slice.len()) };
        if rc > 0 {
            buf.drain(..rc as usize);
        } else {
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return Ok(()),
                _ => return Err(err),
            }
        }
    }
    Ok(())
}

fn forward_nonblock_stream(
    src_fd: RawFd,
    conn_fd: RawFd,
    frame_kind: u8,
    buf: &mut [u8],
) -> io::Result<bool> {
    loop {
        let rc = unsafe { libc::read(src_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if rc > 0 {
            write_vsock_frame_fd(conn_fd, frame_kind, &buf[..rc as usize])?;
        } else if rc == 0 {
            return Ok(false);
        } else {
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return Ok(true),
                // Linux PTY master returns EIO once all slave fds are closed.
                _ if err.raw_os_error() == Some(libc::EIO) => return Ok(false),
                _ => return Err(err),
            }
        }
    }
}

fn poweroff() -> ! {
    unsafe {
        let _ = libc::syscall(
            libc::SYS_reboot,
            0xfee1_dead_u32 as libc::c_int,
            672_274_793i32,
            libc::LINUX_REBOOT_CMD_POWER_OFF,
            0usize,
        );
    }
    loop {
        unsafe {
            libc::pause();
        }
    }
}
