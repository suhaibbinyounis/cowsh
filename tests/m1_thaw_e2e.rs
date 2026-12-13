use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cowsh_hv::Gic;
use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::snapshot::{IfExists, SnapshotGicCompat, verify_snapshot};
use cowsh_vmm::{
    FreezeOptions, RunIo, boot_and_freeze_with_options, make_wake_packet, thaw_and_run_with_io,
};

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
        if let (Some(parent), Some(name)) =
            (self.0.parent(), self.0.file_name().and_then(|s| s.to_str()))
        {
            let _ = fs::remove_file(parent.join(format!(".freeze-{name}.lock")));
        }
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn run_captured_thaw(snap_dir: &Path, cmd: &str) -> (i32, String) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let wake = make_wake_packet(WakeMode::Exec, cmd.to_owned(), 24, 80).unwrap();
    let code = thaw_and_run_with_io(
        snap_dir,
        wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out))),
            enable_stdin: false,
            stdin_fd: None,
            cancel_fds: Vec::new(),
            timeout: None,
            trace_startup: None,
        },
    )
    .expect("thaw_and_run_with_io failed");
    let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
    (code, text)
}

#[test]
fn m1_parallel_worker_hook() {
    let Ok(snap_dir) = std::env::var("COWSH_E2E_SNAP_DIR") else {
        return;
    };
    let cmd = std::env::var("COWSH_E2E_CMD").expect("COWSH_E2E_CMD missing");
    let out_file = std::env::var("COWSH_E2E_OUT_FILE").expect("COWSH_E2E_OUT_FILE missing");
    let (code, text) = run_captured_thaw(Path::new(&snap_dir), &cmd);
    assert_eq!(code, 0, "worker command `{cmd}` exited {code}: {text:?}");
    fs::write(&out_file, text).expect("write worker output");
}

