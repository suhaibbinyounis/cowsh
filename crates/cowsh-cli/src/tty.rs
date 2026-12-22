use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Mutex, Once};
use std::thread::{self, JoinHandle};

const FORWARDED_SIGNALS: [libc::c_int; 4] =
    [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
const TERMIOS_SIZE: usize = std::mem::size_of::<libc::termios>();

static CLEANUP_ONCE: Once = Once::new();
static CLEANUP_ERRNO: AtomicI32 = AtomicI32::new(0);
static NEXT_GUARD_ID: AtomicU64 = AtomicU64::new(1);
static RAW_MODE_STACK: Mutex<Vec<(u64, RawFd, libc::termios)>> = Mutex::new(Vec::new());
static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static RAW_MODE_FD: AtomicI32 = AtomicI32::new(-1);
static RAW_TERMIOS_GEN: AtomicU64 = AtomicU64::new(0);
static RAW_TERMIOS_BYTES: [AtomicU8; TERMIOS_SIZE] = [const { AtomicU8::new(0) }; TERMIOS_SIZE];

static SIG_PIPE_WR: AtomicI32 = AtomicI32::new(-1);
static SIG_FORWARD_COUNT: AtomicUsize = AtomicUsize::new(0);
static WINCH_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

#[inline]
unsafe fn errno_ptr() -> *mut libc::c_int {
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    unsafe {
        libc::__error()
    }
    #[cfg(target_os = "linux")]
    unsafe {
        libc::__errno_location()
    }
}

struct ErrnoGuard(libc::c_int);

impl ErrnoGuard {
    #[inline]
    unsafe fn save() -> Self {
        let e = unsafe { *errno_ptr() };
        Self(e)
    }
}

impl Drop for ErrnoGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            *errno_ptr() = self.0;
        }
    }
}

fn publish_termios(fd: RawFd, termios: &libc::termios) {
    let mut generation = RAW_TERMIOS_GEN.load(Ordering::Relaxed);
    if generation & 1 == 1 {
        generation = generation.wrapping_add(1);
    }
    RAW_TERMIOS_GEN.store(generation.wrapping_add(1), Ordering::Release);
    // SAFETY: `libc::termios` is a Plain Old Data C struct of size `TERMIOS_SIZE`.
    let bytes = unsafe {
        std::slice::from_raw_parts((termios as *const libc::termios).cast::<u8>(), TERMIOS_SIZE)
    };
    for (slot, &b) in RAW_TERMIOS_BYTES.iter().zip(bytes.iter()) {
        slot.store(b, Ordering::Relaxed);
    }
    RAW_MODE_FD.store(fd, Ordering::Release);
    RAW_TERMIOS_GEN.store(generation.wrapping_add(2), Ordering::Release);
    RAW_MODE_ACTIVE.store(true, Ordering::Release);
}

fn clear_global_termios() {
    RAW_MODE_ACTIVE.store(false, Ordering::SeqCst);
    RAW_MODE_FD.store(-1, Ordering::SeqCst);
    let mut generation = RAW_TERMIOS_GEN.load(Ordering::Relaxed);
    if generation & 1 == 1 {
        generation = generation.wrapping_add(1);
    }
    RAW_TERMIOS_GEN.store(generation.wrapping_add(2), Ordering::Release);
}

pub struct RawTerminalGuard {
    guard_id: u64,
    fd: RawFd,
    original: libc::termios,
    restored: bool,
}

