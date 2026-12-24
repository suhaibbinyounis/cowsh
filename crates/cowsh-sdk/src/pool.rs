use std::collections::VecDeque;
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::{PrewarmedVm, RunIo, current_unix_time, host_ticks, ticks_to_ms};
use serde_json::{Value, json};

use crate::store::{Store, read_regular_file_bounded, write_file_atomic_nofollow};

pub const DEFAULT_POOL_SIZE: usize = 4;
pub const MAX_POOL_SIZE: usize = 64;

const POOL_MAGIC: &[u8; 4] = b"CWPL";
const PROTOCOL_VERSION: u8 = 4;
const WORKER_CHANNEL_FD: RawFd = 3;
const READY_PIPE_FD: RawFd = 4;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
const MAX_SCM_FDS: usize = 8;
const MAX_PENDING_CLIENTS: usize = 128;
const MAX_RELOAD_WAITERS: usize = 32;
const CLIENT_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(250);
const START_READY_TIMEOUT: Duration = Duration::from_secs(60);
const START_TERM_GRACE: Duration = Duration::from_millis(500);
const CLIENT_DISPATCH_TIMEOUT: Duration = Duration::from_secs(5);
const REFILL_BACKOFF_BASE_MS: u64 = 50;
const REFILL_BACKOFF_MAX_MS: u64 = 10_000;
const REFILL_CIRCUIT_BREAKER_THRESHOLD: u32 = 16;
const MACOS_SUN_PATH_LEN: usize = 104;

const EXEC_FLAG_STDIN: u8 = 1 << 0;
const EXEC_FLAG_SIGNAL_FD: u8 = 1 << 1;
const EXEC_FLAG_RESIZE_FD: u8 = 1 << 2;
const EXEC_FLAG_NET: u8 = 1 << 3;

const TRACE_CLIENT_TICKS_OFFSET: usize = 21;
const TRACE_COORD_RECV_TICKS_OFFSET: usize = 29;
const TRACE_COORD_DISPATCH_TICKS_OFFSET: usize = 37;

const OP_EXEC: u8 = 1;
const OP_STATUS: u8 = 2;
const OP_RELOAD: u8 = 3;
const BUSY_CANCEL_GRACE: Duration = Duration::from_millis(250);
const BUSY_TERM_GRACE: Duration = Duration::from_millis(250);
const OP_STOP: u8 = 4;

const WORKER_READY: u8 = b'R';
const WORKER_ERR: u8 = b'E';

const RESP_EXIT: u8 = 0;
const RESP_BUSY: u8 = 1;
const RESP_STALE: u8 = 2;
const RESP_ERROR: u8 = 3;
const RESP_STATUS: u8 = 4;
const RESP_OK: u8 = 5;
const RESP_DISPATCHED: u8 = 6;

const ERR_KIND_OTHER: u8 = 0;
const ERR_KIND_TIMED_OUT: u8 = 1;
const ERR_KIND_CANCELED: u8 = 2;

static STOP_SIGNALED: AtomicBool = AtomicBool::new(false);
static STOP_PIPE_WR: AtomicI32 = AtomicI32::new(-1);
static SIGPIPE_INIT: Once = Once::new();

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP_SIGNALED.store(true, Ordering::SeqCst);
    let fd = STOP_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        unsafe {
            let _ = libc::write(fd, (&raw const byte).cast(), 1);
        }
    }
}

fn ignore_sigpipe() {
    SIGPIPE_INIT.call_once(|| unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    });
}

fn set_nonblocking_fd(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct StopSignalState {
    rd: OwnedFd,
    wr: OwnedFd,
    disarmed: bool,
}

impl StopSignalState {
    fn disarm(&mut self) {
        if !self.disarmed {
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
            }
            STOP_PIPE_WR.store(-1, Ordering::SeqCst);
            self.disarmed = true;
        }
    }

    fn wake(&self) {
        let byte: u8 = 1;
        unsafe {
            let _ = libc::write(self.wr.as_raw_fd(), (&raw const byte).cast(), 1);
        }
    }
}

impl Drop for StopSignalState {
    fn drop(&mut self) {
        self.disarm();
    }
}

fn install_stop_signals() -> io::Result<StopSignalState> {
    let (rd, wr) = create_cancel_pipe()?;
    set_nonblocking_fd(rd.as_raw_fd())?;
    set_nonblocking_fd(wr.as_raw_fd())?;
    STOP_SIGNALED.store(false, Ordering::SeqCst);
    STOP_PIPE_WR.store(wr.as_raw_fd(), Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_stop_signal as *const () as usize;
        sa.sa_flags = 0; // Leave SA_RESTART clear so poll() wakes immediately with EINTR.
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
    Ok(StopSignalState {
        rd,
        wr,
        disarmed: false,
    })
}

fn verify_peer_same_uid(stream: &UnixStream) -> bool {
    let mut cred: libc::xucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::xucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc != 0 || cred.cr_version != libc::XUCRED_VERSION {
        return false;
    }
    cred.cr_uid == unsafe { libc::geteuid() }
}

fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &raw mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

fn refill_backoff(consecutive_failures: u32) -> Duration {
    let exp = consecutive_failures.saturating_sub(1).min(8);
    let ms = REFILL_BACKOFF_BASE_MS
        .saturating_mul(1u64 << exp)
        .min(REFILL_BACKOFF_MAX_MS);
    Duration::from_millis(ms)
}

/// Sets `FD_CLOEXEC` directly on newly created/received descriptors (POSIX defines only `FD_CLOEXEC`).
fn set_cloexec_new(fd: RawFd) -> io::Result<()> {
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn elapsed_ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn read_pid_rusage(pid: u32) -> Option<(u64, u64)> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&raw mut info).cast(),
        )
    };
    if rc == 0 {
        Some((info.ri_phys_footprint, info.ri_resident_size))
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PoolStatus {
    pub snapshot: String,
    pub pid: u32,
    pub target_size: usize,
    pub ready: usize,
    pub warming: usize,
    pub busy: usize,
    pub socket: PathBuf,
    pub first_ready_ms: Option<f64>,
    pub full_ready_ms: Option<f64>,
    pub avg_replenish_ms: Option<f64>,
    pub last_replenish_ms: Option<f64>,
    pub max_replenish_ms: Option<f64>,
    pub replenish_samples: u64,
    pub replenish_total_ms: f64,
    pub window_min_ready: usize,
    pub window_max_replenish_ms: f64,
    pub hits: u64,
    pub busy_rejects: u64,
    pub stale_rejects: u64,
    pub worker_failures: u64,
    pub client_timeouts: u64,
    pub coordinator_phys_bytes: u64,
    pub coordinator_rss_bytes: u64,
    pub workers_phys_bytes: u64,
    pub workers_rss_bytes: u64,
    pub idle_worker_phys_avg_bytes: Option<u64>,
    pub idle_worker_rss_avg_bytes: Option<u64>,
    pub raw_json: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub trace_report: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecRequest {
    mode: WakeMode,
    rows: u16,
    cols: u16,
    enable_stdin: bool,
    net: bool,
    has_signal_fd: bool,
    has_resize_fd: bool,
    timeout: Option<Duration>,
    trace_startup: bool,
    trace_client_ticks: u64,
    trace_coord_recv_ticks: u64,
    trace_coord_dispatch_ticks: u64,
    command: String,
    env: Vec<String>,
}

impl ExecRequest {
    fn encode_frame(&self) -> io::Result<Vec<u8>> {
        let cmd_bytes = self.command.as_bytes();
        let cmd_len = u32::try_from(cmd_bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "command too long"))?;
        let env_count = u32::try_from(self.env.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many env vars"))?;
        let timeout_ms: u64 = match self.timeout {
            None => 0,
            Some(d) => d.as_millis().clamp(1, u64::MAX as u128) as u64,
        };
        let mut flags = u8::from(self.enable_stdin);
        if self.has_signal_fd {
            flags |= EXEC_FLAG_SIGNAL_FD;
        }
        if self.has_resize_fd {
            flags |= EXEC_FLAG_RESIZE_FD;
        }
        if self.net {
            flags |= EXEC_FLAG_NET;
        }
        let mut out = Vec::with_capacity(64 + cmd_bytes.len());
        out.extend_from_slice(POOL_MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(OP_EXEC);
        out.push(self.mode as u8);
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&self.cols.to_le_bytes());
        out.push(flags);
        out.extend_from_slice(&timeout_ms.to_le_bytes());
        out.push(u8::from(self.trace_startup));
        debug_assert_eq!(out.len(), TRACE_CLIENT_TICKS_OFFSET);
        out.extend_from_slice(&self.trace_client_ticks.to_le_bytes());
        debug_assert_eq!(out.len(), TRACE_COORD_RECV_TICKS_OFFSET);
        out.extend_from_slice(&self.trace_coord_recv_ticks.to_le_bytes());
        debug_assert_eq!(out.len(), TRACE_COORD_DISPATCH_TICKS_OFFSET);
        out.extend_from_slice(&self.trace_coord_dispatch_ticks.to_le_bytes());
        out.extend_from_slice(&cmd_len.to_le_bytes());
        out.extend_from_slice(cmd_bytes);
        out.extend_from_slice(&env_count.to_le_bytes());
        for entry in &self.env {
            let b = entry.as_bytes();
            let len = u32::try_from(b.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "env var too long"))?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(b);
        }
        if out.len() > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "exec request exceeds pool frame limit",
            ));
        }
        Ok(out)
    }

    /// Validates frame framing, sizes, and UTF-8 strings without heap allocations, returning
    /// the exact number of file descriptors the client must attach.
    fn validate_payload(mut buf: &[u8]) -> io::Result<usize> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
            if b.len() < n {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated pool exec request",
                ));
            }
            let (head, tail) = b.split_at(n);
            *b = tail;
            Ok(head)
        }
        let _ = WakeMode::from_u8(take(&mut buf, 1)?[0])?;
        let _rows = take(&mut buf, 2)?;
        let _cols = take(&mut buf, 2)?;
        let flags = take(&mut buf, 1)?[0];
        if (flags & !(EXEC_FLAG_STDIN | EXEC_FLAG_SIGNAL_FD | EXEC_FLAG_RESIZE_FD | EXEC_FLAG_NET))
            != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid pool exec flags",
            ));
        }
        let _timeout_ms = take(&mut buf, 8)?;
        let _trace_startup = take(&mut buf, 1)?;
        let _trace_client_ticks = take(&mut buf, 8)?;
        let _trace_coord_recv_ticks = take(&mut buf, 8)?;
        let _trace_coord_dispatch_ticks = take(&mut buf, 8)?;
        let cmd_len = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
        let cmd_bytes = take(&mut buf, cmd_len)?;
        std::str::from_utf8(cmd_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 pool command"))?;
        let env_count = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
        for _ in 0..env_count {
            let len = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
            let bytes = take(&mut buf, len)?;
            std::str::from_utf8(bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 pool env"))?;
        }
        if !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trailing bytes in pool exec request",
            ));
        }
        let expected_fds = 4
            + usize::from((flags & EXEC_FLAG_SIGNAL_FD) != 0)
            + usize::from((flags & EXEC_FLAG_RESIZE_FD) != 0);
        Ok(expected_fds)
    }

    fn decode_payload(mut buf: &[u8]) -> io::Result<Self> {
        fn take<'a>(b: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
            if b.len() < n {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated pool exec request",
                ));
            }
            let (head, tail) = b.split_at(n);
            *b = tail;
            Ok(head)
        }
        let mode = WakeMode::from_u8(take(&mut buf, 1)?[0])?;
        let rows = u16::from_le_bytes(take(&mut buf, 2)?.try_into().unwrap());
        let cols = u16::from_le_bytes(take(&mut buf, 2)?.try_into().unwrap());
        let flags = take(&mut buf, 1)?[0];
        let enable_stdin = (flags & EXEC_FLAG_STDIN) != 0;
        let net = (flags & EXEC_FLAG_NET) != 0;
        let has_signal_fd = (flags & EXEC_FLAG_SIGNAL_FD) != 0;
        let has_resize_fd = (flags & EXEC_FLAG_RESIZE_FD) != 0;
        let timeout_ms = u64::from_le_bytes(take(&mut buf, 8)?.try_into().unwrap());
        let timeout = (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms));
        let trace_startup = take(&mut buf, 1)?[0] != 0;
        let trace_client_ticks = u64::from_le_bytes(take(&mut buf, 8)?.try_into().unwrap());
        let trace_coord_recv_ticks = u64::from_le_bytes(take(&mut buf, 8)?.try_into().unwrap());
        let trace_coord_dispatch_ticks = u64::from_le_bytes(take(&mut buf, 8)?.try_into().unwrap());
        let cmd_len = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
        let cmd_bytes = take(&mut buf, cmd_len)?;
        let command = String::from_utf8(cmd_bytes.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 pool command"))?;
        let env_count = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
        let mut env = Vec::with_capacity(env_count.min(64));
        for _ in 0..env_count {
            let len = u32::from_le_bytes(take(&mut buf, 4)?.try_into().unwrap()) as usize;
            let bytes = take(&mut buf, len)?;
            let s = String::from_utf8(bytes.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 pool env"))?;
            env.push(s);
        }
        if !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "trailing bytes in pool exec request",
            ));
        }
        Ok(Self {
            mode,
            rows,
            cols,
            enable_stdin,
            net,
            has_signal_fd,
            has_resize_fd,
            timeout,
            trace_startup,
            trace_client_ticks,
            trace_coord_recv_ticks,
            trace_coord_dispatch_ticks,
            command,
            env,
        })
    }
}

fn encode_control_frame(op: u8) -> [u8; 6] {
    [
        POOL_MAGIC[0],
        POOL_MAGIC[1],
        POOL_MAGIC[2],
        POOL_MAGIC[3],
        PROTOCOL_VERSION,
        op,
    ]
}

fn encode_status_frame(reset_window: bool, include_memory: bool) -> [u8; 8] {
    [
        POOL_MAGIC[0],
        POOL_MAGIC[1],
        POOL_MAGIC[2],
        POOL_MAGIC[3],
        PROTOCOL_VERSION,
        OP_STATUS,
        u8::from(reset_window),
        u8::from(include_memory),
    ]
}

fn raise_nofile_limit() {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut lim) } == 0 {
        let target = lim.rlim_max.min(4096);
        if lim.rlim_cur < target {
            lim.rlim_cur = target;
            unsafe {
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &raw const lim);
            }
        }
    }
}

fn current_nofile_scan_limit() -> libc::c_int {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut lim) } == 0 {
        lim.rlim_cur.clamp(256, 262_144) as libc::c_int
    } else {
        4096
    }
}

