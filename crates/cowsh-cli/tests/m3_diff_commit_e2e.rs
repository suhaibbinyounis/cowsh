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
fn ext4_diff_commit_and_discard_end_to_end() {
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
    let home = std::env::temp_dir().join(format!("cowsh-m3-diff-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&home).unwrap();

    let run = |args: &[&str]| {
        Command::new(&bin)
            .env("COWSH_HOME", &home)
            .env("COWSH_KERNEL", &kernel)
            .env("COWSH_INITRD", &initrd)
            .args(args)
            .output()
            .expect("spawn cowsh")
    };

    // 1. Freeze a 16 MiB sparse ext4 snapshot.
    let freeze_out = run(&["freeze", "diffbox", "--disk-size", "16"]);
    assert!(
        freeze_out.status.success(),
        "freeze failed: {}",
        String::from_utf8_lossy(&freeze_out.stderr)
    );

    // 2. Run with `--keep-disk` creating a directory, file, and symlink.
    let run1 = run(&[
        "-s",
        "diffbox",
        "--keep-disk",
        "-c",
        "mkdir /mnt/sub && printf 'v1-line1\\nv1-line2\\n' > /mnt/sub/notes.txt && ln -s notes.txt /mnt/sub/link",
    ]);
    assert!(
        run1.status.success(),
        "run1 failed: {}",
        String::from_utf8_lossy(&run1.stderr)
    );
    let stderr1 = String::from_utf8_lossy(&run1.stderr);
    let clone1 = stderr1
        .lines()
        .find_map(|l| l.strip_prefix("Preserved CoW disk clone at "))
        .expect("missing preserved clone path")
        .trim()
        .to_owned();
    assert!(PathBuf::from(&clone1).is_file());

    // 3. `cowsh diff` with `--patch` shows added files + unified diff lines.
    let diff1 = run(&["diff", "diffbox", &clone1, "--patch"]);
    assert!(
        diff1.status.success(),
        "diff1 failed: {}",
        String::from_utf8_lossy(&diff1.stderr)
    );
    let diff1_out = String::from_utf8_lossy(&diff1.stdout);
    assert!(diff1_out.contains("A [dir] /sub"), "diff1: {diff1_out}");
    assert!(
        diff1_out.contains("A [file] /sub/notes.txt"),
        "diff1: {diff1_out}"
    );
    assert!(
        diff1_out.contains("A [symlink] /sub/link"),
        "diff1: {diff1_out}"
    );
    assert!(diff1_out.contains("+v1-line1"), "diff1: {diff1_out}");

    // 4. `cowsh snapshot commit` promotes clone1 into `diffbox` and removes tmp clone1.
    let commit1 = run(&["snapshot", "commit", "diffbox", &clone1]);
    assert!(
        commit1.status.success(),
        "commit1 failed: {}",
        String::from_utf8_lossy(&commit1.stderr)
    );
    assert!(!PathBuf::from(&clone1).exists());
    assert!(run(&["snapshot", "verify", "diffbox"]).status.success());

    let verify_read = run(&[
        "-s",
        "diffbox",
        "-c",
        "cat /mnt/sub/notes.txt && readlink /mnt/sub/link",
    ]);
    assert!(
        verify_read.status.success(),
        "verify_read failed ({}):\nstdout: {}\nstderr: {}",
        verify_read.status,
        String::from_utf8_lossy(&verify_read.stdout),
        String::from_utf8_lossy(&verify_read.stderr),
    );
    let vr_stdout = String::from_utf8_lossy(&verify_read.stdout);
    assert!(
        vr_stdout.contains("v1-line1\nv1-line2\nnotes.txt"),
        "unexpected vr_stdout: {vr_stdout}"
    );

    // 5. Modify and delete inside a second `--keep-disk` run, inspect `--json`, then `--discard`.
    let run2 = run(&[
        "-s",
        "diffbox",
        "--keep-disk",
        "-c",
        "printf 'v1-line1\\nv2-edited\\n' > /mnt/sub/notes.txt && rm /mnt/sub/link",
    ]);
    assert!(run2.status.success());
    let stderr2 = String::from_utf8_lossy(&run2.stderr);
    let clone2 = stderr2
        .lines()
        .find_map(|l| l.strip_prefix("Preserved CoW disk clone at "))
        .expect("missing clone2 path")
        .trim()
        .to_owned();

    let diff2 = run(&["diff", "diffbox", &clone2, "--patch", "--discard"]);
    assert!(
        diff2.status.success(),
        "diff2 failed: {}",
        String::from_utf8_lossy(&diff2.stderr)
    );
    let diff2_out = String::from_utf8_lossy(&diff2.stdout);
    assert!(
        diff2_out.contains("M [file] /sub/notes.txt"),
        "diff2: {diff2_out}"
    );
    assert!(diff2_out.contains("-v1-line2"), "diff2: {diff2_out}");
    assert!(diff2_out.contains("+v2-edited"), "diff2: {diff2_out}");
    assert!(
        diff2_out.contains("D [symlink] /sub/link"),
        "diff2: {diff2_out}"
    );
    assert!(!PathBuf::from(&clone2).exists());

    // Discarded run did not mutate `diffbox`.
    let verify_unchanged = run(&["-s", "diffbox", "-c", "cat /mnt/sub/notes.txt"]);
    assert_eq!(
        String::from_utf8_lossy(&verify_unchanged.stdout),
        "v1-line1\nv1-line2\n"
    );

    let _ = fs::remove_dir_all(&home);
}