impl RawTerminalGuard {
    pub fn new(fd: RawFd) -> io::Result<Self> {
        let mut original_uninit = MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, original_uninit.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = unsafe { original_uninit.assume_init() };
        install_cleanup_handlers()?;

        let guard_id = NEXT_GUARD_ID.fetch_add(1, Ordering::Relaxed);
        let mut stack = RAW_MODE_STACK.lock().unwrap_or_else(|e| e.into_inner());
        stack.push((guard_id, fd, original));
        publish_termios(fd, &original);

        let mut raw = original;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            let err = io::Error::last_os_error();
            stack.retain(|(id, _, _)| *id != guard_id);
            if let Some((_, prev_fd, prev_termios)) = stack.last() {
                publish_termios(*prev_fd, prev_termios);
            } else {
                clear_global_termios();
            }
            return Err(err);
        }
        Ok(Self {
            guard_id,
            fd,
            original,
            restored: false,
        })
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        let mut stack = RAW_MODE_STACK.lock().unwrap_or_else(|e| e.into_inner());
        let rc = unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.original) };
        let err = (rc != 0).then(io::Error::last_os_error);

        stack.retain(|(id, _, _)| *id != self.guard_id);
        if let Some((_, prev_fd, prev_termios)) = stack.last() {
            publish_termios(*prev_fd, prev_termios);
        } else {
            clear_global_termios();
        }
        self.restored = true;
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn restore_from_global() {
    if !RAW_MODE_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    // Lock-free seqlock read so signal handlers never allocate or block.
    for _ in 0..4 {
        let g1 = RAW_TERMIOS_GEN.load(Ordering::Acquire);
        if g1 == 0 || g1 & 1 == 1 {
            return;
        }
        let fd = RAW_MODE_FD.load(Ordering::Acquire);
        if fd < 0 {
            return;
        }
        let mut buf = [0u8; TERMIOS_SIZE];
        for (dst, slot) in buf.iter_mut().zip(RAW_TERMIOS_BYTES.iter()) {
            *dst = slot.load(Ordering::Relaxed);
        }
        fence(Ordering::Acquire);
        let g2 = RAW_TERMIOS_GEN.load(Ordering::Acquire);
        if g1 == g2 {
            if !RAW_MODE_ACTIVE.swap(false, Ordering::SeqCst) {
                return;
            }
            let mut termios = MaybeUninit::<libc::termios>::uninit();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    buf.as_ptr(),
                    termios.as_mut_ptr().cast::<u8>(),
                    TERMIOS_SIZE,
                );
                let _ = libc::tcsetattr(fd, libc::TCSANOW, termios.as_ptr());
            }
            return;
        }
    }
}

fn install_cleanup_handlers() -> io::Result<()> {
    CLEANUP_ONCE.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_from_global();
            prev_hook(info);
        }));

        let mut sa = unsafe { MaybeUninit::<libc::sigaction>::zeroed().assume_init() };
        sa.sa_sigaction = terminal_signal_handler as *const () as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        unsafe {
            libc::sigemptyset(&mut sa.sa_mask);
        }

        let mut saved: [(libc::c_int, libc::sigaction); 4] = [(0, unsafe {
            MaybeUninit::<libc::sigaction>::zeroed().assume_init()
        }); 4];
        for (idx, &signal) in FORWARDED_SIGNALS.iter().enumerate() {
            let mut prev = MaybeUninit::<libc::sigaction>::uninit();
            if unsafe { libc::sigaction(signal, &sa, prev.as_mut_ptr()) } != 0 {
                let errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                for &(prev_sig, ref prev_sa) in &saved[..idx] {
                    unsafe {
                        let _ = libc::sigaction(prev_sig, prev_sa, std::ptr::null_mut());
                    }
                }
                CLEANUP_ERRNO.store(errno, Ordering::Release);
                return;
            }
            saved[idx] = (signal, unsafe { prev.assume_init() });
        }
    });
    let err = CLEANUP_ERRNO.load(Ordering::Acquire);
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err));
    }
    Ok(())
}

extern "C" fn terminal_signal_handler(signal: libc::c_int) {
    let _errno = unsafe { ErrnoGuard::save() };
    restore_from_global();
    unsafe {
        let mut dfl = MaybeUninit::<libc::sigaction>::zeroed().assume_init();
        dfl.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut dfl.sa_mask);
        let _ = libc::sigaction(signal, &dfl, std::ptr::null_mut());

        let mut set = MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) == 0
            && libc::sigaddset(set.as_mut_ptr(), signal) == 0
        {
            let _ = libc::sigprocmask(libc::SIG_UNBLOCK, set.as_ptr(), std::ptr::null_mut());
        }
        libc::raise(signal);
        libc::_exit(128 + signal);
    }
}

