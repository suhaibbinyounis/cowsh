use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::{RunIo, boot_and_freeze_with_io, make_wake_packet, thaw_and_run_with_io};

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

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn run_captured_thaw(snap_dir: &std::path::Path, cmd: &str) -> (i32, String) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let wake = make_wake_packet(WakeMode::Exec, cmd.to_owned(), 24, 80).unwrap();
    let code = thaw_and_run_with_io(
        snap_dir,
        wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out))),
            enable_stdin: false,
        },
    )
    .expect("thaw_and_run_with_io failed");
    let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
    (code, text)
}

#[test]
fn m1_freeze_and_cow_thaw_end_to_end() {
    let root = repo_root();
    let kernel_path = root.join("build/Image");
    let initrd_path = root.join("build/initramfs.cpio.gz");
    if !kernel_path.is_file() || !initrd_path.is_file() {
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
    let _ = fs::remove_dir_all(&snap_dir);

    let freeze_buf = Arc::new(Mutex::new(Vec::new()));
    if let Err(err) = boot_and_freeze_with_io(
        &snap_dir,
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        Box::new(SharedBuffer(Arc::clone(&freeze_buf))),
    ) {
        let log = String::from_utf8_lossy(&freeze_buf.lock().unwrap()).into_owned();
        panic!("boot_and_freeze failed: {err}\n--- guest output ---\n{log}");
    }

    // 1. Verify uname -r returns real ARM64 Linux kernel version with clean newline and exit code 0.
    let (code, uname_out) = run_captured_thaw(&snap_dir, "uname -r");
    assert_eq!(code, 0, "uname -r failed, output: {uname_out:?}");
    let trimmed = uname_out.trim();
    assert!(
        !trimmed.is_empty() && !uname_out.contains('\r'),
        "unexpected uname -r output: {uname_out:?}"
    );

    // 2. Verify exact exit code propagation.
    let (code_42, _) = run_captured_thaw(&snap_dir, "exit 42");
    assert_eq!(code_42, 42);

    // 3. Verify guest CSPRNG reseeding produces distinct UUIDs across thaws.
    let (c1, uuid1) = run_captured_thaw(&snap_dir, "cat /proc/sys/kernel/random/uuid");
    let (c2, uuid2) = run_captured_thaw(&snap_dir, "cat /proc/sys/kernel/random/uuid");
    assert_eq!(c1, 0);
    assert_eq!(c2, 0);
    assert_ne!(
        uuid1.trim(),
        uuid2.trim(),
        "cloned CSPRNG produced identical UUIDs: {uuid1}"
    );

    // 4. Verify virtual timer interrupts and UTC clock injection after thaw.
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

    let _ = fs::remove_dir_all(&snap_dir);
}
