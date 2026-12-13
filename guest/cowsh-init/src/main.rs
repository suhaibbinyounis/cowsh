mod protocol;

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};

use protocol::{FREEZE_MAGIC, WakePacket, write_exit};

fn main() {
    let mut control = match OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ttyAMA1")
    {
        Ok(file) => Some(file),
        Err(_) => None,
    };
    if let Err(error) = run(&mut control) {
        let msg = format!("cowsh-init: {error}\n");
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
        poweroff();
    }
}

fn run(control_slot: &mut Option<fs::File>) -> io::Result<()> {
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
    // Default console tty to non-echoing clean line mode BEFORE freezing so piped
    // stdin on `-c` thaws never races with ECHO/ONLCR and `-c` runs avoid extra syscalls.
    let _ = configure_console_tty_fd(console.as_raw_fd(), 1, 0, 0);
    set_default_hostname();

    control.write_all(FREEZE_MAGIC)?;
    control.flush()?;

    let wake = WakePacket::read_from(control)?;
    reseed_kernel_rng(&wake.entropy)?;
    set_clock(wake.unix_sec, wake.unix_nsec)?;
    configure_console_tty_fd(console.as_raw_fd(), wake.mode, wake.rows, wake.cols)?;

    let exit_code = run_payload(&wake, &console)?;
    unsafe {
        let _ = libc::tcdrain(console.as_raw_fd());
    }
    drop(console);
    write_exit(control, exit_code)?;
    unsafe {
        let _ = libc::tcdrain(control.as_raw_fd());
    }
    poweroff();
}

fn mount_pseudo_filesystems() -> io::Result<()> {
    for (target, kind) in [
        ("/proc", "proc"),
        ("/sys", "sysfs"),
        ("/dev", "devtmpfs"),
        ("/tmp", "tmpfs"),
        ("/run", "tmpfs"),
    ] {
        fs::create_dir_all(target)?;
        mount_fs(kind, target, kind, true)?;
    }

    let _ = fs::create_dir_all("/dev/pts");
    let _ = mount_fs("devpts", "/dev/pts", "devpts", false);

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

fn mount_fs(source: &str, target: &str, kind: &str, required: bool) -> io::Result<()> {
    let source_c = CString::new(source).unwrap();
    let target_c = CString::new(target).unwrap();
    let kind_c = CString::new(kind).unwrap();
    let rc = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            kind_c.as_ptr(),
            0,
            std::ptr::null(),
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

fn reseed_kernel_rng(seed: &[u8; 64]) -> io::Result<()> {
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
    let file = OpenOptions::new().write(true).open("/dev/urandom")?;
    const RNDADDENTROPY: libc::Ioctl = 0x4008_5203_u32 as libc::Ioctl;
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), RNDADDENTROPY, &info) };
    if rc != 0 {
        return Err(io::Error::new(
            io::Error::last_os_error().kind(),
            format!("RNDADDENTROPY: {}", io::Error::last_os_error()),
        ));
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

fn configure_console_tty_fd(fd: libc::c_int, mode: u8, rows: u16, cols: u16) -> io::Result<()> {
    if mode == 0 {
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

    if rows > 0 && cols > 0 && (mode == 0 || rows != 24 || cols != 80) {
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

fn run_payload(wake: &WakePacket, console: &fs::File) -> io::Result<i32> {
    let stdin = console.try_clone()?;
    let stdout = console.try_clone()?;
    let stderr = console.try_clone()?;

    let mut command = Command::new("/bin/sh");
    if wake.mode == 0 {
        command.arg("-i");
    } else {
        command.arg("-c").arg(&wake.command);
    }
    command
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    command.env_clear();
    command.env("PATH", "/bin:/sbin:/usr/bin:/usr/sbin");
    command.env("HOME", "/root");
    command.env("USER", "root");
    command.env("SHELL", "/bin/sh");
    command.env("TMPDIR", "/tmp");
    for entry in &wake.env {
        if let Some((key, value)) = entry.split_once('=')
            && !matches!(key, "PATH" | "HOME" | "USER" | "SHELL" | "TMPDIR")
            && !key.is_empty()
            && !key.contains('=')
        {
            command.env(key, value);
        }
    }

    let interactive = wake.mode == 0;
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 1) < 0 && interactive {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let status = command.status()?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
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
