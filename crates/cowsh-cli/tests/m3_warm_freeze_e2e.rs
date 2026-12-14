use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn find_guest_artifacts() -> Option<(PathBuf, PathBuf)> {
    let root = repo_root();
    let k = root.join("build/Image");
    let i = root.join("build/initramfs.cpio.gz");
    if k.is_file() && i.is_file() {
        Some((k, i))
    } else {
        None
    }
}

fn signed_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let ent = repo_root().join("entitlements.plist");
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(&ent)
        .arg(&bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    bin
}

#[test]
fn warm_freeze_from_running_and_from_snapshot_end_to_end() {
    let require = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if require {
            panic!("COWSH_REQUIRE_E2E set without build/Image and build/initramfs.cpio.gz");
        }
        return;
    };

    let bin = signed_bin();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("cowsh-m3-warm-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&home).unwrap();

    let run = |args: &[&str]| {
        Command::new(&bin)
            .env("COWSH_HOME", &home)
            .env("COWSH_KERNEL", &kernel)
            .env("COWSH_INITRD", &initrd)
            .env("COWSH_NO_POOL", "1")
            .args(args)
            .output()
            .expect("spawn cowsh")
    };

    // 1. A failing setup command must fail freeze and not publish a broken snapshot.
    let fail_out = run(&[
        "freeze",
        "badwarm",
        "--from-running",
        "-c",
        "echo fail-msg >&2 && exit 7",
    ]);
    assert!(
        !fail_out.status.success(),
        "failing setup must abort freeze"
    );
    assert!(!home.join("snapshots/badwarm").exists());

    // 2. Cold boot -> warm setup (--from-running) with RAM state, ext4 disk writes, AND an
    //    unredirected background process whose stdio pipes must not deadlock setup completion.
    let setup_cmd = "sleep 45 & echo warm-ok && mkdir -p /mnt/app && printf 'disk-val' > /mnt/app/cfg && printf 'ram-val' > /tmp/ram.txt";
    let warm_out = run(&[
        "freeze",
        "--from-running",
        "warm-base",
        "--disk-size",
        "16",
        "-T",
        "20",
        "-c",
        setup_cmd,
    ]);
    assert!(
        warm_out.status.success(),
        "warm freeze failed: stdout={} stderr={}",
        String::from_utf8_lossy(&warm_out.stdout),
        String::from_utf8_lossy(&warm_out.stderr)
    );
    assert!(String::from_utf8_lossy(&warm_out.stdout).contains("warm-ok"));
    assert!(run(&["snapshot", "verify", "warm-base"]).status.success());

    // 3. Thaw warm-base and confirm RAM file, ext4 file, and background daemon all survived.
    let check1 = run(&[
        "-s",
        "warm-base",
        "-c",
        "cat /tmp/ram.txt && echo '' && cat /mnt/app/cfg && echo '' && ps | grep '[s]leep 45' && echo 'ephemeral' > /tmp/ephemeral.txt",
    ]);
    assert!(
        check1.status.success(),
        "thaw warm-base failed: stderr={}",
        String::from_utf8_lossy(&check1.stderr)
    );
    let check1_stdout = String::from_utf8_lossy(&check1.stdout);
    assert!(check1_stdout.contains("ram-val"), "stdout={check1_stdout}");
    assert!(check1_stdout.contains("disk-val"), "stdout={check1_stdout}");
    assert!(
        check1_stdout.contains("sleep 45"),
        "expected live sleep 45 daemon in RAM, got stdout={check1_stdout}"
    );

    // Ephemeral writes in a previous thaw must remain isolated.
    let check_iso = run(&["-s", "warm-base", "-c", "test ! -e /tmp/ephemeral.txt"]);
    assert!(check_iso.status.success());

    // 4. Branch from `warm-base` into `warm-child` via `--from-snapshot`.
    let branch_out = run(&[
        "freeze",
        "warm-child",
        "--from-snapshot",
        "warm-base",
        "-T",
        "20",
        "-c",
        "printf 'branch-ok' > /mnt/app/branch && printf 'child-ram' > /tmp/child.txt",
    ]);
    assert!(
        branch_out.status.success(),
        "branch freeze failed: stderr={}",
        String::from_utf8_lossy(&branch_out.stderr)
    );
    assert!(run(&["snapshot", "verify", "warm-child"]).status.success());

    let check_child = run(&[
        "-s",
        "warm-child",
        "-c",
        "cat /mnt/app/cfg && cat /mnt/app/branch && cat /tmp/child.txt && ps | grep -q '[s]leep 45'",
    ]);
    assert!(
        check_child.status.success(),
        "thaw warm-child failed: stdout={} stderr={}",
        String::from_utf8_lossy(&check_child.stdout),
        String::from_utf8_lossy(&check_child.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&check_child.stdout).trim(),
        "disk-valbranch-okchild-ram"
    );

    // Parent snapshot must remain untouched by child branch edits.
    let check_parent = run(&["-s", "warm-base", "-c", "test ! -e /mnt/app/branch"]);
    assert!(check_parent.status.success());

    // 5. Self-overwrite (`--from-snapshot warm-child --force`) must succeed without lock deadlock.
    let self_overwrite = run(&[
        "freeze",
        "warm-child",
        "--from-snapshot",
        "warm-child",
        "--force",
        "-c",
        "printf 'inplace-ok' > /mnt/app/branch",
    ]);
    assert!(
        self_overwrite.status.success(),
        "self-overwrite failed: stderr={}",
        String::from_utf8_lossy(&self_overwrite.stderr)
    );
    let check_inplace = run(&["-s", "warm-child", "-c", "cat /mnt/app/branch"]);
    assert!(check_inplace.status.success());
    assert_eq!(
        String::from_utf8_lossy(&check_inplace.stdout).trim(),
        "inplace-ok"
    );

    let _ = fs::remove_dir_all(&home);
}