/// Marks inherited descriptors `>= 3` (except `keep_fd`) `FD_CLOEXEC` in `pre_exec`.
/// Uses only async-signal-safe `fcntl` so Rust's internal exec-error pipe stays intact.
unsafe fn mark_extra_fds_cloexec(keep_fd: libc::c_int, max_fd: libc::c_int) {
    for fd in 3..max_fd {
        if fd != keep_fd {
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
    }
}

/// macOS `<spawn.h>` flag: close every fd not explicitly named in `file_actions` on exec.
const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;

unsafe extern "C" {
    static environ: *const *mut libc::c_char;
}

struct WorkerProc {
    pid: libc::pid_t,
    reaped: Option<libc::c_int>,
}

impl WorkerProc {
    fn id(&self) -> u32 {
        self.pid as u32
    }

    fn status_success(status: libc::c_int) -> bool {
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }

    fn try_wait(&mut self) -> io::Result<Option<bool>> {
        if let Some(status) = self.reaped {
            return Ok(Some(Self::status_success(status)));
        }
        let mut status: libc::c_int = 0;
        loop {
            let rc = unsafe { libc::waitpid(self.pid, &raw mut status, libc::WNOHANG) };
            if rc == 0 {
                return Ok(None);
            }
            if rc == self.pid {
                self.reaped = Some(status);
                return Ok(Some(Self::status_success(status)));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }

    fn wait(&mut self) -> io::Result<bool> {
        if let Some(status) = self.reaped {
            return Ok(Self::status_success(status));
        }
        let mut status: libc::c_int = 0;
        loop {
            let rc = unsafe { libc::waitpid(self.pid, &raw mut status, 0) };
            if rc == self.pid {
                self.reaped = Some(status);
                return Ok(Self::status_success(status));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        if self.reaped.is_some() {
            return Ok(());
        }
        let rc = unsafe { libc::kill(self.pid, libc::SIGKILL) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(err)
        }
    }
}

fn spawn_worker_posix_spawn(
    executable: &Path,
    snapshot: &str,
    child_fd: RawFd,
    #[cfg(debug_assertions)] inject_warm_failure: bool,
) -> io::Result<WorkerProc> {
    let exe_c = CString::new(executable.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid executable path"))?;
    let snap_c = CString::new(snapshot)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid snapshot name"))?;
    let arg_cmd = c"__pool-worker";
    let arg_flag = c"--snapshot";
    let argv: [*mut libc::c_char; 5] = [
        exe_c.as_ptr().cast_mut(),
        arg_cmd.as_ptr().cast_mut(),
        arg_flag.as_ptr().cast_mut(),
        snap_c.as_ptr().cast_mut(),
        std::ptr::null_mut(),
    ];

    let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
    let rc = unsafe { libc::posix_spawnattr_init(&raw mut attr) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    struct AttrGuard(libc::posix_spawnattr_t);
    impl Drop for AttrGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::posix_spawnattr_destroy(&raw mut self.0);
            }
        }
    }
    let mut attr_guard = AttrGuard(attr);
    let rc = unsafe {
        libc::posix_spawnattr_setflags(&raw mut attr_guard.0, POSIX_SPAWN_CLOEXEC_DEFAULT)
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }

    let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
    let rc = unsafe { libc::posix_spawn_file_actions_init(&raw mut actions) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    struct ActionsGuard(libc::posix_spawn_file_actions_t);
    impl Drop for ActionsGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::posix_spawn_file_actions_destroy(&raw mut self.0);
            }
        }
    }
    let mut actions_guard = ActionsGuard(actions);

    let dev_null = c"/dev/null";
    for rc in unsafe {
        [
            libc::posix_spawn_file_actions_addopen(
                &raw mut actions_guard.0,
                0,
                dev_null.as_ptr(),
                libc::O_RDONLY,
                0,
            ),
            libc::posix_spawn_file_actions_addopen(
                &raw mut actions_guard.0,
                1,
                dev_null.as_ptr(),
                libc::O_WRONLY,
                0,
            ),
            libc::posix_spawn_file_actions_adddup2(&raw mut actions_guard.0, 2, 2),
            libc::posix_spawn_file_actions_adddup2(
                &raw mut actions_guard.0,
                child_fd,
                WORKER_CHANNEL_FD,
            ),
        ]
    } {
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
    }

    #[cfg(debug_assertions)]
    let (_custom_env_strings, custom_env_ptrs): (Vec<CString>, Vec<*mut libc::c_char>) =
        if inject_warm_failure {
            let mut strings = Vec::new();
            for (k, v) in std::env::vars_os() {
                if k == "COWSH_TEST_POOL_FAIL_WORKER_WARMUP" {
                    continue;
                }
                let mut bytes = Vec::with_capacity(k.len() + 1 + v.len());
                bytes.extend_from_slice(k.as_bytes());
                bytes.push(b'=');
                bytes.extend_from_slice(v.as_bytes());
                if let Ok(c) = CString::new(bytes) {
                    strings.push(c);
                }
            }
            strings.push(CString::new("COWSH_TEST_POOL_FAIL_WORKER_WARMUP=1").unwrap());
            let mut ptrs: Vec<*mut libc::c_char> =
                strings.iter().map(|s| s.as_ptr().cast_mut()).collect();
            ptrs.push(std::ptr::null_mut());
            (strings, ptrs)
        } else {
            (Vec::new(), Vec::new())
        };

    let envp: *const *mut libc::c_char = {
        #[cfg(debug_assertions)]
        if inject_warm_failure {
            custom_env_ptrs.as_ptr()
        } else {
            unsafe { environ }
        }
        #[cfg(not(debug_assertions))]
        unsafe {
            environ
        }
    };

    let mut pid: libc::pid_t = 0;
    let rc = unsafe {
        libc::posix_spawn(
            &raw mut pid,
            exe_c.as_ptr(),
            &raw const actions_guard.0,
            &raw const attr_guard.0,
            argv.as_ptr(),
            envp,
        )
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    Ok(WorkerProc { pid, reaped: None })
}

fn wait_pid_exit_kqueue(pid: libc::pid_t, timeout: Duration) {
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return;
    }
    let _kq_guard = unsafe { OwnedFd::from_raw_fd(kq) };
    let kev = libc::kevent {
        ident: pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let mut out: libc::kevent = unsafe { std::mem::zeroed() };
    let ts = libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    };
    loop {
        let rc = unsafe { libc::kevent(kq, &raw const kev, 1, &raw mut out, 1, &raw const ts) };
        if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

fn decode_header(frame: &[u8]) -> io::Result<(u8, &[u8])> {
    if frame.len() < 6 || &frame[0..4] != POOL_MAGIC || frame[4] != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid pool protocol header",
        ));
    }
    Ok((frame[5], &frame[6..]))
}

#[repr(C, align(8))]
struct CmsgStorage([u8; 128]);

fn send_frame_with_fds(sock: &UnixStream, payload: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES || fds.len() > MAX_SCM_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pool frame or fd count",
        ));
    }
    if fds.is_empty() {
        return send_frame(sock, payload);
    }
    let len_hdr = (payload.len() as u32).to_le_bytes();
    let total_len = 4 + payload.len();

    let mut iov = [
        libc::iovec {
            iov_base: len_hdr.as_ptr() as *mut libc::c_void,
            iov_len: 4,
        },
        libc::iovec {
            iov_base: payload.as_ptr() as *mut libc::c_void,
            iov_len: payload.len(),
        },
    ];

    let mut cmsg_buf = CmsgStorage([0u8; 128]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = 2;

    let data_len = std::mem::size_of_val(fds) as libc::c_uint;
    let space = unsafe { libc::CMSG_SPACE(data_len) } as usize;
    assert!(space <= cmsg_buf.0.len());
    msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
    msg.msg_controllen = space as libc::socklen_t;
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        assert!(!cmsg.is_null());
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(data_len) as libc::socklen_t;
        std::ptr::copy_nonoverlapping(
            fds.as_ptr().cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            data_len as usize,
        );
    }

    let sent = loop {
        let rc = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        break rc as usize;
    };

    if sent == 0 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "zero-byte sendmsg on pool stream",
        ));
    }

    if sent < total_len {
        let mut s = sock;
        if sent < 4 {
            s.write_all(&len_hdr[sent..])?;
            s.write_all(payload)?;
        } else {
            s.write_all(&payload[sent - 4..])?;
        }
    }
    Ok(())
}

unsafe fn extract_scm_rights(msg: &libc::msghdr, out: &mut Vec<OwnedFd>) -> io::Result<()> {
    let mut newly_received = Vec::new();
    let mut malformed = false;
    let controllen = if msg.msg_control.is_null() {
        0
    } else {
        msg.msg_controllen as usize
    };
    let hdr_len = unsafe { libc::CMSG_LEN(0) } as usize;
    let min_hdr_bytes = hdr_len.max(std::mem::size_of::<libc::cmsghdr>());
    let base = msg.msg_control.cast::<u8>();
    let mut offset = 0usize;

    while let Some(remaining) = controllen.checked_sub(offset)
        && remaining >= min_hdr_bytes
    {
        let cmsg_ptr = unsafe { base.add(offset) };
        let hdr = unsafe { std::ptr::read_unaligned(cmsg_ptr.cast::<libc::cmsghdr>()) };
        let total_len = hdr.cmsg_len as usize;
        if total_len < hdr_len || total_len > remaining {
            malformed = true;
            break;
        }
        let data_len = total_len - hdr_len;
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            let fd_size = std::mem::size_of::<RawFd>();
            if !data_len.is_multiple_of(fd_size) {
                malformed = true;
            }
            let count = data_len / fd_size;
            let data_ptr = unsafe { cmsg_ptr.add(hdr_len) };
            for i in 0..count {
                let mut fd: RawFd = -1;
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        data_ptr.add(i * fd_size),
                        (&mut fd as *mut RawFd).cast::<u8>(),
                        fd_size,
                    );
                }
                if fd >= 0 {
                    // Wrap every received fd immediately so error paths never leak descriptors.
                    newly_received.push(unsafe { OwnedFd::from_raw_fd(fd) });
                } else {
                    malformed = true;
                }
            }
        }
        let step = (unsafe { libc::CMSG_SPACE(data_len as libc::c_uint) } as usize)
            .max(total_len)
            .max(min_hdr_bytes);
        offset = match offset.checked_add(step) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    if controllen > 0 && offset == 0 {
        malformed = true;
    }

    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pool control message truncated",
        ));
    }
    if malformed {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed pool control message",
        ));
    }
    if out.len().saturating_add(newly_received.len()) > MAX_SCM_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many passed descriptors",
        ));
    }
    for owned in newly_received {
        set_cloexec_new(owned.as_raw_fd())?;
        out.push(owned);
    }
    Ok(())
}

fn recvmsg_exact(sock: &UnixStream, mut buf: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<()> {
    while !buf.is_empty() {
        let mut iov = [libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        }];
        let mut cmsg_buf = CmsgStorage([0u8; 128]);
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iov.as_mut_ptr();
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
        msg.msg_controllen = cmsg_buf.0.len() as libc::socklen_t;

        let rc = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        unsafe {
            extract_scm_rights(&msg, fds)?;
        }
        let n = rc as usize;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "pool peer closed socket",
            ));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

fn recv_frame_with_fds(sock: &UnixStream) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut received_fds = Vec::new();
    let mut len_hdr = [0u8; 4];
    recvmsg_exact(sock, &mut len_hdr, &mut received_fds)?;
    let payload_len = u32::from_le_bytes(len_hdr) as usize;
    if payload_len == 0 || payload_len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid pool frame length {payload_len}"),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    recvmsg_exact(sock, &mut payload, &mut received_fds)?;
    Ok((payload, received_fds))
}

fn send_frame(sock: &UnixStream, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pool frame length",
        ));
    }
    let len_hdr = (payload.len() as u32).to_le_bytes();
    if payload.len() <= 508 {
        let mut stack_buf = [0u8; 512];
        stack_buf[..4].copy_from_slice(&len_hdr);
        stack_buf[4..4 + payload.len()].copy_from_slice(payload);
        let mut s = sock;
        return s.write_all(&stack_buf[..4 + payload.len()]);
    }

    let total_len = 4 + payload.len();
    let iov = [
        libc::iovec {
            iov_base: len_hdr.as_ptr() as *mut libc::c_void,
            iov_len: 4,
        },
        libc::iovec {
            iov_base: payload.as_ptr() as *mut libc::c_void,
            iov_len: payload.len(),
        },
    ];
    let sent = loop {
        let rc = unsafe { libc::writev(sock.as_raw_fd(), iov.as_ptr(), 2) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        break rc as usize;
    };
    if sent == 0 {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "zero-byte writev on pool stream",
        ));
    }
    if sent < total_len {
        let mut s = sock;
        if sent < 4 {
            s.write_all(&len_hdr[sent..])?;
            s.write_all(payload)?;
        } else {
            s.write_all(&payload[sent - 4..])?;
        }
    }
    Ok(())
}