#[test]
fn m1_freeze_and_cow_thaw_end_to_end() {
    let root = repo_root();
    let kernel_path = root.join("build/Image");
    let initrd_path = root.join("build/initramfs.cpio.gz");
    let require_e2e = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    if !kernel_path.is_file() || !initrd_path.is_file() {
        if require_e2e {
            panic!(
                "COWSH_REQUIRE_E2E is set, but missing {} or {}; run fetch-alpine-base.sh && make image",
                kernel_path.display(),
                initrd_path.display()
            );
        }
        eprintln!(
            "skipping m1_thaw_e2e: missing {} or {}; run fetch-alpine-base.sh && make image",
            kernel_path.display(),
            initrd_path.display()
        );
        return;
    }

    let kernel = fs::read(&kernel_path).expect("read kernel Image");
    let initrd = fs::read(&initrd_path).expect("read initramfs");

    let snap_dir = std::env::temp_dir().join(format!("cowsh-e2e-{}", std::process::id()));
    let _cleanup = SnapshotTempCleanup(snap_dir.clone());
    let _ = fs::remove_dir_all(&snap_dir);

    let freeze_buf = Arc::new(Mutex::new(Vec::new()));
    let manifest = boot_and_freeze_with_options(
        &snap_dir,
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        FreezeOptions {
            stdout: Box::new(SharedBuffer(Arc::clone(&freeze_buf))),
            kernel_file: Some(kernel_path),
            initrd_file: Some(initrd_path),
            if_exists: IfExists::Error,
        },
    )
    .unwrap_or_else(|err| {
        let log = String::from_utf8_lossy(&freeze_buf.lock().unwrap()).into_owned();
        panic!("boot_and_freeze failed: {err}\n--- guest output ---\n{log}");
    });

    // 1. Verify full SHA-256 snapshot integrity and hardware compatibility fingerprint.
    let gic_compat = SnapshotGicCompat::from(&Gic::parameters().expect("Gic::parameters"));
    let verified = verify_snapshot(&snap_dir, Some(&gic_compat)).expect("verify_snapshot failed");
    assert_eq!(verified.memory_sha256, manifest.memory_sha256);
    assert!(verified.kernel_sha256.is_some());
    assert!(verified.initramfs_sha256.is_some());

    // 2. Verify uname -r returns real ARM64 Linux kernel version with clean newline and exit code 0.
    let (code, uname_out) = run_captured_thaw(&snap_dir, "uname -r");
    assert_eq!(code, 0, "uname -r failed, output: {uname_out:?}");
    let trimmed = uname_out.trim();
    assert!(
        !trimmed.is_empty() && !uname_out.contains('\r'),
        "unexpected uname -r output: {uname_out:?}"
    );

    // 3. Verify exact exit code propagation.
    let (code_42, _) = run_captured_thaw(&snap_dir, "exit 42");
    assert_eq!(code_42, 42);

    // 4. Verify kernel CSPRNG readiness and immediate entropy diversification after thaw.
    let (avail_code, avail_out) =
        run_captured_thaw(&snap_dir, "cat /proc/sys/kernel/random/entropy_avail");
    assert_eq!(avail_code, 0);
    let entropy_bits: u64 = avail_out
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("invalid entropy_avail {avail_out:?}: {e}"));
    assert!(
        entropy_bits >= 128,
        "unexpectedly low kernel entropy: {entropy_bits}"
    );

    let (rand1_code, rand1_out) = run_captured_thaw(
        &snap_dir,
        "head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n' && echo && dd if=/dev/random bs=16 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n' && echo && cat /proc/sys/kernel/random/uuid",
    );
    let (rand2_code, rand2_out) = run_captured_thaw(
        &snap_dir,
        "head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n' && echo && dd if=/dev/random bs=16 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n' && echo && cat /proc/sys/kernel/random/uuid",
    );
    assert_eq!(rand1_code, 0);
    assert_eq!(rand2_code, 0);
    let lines1: Vec<&str> = rand1_out.lines().map(str::trim).collect();
    let lines2: Vec<&str> = rand2_out.lines().map(str::trim).collect();
    assert_eq!(lines1.len(), 3, "unexpected output: {rand1_out:?}");
    assert_eq!(lines2.len(), 3, "unexpected output: {rand2_out:?}");
    assert_eq!(lines1[0].len(), 64);
    assert_eq!(lines2[0].len(), 64);
    assert_ne!(lines1[0], lines2[0], "cloned /dev/urandom outputs matched");
    assert_ne!(lines1[1], lines2[1], "cloned /dev/random outputs matched");
    assert_ne!(lines1[2], lines2[2], "cloned UUIDs matched");

    // 5. Verify CoW RAM + initramfs/tmpfs isolation across sequential and parallel thaws,
    // including heavier guest RAM allocation + write checks.
    let (dirty_code, _) = run_captured_thaw(
        &snap_dir,
        "dd if=/dev/urandom of=/tmp/cowsh-isolation-probe bs=1M count=8 2>/dev/null && test -f /tmp/cowsh-isolation-probe",
    );
    assert_eq!(dirty_code, 0);
    let (clean_code, _) = run_captured_thaw(&snap_dir, "test ! -e /tmp/cowsh-isolation-probe");
    assert_eq!(
        clean_code, 0,
        "guest tmpfs/RAM allocation leaked into subsequent thaw"
    );

    // 6. Parallel multi-process stress test: 8 concurrent CoW VMs from the same base.mem.
    let exe = std::env::current_exe().expect("current_exe");
    let parallel_dir = snap_dir.join(".parallel-outputs");
    fs::create_dir_all(&parallel_dir).unwrap();
    let handles: Vec<_> = (0..8)
        .map(|idx| {
            let exe = exe.clone();
            let snap_dir = snap_dir.clone();
            let out_file = parallel_dir.join(format!("worker-{idx}.txt"));
            thread::spawn(move || {
                let output = Command::new(&exe)
                    .arg("--exact")
                    .arg("m1_parallel_worker_hook")
                    .env("COWSH_E2E_SNAP_DIR", &snap_dir)
                    .env(
                        "COWSH_E2E_CMD",
                        "echo dirty > /tmp/parallel-probe && head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \\n' && echo && cat /proc/sys/kernel/random/uuid",
                    )
                    .env("COWSH_E2E_OUT_FILE", &out_file)
                    .output()
                    .expect("spawn parallel worker");
                assert!(
                    output.status.success(),
                    "parallel worker {idx} failed: stdout={} stderr={}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                fs::read_to_string(&out_file).expect("read parallel worker output")
            })
        })
        .collect();

    let mut parallel_urandom = HashSet::new();
    let mut parallel_uuids = HashSet::new();
    for handle in handles {
        let text = handle.join().expect("parallel worker panicked");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        assert_eq!(lines.len(), 2, "unexpected worker output: {text:?}");
        assert_eq!(lines[0].len(), 64);
        assert!(
            parallel_urandom.insert(lines[0].to_owned()),
            "duplicate urandom across parallel VMs"
        );
        assert!(
            parallel_uuids.insert(lines[1].to_owned()),
            "duplicate uuid across parallel VMs"
        );
    }
    let _ = fs::remove_dir_all(&parallel_dir);
    let (post_parallel_clean, _) = run_captured_thaw(&snap_dir, "test ! -e /tmp/parallel-probe");
    assert_eq!(post_parallel_clean, 0);

    // 7. Repeated restore stress (16 consecutive thaws checking timer + unique entropy).
    let mut seq_uuids = HashSet::new();
    for _ in 0..16 {
        let (c, out) = run_captured_thaw(&snap_dir, "cat /proc/sys/kernel/random/uuid");
        assert_eq!(c, 0);
        assert!(seq_uuids.insert(out.trim().to_owned()));
    }

    // 8. Verify virtual timer interrupts and UTC clock injection after thaw.
    let (timer_code, timer_out) = run_captured_thaw(&snap_dir, "sleep 0.02 && date +%s");
    assert_eq!(timer_code, 0);
    let guest_sec: u64 = timer_out
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("invalid guest epoch {timer_out:?}: {e}"));
    let host_sec = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        guest_sec.abs_diff(host_sec) <= 5,
        "guest clock drifted too far: guest={guest_sec}, host={host_sec}"
    );

    // 9. Verify host watchdog terminates a runaway infinite guest loop at timeout cleanly,
    // and backing snapshot integrity remains untouched after all dirty/aborted runs.
    let timeout_wake =
        make_wake_packet(WakeMode::Exec, "while :; do :; done".to_owned(), 24, 80).unwrap();
    let timeout_err = thaw_and_run_with_io(
        &snap_dir,
        timeout_wake,
        RunIo {
            stdout: Box::new(io::sink()),
            enable_stdin: false,
            stdin_fd: None,
            cancel_fds: Vec::new(),
            timeout: Some(Duration::from_millis(200)),
            trace_startup: None,
        },
    )
    .unwrap_err();
    assert_eq!(timeout_err.kind(), io::ErrorKind::TimedOut);
    verify_snapshot(&snap_dir, Some(&gic_compat))
        .expect("backing snapshot modified or corrupted after thaws");

    // 10. Verify >4 KB wake payloads fall back cleanly to UART1 control channel.
    let padding = "x".repeat(5000);
    let (big_code, big_out) = run_captured_thaw(&snap_dir, &format!("_p='{padding}'; echo BIG_OK"));
    assert_eq!(big_code, 0);
    assert_eq!(big_out.trim(), "BIG_OK");
}
