use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static HANDLERS_INSTALLED: AtomicBool = AtomicBool::new(false);
static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static RAW_MODE_FD: AtomicI32 = AtomicI32::new(-1);
static mut SIGNAL_ORIGINAL: std::mem::MaybeUninit<libc::termios> = std::mem::MaybeUninit::uninit();

pub struct RawTerminalGuard {
    fd: RawFd,
    original: libc::termios,
    restored: bool,
}

impl RawTerminalGuard {
    pub fn new(fd: RawFd) -> io::Result<Self> {
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        install_cleanup_handlers()?;
        unsafe {
            std::ptr::addr_of_mut!(SIGNAL_ORIGINAL).write(std::mem::MaybeUninit::new(original));
        }
        RAW_MODE_FD.store(fd, Ordering::SeqCst);
        RAW_MODE_ACTIVE.store(true, Ordering::SeqCst);
        let mut raw = original;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd,
            original,
            restored: false,
        })
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        if unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.original) } == 0 {
            RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
            self.restored = true;
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

fn restore_from_global() {
    if RAW_MODE_ACTIVE.swap(false, Ordering::SeqCst) {
        let fd = RAW_MODE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            unsafe {
                libc::tcsetattr(
                    fd,
                    libc::TCSANOW,
                    std::ptr::addr_of!(SIGNAL_ORIGINAL).cast::<libc::termios>(),
                );
            }
        }
    }
}

fn install_cleanup_handlers() -> io::Result<()> {
    if HANDLERS_INSTALLED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_from_global();
        prev_hook(info);
    }));

    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        let previous = unsafe {
            libc::signal(
                signal,
                terminal_signal_handler as *const () as libc::sighandler_t,
            )
        };
        if previous == libc::SIG_ERR {
            HANDLERS_INSTALLED.store(false, Ordering::SeqCst);
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

extern "C" fn terminal_signal_handler(signal: libc::c_int) {
    restore_from_global();
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
        libc::_exit(128 + signal);
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub fn terminal_size(fd: RawFd) -> (u16, u16) {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_row > 0
        && size.ws_col > 0
    {
        (size.ws_row, size.ws_col)
    } else {
        (24, 80)
    }
}