extern "C" fn forward_signal_handler(signal: libc::c_int) {
    let _errno = unsafe { ErrnoGuard::save() };
    let pipe_wr = SIG_PIPE_WR.load(Ordering::Relaxed);
    if pipe_wr >= 0 && SIG_FORWARD_COUNT.fetch_add(1, Ordering::SeqCst) == 0 {
        let bytes = signal.to_le_bytes();
        let written = unsafe { libc::write(pipe_wr, bytes.as_ptr().cast(), bytes.len()) };
        if written == bytes.len() as isize {
            return;
        }
    }
    terminal_signal_handler(signal);
}

extern "C" fn winch_signal_handler(_signal: libc::c_int) {
    let _errno = unsafe { ErrnoGuard::save() };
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
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if nonblock_wr {
        let flags = unsafe { libc::fcntl(wr.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(wr.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((rd, wr))
}

struct ForwarderRollback {
    prev_sig_pipe_wr: i32,
    prev_sig_forward_count: usize,
    prev_actions: Vec<(libc::c_int, libc::sigaction)>,
    prev_winch_pipe_wr: Option<i32>,
    prev_winch: Option<libc::sigaction>,
    armed: bool,
}

impl Drop for ForwarderRollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        for &(sig, ref prev) in &self.prev_actions {
            unsafe {
                let _ = libc::sigaction(sig, prev, std::ptr::null_mut());
            }
        }
        SIG_PIPE_WR.store(self.prev_sig_pipe_wr, Ordering::SeqCst);
        SIG_FORWARD_COUNT.store(self.prev_sig_forward_count, Ordering::SeqCst);
        if let Some(ref prev_w) = self.prev_winch {
            unsafe {
                let _ = libc::sigaction(libc::SIGWINCH, prev_w, std::ptr::null_mut());
            }
        }
        if let Some(prev_wr) = self.prev_winch_pipe_wr {
            WINCH_PIPE_WR.store(prev_wr, Ordering::SeqCst);
        }
    }
}

/// Forwards host termination/interrupt signals and optional `SIGWINCH` window resizes
/// into pipes consumed by the VMM / worker pool.
pub struct GuestSignalForwarder {
    sig_rd: OwnedFd,
    sig_wr: OwnedFd,
    prev_sig_pipe_wr: i32,
    prev_sig_forward_count: usize,
    prev_actions: [(libc::c_int, libc::sigaction); 4],
    resize_rd: Option<OwnedFd>,
    winch_stop_wr: Option<OwnedFd>,
    winch_wr: Option<OwnedFd>,
    prev_winch_pipe_wr: Option<i32>,
    prev_winch: Option<libc::sigaction>,
    winch_thread: Option<JoinHandle<()>>,
}

impl GuestSignalForwarder {
    pub fn new(enable_winch: bool, tty_fd: RawFd) -> io::Result<Self> {
        let (sig_rd, sig_wr) = make_cloexec_pipe(true)?;
        let prev_sig_forward_count = SIG_FORWARD_COUNT.swap(0, Ordering::SeqCst);
        let prev_sig_pipe_wr = SIG_PIPE_WR.swap(sig_wr.as_raw_fd(), Ordering::SeqCst);

        let mut rollback = ForwarderRollback {
            prev_sig_pipe_wr,
            prev_sig_forward_count,
            prev_actions: Vec::with_capacity(FORWARDED_SIGNALS.len()),
            prev_winch_pipe_wr: None,
            prev_winch: None,
            armed: true,
        };

        let mut sa = unsafe { MaybeUninit::<libc::sigaction>::zeroed().assume_init() };
        sa.sa_sigaction = forward_signal_handler as *const () as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        unsafe {
            libc::sigemptyset(&mut sa.sa_mask);
        }
        let mut prev_actions: [(libc::c_int, libc::sigaction); 4] = [(0, unsafe {
            MaybeUninit::<libc::sigaction>::zeroed().assume_init()
        }); 4];
        for (slot, &sig) in prev_actions.iter_mut().zip(&FORWARDED_SIGNALS) {
            let mut prev = MaybeUninit::<libc::sigaction>::uninit();
            if unsafe { libc::sigaction(sig, &sa, prev.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let prev_sa = unsafe { prev.assume_init() };
            rollback.prev_actions.push((sig, prev_sa));
            *slot = (sig, prev_sa);
        }

        let (resize_rd, winch_stop_wr, winch_wr, prev_winch_pipe_wr, prev_winch, winch_thread) =
            if enable_winch {
                let (winch_rd, winch_wr) = make_cloexec_pipe(true)?;
                let (resize_rd, resize_wr) = make_cloexec_pipe(true)?;
                let (stop_rd, stop_wr) = make_cloexec_pipe(true)?;
                let prev_winch_wr = WINCH_PIPE_WR.swap(winch_wr.as_raw_fd(), Ordering::SeqCst);
                rollback.prev_winch_pipe_wr = Some(prev_winch_wr);

                let mut w_sa = unsafe { MaybeUninit::<libc::sigaction>::zeroed().assume_init() };
                w_sa.sa_sigaction = winch_signal_handler as *const () as libc::sighandler_t;
                w_sa.sa_flags = libc::SA_RESTART;
                unsafe {
                    libc::sigemptyset(&mut w_sa.sa_mask);
                }
                let mut prev_w_uninit = MaybeUninit::<libc::sigaction>::uninit();
                if unsafe { libc::sigaction(libc::SIGWINCH, &w_sa, prev_w_uninit.as_mut_ptr()) }
                    != 0
                {
                    return Err(io::Error::last_os_error());
                }
                let prev_w = unsafe { prev_w_uninit.assume_init() };
                rollback.prev_winch = Some(prev_w);

                let handle = thread::Builder::new()
                    .name("cowsh-winch".to_owned())
                    .spawn(move || {
                        winch_relay_loop(stop_rd, winch_rd, resize_wr, tty_fd);
                    })?;
                (
                    Some(resize_rd),
                    Some(stop_wr),
                    Some(winch_wr),
                    Some(prev_winch_wr),
                    Some(prev_w),
                    Some(handle),
                )
            } else {
                (None, None, None, None, None, None)
            };

        rollback.armed = false;
        Ok(Self {
            sig_rd,
            sig_wr,
            prev_sig_pipe_wr,
            prev_sig_forward_count,
            prev_actions,
            resize_rd,
            winch_stop_wr,
            winch_wr,
            prev_winch_pipe_wr,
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
        for &(sig, ref prev) in &self.prev_actions {
            if sig != 0 {
                unsafe {
                    let _ = libc::sigaction(sig, prev, std::ptr::null_mut());
                }
            }
        }
        SIG_PIPE_WR.store(self.prev_sig_pipe_wr, Ordering::SeqCst);
        SIG_FORWARD_COUNT.store(self.prev_sig_forward_count, Ordering::SeqCst);

        if let Some(ref prev_w) = self.prev_winch {
            unsafe {
                let _ = libc::sigaction(libc::SIGWINCH, prev_w, std::ptr::null_mut());
            }
        }
        if let Some(prev_wr) = self.prev_winch_pipe_wr {
            WINCH_PIPE_WR.store(prev_wr, Ordering::SeqCst);
        }
        if let Some(ref stop_wr) = self.winch_stop_wr {
            let b = [1u8];
            unsafe {
                let _ = libc::write(stop_wr.as_raw_fd(), b.as_ptr().cast(), 1);
            }
        }
        drop(self.resize_rd.take());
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
        if pfds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            break;
        }
        if pfds[1].revents & libc::POLLIN != 0 {
            let _ =
                unsafe { libc::read(winch_rd.as_raw_fd(), trash.as_mut_ptr().cast(), trash.len()) };
            let (rows, cols) = terminal_size(tty_fd);
            let mut pkt = [0u8; 4];
            pkt[0..2].copy_from_slice(&rows.to_le_bytes());
            pkt[2..4].copy_from_slice(&cols.to_le_bytes());
            let written =
                unsafe { libc::write(resize_wr.as_raw_fd(), pkt.as_ptr().cast(), pkt.len()) };
            if written < 0 {
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::EPIPE | libc::EBADF)) {
                    break;
                }
            }
        }
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub fn terminal_size(fd: RawFd) -> (u16, u16) {
    let mut size = MaybeUninit::<libc::winsize>::uninit();
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, size.as_mut_ptr()) } == 0 {
        let size = unsafe { size.assume_init() };
        if size.ws_row > 0 && size.ws_col > 0 {
            return (size.ws_row, size.ws_col);
        }
    }
    (24, 80)
}