fn create_cancel_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if let Err(err) = set_cloexec_new(fds[0]).and_then(|()| set_cloexec_new(fds[1])) {
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return Err(err);
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn recv_frame(sock: &UnixStream) -> io::Result<Vec<u8>> {
    let mut s = sock;
    let mut len_hdr = [0u8; 4];
    s.read_exact(&mut len_hdr)?;
    let payload_len = u32::from_le_bytes(len_hdr) as usize;
    if payload_len == 0 || payload_len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid pool frame length {payload_len}"),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    s.read_exact(&mut payload)?;
    Ok(payload)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
}

impl FileStamp {
    fn from_path_opt(path: &Path) -> io::Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(Self {
                dev: meta.dev(),
                ino: meta.ino(),
                size: meta.size(),
                mtime_sec: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestStamp {
    manifest: FileStamp,
    mem: Option<FileStamp>,
    state: Option<FileStamp>,
    disk: Option<FileStamp>,
    runtime: Option<FileStamp>,
}

impl ManifestStamp {
    fn capture(manifest_path: &Path) -> io::Result<Self> {
        let meta = fs::symlink_metadata(manifest_path)?;
        let dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
        Ok(Self {
            manifest: FileStamp {
                dev: meta.dev(),
                ino: meta.ino(),
                size: meta.size(),
                mtime_sec: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
            },
            mem: FileStamp::from_path_opt(&dir.join("base.mem"))?,
            state: FileStamp::from_path_opt(&dir.join("base.state"))?,
            disk: FileStamp::from_path_opt(&dir.join("base.ext4"))?,
            runtime: FileStamp::from_path_opt(&dir.join("cowfile.runtime.json"))?,
        })
    }
}

struct WarmingWorker {
    child: WorkerProc,
    sock: UnixStream,
    generation: u64,
    spawned_at: Instant,
    is_initial: bool,
}

struct ReadyWorker {
    child: WorkerProc,
    sock: UnixStream,
    generation: u64,
}

struct BusyWorker {
    child: WorkerProc,
    // Kept open for the duration of execution so coordinator death can cancel the guest.
    supervisor: Option<UnixStream>,
    expected_exit: bool,
}

enum ClientReadState {
    Incomplete,
    Complete(Vec<u8>, Vec<OwnedFd>),
    Closed,
}

struct PendingClient {
    stream: UnixStream,
    buf: Vec<u8>,
    expected_len: Option<usize>,
    fds: Vec<OwnedFd>,
    deadline: Instant,
}

impl PendingClient {
    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            buf: Vec::new(),
            expected_len: None,
            fds: Vec::new(),
            deadline: Instant::now() + CLIENT_HANDSHAKE_TIMEOUT,
        })
    }

    fn try_read_step(&mut self) -> ClientReadState {
        let mut scratch = [0u8; 4096];
        loop {
            let mut iov = [libc::iovec {
                iov_base: scratch.as_mut_ptr().cast(),
                iov_len: scratch.len(),
            }];
            let mut cmsg_buf = CmsgStorage([0u8; 128]);
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = iov.as_mut_ptr();
            msg.msg_iovlen = 1;
            msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_buf.0.len() as libc::socklen_t;

            let rc =
                unsafe { libc::recvmsg(self.stream.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                match err.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => return ClientReadState::Incomplete,
                    _ => return ClientReadState::Closed,
                }
            }
            if unsafe { extract_scm_rights(&msg, &mut self.fds) }.is_err() {
                return ClientReadState::Closed;
            }

            let n = rc as usize;
            if n == 0 {
                return ClientReadState::Closed;
            }
            if self.buf.is_empty() && self.expected_len.is_none() && n >= 4 {
                let len = u32::from_le_bytes(scratch[..4].try_into().unwrap()) as usize;
                if len == 0 || len > MAX_FRAME_BYTES {
                    return ClientReadState::Closed;
                }
                if n == 4 + len {
                    let payload = scratch[4..4 + len].to_vec();
                    let fds = std::mem::take(&mut self.fds);
                    return ClientReadState::Complete(payload, fds);
                }
                if n > 4 + len {
                    return ClientReadState::Closed;
                }
                self.expected_len = Some(len);
                let want = (4 + len).min(64 * 1024);
                if self.buf.try_reserve(want).is_err() {
                    return ClientReadState::Closed;
                }
                self.buf.extend_from_slice(&scratch[..n]);
                continue;
            }
            if self.buf.len() + n > 4 + MAX_FRAME_BYTES {
                return ClientReadState::Closed;
            }
            self.buf.extend_from_slice(&scratch[..n]);

            if self.expected_len.is_none() && self.buf.len() >= 4 {
                let len = u32::from_le_bytes(self.buf[..4].try_into().unwrap()) as usize;
                if len == 0 || len > MAX_FRAME_BYTES {
                    return ClientReadState::Closed;
                }
                self.expected_len = Some(len);
                let want = (4 + len).min(64 * 1024).saturating_sub(self.buf.len());
                if want > 0 && self.buf.try_reserve(want).is_err() {
                    return ClientReadState::Closed;
                }
            }
            if let Some(len) = self.expected_len {
                if self.buf.len() == 4 + len {
                    let payload = self.buf.split_off(4);
                    let fds = std::mem::take(&mut self.fds);
                    return ClientReadState::Complete(payload, fds);
                }
                if self.buf.len() > 4 + len {
                    return ClientReadState::Closed;
                }
            }
        }
    }
}

struct Coordinator {
    snapshot: String,
    manifest_path: PathBuf,
    sock_path: PathBuf,
    pid_path: PathBuf,
    executable: PathBuf,
    target_size: usize,
    listener: UnixListener,
    stop_sig: StopSignalState,
    _lock_file: File,
    stamp: Option<ManifestStamp>,
    generation: u64,
    warming: Vec<WarmingWorker>,
    ready: VecDeque<ReadyWorker>,
    busy: Vec<BusyWorker>,
    pending: Vec<PendingClient>,
    reload_waiters: Vec<UnixStream>,
    pollfds: Vec<libc::pollfd>,
    ready_indices: Vec<usize>,
    hup_indices: Vec<usize>,
    pending_indices: Vec<usize>,
    ready_pipe: Option<File>,
    initial_failures: usize,
    consecutive_warm_failures: u32,
    next_refill_at: Option<Instant>,
    accept_backoff_until: Option<Instant>,
    started_at: Instant,
    first_ready_ms: Option<f64>,
    full_ready_ms: Option<f64>,
    replenish_count: u64,
    replenish_total_ms: f64,
    last_replenish_ms: Option<f64>,
    max_replenish_ms: f64,
    window_min_ready: usize,
    window_max_replenish_ms: f64,
    hits: u64,
    busy_rejects: u64,
    stale_rejects: u64,
    worker_failures: u64,
    client_timeouts: u64,
    #[cfg(debug_assertions)]
    injected_spawn_failures: usize,
    #[cfg(debug_assertions)]
    injected_warm_failures: usize,
    #[cfg(debug_assertions)]
    injected_reload_failures: usize,
}

#[cfg(debug_assertions)]
fn test_failure_count(name: &str) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

impl Coordinator {
    fn spawn_worker(&mut self, is_initial: bool) -> io::Result<()> {
        #[cfg(debug_assertions)]
        if self.injected_spawn_failures > 0
            && (self
                .ready
                .iter()
                .any(|worker| worker.generation == self.generation)
                || self
                    .warming
                    .iter()
                    .any(|worker| worker.generation == self.generation))
        {
            self.injected_spawn_failures -= 1;
            return Err(io::Error::other("injected test worker spawn failure"));
        }

        #[cfg(debug_assertions)]
        let inject_warm_failure = if self.injected_warm_failures > 0 {
            self.injected_warm_failures -= 1;
            true
        } else {
            false
        };

        let mut fds = [-1 as libc::c_int; 2];
        if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let host_fd = fds[0];
        let child_fd = fds[1];
        if let Err(err) = set_cloexec_new(host_fd).and_then(|()| set_cloexec_new(child_fd)) {
            unsafe {
                libc::close(host_fd);
                libc::close(child_fd);
            }
            return Err(err);
        }

        let spawned_at = Instant::now();
        let child = match spawn_worker_posix_spawn(
            &self.executable,
            &self.snapshot,
            child_fd,
            #[cfg(debug_assertions)]
            inject_warm_failure,
        ) {
            Ok(child) => child,
            Err(err) => {
                unsafe {
                    libc::close(host_fd);
                    libc::close(child_fd);
                }
                return Err(err);
            }
        };
        unsafe {
            libc::close(child_fd);
        }
        let sock = unsafe { UnixStream::from_raw_fd(host_fd) };
        self.warming.push(WarmingWorker {
            child,
            sock,
            generation: self.generation,
            spawned_at,
            is_initial,
        });
        Ok(())
    }

    fn record_warm_failure(&mut self, is_initial: bool) {
        self.worker_failures += 1;
        if is_initial {
            self.initial_failures += 1;
        } else {
            self.consecutive_warm_failures = self.consecutive_warm_failures.saturating_add(1);
            if self.consecutive_warm_failures < REFILL_CIRCUIT_BREAKER_THRESHOLD {
                self.next_refill_at =
                    Some(Instant::now() + refill_backoff(self.consecutive_warm_failures));
            } else {
                self.next_refill_at = None;
            }
        }
    }

    fn refill(&mut self, is_initial: bool) {
        if !is_initial {
            if self.consecutive_warm_failures >= REFILL_CIRCUIT_BREAKER_THRESHOLD {
                return;
            }
            if let Some(when) = self.next_refill_at
                && Instant::now() < when
            {
                return;
            }
            self.next_refill_at = None;
        }
        let active_matching = self
            .ready
            .iter()
            .filter(|w| w.generation == self.generation)
            .count()
            + self
                .warming
                .iter()
                .filter(|w| w.generation == self.generation)
                .count();
        for _ in active_matching..self.target_size {
            if let Err(err) = self.spawn_worker(is_initial) {
                eprintln!("cowsh pool: failed to spawn worker: {err}");
                self.record_warm_failure(is_initial);
                break;
            }
        }
    }

    fn reap_children(&mut self) {
        let mut failures = 0;
        self.busy
            .retain_mut(|worker| match worker.child.try_wait() {
                Ok(Some(succeeded)) => {
                    if !succeeded && !worker.expected_exit {
                        failures += 1;
                    }
                    worker.supervisor.take();
                    false
                }
                Err(_) => {
                    if !worker.expected_exit {
                        failures += 1;
                    }
                    worker.supervisor.take();
                    let _ = worker.child.kill();
                    let _ = worker.child.wait();
                    false
                }
                Ok(None) => true,
            });
        self.worker_failures += failures as u64;
    }

    fn discard_stale_workers(&mut self) {
        self.generation = self.generation.saturating_add(1);
        for w in self.ready.drain(..) {
            drop(w.sock);
            self.busy.push(BusyWorker {
                child: w.child,
                supervisor: None,
                expected_exit: true,
            });
        }
        self.window_min_ready = self.window_min_ready.min(self.ready.len());
        for mut w in self.warming.drain(..) {
            drop(w.sock);
            let _ = w.child.kill();
            self.busy.push(BusyWorker {
                child: w.child,
                supervisor: None,
                expected_exit: true,
            });
        }
    }

    fn maybe_notify_ready(&mut self) {
        let ready_now = self
            .ready
            .iter()
            .filter(|w| w.generation == self.generation)
            .count();
        if self.full_ready_ms.is_none() && ready_now >= self.target_size {
            self.full_ready_ms = Some(elapsed_ms(self.started_at));
        }

        if self.ready_pipe.is_some()
            && ready_now < self.target_size
            && self.warming.is_empty()
            && self.initial_failures < self.target_size
        {
            self.refill(true);
        }

        if let Some(mut pipe) = self.ready_pipe.take() {
            if ready_now >= self.target_size {
                let _ = pipe.write_all(b"OK\n");
                let _ = pipe.flush();
                return;
            }
            if self.warming.is_empty()
                && ready_now < self.target_size
                && self.initial_failures >= self.target_size
            {
                let _ = pipe.write_all(b"ERR:could not start requested pool size\n");
                let _ = pipe.flush();
                STOP_SIGNALED.store(true, Ordering::SeqCst);
                self.stop_sig.wake();
                return;
            }
            self.ready_pipe = Some(pipe);
        }

        if !self.reload_waiters.is_empty()
            && self.warming.iter().all(|w| w.generation != self.generation)
        {
            let reply = if ready_now >= self.target_size {
                RESP_OK
            } else {
                RESP_ERROR
            };
            for waiter in self.reload_waiters.drain(..) {
                let _ = waiter.set_write_timeout(Some(Duration::from_millis(50)));
                let _ = send_frame(&waiter, &[reply]);
            }
        }
    }

    fn handle_warming_events(&mut self, ready_indices: &[usize]) {
        // Process in reverse index order so swap_remove preserves earlier indices.
        for &idx in ready_indices.iter().rev() {
            let mut w = self.warming.swap_remove(idx);
            let _ = w.sock.set_read_timeout(Some(Duration::from_millis(50)));
            match recv_frame(&w.sock) {
                Ok(frame) if frame.first() == Some(&WORKER_READY) => {
                    if w.generation == self.generation {
                        self.consecutive_warm_failures = 0;
                        self.next_refill_at = None;
                        if self.first_ready_ms.is_none() {
                            self.first_ready_ms = Some(elapsed_ms(self.started_at));
                        }
                        if !w.is_initial {
                            let warm_ms = elapsed_ms(w.spawned_at);
                            self.replenish_count += 1;
                            self.replenish_total_ms += warm_ms;
                            self.last_replenish_ms = Some(warm_ms);
                            if warm_ms > self.max_replenish_ms {
                                self.max_replenish_ms = warm_ms;
                            }
                            if warm_ms > self.window_max_replenish_ms {
                                self.window_max_replenish_ms = warm_ms;
                            }
                        }
                        self.ready.push_back(ReadyWorker {
                            child: w.child,
                            sock: w.sock,
                            generation: w.generation,
                        });
                    } else {
                        drop(w.sock);
                        let _ = w.child.kill();
                        self.busy.push(BusyWorker {
                            child: w.child,
                            supervisor: None,
                            expected_exit: true,
                        });
                    }
                }
                Ok(frame) if frame.first() == Some(&WORKER_ERR) => {
                    let msg = String::from_utf8_lossy(&frame[1..]);
                    eprintln!(
                        "cowsh pool: worker failed to warm `{}`: {msg}",
                        self.snapshot
                    );
                    if w.generation == self.generation {
                        self.record_warm_failure(w.is_initial);
                    }
                    drop(w.sock);
                    let _ = w.child.kill();
                    self.busy.push(BusyWorker {
                        child: w.child,
                        supervisor: None,
                        expected_exit: true,
                    });
                }
                Ok(_) | Err(_) => {
                    if w.generation == self.generation {
                        self.record_warm_failure(w.is_initial);
                    }
                    drop(w.sock);
                    let _ = w.child.kill();
                    self.busy.push(BusyWorker {
                        child: w.child,
                        supervisor: None,
                        expected_exit: true,
                    });
                }
            }
        }
    }

    fn handle_ready_hup(&mut self, hup_indices: &[usize]) {
        for &idx in hup_indices.iter().rev() {
            if let Some(mut w) = self.ready.remove(idx) {
                self.worker_failures += 1;
                drop(w.sock);
                let _ = w.child.kill();
                self.busy.push(BusyWorker {
                    child: w.child,
                    supervisor: None,
                    expected_exit: true,
                });
            }
        }
        self.window_min_ready = self.window_min_ready.min(self.ready.len());
    }

    fn collect_memory_metrics(&self) -> (u64, u64, u64, u64, Option<u64>, Option<u64>) {
        let (coord_phys, coord_rss) = read_pid_rusage(std::process::id()).unwrap_or((0, 0));
        let mut workers_phys = 0u64;
        let mut workers_rss = 0u64;
        let mut idle_phys_sum = 0u64;
        let mut idle_rss_sum = 0u64;
        let mut idle_count = 0u64;

        for w in &self.ready {
            if let Some((phys, rss)) = read_pid_rusage(w.child.id()) {
                workers_phys = workers_phys.saturating_add(phys);
                workers_rss = workers_rss.saturating_add(rss);
                idle_phys_sum = idle_phys_sum.saturating_add(phys);
                idle_rss_sum = idle_rss_sum.saturating_add(rss);
                idle_count += 1;
            }
        }
        for w in &self.warming {
            if let Some((phys, rss)) = read_pid_rusage(w.child.id()) {
                workers_phys = workers_phys.saturating_add(phys);
                workers_rss = workers_rss.saturating_add(rss);
            }
        }
        for c in &self.busy {
            if let Some((phys, rss)) = read_pid_rusage(c.child.id()) {
                workers_phys = workers_phys.saturating_add(phys);
                workers_rss = workers_rss.saturating_add(rss);
            }
        }
        let idle_phys_avg = (idle_count > 0).then(|| idle_phys_sum / idle_count);
        let idle_rss_avg = (idle_count > 0).then(|| idle_rss_sum / idle_count);
        (
            coord_phys,
            coord_rss,
            workers_phys,
            workers_rss,
            idle_phys_avg,
            idle_rss_avg,
        )
    }

    fn dispatch_client(&mut self, client: UnixStream, mut frame: Vec<u8>, fds: Vec<OwnedFd>) {
        let coord_recv_ticks = host_ticks();
        let _ = client.set_nonblocking(false);
        let _ = client.set_write_timeout(Some(Duration::from_millis(250)));

        let Ok((op, body)) = decode_header(&frame) else {
            let _ = send_frame(&client, &[RESP_ERROR]);
            return;
        };

        match op {
            OP_STATUS => {
                if !fds.is_empty() || body.len() > 2 {
                    drop(fds);
                    let _ = send_frame(&client, &[RESP_ERROR]);
                    return;
                }
                drop(fds);
                self.reap_children();
                let reset_window = body.first().copied() == Some(1);
                let include_memory = body.get(1).copied() != Some(0);
                let (coord_phys, coord_rss, workers_phys, workers_rss, idle_phys_avg, idle_rss_avg) =
                    if include_memory {
                        self.collect_memory_metrics()
                    } else {
                        (0, 0, 0, 0, None, None)
                    };
                let ready_pids: Vec<u32> = if include_memory {
                    self.ready.iter().map(|w| w.child.id()).collect()
                } else {
                    Vec::new()
                };
                let busy_pids: Vec<u32> = if include_memory {
                    self.busy.iter().map(|w| w.child.id()).collect()
                } else {
                    Vec::new()
                };
                let warming_pids: Vec<u32> = if include_memory {
                    self.warming.iter().map(|w| w.child.id()).collect()
                } else {
                    Vec::new()
                };
                let avg_replenish_ms = if self.replenish_count > 0 {
                    Some(self.replenish_total_ms / self.replenish_count as f64)
                } else {
                    None
                };
                let max_replenish_ms = (self.replenish_count > 0).then_some(self.max_replenish_ms);
                let payload = json!({
                    "running": true,
                    "snapshot": self.snapshot,
                    "pid": std::process::id(),
                    "target_size": self.target_size,
                    "ready": self.ready.len(),
                    "ready_pids": ready_pids,
                    "busy_pids": busy_pids,
                    "warming": self.warming.len(),
                    "warming_pids": warming_pids,
                    "busy": self.busy.len(),
                    "first_ready_ms": self.first_ready_ms,
                    "full_ready_ms": self.full_ready_ms,
                    "avg_replenish_ms": avg_replenish_ms,
                    "last_replenish_ms": self.last_replenish_ms,
                    "max_replenish_ms": max_replenish_ms,
                    "replenish_samples": self.replenish_count,
                    "replenish_total_ms": self.replenish_total_ms,
                    "window_min_ready": self.window_min_ready,
                    "window_max_replenish_ms": self.window_max_replenish_ms,
                    "hits": self.hits,
                    "busy_rejects": self.busy_rejects,
                    "stale_rejects": self.stale_rejects,
                    "worker_failures": self.worker_failures,
                    "client_timeouts": self.client_timeouts,
                    "coordinator_phys_bytes": coord_phys,
                    "coordinator_rss_bytes": coord_rss,
                    "workers_phys_bytes": workers_phys,
                    "workers_rss_bytes": workers_rss,
                    "idle_worker_phys_avg_bytes": idle_phys_avg,
                    "idle_worker_rss_avg_bytes": idle_rss_avg,
                });
                if reset_window {
                    self.window_min_ready = self.ready.len();
                    self.window_max_replenish_ms = 0.0;
                }
                let bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
                let mut resp = Vec::with_capacity(1 + bytes.len());
                resp.push(RESP_STATUS);
                resp.extend_from_slice(&bytes);
                let _ = send_frame(&client, &resp);
            }
            OP_STOP => {
                if !fds.is_empty() || !body.is_empty() {
                    drop(fds);
                    let _ = send_frame(&client, &[RESP_ERROR]);
                    return;
                }
                drop(fds);
                let _ = send_frame(&client, &[RESP_OK]);
                STOP_SIGNALED.store(true, Ordering::SeqCst);
                self.stop_sig.wake();
            }
            OP_RELOAD => {
                if !fds.is_empty() || !body.is_empty() {
                    drop(fds);
                    let _ = send_frame(&client, &[RESP_ERROR]);
                    return;
                }
                drop(fds);
                if self.reload_waiters.len() >= MAX_RELOAD_WAITERS {
                    let _ = send_frame(&client, &[RESP_BUSY]);
                    return;
                }
                self.stamp = ManifestStamp::capture(&self.manifest_path).ok();
                self.consecutive_warm_failures = 0;
                self.next_refill_at = None;
                self.discard_stale_workers();
                #[cfg(debug_assertions)]
                if self.injected_reload_failures > 0 {
                    self.injected_reload_failures -= 1;
                    self.injected_spawn_failures = 1;
                }
                self.refill(false);
                if self.warming.is_empty() {
                    let reply = if self.ready.len() >= self.target_size {
                        RESP_OK
                    } else {
                        RESP_ERROR
                    };
                    let _ = send_frame(&client, &[reply]);
                } else {
                    self.reload_waiters.push(client);
                }
            }
            OP_EXEC => {
                let Ok(expected_fds) = ExecRequest::validate_payload(body) else {
                    let _ = send_frame(&client, &[RESP_ERROR]);
                    return;
                };
                if fds.len() != expected_fds {
                    let _ = send_frame(&client, &[RESP_ERROR]);
                    return;
                }
                match ManifestStamp::capture(&self.manifest_path) {
                    Ok(cur) if self.stamp.as_ref() == Some(&cur) => {}
                    Ok(cur) => {
                        self.stale_rejects += 1;
                        self.stamp = Some(cur);
                        self.discard_stale_workers();
                        self.refill(false);
                        let _ = send_frame(&client, &[RESP_STALE]);
                        return;
                    }
                    Err(_) => {
                        self.stale_rejects += 1;
                        self.stamp = None;
                        self.discard_stale_workers();
                        let _ = send_frame(&client, &[RESP_STALE]);
                        return;
                    }
                }

                // Clear coordinator write timeout before transferring client_fd to worker, since
                // guest commands may run indefinitely (subject to user --timeout).
                let _ = client.set_write_timeout(None);

                let trace_enabled = frame[20] != 0;
                if trace_enabled && frame.len() >= TRACE_COORD_DISPATCH_TICKS_OFFSET + 8 {
                    frame[TRACE_COORD_RECV_TICKS_OFFSET..TRACE_COORD_RECV_TICKS_OFFSET + 8]
                        .copy_from_slice(&coord_recv_ticks.to_le_bytes());
                }

                let mut pass_fds = [-1 as RawFd; 7];
                pass_fds[0] = fds[0].as_raw_fd();
                pass_fds[1] = fds[1].as_raw_fd();
                pass_fds[2] = fds[2].as_raw_fd();
                pass_fds[3] = client.as_raw_fd();
                pass_fds[4] = fds[3].as_raw_fd();
                let mut pass_len = 5;
                for extra in &fds[4..] {
                    pass_fds[pass_len] = extra.as_raw_fd();
                    pass_len += 1;
                }
                let mut dispatched = false;
                while let Some(mut worker) = self.ready.pop_front() {
                    if worker.generation != self.generation {
                        drop(worker.sock);
                        let _ = worker.child.kill();
                        self.busy.push(BusyWorker {
                            child: worker.child,
                            supervisor: None,
                            expected_exit: true,
                        });
                        continue;
                    }
                    if trace_enabled && frame.len() >= TRACE_COORD_DISPATCH_TICKS_OFFSET + 8 {
                        let dispatch_ticks = host_ticks();
                        frame[TRACE_COORD_DISPATCH_TICKS_OFFSET
                            ..TRACE_COORD_DISPATCH_TICKS_OFFSET + 8]
                            .copy_from_slice(&dispatch_ticks.to_le_bytes());
                    }
                    let _ = worker
                        .sock
                        .set_write_timeout(Some(Duration::from_millis(250)));
                    if send_frame_with_fds(&worker.sock, &frame, &pass_fds[..pass_len]).is_ok() {
                        let _ = worker.sock.set_write_timeout(None);
                        self.busy.push(BusyWorker {
                            child: worker.child,
                            supervisor: Some(worker.sock),
                            expected_exit: false,
                        });
                        self.hits += 1;
                        dispatched = true;
                        break;
                    }
                    self.worker_failures += 1;
                    drop(worker.sock);
                    let _ = worker.child.kill();
                    self.busy.push(BusyWorker {
                        child: worker.child,
                        supervisor: None,
                        expected_exit: true,
                    });
                }
                self.window_min_ready = self.window_min_ready.min(self.ready.len());
                if dispatched {
                    self.refill(false);
                } else {
                    self.busy_rejects += 1;
                    let _ = send_frame(&client, &[RESP_BUSY]);
                    self.refill(false);
                }
            }
            _ => {
                drop(fds);
                let _ = send_frame(&client, &[RESP_ERROR]);
            }
        }
    }

    fn expire_pending_clients(&mut self, now: Instant) {
        let mut i = self.pending.len();
        while i > 0 {
            i -= 1;
            if now >= self.pending[i].deadline {
                self.client_timeouts += 1;
                self.pending.swap_remove(i);
            }
        }
    }

    fn run(mut self) -> io::Result<()> {
        self.refill(true);
        while !STOP_SIGNALED.load(Ordering::SeqCst) {
            self.reap_children();
            self.expire_pending_clients(Instant::now());
            self.maybe_notify_ready();
            if self.ready_pipe.is_none()
                && self.reload_waiters.is_empty()
                && let Some(when) = self.next_refill_at
                && Instant::now() >= when
            {
                self.refill(false);
            }
            if STOP_SIGNALED.load(Ordering::SeqCst) {
                break;
            }

            let now = Instant::now();
            if self.accept_backoff_until.is_some_and(|until| now >= until) {
                self.accept_backoff_until = None;
            }
            let listen_listener =
                self.pending.len() < MAX_PENDING_CLIENTS && self.accept_backoff_until.is_none();
            let listener_start = 1usize; // slot 0 is always the self-pipe stop fd.
            let warming_start = listener_start + usize::from(listen_listener);
            let ready_start = warming_start + self.warming.len();
            let pending_start = ready_start + self.ready.len();
            self.pollfds.clear();
            self.pollfds.push(libc::pollfd {
                fd: self.stop_sig.rd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            if listen_listener {
                self.pollfds.push(libc::pollfd {
                    fd: self.listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for w in &self.warming {
                self.pollfds.push(libc::pollfd {
                    fd: w.sock.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for w in &self.ready {
                self.pollfds.push(libc::pollfd {
                    fd: w.sock.as_raw_fd(),
                    // XNU poll() ignores fds with `events = 0`; an idle worker sends zero bytes
                    // after WORKER_READY, so POLLIN fires immediately on EOF/crash (`POLLIN | POLLHUP`).
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for p in &self.pending {
                self.pollfds.push(libc::pollfd {
                    fd: p.stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }

            let mut next_timeout_ms: Option<i32> = None;
            let mut clamp_timeout = |dur: Duration| {
                let ms = (dur.as_millis() as i32).clamp(1, 50);
                next_timeout_ms = Some(next_timeout_ms.map_or(ms, |cur| cur.min(ms)));
            };
            if let Some(min_dl) = self.pending.iter().map(|p| p.deadline).min() {
                clamp_timeout(min_dl.saturating_duration_since(now));
            }
            if let Some(refill_at) = self.next_refill_at {
                clamp_timeout(refill_at.saturating_duration_since(now));
            }
            if let Some(accept_at) = self.accept_backoff_until {
                clamp_timeout(accept_at.saturating_duration_since(now));
            }
            let timeout_ms = if let Some(ms) = next_timeout_ms {
                ms
            } else if self.ready_pipe.is_some() || !self.busy.is_empty() || !self.warming.is_empty()
            {
                50
            } else {
                -1
            };

            let rc = unsafe {
                libc::poll(
                    self.pollfds.as_mut_ptr(),
                    self.pollfds.len() as libc::nfds_t,
                    timeout_ms,
                )
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if (self.pollfds[0].revents & libc::POLLIN) != 0 || STOP_SIGNALED.load(Ordering::SeqCst)
            {
                break;
            }

            let mut ready_indices = std::mem::take(&mut self.ready_indices);
            let mut hup_indices = std::mem::take(&mut self.hup_indices);
            let mut pending_indices = std::mem::take(&mut self.pending_indices);
            ready_indices.clear();
            hup_indices.clear();
            pending_indices.clear();

            for i in 0..self.warming.len() {
                if self.pollfds[warming_start + i].revents
                    & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                    != 0
                {
                    ready_indices.push(i);
                }
            }
            for i in 0..self.ready.len() {
                if self.pollfds[ready_start + i].revents
                    & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                    != 0
                {
                    hup_indices.push(i);
                }
            }
            for i in 0..self.pending.len() {
                if self.pollfds[pending_start + i].revents
                    & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)
                    != 0
                {
                    pending_indices.push(i);
                }
            }

            if !ready_indices.is_empty() {
                self.handle_warming_events(&ready_indices);
                if self.ready_pipe.is_none() && self.reload_waiters.is_empty() {
                    self.refill(false);
                }
            }
            if !hup_indices.is_empty() {
                self.handle_ready_hup(&hup_indices);
                self.refill(false);
            }

            for idx in pending_indices.drain(..).rev() {
                let state = self.pending[idx].try_read_step();
                match state {
                    ClientReadState::Incomplete => {}
                    ClientReadState::Closed => {
                        self.pending.swap_remove(idx);
                    }
                    ClientReadState::Complete(frame, fds) => {
                        let client = self.pending.swap_remove(idx).stream;
                        self.dispatch_client(client, frame, fds);
                    }
                }
            }
            self.ready_indices = ready_indices;
            self.hup_indices = hup_indices;
            self.pending_indices = pending_indices;

            if listen_listener && (self.pollfds[listener_start].revents & libc::POLLIN) != 0 {
                while self.pending.len() < MAX_PENDING_CLIENTS {
                    match self.listener.accept() {
                        Ok((stream, _)) => {
                            if !verify_peer_same_uid(&stream) {
                                continue;
                            }
                            if let Ok(mut pending) = PendingClient::new(stream) {
                                match pending.try_read_step() {
                                    ClientReadState::Complete(frame, fds) => {
                                        self.dispatch_client(pending.stream, frame, fds);
                                    }
                                    ClientReadState::Incomplete => {
                                        self.pending.push(pending);
                                    }
                                    ClientReadState::Closed => {}
                                }
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e)
                            if matches!(
                                e.raw_os_error(),
                                Some(libc::ECONNABORTED | libc::EPROTO)
                            ) =>
                        {
                            continue;
                        }
                        Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => {
                            self.accept_backoff_until =
                                Some(Instant::now() + Duration::from_millis(25));
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                    if STOP_SIGNALED.load(Ordering::SeqCst) {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.stop_sig.disarm();
        self.pending.clear();
        self.reload_waiters.clear();
        self.generation = self.generation.saturating_add(1);
        // Tear down warming, standby, and active supervisor channels first so all workers exit concurrently.
        let mut warming_children: Vec<WorkerProc> = self
            .warming
            .drain(..)
            .map(|mut w| {
                drop(w.sock);
                let _ = w.child.kill();
                w.child
            })
            .collect();
        let mut ready_children: Vec<WorkerProc> = self
            .ready
            .drain(..)
            .map(|w| {
                // Closing the channel socket tells idle standby workers to exit cleanly.
                drop(w.sock);
                w.child
            })
            .collect();
        for worker in &mut self.busy {
            // Closing the supervisor channel asks the worker to cancel its guest.
            worker.supervisor.take();
        }
        let warming_summary =
            shutdown_wait_and_escalate(&mut warming_children, BUSY_CANCEL_GRACE, BUSY_TERM_GRACE);
        let ready_summary =
            shutdown_wait_and_escalate(&mut ready_children, BUSY_CANCEL_GRACE, BUSY_TERM_GRACE);
        let mut busy_children: Vec<BusyWorker> = std::mem::take(&mut self.busy);
        let summary =
            shutdown_wait_and_escalate(&mut busy_children, BUSY_CANCEL_GRACE, BUSY_TERM_GRACE);
        let total_wait_errors =
            warming_summary.wait_errors + ready_summary.wait_errors + summary.wait_errors;
        if total_wait_errors > 0 {
            eprintln!(
                "cowsh pool: coordinator shutdown encountered {total_wait_errors} child wait error(s)"
            );
        }
        let _ = fs::remove_file(&self.sock_path);
        let _ = fs::remove_file(&self.pid_path);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ShutdownSummary {
    cancel_timed_out: bool,
    term_timed_out: bool,
    sigterm_sent: usize,
    sigkill_sent: usize,
    wait_errors: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TryWaitState {
    Exited,
    Running,
    AlreadyReaped,
    Error,
}

trait ShutdownChild {
    fn try_wait_state(&mut self) -> TryWaitState;
    fn send_signal(&mut self, signal: libc::c_int) -> bool;
    fn wait_reap(&mut self) -> bool;
}

impl ShutdownChild for WorkerProc {
    fn try_wait_state(&mut self) -> TryWaitState {
        match self.try_wait() {
            Ok(Some(_)) => TryWaitState::Exited,
            Ok(None) => TryWaitState::Running,
            Err(err) if err.raw_os_error() == Some(libc::ECHILD) => TryWaitState::AlreadyReaped,
            Err(_) => TryWaitState::Error,
        }
    }

    fn send_signal(&mut self, signal: libc::c_int) -> bool {
        if !matches!(
            self.try_wait_state(),
            TryWaitState::Running | TryWaitState::Error
        ) {
            return false;
        }
        let rc = unsafe { libc::kill(self.id() as libc::pid_t, signal) };
        rc == 0
    }

    fn wait_reap(&mut self) -> bool {
        match self.wait() {
            Ok(_) => true,
            Err(err) => err.raw_os_error() == Some(libc::ECHILD),
        }
    }
}

impl ShutdownChild for BusyWorker {
    fn try_wait_state(&mut self) -> TryWaitState {
        self.child.try_wait_state()
    }

    fn send_signal(&mut self, signal: libc::c_int) -> bool {
        self.child.send_signal(signal)
    }

    fn wait_reap(&mut self) -> bool {
        self.child.wait_reap()
    }
}

fn wait_for_children_exited<C: ShutdownChild>(workers: &mut [C], grace: Duration) -> (bool, usize) {
    if workers.is_empty() {
        return (true, 0);
    }
    let deadline = Instant::now() + grace;
    let mut backoff = Duration::from_micros(200);
    let max_backoff = Duration::from_millis(5);
    loop {
        let mut still_running_or_unknown = false;
        let mut error_count = 0usize;
        for worker in workers.iter_mut() {
            match worker.try_wait_state() {
                TryWaitState::Exited | TryWaitState::AlreadyReaped => {}
                TryWaitState::Running => still_running_or_unknown = true,
                TryWaitState::Error => {
                    // Never assume an unreadable try_wait state has exited cleanly.
                    still_running_or_unknown = true;
                    error_count += 1;
                }
            }
        }
        if !still_running_or_unknown {
            return (true, 0);
        }
        let now = Instant::now();
        if now >= deadline {
            return (false, error_count);
        }
        std::thread::sleep(backoff.min(deadline.saturating_duration_since(now)));
        backoff = (backoff * 2).min(max_backoff);
    }
}

fn signal_children<C: ShutdownChild>(workers: &mut [C], signal: libc::c_int) -> usize {
    let mut sent = 0usize;
    for worker in workers {
        if worker.send_signal(signal) {
            sent += 1;
        }
    }
    sent
}

fn shutdown_wait_and_escalate<C: ShutdownChild>(
    workers: &mut [C],
    cancel_grace: Duration,
    term_grace: Duration,
) -> ShutdownSummary {
    let mut summary = ShutdownSummary::default();
    if workers.is_empty() {
        return summary;
    }

    let (exited, cancel_errs) = wait_for_children_exited(workers, cancel_grace);
    summary.wait_errors += cancel_errs;
    if !exited {
        summary.cancel_timed_out = true;
        summary.sigterm_sent = signal_children(workers, libc::SIGTERM);
        let (term_exited, term_errs) = wait_for_children_exited(workers, term_grace);
        summary.wait_errors += term_errs;
        if !term_exited {
            summary.term_timed_out = true;
            summary.sigkill_sent = signal_children(workers, libc::SIGKILL);
        }
    }

    for worker in workers.iter_mut() {
        if !worker.wait_reap() {
            summary.wait_errors += 1;
        }
    }
    summary
}

pub fn run_worker_from_inherited_fd(snapshot_name: &str) -> io::Result<()> {
    ignore_sigpipe();
    if unsafe { libc::fcntl(WORKER_CHANNEL_FD, libc::F_GETFD) } < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing inherited pool worker channel fd",
        ));
    }
    let _ = set_cloexec_new(WORKER_CHANNEL_FD);
    let channel = unsafe { UnixStream::from_raw_fd(WORKER_CHANNEL_FD) };

    #[cfg(debug_assertions)]
    if std::env::var_os("COWSH_TEST_POOL_FAIL_WORKER_WARMUP").is_some() {
        let mut msg = vec![WORKER_ERR];
        msg.extend_from_slice(b"injected test snapshot preparation failure");
        let _ = send_frame(&channel, &msg);
        return Err(io::Error::other(
            "injected test snapshot preparation failure",
        ));
    }

    #[cfg(debug_assertions)]
    if let Ok(delay_ms) = std::env::var("COWSH_TEST_POOL_WARM_DELAY_MS")
        && let Ok(delay_ms) = delay_ms.parse::<u64>()
    {
        std::thread::sleep(Duration::from_millis(delay_ms.min(10_000)));
    }

    let store = Store::open()?;
    let snapshot_dir = store.snapshot(snapshot_name)?;
    let vm = match PrewarmedVm::prepare_with_options(
        &snapshot_dir,
        None,
        Some(&store.tmp_dir()),
        false,
        false,
    ) {
        Ok(vm) => vm,
        Err(err) => {
            let mut msg = Vec::new();
            msg.push(WORKER_ERR);
            msg.extend_from_slice(err.to_string().as_bytes());
            let _ = send_frame(&channel, &msg);
            return Err(err);
        }
    };

    if send_frame(&channel, &[WORKER_READY]).is_err() {
        return Ok(());
    }

    let Ok((frame, fds)) = recv_frame_with_fds(&channel) else {
        // Coordinator stopped or reloaded cleanly before dispatching to this worker.
        return Ok(());
    };
    let worker_recv_ticks = host_ticks();
    // Keep the control channel open for the run so coordinator death becomes guest cancellation.

    let Ok((op, body)) = decode_header(&frame) else {
        return Ok(());
    };
    if op != OP_EXEC || fds.len() < 5 {
        return Ok(());
    }
    let mut fds = fds.into_iter();
    let stdin_owned = fds.next().unwrap();
    let stdout_owned = fds.next().unwrap();
    let stderr_owned = fds.next().unwrap();
    let client_owned = fds.next().unwrap();
    let cancel_owned = fds.next().unwrap();
    let client_sock = UnixStream::from(client_owned);

    let req = match ExecRequest::decode_payload(body) {
        Ok(req) => req,
        Err(err) => {
            send_error_reply(&client_sock, &err);
            return Err(err);
        }
    };
    let expected_extra = usize::from(req.has_signal_fd) + usize::from(req.has_resize_fd);
    if fds.len() != expected_extra {
        let err = io::Error::new(io::ErrorKind::InvalidData, "mismatched pool fd count");
        send_error_reply(&client_sock, &err);
        return Err(err);
    }
    let signal_owned = req.has_signal_fd.then(|| fds.next().unwrap());
    let resize_owned = req.has_resize_fd.then(|| fds.next().unwrap());

    let mut entropy = [0u8; 64];
    if unsafe { libc::getentropy(entropy.as_mut_ptr().cast(), entropy.len()) } != 0 {
        let err = io::Error::last_os_error();
        send_error_reply(&client_sock, &err);
        return Err(err);
    }
    let (unix_sec, unix_nsec) = match current_unix_time() {
        Ok(t) => t,
        Err(err) => {
            send_error_reply(&client_sock, &err);
            return Err(err);
        }
    };
    let wake = cowsh_vmm::protocol::WakePacket {
        entropy,
        unix_sec,
        unix_nsec,
        mode: req.mode,
        net: req.net,
        gui: false,
        rows: req.rows,
        cols: req.cols,
        command: req.command,
        env: req.env,
    };

    let trace_start = req.trace_startup.then(Instant::now);
    let stdout_file = File::from(stdout_owned);
    let stderr_file = File::from(stderr_owned);
    if send_frame(&client_sock, &[RESP_DISPATCHED]).is_err() {
        // Client already disconnected before execution began; exit cleanly without starting guest.
        return Ok(());
    }
    let io_cfg = RunIo {
        stdout: Box::new(stdout_file),
        stderr: Box::new(stderr_file),
        enable_stdin: req.enable_stdin,
        stdin_fd: Some(stdin_owned.as_raw_fd()),
        cancel_fds: vec![cancel_owned.as_raw_fd(), channel.as_raw_fd()],
        signal_fd: signal_owned.as_ref().map(AsRawFd::as_raw_fd),
        resize_fd: resize_owned.as_ref().map(AsRawFd::as_raw_fd),
        cold_disk: None,
        shared_dir: None,
        disk_tmp_dir: None,
        keep_disk: false,
        timeout: req.timeout,
        trace_startup: trace_start,
        gui_bridge: None,
    };

    let deferred_vm = match vm.run_traced_deferred_drop(wake, io_cfg, "pool-thaw") {
        Ok((code, trace_report, finished_vm)) => {
            if req.trace_startup {
                let worker_done_ticks = host_ticks();
                let report_bytes = trace_report.as_deref().map(str::as_bytes).unwrap_or(&[]);
                let mut reply = Vec::with_capacity(46 + report_bytes.len());
                reply.push(RESP_EXIT);
                reply.extend_from_slice(&code.to_le_bytes());
                reply.push(1);
                reply.extend_from_slice(&req.trace_client_ticks.to_le_bytes());
                reply.extend_from_slice(&req.trace_coord_recv_ticks.to_le_bytes());
                reply.extend_from_slice(&req.trace_coord_dispatch_ticks.to_le_bytes());
                reply.extend_from_slice(&worker_recv_ticks.to_le_bytes());
                reply.extend_from_slice(&worker_done_ticks.to_le_bytes());
                reply.extend_from_slice(report_bytes);
                let _ = send_frame(&client_sock, &reply);
            } else {
                let c = code.to_le_bytes();
                let reply = [RESP_EXIT, c[0], c[1], c[2], c[3], 0];
                let _ = send_frame(&client_sock, &reply);
            }
            Some(finished_vm)
        }
        Err(err) => {
            send_error_reply(&client_sock, &err);
            if !matches!(
                err.kind(),
                io::ErrorKind::ConnectionAborted | io::ErrorKind::TimedOut
            ) {
                return Err(err);
            }
            None
        }
    };
    drop(client_sock);
    drop(stdin_owned);
    drop(signal_owned);
    drop(resize_owned);
    drop(deferred_vm);
    Ok(())
}

fn send_error_reply(sock: &UnixStream, err: &io::Error) {
    let mut reply = Vec::with_capacity(64);
    reply.push(RESP_ERROR);
    reply.push(match err.kind() {
        io::ErrorKind::TimedOut => ERR_KIND_TIMED_OUT,
        io::ErrorKind::ConnectionAborted => ERR_KIND_CANCELED,
        _ => ERR_KIND_OTHER,
    });
    reply.extend_from_slice(err.to_string().as_bytes());
    let _ = send_frame(sock, &reply);
}

pub fn run_coordinator(
    snapshot_name: &str,
    size: usize,
    ready_fd: Option<RawFd>,
) -> io::Result<()> {
    ignore_sigpipe();
    raise_nofile_limit();

    let ready_pipe = match ready_fd {
        Some(fd) => {
            if fd <= 2 || unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid pool coordinator ready_fd {fd}"),
                ));
            }
            let _ = set_cloexec_new(fd);
            // SAFETY: `fd` was validated as an open non-stdio descriptor inherited specifically
            // for the one-shot startup readiness protocol, and ownership transfers here once.
            Some(unsafe { File::from_raw_fd(fd) })
        }
        None => None,
    };

    let fail = |mut pipe: Option<File>, err: io::Error| -> io::Result<()> {
        if let Some(ref mut p) = pipe {
            let _ = writeln!(p, "ERR:{err}");
            let _ = p.flush();
        }
        Err(err)
    };

    if size == 0 || size > MAX_POOL_SIZE {
        return fail(
            ready_pipe,
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("pool size must be between 1 and {MAX_POOL_SIZE}"),
            ),
        );
    }

    let stop_sig = match install_stop_signals() {
        Ok(s) => s,
        Err(e) => return fail(ready_pipe, e),
    };

    let store = match Store::open() {
        Ok(s) => s,
        Err(e) => return fail(ready_pipe, e),
    };
    if let Err(e) = store.ensure_run_dir() {
        return fail(ready_pipe, e);
    }
    let snapshot_dir = match store.snapshot(snapshot_name) {
        Ok(p) => p,
        Err(e) => return fail(ready_pipe, e),
    };
    let sock_path = match store.pool_socket(snapshot_name) {
        Ok(p) => p,
        Err(e) => return fail(ready_pipe, e),
    };
    if sock_path.as_os_str().as_bytes().len() >= MACOS_SUN_PATH_LEN {
        return fail(
            ready_pipe,
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "pool socket path exceeds macOS {MACOS_SUN_PATH_LEN}-byte sun_path limit: {}",
                    sock_path.display()
                ),
            ),
        );
    }
    let pid_path = match store.pool_pid(snapshot_name) {
        Ok(p) => p,
        Err(e) => return fail(ready_pipe, e),
    };
    let lock_path = match store.pool_lock(snapshot_name) {
        Ok(p) => p,
        Err(e) => return fail(ready_pipe, e),
    };

    let lock_file = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
    {
        Ok(f) => f,
        Err(e) => return fail(ready_pipe, e),
    };
    let _ = set_cloexec_new(lock_file.as_raw_fd());
    if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("pool coordinator for `{snapshot_name}` is already active"),
        );
        return fail(ready_pipe, err);
    }

    let manifest_path = snapshot_dir.join("manifest.json");
    let stamp = match ManifestStamp::capture(&manifest_path) {
        Ok(s) => s,
        Err(e) => {
            return fail(
                ready_pipe,
                io::Error::new(
                    e.kind(),
                    format!("snapshot `{snapshot_name}` not ready: {e}"),
                ),
            );
        }
    };

    match fs::symlink_metadata(&sock_path) {
        Ok(meta) if (meta.mode() & u32::from(libc::S_IFMT)) == u32::from(libc::S_IFSOCK) => {
            let _ = fs::remove_file(&sock_path);
        }
        Ok(_) => {
            return fail(
                ready_pipe,
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to overwrite non-socket file at {}",
                        sock_path.display()
                    ),
                ),
            );
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return fail(ready_pipe, e),
    }
    let listener = match UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(e) => return fail(ready_pipe, e),
    };
    if let Err(e) = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&sock_path);
        return fail(ready_pipe, e);
    }
    if let Err(e) = listener.set_nonblocking(true) {
        let _ = fs::remove_file(&sock_path);
        return fail(ready_pipe, e);
    }
    if let Err(e) = write_file_atomic_nofollow(
        &pid_path,
        format!("{}\n", std::process::id()).as_bytes(),
        0o600,
    ) {
        let _ = fs::remove_file(&sock_path);
        return fail(ready_pipe, e);
    }

    let executable = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            let _ = fs::remove_file(&sock_path);
            let _ = fs::remove_file(&pid_path);
            return fail(ready_pipe, e);
        }
    };

    let coord = Coordinator {
        snapshot: snapshot_name.to_owned(),
        manifest_path,
        sock_path,
        pid_path,
        executable,
        target_size: size,
        listener,
        stop_sig,
        _lock_file: lock_file,
        stamp: Some(stamp),
        generation: 1,
        warming: Vec::with_capacity(size),
        ready: VecDeque::with_capacity(size),
        busy: Vec::with_capacity(size),
        pending: Vec::new(),
        reload_waiters: Vec::new(),
        pollfds: Vec::with_capacity(2 + size * 2),
        ready_indices: Vec::with_capacity(size),
        hup_indices: Vec::with_capacity(size),
        pending_indices: Vec::with_capacity(8),
        ready_pipe,
        initial_failures: 0,
        consecutive_warm_failures: 0,
        next_refill_at: None,
        accept_backoff_until: None,
        started_at: Instant::now(),
        first_ready_ms: None,
        full_ready_ms: None,
        replenish_count: 0,
        replenish_total_ms: 0.0,
        last_replenish_ms: None,
        max_replenish_ms: 0.0,
        window_min_ready: size,
        window_max_replenish_ms: 0.0,
        hits: 0,
        busy_rejects: 0,
        stale_rejects: 0,
        worker_failures: 0,
        client_timeouts: 0,
        #[cfg(debug_assertions)]
        injected_spawn_failures: test_failure_count("COWSH_TEST_POOL_SPAWN_FAILURES"),
        #[cfg(debug_assertions)]
        injected_warm_failures: test_failure_count("COWSH_TEST_POOL_WARM_FAILURES"),
        #[cfg(debug_assertions)]
        injected_reload_failures: test_failure_count("COWSH_TEST_POOL_RELOAD_FAILURES"),
    };
    coord.run()
}

fn cleanup_stale_pool_files(store: &Store, snapshot_name: &str, holds_start_lock: bool) {
    let Ok(start_lock_path) = store.pool_start_lock(snapshot_name) else {
        return;
    };
    let Ok(lock_path) = store.pool_lock(snapshot_name) else {
        return;
    };
    let Ok(sock_path) = store.pool_socket(snapshot_name) else {
        return;
    };
    let Ok(pid_path) = store.pool_pid(snapshot_name) else {
        return;
    };
    let _start_guard = if holds_start_lock {
        None
    } else if let Ok(f) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&start_lock_path)
    {
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return;
        }
        Some(f)
    } else {
        None
    };

    let Ok(lock_file) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
    else {
        if !lock_path.exists() {
            let _ = fs::remove_file(&sock_path);
            let _ = fs::remove_file(&pid_path);
        }
        return;
    };
    if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        let _ = fs::remove_file(&sock_path);
        let _ = fs::remove_file(&pid_path);
        unsafe {
            libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn read_ready_pipe_with_deadline(pipe_file: &mut File, deadline: Instant) -> String {
    let fd = pipe_file.as_raw_fd();
    let _ = set_nonblocking_fd(fd);
    let mut out = Vec::new();
    let mut chunk = [0u8; 512];
    while out.len() < 4096 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&raw mut pfd, 1, rem_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            break;
        }
        match pipe_file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(4096 - out.len());
                out.extend_from_slice(&chunk[..take]);
                if out.contains(&b'\n') {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn terminate_child_escalating(child: &mut std::process::Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let _ = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn start_daemon(store: &Store, snapshot_name: &str, size: usize) -> io::Result<PoolStatus> {
    if size == 0 || size > MAX_POOL_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("pool size must be between 1 and {MAX_POOL_SIZE}"),
        ));
    }
    store.ensure_run_dir()?;
    let sock_path = store.pool_socket(snapshot_name)?;
    if sock_path.as_os_str().as_bytes().len() >= MACOS_SUN_PATH_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "pool socket path exceeds macOS {MACOS_SUN_PATH_LEN}-byte sun_path limit: {}",
                sock_path.display()
            ),
        ));
    }
    let start_lock_path = store.pool_start_lock(snapshot_name)?;
    let start_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&start_lock_path)?;
    if unsafe { libc::flock(start_lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error());
    }

    if let Some(status) = query_status_with_options(store, snapshot_name, false, true, true)? {
        return Ok(status);
    }

    let mut pipe_fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let ready_rd = pipe_fds[0];
    let ready_wr = pipe_fds[1];
    if let Err(err) = set_cloexec_new(ready_rd).and_then(|()| set_cloexec_new(ready_wr)) {
        unsafe {
            libc::close(ready_rd);
            libc::close(ready_wr);
        }
        return Err(err);
    }

    let log_path = store.pool_log(snapshot_name)?;
    let log_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&log_path)?;

    let exe = match std::env::var_os("COWSH_BIN") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => std::env::current_exe()?,
    };
    let mut cmd = Command::new(exe);
    cmd.env("COWSH_HOME", store.root())
        .arg("__pool-coordinator")
        .arg("--snapshot")
        .arg(snapshot_name)
        .arg("--size")
        .arg(size.to_string())
        .arg("--ready-fd")
        .arg(READY_PIPE_FD.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));

    let max_fd = current_nofile_scan_limit();
    unsafe {
        cmd.pre_exec(move || {
            let _ = libc::setsid();
            if ready_wr != READY_PIPE_FD && libc::dup2(ready_wr, READY_PIPE_FD) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::fcntl(READY_PIPE_FD, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            mark_extra_fds_cloexec(READY_PIPE_FD, max_fd);
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            unsafe {
                libc::close(ready_rd);
                libc::close(ready_wr);
            }
            return Err(err);
        }
    };
    unsafe {
        libc::close(ready_wr);
    }
    let mut pipe_file = unsafe { File::from_raw_fd(ready_rd) };
    let deadline = Instant::now() + START_READY_TIMEOUT;
    let status_line = read_ready_pipe_with_deadline(&mut pipe_file, deadline);

    if status_line.trim() == "OK"
        && let Some(status) = query_status_with_options(store, snapshot_name, false, true, true)?
    {
        return Ok(status);
    }

    terminate_child_escalating(&mut child, START_TERM_GRACE);
    let msg = status_line
        .trim()
        .strip_prefix("ERR:")
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if Instant::now() >= deadline && status_line.is_empty() {
                "pool coordinator timed out before becoming ready".to_owned()
            } else {
                fs::read_to_string(&log_path)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "pool coordinator exited before becoming ready".to_owned())
            }
        });
    Err(io::Error::other(msg))
}

