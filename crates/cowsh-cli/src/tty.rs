use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};

static HANDLERS_INSTALLED: AtomicBool = AtomicBool::new(false);
static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static RAW_MODE_FD: AtomicI32 = AtomicI32::new(-1);
static mut SIGNAL_ORIGINAL: std::mem::MaybeUninit<libc::termios> = std::mem::MaybeUninit::uninit();

static SIG_PIPE_WR: AtomicI32 = AtomicI32::new(-1);
static SIG_FORWARD_COUNT: AtomicUsize = AtomicUsize::new(0);
static WINCH_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

const FORWARDED_SIGNALS: [libc::c_int; 4] =
    [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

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

    for signal in FORWARDED_SIGNALS {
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

extern "C" fn forward_signal_handler(signal: libc::c_int) {
    let pipe_wr = SIG_PIPE_WR.load(Ordering::Relaxed);
    if pipe_wr >= 0 && SIG_FORWARD_COUNT.fetch_add(1, Ordering::SeqCst) == 0 {
        let bytes = signal.to_le_bytes();
        unsafe {
            let _ = libc::write(pipe_wr, bytes.as_ptr().cast(), bytes.len());
        }
        return;
    }
    terminal_signal_handler(signal);
}

extern "C" fn winch_signal_handler(_signal: libc::c_int) {
    let pipe_wr = WINCH_PIPE_WR.load(Ordering::Relaxed);
    if pipe_wr >= 0 {
        let b = [1u8];
        unsafe {
            let _ = libc::write(pipe_wr, b.as_ptr().cast(), 1);
        }
    }
}

fn make_cloexec_pipe(nonblock_wr: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    for fd in [rd.as_raw_fd(), wr.as_raw_fd()] {
        unsafe {
            let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    if nonblock_wr {
        unsafe {
            let flags = libc::fcntl(wr.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(wr.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
    }
    Ok((rd, wr))
}

/// Forwards host termination/interrupt signals and optional `SIGWINCH` window resizes
/// into pipes consumed by the VMM / worker pool.
pub struct GuestSignalForwarder {
    sig_rd: OwnedFd,
    sig_wr: OwnedFd,
    prev_actions: [(libc::c_int, libc::sigaction); 4],
    resize_rd: Option<OwnedFd>,
    winch_stop_wr: Option<OwnedFd>,
    winch_wr: Option<OwnedFd>,
    prev_winch: Option<libc::sigaction>,
    winch_thread: Option<JoinHandle<()>>,
}

impl GuestSignalForwarder {
    pub fn new(enable_winch: bool, tty_fd: RawFd) -> io::Result<Self> {
        let (sig_rd, sig_wr) = make_cloexec_pipe(true)?;
        SIG_FORWARD_COUNT.store(0, Ordering::SeqCst);
        SIG_PIPE_WR.store(sig_wr.as_raw_fd(), Ordering::SeqCst);

        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = forward_signal_handler as *const () as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        unsafe {
            libc::sigemptyset(&mut sa.sa_mask);
        }
        let mut prev_actions = [(0, unsafe { std::mem::zeroed::<libc::sigaction>() }); 4];
        for (slot, &sig) in prev_actions.iter_mut().zip(&FORWARDED_SIGNALS) {
            let mut prev = unsafe { std::mem::zeroed::<libc::sigaction>() };
            if unsafe { libc::sigaction(sig, &sa, &mut prev) } != 0 {
                SIG_PIPE_WR.store(-1, Ordering::SeqCst);
                return Err(io::Error::last_os_error());
            }
            *slot = (sig, prev);
        }

        let (resize_rd, winch_stop_wr, winch_wr, prev_winch, winch_thread) = if enable_winch {
            let (winch_rd, winch_wr) = make_cloexec_pipe(true)?;
            let (resize_rd, resize_wr) = make_cloexec_pipe(false)?;
            let (stop_rd, stop_wr) = make_cloexec_pipe(true)?;
            WINCH_PIPE_WR.store(winch_wr.as_raw_fd(), Ordering::SeqCst);
            let mut w_sa: libc::sigaction = unsafe { std::mem::zeroed() };
            w_sa.sa_sigaction = winch_signal_handler as *const () as libc::sighandler_t;
            w_sa.sa_flags = libc::SA_RESTART;
            unsafe {
                libc::sigemptyset(&mut w_sa.sa_mask);
            }
            let mut prev_w = unsafe { std::mem::zeroed::<libc::sigaction>() };
            if unsafe { libc::sigaction(libc::SIGWINCH, &w_sa, &mut prev_w) } != 0 {
                WINCH_PIPE_WR.store(-1, Ordering::SeqCst);
                return Err(io::Error::last_os_error());
            }
            let handle = thread::Builder::new()
                .name("cowsh-winch".to_owned())
                .spawn(move || {
                    winch_relay_loop(stop_rd, winch_rd, resize_wr, tty_fd);
                })?;
            (
                Some(resize_rd),
                Some(stop_wr),
                Some(winch_wr),
                Some(prev_w),
                Some(handle),
            )
        } else {
            (None, None, None, None, None)
        };

        Ok(Self {
            sig_rd,
            sig_wr,
            prev_actions,
            resize_rd,
            winch_stop_wr,
            winch_wr,
            prev_winch,
            winch_thread,
        })
    }

    pub fn signal_fd(&self) -> RawFd {
        self.sig_rd.as_raw_fd()
    }

    pub fn resize_fd(&self) -> Option<RawFd> {
        self.resize_rd.as_ref().map(AsRawFd::as_raw_fd)
    }
}

impl Drop for GuestSignalForwarder {
    fn drop(&mut self) {
        SIG_PIPE_WR.store(-1, Ordering::SeqCst);
        SIG_FORWARD_COUNT.store(0, Ordering::SeqCst);
        for &(sig, ref prev) in &self.prev_actions {
            if sig != 0 {
                unsafe {
                    let _ = libc::sigaction(sig, prev, std::ptr::null_mut());
                }
            }
        }
        if let Some(ref prev_w) = self.prev_winch {
            WINCH_PIPE_WR.store(-1, Ordering::SeqCst);
            unsafe {
                let _ = libc::sigaction(libc::SIGWINCH, prev_w, std::ptr::null_mut());
            }
        }
        if let Some(ref stop_wr) = self.winch_stop_wr {
            let b = [1u8];
            unsafe {
                let _ = libc::write(stop_wr.as_raw_fd(), b.as_ptr().cast(), 1);
            }
        }
        if let Some(handle) = self.winch_thread.take() {
            let _ = handle.join();
        }
        let _ = &self.sig_wr;
        let _ = &self.winch_wr;
    }
}

fn winch_relay_loop(stop_rd: OwnedFd, winch_rd: OwnedFd, resize_wr: OwnedFd, tty_fd: RawFd) {
    let mut pfds = [
        libc::pollfd {
            fd: stop_rd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: winch_rd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut trash = [0u8; 64];
    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfds[0].revents != 0 {
            break;
        }
        if pfds[1].revents & libc::POLLIN != 0 {
            let _ =
                unsafe { libc::read(winch_rd.as_raw_fd(), trash.as_mut_ptr().cast(), trash.len()) };
            let (rows, cols) = terminal_size(tty_fd);
            let mut pkt = [0u8; 4];
            pkt[0..2].copy_from_slice(&rows.to_le_bytes());
            pkt[2..4].copy_from_slice(&cols.to_le_bytes());
            let _ = unsafe { libc::write(resize_wr.as_raw_fd(), pkt.as_ptr().cast(), pkt.len()) };
        }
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
