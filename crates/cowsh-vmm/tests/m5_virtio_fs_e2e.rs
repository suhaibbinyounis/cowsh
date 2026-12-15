use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::{RunIo, SharedDir, cold_boot_and_run_with_io, make_wake_packet};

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

struct TempDirCleanup(PathBuf);

impl Drop for TempDirCleanup {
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

fn run_with_shared_dir(
    kernel: &[u8],
    initrd: &[u8],
    shared_dir: SharedDir,
    cmd: &str,
) -> (i32, Vec<u8>, Vec<u8>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let wake = make_wake_packet(WakeMode::Exec, cmd.to_owned(), 24, 80).unwrap();
    let code = cold_boot_and_run_with_io(
        kernel,
        Some(initrd),
        DEFAULT_RAM_SIZE,
        wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&err))),
            enable_stdin: false,
            shared_dir: Some(shared_dir),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("cold_boot_and_run_with_io failed");
    let out_bytes = out.lock().unwrap().clone();
    let err_bytes = err.lock().unwrap().clone();
    (code, out_bytes, err_bytes)
}

#[test]
fn m5_virtio_fs_live_host_mount_end_to_end() {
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
            "skipping m5_virtio_fs_e2e: missing {} or {}",
            kernel_path.display(),
            initrd_path.display()
        );
        return;
    }

    let kernel = fs::read(&kernel_path).expect("read kernel Image");
    let initrd = fs::read(&initrd_path).expect("read initramfs");

    let work_dir =
        std::env::temp_dir().join(format!("cowsh-m5-virtio-fs-e2e-{}", std::process::id()));
    let _cleanup = TempDirCleanup(work_dir.clone());
    let _ = fs::remove_dir_all(&work_dir);
    let share_dir = work_dir.join("host-share");
    fs::create_dir_all(&share_dir).unwrap();
    fs::write(share_dir.join("from-host.txt"), b"hello-from-macos\n").unwrap();

    // 1. Read-write virtio-fs mount: read host file, write/mkdir/rename/unlink, verify live on host.
    let (rw_code, rw_out, rw_err) = run_with_shared_dir(
        &kernel,
        &initrd,
        SharedDir::new(&share_dir),
        "if ! grep -q virtiofs /proc/filesystems; then exit 99; fi; \
         mkdir -p /mnt/host && \
         mount -t virtiofs host /mnt/host && \
         cat /mnt/host/from-host.txt && \
         echo hello-from-linux > /mnt/host/from-guest.txt && \
         mkdir -p /mnt/host/sub && \
         echo nested > /mnt/host/sub/tmp.txt && \
         mv /mnt/host/sub/tmp.txt /mnt/host/sub/renamed.txt && \
         echo scratch > /mnt/host/delete-me.txt && \
         rm /mnt/host/delete-me.txt && \
         umount /mnt/host",
    );
    if rw_code == 99 {
        if require_e2e {
            panic!("COWSH_REQUIRE_E2E is set, but kernel lacks CONFIG_VIRTIO_FS");
        }
        eprintln!("skipping m5_virtio_fs_e2e: kernel does not expose virtiofs");
        return;
    }
    assert_eq!(
        rw_code,
        0,
        "virtio-fs read-write test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rw_out),
        String::from_utf8_lossy(&rw_err)
    );
    assert_eq!(String::from_utf8_lossy(&rw_out).trim(), "hello-from-macos");
    assert_eq!(
        fs::read_to_string(share_dir.join("from-guest.txt"))
            .unwrap()
            .trim(),
        "hello-from-linux"
    );
    assert_eq!(
        fs::read_to_string(share_dir.join("sub/renamed.txt"))
            .unwrap()
            .trim(),
        "nested"
    );
    assert!(!share_dir.join("delete-me.txt").exists());

    // 2. Read-only virtio-fs mount: reads succeed and writes are rejected with EROFS.
    let (ro_code, ro_out, ro_err) = run_with_shared_dir(
        &kernel,
        &initrd,
        SharedDir::read_only(&share_dir),
        "mkdir -p /mnt/host && \
         mount -t virtiofs host /mnt/host && \
         cat /mnt/host/from-guest.txt && \
         if (echo blocked > /mnt/host/blocked.txt) 2>/dev/null; then exit 42; fi; \
         umount /mnt/host",
    );
    assert_eq!(
        ro_code,
        0,
        "virtio-fs read-only test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ro_out),
        String::from_utf8_lossy(&ro_err)
    );
    assert_eq!(String::from_utf8_lossy(&ro_out).trim(), "hello-from-linux");
    assert!(!share_dir.join("blocked.txt").exists());

    // 3. Thaw-time virtio-fs: freeze once with no host directory attached, then thaw twice
    //    against two different macOS directories (one RW, one RO).
    let snap_dir = work_dir.join("snap");
    let share_a = work_dir.join("share-a");
    let share_b = work_dir.join("share-b");
    fs::create_dir_all(&share_a).unwrap();
    fs::create_dir_all(&share_b).unwrap();
    fs::write(share_a.join("a.txt"), b"from-share-a\n").unwrap();
    fs::write(share_b.join("b.txt"), b"from-share-b\n").unwrap();

    cowsh_vmm::boot_and_freeze(&snap_dir, &kernel, Some(&initrd), DEFAULT_RAM_SIZE)
        .expect("boot_and_freeze failed");

    // 1. Thaw #1 with share_a (RW).
    let out_a = Arc::new(Mutex::new(Vec::new()));
    let err_a = Arc::new(Mutex::new(Vec::new()));
    let wake_a = make_wake_packet(
        WakeMode::Exec,
        "if ! grep -q virtiofs /proc/filesystems; then exit 99; fi; \
         mkdir -p /mnt/host && mount -t virtiofs host /mnt/host && \
         cat /mnt/host/a.txt && \
         echo written-on-thaw > /mnt/host/thaw.txt && \
         umount /mnt/host"
            .to_owned(),
        24,
        80,
    )
    .unwrap();
    let code_a = cowsh_vmm::thaw_and_run_with_io(
        &snap_dir,
        wake_a,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out_a))),
            stderr: Box::new(SharedBuffer(Arc::clone(&err_a))),
            enable_stdin: false,
            shared_dir: Some(SharedDir::new(&share_a)),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("thaw #1 failed");
    if code_a == 99 {
        if require_e2e {
            panic!("COWSH_REQUIRE_E2E is set, but kernel lacks CONFIG_VIRTIO_FS");
        }
        return;
    }
    assert_eq!(
        code_a,
        0,
        "thaw #1 RW mount failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_a.lock().unwrap()),
        String::from_utf8_lossy(&err_a.lock().unwrap())
    );
    assert_eq!(
        String::from_utf8_lossy(&out_a.lock().unwrap()).trim(),
        "from-share-a"
    );
    assert_eq!(
        fs::read_to_string(share_a.join("thaw.txt")).unwrap().trim(),
        "written-on-thaw"
    );

    // 2. Thaw #2 from the exact same snapshot with a different host dir (share_b, RO).
    let out_b = Arc::new(Mutex::new(Vec::new()));
    let err_b = Arc::new(Mutex::new(Vec::new()));
    let wake_b = make_wake_packet(
        WakeMode::Exec,
        "mkdir -p /mnt/host && mount -t virtiofs -o ro host /mnt/host && \
         cat /mnt/host/b.txt && \
         if [ -e /mnt/host/a.txt ]; then exit 41; fi; \
         if (echo nope > /mnt/host/blocked.txt) 2>/dev/null; then exit 42; fi; \
         umount /mnt/host"
            .to_owned(),
        24,
        80,
    )
    .unwrap();
    let code_b = cowsh_vmm::thaw_and_run_with_io(
        &snap_dir,
        wake_b,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out_b))),
            stderr: Box::new(SharedBuffer(Arc::clone(&err_b))),
            enable_stdin: false,
            shared_dir: Some(SharedDir::read_only(&share_b)),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("thaw #2 failed");
    assert_eq!(
        code_b,
        0,
        "thaw #2 RO mount failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_b.lock().unwrap()),
        String::from_utf8_lossy(&err_b.lock().unwrap())
    );
    assert_eq!(
        String::from_utf8_lossy(&out_b.lock().unwrap()).trim(),
        "from-share-b"
    );
    assert!(!share_b.join("blocked.txt").exists());
}