fn connect_pool(
    store: &Store,
    snapshot_name: &str,
    holds_start_lock: bool,
) -> io::Result<Option<UnixStream>> {
    ignore_sigpipe();
    let sock_path = store.pool_socket(snapshot_name)?;
    if !sock_path.exists() {
        return Ok(None);
    }
    match UnixStream::connect(&sock_path) {
        Ok(stream) => Ok(Some(stream)),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            if err.kind() == io::ErrorKind::ConnectionRefused {
                cleanup_stale_pool_files(store, snapshot_name, holds_start_lock);
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub fn query_status(store: &Store, snapshot_name: &str) -> io::Result<Option<PoolStatus>> {
    query_status_with_options(store, snapshot_name, false, true, false)
}

pub fn query_status_with_reset(
    store: &Store,
    snapshot_name: &str,
    reset_window: bool,
) -> io::Result<Option<PoolStatus>> {
    query_status_with_options(store, snapshot_name, reset_window, true, false)
}

pub fn query_status_light(store: &Store, snapshot_name: &str) -> io::Result<Option<PoolStatus>> {
    query_status_with_options(store, snapshot_name, false, false, false)
}

fn query_status_with_options(
    store: &Store,
    snapshot_name: &str,
    reset_window: bool,
    include_memory: bool,
    holds_start_lock: bool,
) -> io::Result<Option<PoolStatus>> {
    let sock_path = store.pool_socket(snapshot_name)?;
    let Some(stream) = connect_pool(store, snapshot_name, holds_start_lock)? else {
        return Ok(None);
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if send_frame(&stream, &encode_status_frame(reset_window, include_memory)).is_err() {
        return Ok(None);
    }
    let Ok(reply) = recv_frame(&stream) else {
        return Ok(None);
    };
    if reply.first() != Some(&RESP_STATUS) {
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(&reply[1..])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(PoolStatus {
        snapshot: v["snapshot"].as_str().unwrap_or(snapshot_name).to_owned(),
        pid: v["pid"].as_u64().unwrap_or(0) as u32,
        target_size: v["target_size"].as_u64().unwrap_or(0) as usize,
        ready: v["ready"].as_u64().unwrap_or(0) as usize,
        warming: v["warming"].as_u64().unwrap_or(0) as usize,
        busy: v["busy"].as_u64().unwrap_or(0) as usize,
        socket: sock_path,
        first_ready_ms: v["first_ready_ms"].as_f64(),
        full_ready_ms: v["full_ready_ms"].as_f64(),
        avg_replenish_ms: v["avg_replenish_ms"].as_f64(),
        last_replenish_ms: v["last_replenish_ms"].as_f64(),
        max_replenish_ms: v["max_replenish_ms"].as_f64(),
        replenish_samples: v["replenish_samples"].as_u64().unwrap_or(0),
        replenish_total_ms: v["replenish_total_ms"].as_f64().unwrap_or(0.0),
        window_min_ready: v["window_min_ready"].as_u64().unwrap_or(0) as usize,
        window_max_replenish_ms: v["window_max_replenish_ms"].as_f64().unwrap_or(0.0),
        hits: v["hits"].as_u64().unwrap_or(0),
        busy_rejects: v["busy_rejects"].as_u64().unwrap_or(0),
        stale_rejects: v["stale_rejects"].as_u64().unwrap_or(0),
        worker_failures: v["worker_failures"].as_u64().unwrap_or(0),
        client_timeouts: v["client_timeouts"].as_u64().unwrap_or(0),
        coordinator_phys_bytes: v["coordinator_phys_bytes"].as_u64().unwrap_or(0),
        coordinator_rss_bytes: v["coordinator_rss_bytes"].as_u64().unwrap_or(0),
        workers_phys_bytes: v["workers_phys_bytes"].as_u64().unwrap_or(0),
        workers_rss_bytes: v["workers_rss_bytes"].as_u64().unwrap_or(0),
        idle_worker_phys_avg_bytes: v["idle_worker_phys_avg_bytes"].as_u64(),
        idle_worker_rss_avg_bytes: v["idle_worker_rss_avg_bytes"].as_u64(),
        raw_json: v,
    }))
}

pub fn stop_if_running(store: &Store, snapshot_name: &str) -> io::Result<bool> {
    let sock_path = store.pool_socket(snapshot_name)?;
    let coord_pid = store
        .pool_pid(snapshot_name)
        .ok()
        .and_then(|p| read_regular_file_bounded(&p, 64).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
        .filter(|&pid| pid > 0);
    let Some(stream) = connect_pool(store, snapshot_name, false)? else {
        cleanup_stale_pool_files(store, snapshot_name, false);
        return Ok(false);
    };
    let actual_pid = peer_pid(&stream);
    let verified_pid = match (actual_pid, coord_pid) {
        (Some(ap), Some(cp)) if ap == cp => Some(ap),
        (Some(ap), None) => Some(ap),
        _ => None,
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    send_frame(&stream, &encode_control_frame(OP_STOP))?;
    let _ = recv_frame(&stream);
    drop(stream);
    let deadline = Instant::now() + Duration::from_millis(1200);
    if let Some(pid) = verified_pid {
        wait_pid_exit_kqueue(pid, Duration::from_millis(1200));
    }
    let mut backoff = Duration::from_micros(250);
    let max_backoff = Duration::from_millis(10);
    while sock_path.exists() && Instant::now() < deadline {
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(max_backoff);
    }
    Ok(true)
}

/// Stops any running pool for `snapshot_name` and removes all associated pool runtime files
/// (`.sock`, `.pid`, `.lock`, `.start.lock`, and `.log`) from `$COWSH_HOME/run/`.
pub fn cleanup_pool_artifacts(store: &Store, snapshot_name: &str) -> io::Result<bool> {
    let stopped = stop_if_running(store, snapshot_name)?;
    for path in [
        store.pool_socket(snapshot_name),
        store.pool_pid(snapshot_name),
        store.pool_lock(snapshot_name),
        store.pool_start_lock(snapshot_name),
        store.pool_log(snapshot_name),
    ]
    .into_iter()
    .flatten()
    {
        let _ = fs::remove_file(path);
    }
    Ok(stopped)
}

/// Discovers and stops any running or stale pools under `$COWSH_HOME/run/`, returning the
/// snapshot names of pools that were actively stopped.
pub fn stop_all_running(store: &Store) -> io::Result<Vec<String>> {
    let run_dir = store.run_dir();
    let entries = match fs::read_dir(&run_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut names = std::collections::BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(s) = file_name.to_str() else {
            continue;
        };
        let snapshot = s.strip_prefix("pool-").and_then(|rest| {
            rest.strip_suffix(".sock")
                .or_else(|| rest.strip_suffix(".pid"))
        });
        if let Some(name) = snapshot
            && crate::store::validate_name(name).is_ok()
        {
            names.insert(name.to_owned());
        }
    }
    let mut stopped = Vec::new();
    for name in names {
        if stop_if_running(store, &name)? {
            stopped.push(name.clone());
        }
        if let Ok(log_path) = store.pool_log(&name) {
            let _ = fs::remove_file(log_path);
        }
    }
    Ok(stopped)
}

pub fn reload_if_running(store: &Store, snapshot_name: &str) -> io::Result<bool> {
    let Some(stream) = connect_pool(store, snapshot_name, false)? else {
        return Ok(false);
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    send_frame(&stream, &encode_control_frame(OP_RELOAD))?;
    match recv_frame(&stream)?.first().copied() {
        Some(RESP_OK) => Ok(true),
        Some(RESP_ERROR) => Err(io::Error::other(
            "pool reload failed to warm the requested worker capacity",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response to pool reload",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn try_exec(
    store: &Store,
    snapshot_name: &str,
    mode: WakeMode,
    command: &str,
    rows: u16,
    cols: u16,
    env: &[String],
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    stderr_fd: RawFd,
    enable_stdin: bool,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    timeout: Option<Duration>,
    trace_startup: bool,
) -> io::Result<Option<ExecOutcome>> {
    try_exec_with_net(
        store,
        snapshot_name,
        mode,
        command,
        rows,
        cols,
        env,
        stdin_fd,
        stdout_fd,
        stderr_fd,
        enable_stdin,
        false,
        signal_fd,
        resize_fd,
        timeout,
        trace_startup,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn try_exec_with_net(
    store: &Store,
    snapshot_name: &str,
    mode: WakeMode,
    command: &str,
    rows: u16,
    cols: u16,
    env: &[String],
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    stderr_fd: RawFd,
    enable_stdin: bool,
    net: bool,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    timeout: Option<Duration>,
    trace_startup: bool,
) -> io::Result<Option<ExecOutcome>> {
    if unsafe { libc::fcntl(stdin_fd, libc::F_GETFD) } < 0
        || unsafe { libc::fcntl(stdout_fd, libc::F_GETFD) } < 0
        || unsafe { libc::fcntl(stderr_fd, libc::F_GETFD) } < 0
    {
        return Ok(None);
    }
    let sock_path = store.pool_socket(snapshot_name)?;
    exec_via_socket(
        &sock_path,
        mode,
        command,
        rows,
        cols,
        env,
        stdin_fd,
        stdout_fd,
        stderr_fd,
        enable_stdin,
        net,
        signal_fd,
        resize_fd,
        timeout,
        trace_startup,
    )
}

pub struct PoolClient {
    sock_path: PathBuf,
    frame: Vec<u8>,
    null_fd: File,
}

impl PoolClient {
    pub fn connect(store: &Store, snapshot_name: &str, command: &str) -> io::Result<Self> {
        ignore_sigpipe();
        let sock_path = store.pool_socket(snapshot_name)?;
        if !sock_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("pool socket not found at {}", sock_path.display()),
            ));
        }
        let null_fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")?;
        let frame = ExecRequest {
            mode: WakeMode::Exec,
            rows: 24,
            cols: 80,
            enable_stdin: false,
            net: false,
            has_signal_fd: false,
            has_resize_fd: false,
            timeout: None,
            trace_startup: false,
            trace_client_ticks: 0,
            trace_coord_recv_ticks: 0,
            trace_coord_dispatch_ticks: 0,
            command: command.to_owned(),
            env: Vec::new(),
        }
        .encode_frame()?;
        Ok(Self {
            sock_path,
            frame,
            null_fd,
        })
    }

    /// Executes one fresh pooled VM over the Unix socket with null I/O, returning `Some(exit_code)`
    /// on a pool hit or `None` if the pool returned BUSY/STALE before executing.
    pub fn exec_once(&self) -> io::Result<Option<i32>> {
        let null_raw = self.null_fd.as_raw_fd();
        exec_encoded_via_socket(
            &self.sock_path,
            &self.frame,
            null_raw,
            null_raw,
            null_raw,
            None,
            None,
            false,
        )
        .map(|opt| opt.map(|o| o.exit_code))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn exec_command(
        &self,
        command: &str,
        env: &[String],
        stdin_fd: Option<RawFd>,
        stdout_fd: RawFd,
        stderr_fd: RawFd,
        enable_stdin: bool,
        timeout: Option<Duration>,
        trace_startup: bool,
    ) -> io::Result<Option<ExecOutcome>> {
        let stdin_raw = stdin_fd.unwrap_or_else(|| self.null_fd.as_raw_fd());
        exec_via_socket(
            &self.sock_path,
            WakeMode::Exec,
            command,
            24,
            80,
            env,
            stdin_raw,
            stdout_fd,
            stderr_fd,
            enable_stdin,
            false,
            None,
            None,
            timeout,
            trace_startup,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_via_socket(
    sock_path: &Path,
    mode: WakeMode,
    command: &str,
    rows: u16,
    cols: u16,
    env: &[String],
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    stderr_fd: RawFd,
    enable_stdin: bool,
    net: bool,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    timeout: Option<Duration>,
    trace_startup: bool,
) -> io::Result<Option<ExecOutcome>> {
    ignore_sigpipe();
    let trace_client_ticks = if trace_startup { host_ticks() } else { 0 };
    let frame = ExecRequest {
        mode,
        rows,
        cols,
        enable_stdin,
        net,
        has_signal_fd: signal_fd.is_some(),
        has_resize_fd: resize_fd.is_some(),
        timeout,
        trace_startup,
        trace_client_ticks,
        trace_coord_recv_ticks: 0,
        trace_coord_dispatch_ticks: 0,
        command: command.to_owned(),
        env: env.to_vec(),
    }
    .encode_frame()?;
    exec_encoded_via_socket(
        sock_path,
        &frame,
        stdin_fd,
        stdout_fd,
        stderr_fd,
        signal_fd,
        resize_fd,
        trace_startup,
    )
}

fn format_hop_breakdown(
    client_send_ticks: u64,
    coord_recv_ticks: u64,
    coord_dispatch_ticks: u64,
    worker_recv_ticks: u64,
    worker_done_ticks: u64,
    client_recv_ticks: u64,
) -> String {
    let mut out = String::with_capacity(256);
    let _ = writeln!(out, "[cowsh --trace-startup (pool-hop-breakdown)]");
    let _ = writeln!(
        out,
        "  client_to_coord_ipc: {:7.3} ms",
        ticks_to_ms(coord_recv_ticks.saturating_sub(client_send_ticks))
    );
    let _ = writeln!(
        out,
        "  coord_dispatch:      {:7.3} ms",
        ticks_to_ms(coord_dispatch_ticks.saturating_sub(coord_recv_ticks))
    );
    let _ = writeln!(
        out,
        "  coord_to_worker_ipc: {:7.3} ms",
        ticks_to_ms(worker_recv_ticks.saturating_sub(coord_dispatch_ticks))
    );
    let _ = writeln!(
        out,
        "  worker_in_proc_span: {:7.3} ms",
        ticks_to_ms(worker_done_ticks.saturating_sub(worker_recv_ticks))
    );
    let _ = writeln!(
        out,
        "  worker_reply_ipc:    {:7.3} ms",
        ticks_to_ms(client_recv_ticks.saturating_sub(worker_done_ticks))
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn exec_encoded_via_socket(
    sock_path: &Path,
    frame: &[u8],
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    stderr_fd: RawFd,
    signal_fd: Option<RawFd>,
    resize_fd: Option<RawFd>,
    trace_startup: bool,
) -> io::Result<Option<ExecOutcome>> {
    if !sock_path.exists() {
        return Ok(None);
    }
    let stream = match UnixStream::connect(sock_path) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };

    let (cancel_read, _cancel_write) = create_cancel_pipe()?;
    let mut fds = [-1 as RawFd; 6];
    fds[0] = stdin_fd;
    fds[1] = stdout_fd;
    fds[2] = stderr_fd;
    fds[3] = cancel_read.as_raw_fd();
    let mut fd_len = 4;
    if let Some(sfd) = signal_fd {
        fds[fd_len] = sfd;
        fd_len += 1;
    }
    if let Some(rfd) = resize_fd {
        fds[fd_len] = rfd;
        fd_len += 1;
    }
    let _ = stream.set_write_timeout(Some(CLIENT_DISPATCH_TIMEOUT));
    let _ = stream.set_read_timeout(Some(CLIENT_DISPATCH_TIMEOUT));
    if let Err(err) = send_frame_with_fds(&stream, frame, &fds[..fd_len]) {
        if matches!(
            err.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ) {
            return Ok(None);
        }
        return Err(err);
    }

    let mut dispatched = false;
    let reply = loop {
        match recv_frame(&stream) {
            Ok(frame) if frame.first().copied() == Some(RESP_DISPATCHED) => {
                dispatched = true;
                let _ = stream.set_read_timeout(None);
                continue;
            }
            Ok(frame) => break frame,
            Err(err)
                if !dispatched
                    && matches!(
                        err.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                    ) =>
            {
                return Ok(None);
            }
            Err(err) if dispatched => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("pooled worker terminated while executing guest command: {err}"),
                ));
            }
            Err(err) => return Err(err),
        }
    };
    let client_recv_ticks = if trace_startup { host_ticks() } else { 0 };

    match reply.first().copied() {
        Some(RESP_BUSY | RESP_STALE) => Ok(None),
        Some(RESP_EXIT) => {
            if reply.len() < 6 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated pool exit packet",
                ));
            }
            let exit_code = i32::from_le_bytes(reply[1..5].try_into().unwrap());
            let trace_flag = reply[5];
            let trace_report = if trace_flag == 1 && reply.len() >= 46 {
                let c_send = u64::from_le_bytes(reply[6..14].try_into().unwrap());
                let c_recv = u64::from_le_bytes(reply[14..22].try_into().unwrap());
                let c_disp = u64::from_le_bytes(reply[22..30].try_into().unwrap());
                let w_recv = u64::from_le_bytes(reply[30..38].try_into().unwrap());
                let w_done = u64::from_le_bytes(reply[38..46].try_into().unwrap());
                let mut combined = String::from_utf8_lossy(&reply[46..]).into_owned();
                combined.push_str(&format_hop_breakdown(
                    c_send,
                    c_recv,
                    c_disp,
                    w_recv,
                    w_done,
                    client_recv_ticks,
                ));
                Some(combined)
            } else {
                None
            };
            Ok(Some(ExecOutcome {
                exit_code,
                trace_report,
            }))
        }
        Some(RESP_ERROR) => {
            let kind = match reply.get(1).copied() {
                Some(ERR_KIND_TIMED_OUT) => io::ErrorKind::TimedOut,
                Some(ERR_KIND_CANCELED) => io::ErrorKind::ConnectionAborted,
                _ => io::ErrorKind::Other,
            };
            let msg = if reply.len() > 2 {
                String::from_utf8_lossy(&reply[2..]).into_owned()
            } else {
                "pooled VM execution failed".to_owned()
            };
            Err(io::Error::new(kind, msg))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown response from pool",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_request_roundtrips() {
        let req = ExecRequest {
            mode: WakeMode::Exec,
            rows: 40,
            cols: 120,
            enable_stdin: true,
            net: true,
            has_signal_fd: true,
            has_resize_fd: false,
            timeout: Some(Duration::from_millis(2500)),
            trace_startup: true,
            trace_client_ticks: 111,
            trace_coord_recv_ticks: 222,
            trace_coord_dispatch_ticks: 333,
            command: "echo hi".to_owned(),
            env: vec!["TERM=xterm-256color".to_owned(), "TZ=UTC".to_owned()],
        };
        let encoded = req.encode_frame().unwrap();
        let (op, body) = decode_header(&encoded).unwrap();
        assert_eq!(op, OP_EXEC);
        assert_eq!(ExecRequest::validate_payload(body).unwrap(), 5);
        assert_eq!(ExecRequest::decode_payload(body).unwrap(), req);
    }

    #[test]
    fn scm_rights_passes_multiple_fds_and_preserves_data() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut pipe_fds = [-1 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let pipe_rd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let pipe_wr = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let req = ExecRequest {
            mode: WakeMode::Interactive,
            rows: 24,
            cols: 80,
            enable_stdin: false,
            net: false,
            has_signal_fd: false,
            has_resize_fd: false,
            timeout: None,
            trace_startup: false,
            trace_client_ticks: 0,
            trace_coord_recv_ticks: 0,
            trace_coord_dispatch_ticks: 0,
            command: String::new(),
            env: Vec::new(),
        }
        .encode_frame()
        .unwrap();

        send_frame_with_fds(&a, &req, &[pipe_rd.as_raw_fd(), pipe_wr.as_raw_fd()]).unwrap();
        drop(pipe_rd);
        drop(pipe_wr);

        let (received, fds) = recv_frame_with_fds(&b).unwrap();
        assert_eq!(received, req);
        assert_eq!(fds.len(), 2);

        let mut fds = fds.into_iter();
        let mut rd = File::from(fds.next().unwrap());
        let mut wr = File::from(fds.next().unwrap());
        wr.write_all(b"COWSH_SCM_OK").unwrap();
        drop(wr);

        let mut buf = Vec::new();
        rd.read_to_end(&mut buf).unwrap();
        assert_eq!(&buf, b"COWSH_SCM_OK");
    }

    #[test]
    fn pending_client_handles_partial_writes_and_disconnects() {
        let (client, server) = UnixStream::pair().unwrap();
        let mut pending = PendingClient::new(server).unwrap();
        assert!(matches!(
            pending.try_read_step(),
            ClientReadState::Incomplete
        ));

        let req = ExecRequest {
            mode: WakeMode::Exec,
            rows: 24,
            cols: 80,
            enable_stdin: false,
            net: false,
            has_signal_fd: false,
            has_resize_fd: false,
            timeout: None,
            trace_startup: false,
            trace_client_ticks: 0,
            trace_coord_recv_ticks: 0,
            trace_coord_dispatch_ticks: 0,
            command: "true".to_owned(),
            env: Vec::new(),
        }
        .encode_frame()
        .unwrap();
        let mut full = Vec::with_capacity(4 + req.len());
        full.extend_from_slice(&(req.len() as u32).to_le_bytes());
        full.extend_from_slice(&req);

        let mut c = client;
        c.write_all(&full[..2]).unwrap();
        assert!(matches!(
            pending.try_read_step(),
            ClientReadState::Incomplete
        ));

        c.write_all(&full[2..10]).unwrap();
        assert!(matches!(
            pending.try_read_step(),
            ClientReadState::Incomplete
        ));

        c.write_all(&full[10..]).unwrap();
        match pending.try_read_step() {
            ClientReadState::Complete(frame, fds) => {
                assert!(fds.is_empty());
                assert_eq!(frame, req);
            }
            _ => panic!("expected complete frame"),
        }

        // Shut down the peer explicitly before dropping so a concurrent test's subprocess spawn
        // cannot keep the socket open across macOS's non-atomic socketpair() + FD_CLOEXEC window.
        c.shutdown(std::net::Shutdown::Both).unwrap();
        drop(c);
        let mut pfd = libc::pollfd {
            fd: pending.stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&raw mut pfd, 1, 50) }, 1);
        assert!(matches!(pending.try_read_step(), ClientReadState::Closed));
    }

    #[test]
    fn poll_reports_half_close_as_readable_and_full_close_as_hangup() {
        let (a, b) = UnixStream::pair().unwrap();
        a.shutdown(std::net::Shutdown::Write).unwrap();
        let mut pfd = libc::pollfd {
            fd: b.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&raw mut pfd, 1, 50) }, 1);
        assert_ne!(pfd.revents & libc::POLLIN, 0);

        drop(a);
        pfd.revents = 0;
        assert_eq!(unsafe { libc::poll(&raw mut pfd, 1, 50) }, 1);
        assert_ne!(
            pfd.revents & libc::POLLHUP,
            0,
            "full peer drop must set POLLHUP"
        );
    }

    #[test]
    fn coalesced_frames_on_stream_are_not_truncated() {
        let (a, b) = UnixStream::pair().unwrap();
        let code_bytes = 42i32.to_le_bytes();
        let exit_payload = [
            RESP_EXIT,
            code_bytes[0],
            code_bytes[1],
            code_bytes[2],
            code_bytes[3],
            0,
        ];
        send_frame(&a, &[RESP_DISPATCHED]).unwrap();
        send_frame(&a, &exit_payload).unwrap();

        assert_eq!(recv_frame(&b).unwrap(), vec![RESP_DISPATCHED]);
        assert_eq!(recv_frame(&b).unwrap(), exit_payload.to_vec());
    }

    #[test]
    fn scm_rights_frame_preserves_following_stream_frame() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut pipe_fds = [-1 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let pipe_rd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let pipe_wr = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let first = vec![b'A'; 640];
        let second = vec![b'B'; 128];
        send_frame_with_fds(&a, &first, &[pipe_rd.as_raw_fd(), pipe_wr.as_raw_fd()]).unwrap();
        send_frame(&a, &second).unwrap();
        drop(pipe_rd);
        drop(pipe_wr);

        let (got_first, fds) = recv_frame_with_fds(&b).unwrap();
        assert_eq!(got_first, first);
        assert_eq!(fds.len(), 2);
        assert_eq!(recv_frame(&b).unwrap(), second);
    }

    fn count_open_fds() -> usize {
        fs::read_dir("/dev/fd")
            .unwrap()
            .filter_map(Result::ok)
            .count()
    }

    fn send_raw_scm_payload(sock: &UnixStream, data: &[u8], fds: &[RawFd]) -> io::Result<()> {
        let mut iov = [libc::iovec {
            iov_base: data.as_ptr() as *mut libc::c_void,
            iov_len: data.len(),
        }];
        let mut cmsg_buf = [0u8; 256];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iov.as_mut_ptr();
        msg.msg_iovlen = 1;
        if !fds.is_empty() {
            let data_len = std::mem::size_of_val(fds) as libc::c_uint;
            let space = unsafe { libc::CMSG_SPACE(data_len) } as usize;
            assert!(space <= cmsg_buf.len());
            msg.msg_control = cmsg_buf.as_mut_ptr().cast();
            msg.msg_controllen = space as libc::socklen_t;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                assert!(!cmsg.is_null());
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(data_len) as libc::socklen_t;
                std::ptr::copy_nonoverlapping(
                    fds.as_ptr().cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    data_len as usize,
                );
            }
        }
        let rc = unsafe { libc::sendmsg(sock.as_raw_fd(), &msg, 0) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[test]
    fn scm_rights_with_partial_header_and_split_payload_recovers_all() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let mut pipe_fds = [-1 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let pipe_rd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let pipe_wr = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let payload = b"PARTIAL_HDR_PAYLOAD_DATA".to_vec();
        let hdr = (payload.len() as u32).to_le_bytes();
        let rd_raw = pipe_rd.as_raw_fd();
        let wr_raw = pipe_wr.as_raw_fd();

        let sender = std::thread::spawn(move || {
            // Split header into 1 byte + (1 byte + SCM_RIGHTS) + 2 bytes, then split payload.
            a.write_all(&hdr[..1]).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            send_raw_scm_payload(&a, &hdr[1..2], &[rd_raw]).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            send_raw_scm_payload(&a, &hdr[2..4], &[wr_raw]).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            a.write_all(&payload[..8]).unwrap();
            std::thread::sleep(Duration::from_millis(5));
            a.write_all(&payload[8..]).unwrap();
            drop(pipe_rd);
            drop(pipe_wr);
        });

        let (got_payload, fds) = recv_frame_with_fds(&b).unwrap();
        sender.join().unwrap();
        assert_eq!(got_payload, b"PARTIAL_HDR_PAYLOAD_DATA");
        assert_eq!(fds.len(), 2);

        let mut fds = fds.into_iter();
        let mut rd = File::from(fds.next().unwrap());
        let mut wr = File::from(fds.next().unwrap());
        wr.write_all(b"SPLIT_HDR_OK").unwrap();
        drop(wr);
        let mut got_pipe = Vec::new();
        rd.read_to_end(&mut got_pipe).unwrap();
        assert_eq!(&got_pipe, b"SPLIT_HDR_OK");
    }

    #[test]
    fn extract_scm_rights_rejects_malformed_and_excess_fds_without_leaking() {
        let open_before = count_open_fds();

        // 1. Excess FDs beyond MAX_SCM_FDS must be rejected and closed without leaking across many attempts.
        for _ in 0..64 {
            let (a, b) = UnixStream::pair().unwrap();
            let mut held = Vec::new();
            let mut raw = Vec::new();
            for _ in 0..=MAX_SCM_FDS {
                let f = OpenOptions::new().read(true).open("/dev/null").unwrap();
                raw.push(f.as_raw_fd());
                held.push(f);
            }
            send_raw_scm_payload(&a, &1u32.to_le_bytes(), &raw).unwrap();
            drop(held);
            let err = recv_frame_with_fds(&b).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }

        // 2. Malformed ancillary lengths (unaligned, zero, sub-header, or exceeding msg_controllen) must reject safely.
        for bad_len in [
            0usize,
            std::mem::size_of::<libc::cmsghdr>() - 1,
            unsafe { libc::CMSG_LEN(0) as usize + 1 },
            256usize,
        ] {
            let mut cmsg_buf = CmsgStorage([0u8; 128]);
            unsafe {
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
                msg.msg_controllen = 64;
                let cmsg = msg.msg_control.cast::<libc::cmsghdr>();
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = bad_len as libc::socklen_t;
                let mut out = Vec::new();
                let err = extract_scm_rights(&msg, &mut out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(out.is_empty());
            }
        }

        // 3. MSG_CTRUNC must still wrap/close any delivered FDs cleanly before returning InvalidData.
        {
            let null_fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
            assert!(null_fd >= 0);
            let mut cmsg_buf = CmsgStorage([0u8; 128]);
            unsafe {
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_control = cmsg_buf.0.as_mut_ptr().cast();
                msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32);
                msg.msg_flags = libc::MSG_CTRUNC;
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                assert!(!cmsg.is_null());
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::copy_nonoverlapping(
                    (&null_fd as *const RawFd).cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
                let mut out = Vec::new();
                let err = extract_scm_rights(&msg, &mut out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(out.is_empty());
            }
        }

        // 64 cycles x (MAX_SCM_FDS + 1) = 576 FDs if leaked; allow slack for sibling parallel tests.
        let open_after = count_open_fds();
        assert!(
            open_after <= open_before + 64,
            "descriptor count grew across 64 SCM_RIGHTS rejection cycles ({open_before} -> {open_after})"
        );
    }

    #[test]
    fn pending_client_handles_split_header_with_scm_rights_and_rejects_leaks() {
        let open_before = count_open_fds();
        {
            let (mut client, server) = UnixStream::pair().unwrap();
            let mut pending = PendingClient::new(server).unwrap();
            let mut pipe_fds = [-1 as libc::c_int; 2];
            assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
            let pipe_rd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
            let pipe_wr = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

            let payload = b"PENDING_SPLIT_WITH_FDS".to_vec();
            let hdr = (payload.len() as u32).to_le_bytes();

            // 1. Partial 2-byte header without FDs.
            client.write_all(&hdr[..2]).unwrap();
            assert!(matches!(
                pending.try_read_step(),
                ClientReadState::Incomplete
            ));

            // 2. Remaining 2 header bytes with SCM_RIGHTS attached, plus split payload.
            send_raw_scm_payload(
                &client,
                &hdr[2..4],
                &[pipe_rd.as_raw_fd(), pipe_wr.as_raw_fd()],
            )
            .unwrap();
            drop(pipe_rd);
            drop(pipe_wr);
            assert!(matches!(
                pending.try_read_step(),
                ClientReadState::Incomplete
            ));

            client.write_all(&payload[..10]).unwrap();
            assert!(matches!(
                pending.try_read_step(),
                ClientReadState::Incomplete
            ));

            client.write_all(&payload[10..]).unwrap();
            match pending.try_read_step() {
                ClientReadState::Complete(got, fds) => {
                    assert_eq!(got, payload);
                    assert_eq!(fds.len(), 2);
                }
                _ => panic!("expected complete frame with split header SCM_RIGHTS"),
            }
        }

        // Excess FDs arriving across split reads must close cleanly on Closed without leaking.
        for _ in 0..64 {
            let (client, server) = UnixStream::pair().unwrap();
            let mut pending = PendingClient::new(server).unwrap();
            let mut held = Vec::new();
            let mut raw = Vec::new();
            for _ in 0..=MAX_SCM_FDS {
                let f = OpenOptions::new().read(true).open("/dev/null").unwrap();
                raw.push(f.as_raw_fd());
                held.push(f);
            }
            send_raw_scm_payload(&client, &4u32.to_le_bytes(), &raw).unwrap();
            drop(held);
            assert!(matches!(pending.try_read_step(), ClientReadState::Closed));
        }

        // 64 cycles x (MAX_SCM_FDS + 1) = 576 FDs if leaked; allow slack for sibling parallel tests.
        let open_after = count_open_fds();
        assert!(
            open_after <= open_before + 64,
            "PendingClient leaked descriptors across 64 rejected SCM_RIGHTS cycles ({open_before} -> {open_after})"
        );
    }

    #[test]
    fn shutdown_escalation_handles_cancel_sigterm_sigkill_and_wait_errors() {
        struct MockChild {
            steps_before_exit: Option<usize>,
            exit_on_sigterm: bool,
            exit_on_sigkill: bool,
            try_wait_error: Option<TryWaitState>,
            wait_reap_ok: bool,
            exited: bool,
        }

        impl ShutdownChild for MockChild {
            fn try_wait_state(&mut self) -> TryWaitState {
                if self.exited {
                    return TryWaitState::Exited;
                }
                if let Some(err_state) = self.try_wait_error {
                    return err_state;
                }
                if let Some(ref mut n) = self.steps_before_exit {
                    if *n == 0 {
                        self.exited = true;
                        return TryWaitState::Exited;
                    }
                    *n -= 1;
                }
                TryWaitState::Running
            }

            fn send_signal(&mut self, signal: libc::c_int) -> bool {
                if !matches!(
                    self.try_wait_state(),
                    TryWaitState::Running | TryWaitState::Error
                ) {
                    return false;
                }
                if (signal == libc::SIGTERM && self.exit_on_sigterm)
                    || (signal == libc::SIGKILL && self.exit_on_sigkill)
                {
                    self.exited = true;
                    self.try_wait_error = None;
                }
                true
            }

            fn wait_reap(&mut self) -> bool {
                self.wait_reap_ok
            }
        }

        // Case 1: Clean cancel exit skips SIGTERM and SIGKILL.
        let mut clean = [MockChild {
            steps_before_exit: Some(0),
            exit_on_sigterm: true,
            exit_on_sigkill: true,
            try_wait_error: None,
            wait_reap_ok: true,
            exited: false,
        }];
        assert_eq!(
            shutdown_wait_and_escalate(
                &mut clean,
                Duration::from_millis(2),
                Duration::from_millis(2)
            ),
            ShutdownSummary::default()
        );

        // Case 2: Ignores cancel, exits on SIGTERM.
        let mut term_only = [MockChild {
            steps_before_exit: None,
            exit_on_sigterm: true,
            exit_on_sigkill: true,
            try_wait_error: None,
            wait_reap_ok: true,
            exited: false,
        }];
        assert_eq!(
            shutdown_wait_and_escalate(
                &mut term_only,
                Duration::from_millis(1),
                Duration::from_millis(5)
            ),
            ShutdownSummary {
                cancel_timed_out: true,
                term_timed_out: false,
                sigterm_sent: 1,
                sigkill_sent: 0,
                wait_errors: 0,
            }
        );

        // Case 3: Persistent try_wait error triggers escalation (does NOT assume exited) and counts errors.
        let mut failing_wait = [MockChild {
            steps_before_exit: None,
            exit_on_sigterm: false,
            exit_on_sigkill: true,
            try_wait_error: Some(TryWaitState::Error),
            wait_reap_ok: true,
            exited: false,
        }];
        let err_summary = shutdown_wait_and_escalate(
            &mut failing_wait,
            Duration::from_millis(1),
            Duration::from_millis(1),
        );
        assert!(err_summary.cancel_timed_out);
        assert!(err_summary.term_timed_out);
        assert_eq!(err_summary.sigterm_sent, 1);
        assert_eq!(err_summary.sigkill_sent, 1);
        assert!(err_summary.wait_errors >= 2);
        assert!(failing_wait[0].exited);

        // Case 4: ECHILD (already reaped) skips signals cleanly, and failing wait_reap counts error.
        let mut already_reaped = [MockChild {
            steps_before_exit: None,
            exit_on_sigterm: true,
            exit_on_sigkill: true,
            try_wait_error: Some(TryWaitState::AlreadyReaped),
            wait_reap_ok: false,
            exited: false,
        }];
        assert_eq!(
            shutdown_wait_and_escalate(
                &mut already_reaped,
                Duration::from_millis(1),
                Duration::from_millis(1)
            ),
            ShutdownSummary {
                cancel_timed_out: false,
                term_timed_out: false,
                sigterm_sent: 0,
                sigkill_sent: 0,
                wait_errors: 1,
            }
        );
    }

    #[test]
    fn manifest_stamp_tracks_core_and_runtime_files() {
        let dir =
            std::env::temp_dir().join(format!("cowsh-pool-stamp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("manifest.json");
        fs::write(&manifest, b"{}").unwrap();
        fs::write(dir.join("base.mem"), b"m1").unwrap();
        let s1 = ManifestStamp::capture(&manifest).unwrap();

        fs::write(dir.join("base.mem"), b"m2-longer").unwrap();
        let s2 = ManifestStamp::capture(&manifest).unwrap();
        assert_ne!(s1, s2);

        fs::write(dir.join("cowfile.runtime.json"), b"{}").unwrap();
        let s3 = ManifestStamp::capture(&manifest).unwrap();
        assert_ne!(s2, s3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_coordinator_rejects_invalid_ready_fd() {
        assert!(run_coordinator("default", 1, Some(0)).is_err());
        assert!(run_coordinator("default", 1, Some(-1)).is_err());
        assert!(run_coordinator("default", 1, Some(99999)).is_err());
    }
}
