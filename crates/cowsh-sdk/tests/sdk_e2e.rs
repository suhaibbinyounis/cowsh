use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use cowsh_sdk::{Cowsh, ExecOptions, FreezeConfig};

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

#[test]
fn sdk_freeze_and_exec_capture_stdout_stderr_and_stdin() {
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if std::env::var_os("COWSH_REQUIRE_E2E").is_some() {
            panic!("COWSH_REQUIRE_E2E set without build/Image and build/initramfs.cpio.gz");
        }
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let home = std::env::temp_dir().join(format!("cowsh-sdk-e2e-{}-{nanos}", std::process::id()));
    let sdk = Cowsh::with_home(&home);

    let cfg = FreezeConfig {
        kernel: Some(kernel),
        initrd: Some(initrd),
        ..Default::default()
    };
    let manifest = sdk.freeze("sdktest", &cfg).expect("freeze via SDK");
    assert_eq!(manifest.vcpu_count, 1);

    let out = sdk
        .exec(
            "sdktest",
            "cat; echo err_line >&2; exit 7",
            &ExecOptions {
                stdin: Some(b"hello sdk\n".to_vec()),
                ..ExecOptions::new()
            },
        )
        .expect("exec via SDK");
    assert_eq!(out.exit_code, 7);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello sdk\n");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "err_line\n");
    assert!(!out.used_pool);

    let listed = sdk.list_snapshots().expect("list snapshots");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "sdktest");
    sdk.verify_snapshot("sdktest").expect("verify snapshot");
    sdk.remove_snapshot("sdktest").expect("remove snapshot");
    let _ = fs::remove_dir_all(&home);
}
