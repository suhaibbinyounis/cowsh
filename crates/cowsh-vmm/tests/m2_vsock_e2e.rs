use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::snapshot::IfExists;
use cowsh_vmm::{
    FreezeOptions, PrewarmedVm, RunIo, boot_and_freeze_with_options, cold_boot_and_run_with_io,
    make_wake_packet, thaw_and_run_with_io,
};

#[derive(Clone)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct SnapshotTempCleanup(PathBuf);

impl Drop for SnapshotTempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn make_pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [-1 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn wait_for_bytes(buf: &Arc<Mutex<Vec<u8>>>, needle: &[u8], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if buf
            .lock()
            .unwrap()
            .windows(needle.len())
            .any(|w| w == needle)
        {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let snapshot = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
    panic!(
        "timed out waiting for {:?} in buffer: {:?}",
        String::from_utf8_lossy(needle),
        snapshot
    );
}

fn run_thaw_split(snap_dir: &Path, cmd: &str) -> (i32, Vec<u8>, Vec<u8>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let wake = make_wake_packet(WakeMode::Exec, cmd.to_owned(), 24, 80).unwrap();
    let code = thaw_and_run_with_io(
        snap_dir,
        wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&err))),
            enable_stdin: false,
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("thaw_and_run_with_io failed");
    let out_bytes = out.lock().unwrap().clone();
    let err_bytes = err.lock().unwrap().clone();
    (code, out_bytes, err_bytes)
}

