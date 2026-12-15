use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cowsh_vmm::ext4::create_ext4_image;
use cowsh_vmm::layout::DEFAULT_RAM_SIZE;
use cowsh_vmm::protocol::WakeMode;
use cowsh_vmm::snapshot::{IfExists, verify_snapshot};
use cowsh_vmm::{
    FreezeDisk, FreezeOptions, RunIo, boot_and_freeze_with_options, cold_boot_and_run_with_io,
    make_wake_packet, thaw_and_run_with_disk_outcome, thaw_and_run_with_io,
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

fn run_cold_with_disk(
    kernel: &[u8],
    initrd: &[u8],
    disk_path: &Path,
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
            cold_disk: Some(disk_path.to_path_buf()),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("cold_boot_and_run_with_io failed");
    let out_bytes = out.lock().unwrap().clone();
    let err_bytes = err.lock().unwrap().clone();
    (code, out_bytes, err_bytes)
}

fn run_thaw_with_disk(
    snap_dir: &Path,
    disk_tmp_dir: &Path,
    keep_disk: bool,
    cmd: &str,
) -> (i32, Vec<u8>, Vec<u8>, Option<PathBuf>) {
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let wake = make_wake_packet(WakeMode::Exec, cmd.to_owned(), 24, 80).unwrap();
    let (code, kept_path) = thaw_and_run_with_disk_outcome(
        snap_dir,
        wake,
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&out))),
            stderr: Box::new(SharedBuffer(Arc::clone(&err))),
            enable_stdin: false,
            disk_tmp_dir: Some(disk_tmp_dir.to_path_buf()),
            keep_disk,
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .expect("thaw_and_run_with_disk_outcome failed");
    let out_bytes = out.lock().unwrap().clone();
    let err_bytes = err.lock().unwrap().clone();
    (code, out_bytes, err_bytes, kept_path)
}

