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
fn smp_multi_vcpu_cold_freeze_and_thaw_end_to_end() {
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
    let home = std::env::temp_dir().join(format!("cowsh-m3-smp-{}-{nanos}", std::process::id()));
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

    // 1. Cold multi-vCPU execution with `--cold --cpus 2`.
    let cold2 = run(&[
        "--cold",
        "--cpus",
        "2",
        "-T",
        "20",
        "-c",
        "nproc && grep -c '^processor' /proc/cpuinfo",
    ]);
    assert!(
        cold2.status.success(),
        "cold --cpus 2 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cold2.stdout),
        String::from_utf8_lossy(&cold2.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&cold2.stdout).trim(), "2\n2");

    // 2. Freeze a 4-vCPU snapshot and verify manifest + parallel thaw work across cores.
    let freeze4 = run(&["freeze", "smp4", "--cpus", "4"]);
    assert!(
        freeze4.status.success(),
        "freeze smp4 failed: stderr={}",
        String::from_utf8_lossy(&freeze4.stderr)
    );
    assert!(run(&["snapshot", "verify", "smp4"]).status.success());

    let inspect = run(&["snapshot", "inspect", "smp4"]);
    assert!(inspect.status.success());
    let inspect_str = String::from_utf8_lossy(&inspect.stdout);
    assert!(
        inspect_str.contains("\"vcpu_count\": 4"),
        "expected vcpu_count: 4 in manifest, got: {inspect_str}"
    );

    let thaw4 = run(&[
        "-s",
        "smp4",
        "-T",
        "20",
        "-c",
        "nproc && grep -c '^processor' /proc/cpuinfo && for i in 1 2 3 4; do (awk 'BEGIN{s=0;for(j=0;j<50000;j++)s+=j;print \"w\"'$i'}') & done; wait",
    ]);
    assert!(
        thaw4.status.success(),
        "thaw smp4 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&thaw4.stdout),
        String::from_utf8_lossy(&thaw4.stderr)
    );
    let thaw4_out = String::from_utf8_lossy(&thaw4.stdout);
    assert!(thaw4_out.starts_with("4\n4\n"), "stdout={thaw4_out}");
    for i in 1..=4 {
        assert!(
            thaw4_out.contains(&format!("w{i}")),
            "missing worker w{i} in stdout={thaw4_out}"
        );
    }

    // 3. Branching `--from-snapshot smp4` preserves 4 vCPUs across warm setup and subsequent thaw.
    let branch4 = run(&[
        "freeze",
        "smp4-warm",
        "--from-snapshot",
        "smp4",
        "-T",
        "20",
        "-c",
        "nproc > /tmp/smp_cpus && sleep 30 &",
    ]);
    assert!(
        branch4.status.success(),
        "branch smp4-warm failed: stderr={}",
        String::from_utf8_lossy(&branch4.stderr)
    );
    let check_branch = run(&[
        "-s",
        "smp4-warm",
        "-T",
        "20",
        "-c",
        "cat /tmp/smp_cpus && nproc && ps | grep -q '[s]leep 30'",
    ]);
    assert!(
        check_branch.status.success(),
        "thaw smp4-warm failed: stderr={}",
        String::from_utf8_lossy(&check_branch.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&check_branch.stdout).trim(), "4\n4");

    let _ = fs::remove_dir_all(&home);
}