#[test]
fn m2_virtio_vsock_end_to_end() {
    let root = repo_root();
    let kernel_path = std::env::var_os("COWSH_KERNEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build/Image"));
    let initrd_path = std::env::var_os("COWSH_INITRD")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build/initramfs.cpio.gz"));
    let require_e2e = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    if !kernel_path.is_file() || !initrd_path.is_file() {
        if require_e2e {
            panic!(
                "COWSH_REQUIRE_E2E is set, but missing {} or {}",
                kernel_path.display(),
                initrd_path.display()
            );
        }
        eprintln!(
            "skipping m2_vsock_e2e: missing {} or {}",
            kernel_path.display(),
            initrd_path.display()
        );
        return;
    }

    let kernel = fs::read(&kernel_path).expect("read kernel Image");
    let initrd = fs::read(&initrd_path).expect("read initramfs");

    let snap_dir = std::env::temp_dir().join(format!("cowsh-m2-e2e-{}", std::process::id()));
    let _cleanup = SnapshotTempCleanup(snap_dir.clone());
    let _ = fs::remove_dir_all(&snap_dir);

    let freeze_buf = Arc::new(Mutex::new(Vec::new()));
    boot_and_freeze_with_options(
        &snap_dir,
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        FreezeOptions {
            stdout: Box::new(SharedBuffer(Arc::clone(&freeze_buf))),
            kernel_file: Some(kernel_path),
            initrd_file: Some(initrd_path),
            if_exists: IfExists::Error,
            ..Default::default()
        },
    )
    .unwrap_or_else(|err| {
        let log = String::from_utf8_lossy(&freeze_buf.lock().unwrap()).into_owned();
        panic!("boot_and_freeze failed: {err}\n--- guest output ---\n{log}");
    });

    let probe_vm = PrewarmedVm::prepare(&snap_dir, None).expect("PrewarmedVm::prepare failed");
    let vsock_active = probe_vm.vsock_active();
    drop(probe_vm);
    if !vsock_active {
        if std::env::var_os("COWSH_REQUIRE_M2").is_some() {
            panic!("COWSH_REQUIRE_M2 is set, but kernel does not expose AF_VSOCK / virtio-vsock");
        }
        eprintln!(
            "skipping m2_vsock_e2e: kernel does not expose virtio-vsock (fallback verified in m1_thaw_e2e)"
        );
        return;
    }

    // 1. Cold boot separated stdout & stderr + exact exit status.
    let cold_out = Arc::new(Mutex::new(Vec::new()));
    let cold_err = Arc::new(Mutex::new(Vec::new()));
    let cold_wake = make_wake_packet(
        WakeMode::Exec,
        "echo COLD_OUT; echo COLD_ERR >&2; exit 13".to_owned(),
        24,
        80,
    )
    .unwrap();
    let cold_code = cold_boot_and_run_with_io(
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        cold_wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&cold_out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&cold_err))),
            enable_stdin: false,
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("cold_boot_and_run_with_io failed");
    assert_eq!(cold_code, 13);
    assert_eq!(&*cold_out.lock().unwrap(), b"COLD_OUT\n");
    assert_eq!(&*cold_err.lock().unwrap(), b"COLD_ERR\n");

    // 2. Thaw separated stdout & stderr, including >512 KiB credit-flow streaming.
    let (code, out, err) = run_thaw_split(
        &snap_dir,
        "head -c 524288 /dev/zero | tr '\\0' 'X' && head -c 524288 /dev/zero | tr '\\0' 'Y' >&2",
    );
    assert_eq!(code, 0);
    assert_eq!(out.len(), 524_288);
    assert!(out.iter().all(|&b| b == b'X'));
    assert_eq!(err.len(), 524_288);
    assert!(err.iter().all(|&b| b == b'Y'));

    // 3. 8-bit clean binary stdin containing 0x00 and 0x04 (>128 KiB) + clean STDIN_EOF.
    let mut payload = Vec::with_capacity(160_000);
    for i in 0..40_000usize {
        payload.extend_from_slice(&[0x00, 0x04, 0xff, (i & 0xff) as u8]);
    }
    let expected_echo = payload.clone();
    let (in_rd, in_wr) = make_pipe();
    let writer_handle = thread::spawn(move || {
        let mut f = fs::File::from(in_wr);
        f.write_all(&payload).unwrap();
        drop(f);
    });
    let bin_out = Arc::new(Mutex::new(Vec::new()));
    let bin_err = Arc::new(Mutex::new(Vec::new()));
    let bin_wake =
        make_wake_packet(WakeMode::Exec, "cat && printf EOF_OK".to_owned(), 24, 80).unwrap();
    let bin_code = thaw_and_run_with_io(
        &snap_dir,
        bin_wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&bin_out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&bin_err))),
            enable_stdin: true,
            stdin_fd: Some(in_rd.as_raw_fd()),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("binary stdin thaw failed");
    writer_handle.join().unwrap();
    drop(in_rd);
    assert_eq!(bin_code, 0);
    assert!(bin_err.lock().unwrap().is_empty());
    let mut expected_total = expected_echo;
    expected_total.extend_from_slice(b"EOF_OK");
    assert_eq!(*bin_out.lock().unwrap(), expected_total);

    // 4. Signal forwarding (`SIGTERM` caught by shell trap + untrapped `SIGINT` -> 130).
    let (sig_rd, sig_wr) = make_pipe();
    let sig_out = Arc::new(Mutex::new(Vec::new()));
    let sig_err = Arc::new(Mutex::new(Vec::new()));
    let sig_out_waiter = Arc::clone(&sig_out);
    let sig_sender = thread::spawn(move || {
        wait_for_bytes(&sig_out_waiter, b"READY\n", Duration::from_secs(5));
        let mut f = fs::File::from(sig_wr);
        f.write_all(&libc::SIGTERM.to_le_bytes()).unwrap();
        f
    });
    let sig_wake = make_wake_packet(
        WakeMode::Exec,
        "trap 'echo TRAPPED_TERM; exit 42' TERM; echo READY; sleep 5".to_owned(),
        24,
        80,
    )
    .unwrap();
    let sig_code = thaw_and_run_with_io(
        &snap_dir,
        sig_wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&sig_out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&sig_err))),
            enable_stdin: false,
            signal_fd: Some(sig_rd.as_raw_fd()),
            timeout: Some(Duration::from_secs(5)),
            ..RunIo::default()
        },
    )
    .expect("SIGTERM forward thaw failed");
    let _sig_wr_keep = sig_sender.join().unwrap();
    drop(sig_rd);
    assert_eq!(sig_code, 42);
    assert_eq!(&*sig_out.lock().unwrap(), b"READY\nTRAPPED_TERM\n");

    let (int_rd, int_wr) = make_pipe();
    let int_out = Arc::new(Mutex::new(Vec::new()));
    let int_out_waiter = Arc::clone(&int_out);
    let int_sender = thread::spawn(move || {
        wait_for_bytes(&int_out_waiter, b"INT_READY\n", Duration::from_secs(5));
        let mut f = fs::File::from(int_wr);
        f.write_all(&libc::SIGINT.to_le_bytes()).unwrap();
        f
    });
    let int_wake =
        make_wake_packet(WakeMode::Exec, "echo INT_READY; sleep 5".to_owned(), 24, 80).unwrap();
    let int_code = thaw_and_run_with_io(
        &snap_dir,
        int_wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&int_out))),
            stderr: Box::new(io::sink()),
            enable_stdin: false,
            signal_fd: Some(int_rd.as_raw_fd()),
            timeout: Some(Duration::from_secs(5)),
            ..RunIo::default()
        },
    )
    .expect("SIGINT forward thaw failed");
    let _int_wr_keep = int_sender.join().unwrap();
    drop(int_rd);
    assert_eq!(int_code, 130);

    // 5. Interactive PTY window size + live resize over vsock (`resize_fd`).
    let (pty_in_rd, pty_in_wr) = make_pipe();
    let (win_rd, win_wr) = make_pipe();
    let pty_out = Arc::new(Mutex::new(Vec::new()));
    let pty_out_waiter = Arc::clone(&pty_out);
    let pty_driver = thread::spawn(move || {
        let mut f_in = fs::File::from(pty_in_wr);
        let mut f_win = fs::File::from(win_wr);
        wait_for_bytes(&pty_out_waiter, b"# ", Duration::from_secs(5));
        f_in.write_all(b"stty size\n").unwrap();
        f_in.flush().unwrap();
        wait_for_bytes(&pty_out_waiter, b"31 101", Duration::from_secs(5));

        let mut resize_pkt = [0u8; 4];
        resize_pkt[0..2].copy_from_slice(&48u16.to_le_bytes());
        resize_pkt[2..4].copy_from_slice(&140u16.to_le_bytes());
        f_win.write_all(&resize_pkt).unwrap();
        f_win.flush().unwrap();
        thread::sleep(Duration::from_millis(20));

        f_in.write_all(b"stty size\nexit 19\n").unwrap();
        f_in.flush().unwrap();
        wait_for_bytes(&pty_out_waiter, b"48 140", Duration::from_secs(5));
        (f_in, f_win)
    });
    let pty_wake = make_wake_packet(WakeMode::Interactive, String::new(), 31, 101).unwrap();
    let pty_code = thaw_and_run_with_io(
        &snap_dir,
        pty_wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&pty_out))),
            stderr: Box::new(io::sink()),
            enable_stdin: true,
            stdin_fd: Some(pty_in_rd.as_raw_fd()),
            resize_fd: Some(win_rd.as_raw_fd()),
            timeout: Some(Duration::from_secs(8)),
            ..RunIo::default()
        },
    )
    .expect("interactive PTY thaw failed");
    let _pty_handles = pty_driver.join().unwrap();
    drop(pty_in_rd);
    drop(win_rd);
    assert_eq!(pty_code, 19);
}