#[test]
fn m2_virtio_blk_cow_and_rootfs_end_to_end() {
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
            "skipping m2_blk_e2e: missing {} or {}",
            kernel_path.display(),
            initrd_path.display()
        );
        return;
    }

    let kernel = fs::read(&kernel_path).expect("read kernel Image");
    let initrd = fs::read(&initrd_path).expect("read initramfs");

    let work_dir = std::env::temp_dir().join(format!("cowsh-m2-blk-e2e-{}", std::process::id()));
    let _cleanup = TempDirCleanup(work_dir.clone());
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).unwrap();
    let tmp_dir = work_dir.join("tmp");
    fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Probe virtio-blk capability + verify persistent writes on cold boot.
    let cold_disk = work_dir.join("cold-data.ext4");
    create_ext4_image(&cold_disk, 16 * 1024 * 1024).unwrap();
    let (probe_code, probe_out, probe_err) = run_cold_with_disk(
        &kernel,
        &initrd,
        &cold_disk,
        "if [ ! -e /sys/block/vda/size ]; then exit 99; fi; \
         test \"$(readlink /workspace)\" = \"/mnt\" && \
         echo COLD_PERSIST > /mnt/persist.txt && sync",
    );
    if probe_code == 99 {
        if std::env::var_os("COWSH_REQUIRE_M2").is_some() {
            panic!("COWSH_REQUIRE_M2 is set, but kernel does not expose virtio-blk (/dev/vda)");
        }
        eprintln!(
            "skipping m2_blk_e2e: kernel does not expose virtio-blk (fallback verified in m1_thaw_e2e)"
        );
        return;
    }
    assert_eq!(
        probe_code,
        0,
        "cold blk probe failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&probe_out),
        String::from_utf8_lossy(&probe_err)
    );

    let (read_code, read_out, read_err) =
        run_cold_with_disk(&kernel, &initrd, &cold_disk, "cat /mnt/persist.txt");
    assert_eq!(
        read_code,
        0,
        "cold disk read failed: {}",
        String::from_utf8_lossy(&read_err)
    );
    assert_eq!(String::from_utf8_lossy(&read_out).trim(), "COLD_PERSIST");

    // 2. Freeze a snapshot with an inline 16 MiB ext4 disk image and verify base SHA-256.
    let blk_snap = work_dir.join("snap-data");
    let freeze_buf = Arc::new(Mutex::new(Vec::new()));
    let manifest = boot_and_freeze_with_options(
        &blk_snap,
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        FreezeOptions {
            stdout: Box::new(SharedBuffer(Arc::clone(&freeze_buf))),
            kernel_file: Some(kernel_path.clone()),
            initrd_file: Some(initrd_path.clone()),
            disk: FreezeDisk::CreateMb(16),
            if_exists: IfExists::Error,
            ..FreezeOptions::default()
        },
    )
    .expect("freeze data-disk snapshot");
    assert_eq!(manifest.disk_file.as_deref(), Some("base.ext4"));
    verify_snapshot(&blk_snap, None).expect("verify data-disk snapshot");

    // 3. Repeated CoW disk writes across sequential thaws (one VM per process in HV.framework)
    // must remain isolated and keep `base.ext4` immutable without leaking temp files.
    for worker_id in 0..4 {
        let cmd = format!(
            "for i in 0 1 2 3; do \
               if [ \"$i\" != \"{worker_id}\" ] && [ -e \"/mnt/w-$i\" ]; then exit 41; fi; \
             done; \
             echo WORKER_{worker_id} > /mnt/w-{worker_id}; \
             cat /mnt/w-{worker_id}"
        );
        let (code, out, err, kept) = run_thaw_with_disk(&blk_snap, &tmp_dir, false, &cmd);
        assert!(kept.is_none());
        assert_eq!(
            code,
            0,
            "CoW thaw worker {worker_id} failed:\nstderr: {}",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(
            String::from_utf8_lossy(&out).trim(),
            format!("WORKER_{worker_id}")
        );
    }

    // No temp run-*.ext4 files may leak after non-keep_disk runs, and base disk stays untouched.
    assert_eq!(
        fs::read_dir(&tmp_dir).unwrap().count(),
        0,
        "non-keep_disk CoW runs leaked temp files"
    );
    let check_out = Arc::new(Mutex::new(Vec::new()));
    let check_code = thaw_and_run_with_io(
        &blk_snap,
        make_wake_packet(
            WakeMode::Exec,
            "ls -A /mnt | grep '^w-' || echo CLEAN_DATA_DISK".to_owned(),
            24,
            80,
        )
        .unwrap(),
        RunIo {
            stdout: Box::new(SharedBuffer(Arc::clone(&check_out))),
            stderr: Box::new(SharedBuffer(Arc::new(Mutex::new(Vec::new())))),
            enable_stdin: false,
            disk_tmp_dir: Some(tmp_dir.clone()),
            timeout: Some(Duration::from_secs(10)),
            ..RunIo::default()
        },
    )
    .unwrap();
    assert_eq!(check_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&check_out.lock().unwrap()).trim(),
        "CLEAN_DATA_DISK"
    );
    verify_snapshot(&blk_snap, None).expect("base snapshot remained immutable after CoW writes");

    // 4. --keep-disk preserves writable CoW clone on exit without user `sync`.
    let (kept_code, _kept_out, kept_err, kept_path) = run_thaw_with_disk(
        &blk_snap,
        &tmp_dir,
        true,
        "echo KEPT_WRITE_OK > /mnt/kept.txt",
    );
    assert_eq!(
        kept_code,
        0,
        "keep_disk thaw failed: {}",
        String::from_utf8_lossy(&kept_err)
    );
    let kept_path = kept_path.expect("expected preserved CoW disk clone path");
    assert!(kept_path.is_file());
    let (kept_read_code, kept_read_out, _) =
        run_cold_with_disk(&kernel, &initrd, &kept_path, "cat /mnt/kept.txt");
    assert_eq!(kept_read_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&kept_read_out).trim(),
        "KEPT_WRITE_OK"
    );

    // 5. Rootfs auto-chroot mode: populate ext4 image with /bin/{sh,busybox,...} & /etc,
    // freeze once, and verify commands run inside chroot with CoW isolation + clean flush.
    let rootfs_disk = work_dir.join("rootfs.ext4");
    create_ext4_image(&rootfs_disk, 16 * 1024 * 1024).unwrap();
    let (prep_code, _, prep_err) = run_cold_with_disk(
        &kernel,
        &initrd,
        &rootfs_disk,
        "mkdir -p /mnt/bin /mnt/etc /mnt/usr/bin && \
         cp /bin/busybox /mnt/bin/busybox && \
         for a in sh cat ls echo test rm grep; do ln -s busybox \"/mnt/bin/$a\"; done && \
         echo ROOTFS_OK > /mnt/etc/cowsh-marker && sync",
    );
    assert_eq!(
        prep_code,
        0,
        "prepare rootfs disk failed: {}",
        String::from_utf8_lossy(&prep_err)
    );

    let rootfs_snap = work_dir.join("snap-rootfs");
    boot_and_freeze_with_options(
        &rootfs_snap,
        &kernel,
        Some(&initrd),
        DEFAULT_RAM_SIZE,
        FreezeOptions {
            stdout: Box::new(SharedBuffer(Arc::new(Mutex::new(Vec::new())))),
            kernel_file: Some(kernel_path),
            initrd_file: Some(initrd_path),
            disk: FreezeDisk::File(rootfs_disk),
            if_exists: IfExists::Error,
            ..FreezeOptions::default()
        },
    )
    .expect("freeze rootfs snapshot");
    verify_snapshot(&rootfs_snap, None).expect("verify rootfs snapshot");

    let (chroot_code, chroot_out, chroot_err, kept_chroot) = run_thaw_with_disk(
        &rootfs_snap,
        &tmp_dir,
        true,
        "cat /etc/cowsh-marker && test -e /proc/self && test -c /dev/null && \
         echo AUTO_SYNCED > /etc/autosync",
    );
    assert_eq!(
        chroot_code,
        0,
        "chroot thaw failed: {}",
        String::from_utf8_lossy(&chroot_err)
    );
    assert_eq!(String::from_utf8_lossy(&chroot_out).trim(), "ROOTFS_OK");

    let (iso_code, iso_out, _, _) = run_thaw_with_disk(
        &rootfs_snap,
        &tmp_dir,
        false,
        "test ! -e /etc/autosync && echo CHROOT_ISOLATED",
    );
    assert_eq!(iso_code, 0);
    assert_eq!(String::from_utf8_lossy(&iso_out).trim(), "CHROOT_ISOLATED");

    let kept_chroot = kept_chroot.expect("kept chroot clone path");
    let (verify_kept_code, verify_kept_out, _) =
        run_cold_with_disk(&kernel, &initrd, &kept_chroot, "cat /etc/autosync");
    assert_eq!(verify_kept_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&verify_kept_out).trim(),
        "AUTO_SYNCED"
    );
}
