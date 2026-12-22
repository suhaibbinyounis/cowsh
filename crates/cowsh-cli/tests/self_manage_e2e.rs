use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use cowsh_vmm::sha256::sha256_file_hex;

fn temp_test_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "cowsh-self-manage-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn has_hv_support() -> bool {
    Command::new("sysctl")
        .args(["-n", "kern.hv_support"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false)
}

#[test]
fn self_update_and_uninstall_work_end_to_end() {
    let bin_src = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let entitlements = repo_root().join("entitlements.plist");

    let work = temp_test_dir("e2e");
    let install_dir = work.join("bin");
    let fake_home = work.join("fake_home");
    let fake_cargo = work.join("fake_cargo");
    let home_dir = work.join("cowsh_home");
    let release_dir = work.join("release");
    let stage_dir = work.join("stage");
    let test_tmp = work.join("tmp");
    fs::create_dir_all(&install_dir).unwrap();
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&fake_cargo).unwrap();
    fs::create_dir_all(&home_dir).unwrap();
    fs::create_dir_all(&release_dir).unwrap();
    fs::create_dir_all(&stage_dir).unwrap();
    fs::create_dir_all(&test_tmp).unwrap();

    // Package a local release tarball from the compiled cowsh binary.
    fs::copy(&bin_src, stage_dir.join("cowsh")).unwrap();
    fs::copy(&entitlements, stage_dir.join("entitlements.plist")).unwrap();
    let tarball = release_dir.join("cowsh-darwin-arm64.tar.gz");
    let tar_status = Command::new("/usr/bin/tar")
        .arg("-C")
        .arg(&stage_dir)
        .args(["-czf"])
        .arg(&tarball)
        .args(["cowsh", "entitlements.plist"])
        .status()
        .unwrap();
    assert!(tar_status.success());
    let sha = sha256_file_hex(&tarball).unwrap();
    fs::write(
        release_dir.join("cowsh-darwin-arm64.tar.gz.sha256"),
        format!("{sha}  cowsh-darwin-arm64.tar.gz\n"),
    )
    .unwrap();

    // Test self-update against a local file:// release mirror when HV is available.
    let installed_bin = install_dir.join("cowsh");
    fs::copy(&bin_src, &installed_bin).unwrap();
    if has_hv_support() {
        let release_url = format!("file://{}", release_dir.display());
        let update_out = Command::new(&installed_bin)
            .env("TMPDIR", &test_tmp)
            .env("COWSH_HOME", &home_dir)
            .env("COWSH_RELEASE_URL", &release_url)
            .args(["--update", "--force"])
            .output()
            .unwrap();
        assert!(
            update_out.status.success(),
            "cowsh --update failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&update_out.stdout),
            String::from_utf8_lossy(&update_out.stderr),
        );
        let update_stdout = String::from_utf8_lossy(&update_out.stdout);
        assert!(update_stdout.contains("Updated cowsh at"));

        // Verify codesign integrity on the updated binary.
        let verify_sig = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(&installed_bin)
            .status()
            .unwrap();
        assert!(verify_sig.success());
    }

    // Refuse non-interactive uninstall without --yes.
    fs::create_dir_all(home_dir.join("snapshots/demo")).unwrap();
    let refuse_out = Command::new(&installed_bin)
        .env("TMPDIR", &test_tmp)
        .env("HOME", &fake_home)
        .env("CARGO_HOME", &fake_cargo)
        .env("PATH", "/usr/bin:/bin")
        .env("COWSH_HOME", &home_dir)
        .args(["--uninstall"])
        .output()
        .unwrap();
    assert!(!refuse_out.status.success());
    assert!(installed_bin.exists());
    assert!(home_dir.exists());

    // `--data-only --yes` removes COWSH_HOME while keeping the binary.
    let data_only_out = Command::new(&installed_bin)
        .env("TMPDIR", &test_tmp)
        .env("HOME", &fake_home)
        .env("CARGO_HOME", &fake_cargo)
        .env("PATH", "/usr/bin:/bin")
        .env("COWSH_HOME", &home_dir)
        .args(["uninstall", "--yes", "--data-only"])
        .output()
        .unwrap();
    assert!(data_only_out.status.success());
    assert!(!home_dir.exists());
    assert!(installed_bin.exists());

    // `--keep-data --yes` removes the binary while preserving COWSH_HOME.
    fs::create_dir_all(home_dir.join("snapshots/demo")).unwrap();
    let keep_bin = install_dir.join("cowsh-keep");
    fs::copy(&installed_bin, &keep_bin).unwrap();
    let keep_out = Command::new(&keep_bin)
        .env("TMPDIR", &test_tmp)
        .env("HOME", &fake_home)
        .env("CARGO_HOME", &fake_cargo)
        .env("PATH", "/usr/bin:/bin")
        .env("COWSH_HOME", &home_dir)
        .args(["--uninstall", "--yes", "--keep-data"])
        .output()
        .unwrap();
    assert!(keep_out.status.success());
    assert!(!keep_bin.exists());
    assert!(home_dir.exists());

    // Full `--uninstall --yes` removes both the binary and COWSH_HOME.
    let full_out = Command::new(&installed_bin)
        .env("TMPDIR", &test_tmp)
        .env("HOME", &fake_home)
        .env("CARGO_HOME", &fake_cargo)
        .env("PATH", "/usr/bin:/bin")
        .env("COWSH_HOME", &home_dir)
        .args(["--uninstall", "--yes"])
        .output()
        .unwrap();
    assert!(
        full_out.status.success(),
        "cowsh --uninstall --yes failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&full_out.stdout),
        String::from_utf8_lossy(&full_out.stderr),
    );
    assert!(!installed_bin.exists());
    assert!(!home_dir.exists());

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn uninstall_removes_apps_ssh_include_and_extra_binaries() {
    let bin_src = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let work = temp_test_dir("full-cleanup");
    let fake_home = work.join("home");
    let fake_cargo = work.join("cargo");
    let extra_path_dir = work.join("extra_bin");
    let primary_dir = work.join("primary_bin");
    let test_tmp = work.join("tmp");
    let cowsh_home = fake_home.join(".cowsh");

    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(fake_cargo.join("bin")).unwrap();
    fs::create_dir_all(fake_home.join(".local/bin")).unwrap();
    fs::create_dir_all(&extra_path_dir).unwrap();
    fs::create_dir_all(&primary_dir).unwrap();
    fs::create_dir_all(&test_tmp).unwrap();
    fs::create_dir_all(cowsh_home.join("snapshots/default")).unwrap();

    // Populate a registered macOS .app launcher under ~/Applications/cowsh Apps.
    let apps_dir = fake_home.join("Applications/cowsh Apps");
    let app_bundle = apps_dir.join("Linux XClock.app");
    fs::create_dir_all(app_bundle.join("Contents/MacOS")).unwrap();
    fs::write(
        app_bundle.join("Contents/MacOS/launcher"),
        "#!/bin/sh\n# cowsh-app v1\nexec cowsh app launch 'xclock' -- \"$@\"\n",
    )
    .unwrap();
    fs::write(apps_dir.join(".DS_Store"), b"finder").unwrap();
    fs::create_dir_all(cowsh_home.join("apps")).unwrap();
    fs::write(
        cowsh_home.join("apps/apps.json"),
        serde_json::json!({
            "xclock": {
                "slug": "xclock",
                "name": "Linux XClock",
                "snapshot": "debian",
                "exec": "xclock",
                "bundle_path": app_bundle
            }
        })
        .to_string(),
    )
    .unwrap();

    // Populate ~/.ssh/config with cowsh Include + existing host block.
    let ssh_dir = fake_home.join(".ssh");
    fs::create_dir_all(&ssh_dir).unwrap();
    let ssh_inc = cowsh_home.join("ide/ssh_config");
    fs::write(
        ssh_dir.join("config"),
        format!(
            "Include \"{}\"\n\nHost prod\n    HostName 10.0.0.5\n",
            ssh_inc.display()
        ),
    )
    .unwrap();

    // Populate primary binary + Cargo, ~/.local/bin, and PATH copies.
    let primary_bin = primary_dir.join("cowsh");
    let cargo_bin = fake_cargo.join("bin/cowsh");
    let local_bin = fake_home.join(".local/bin/cowsh");
    let path_bin = extra_path_dir.join("cowsh");
    fs::copy(&bin_src, &primary_bin).unwrap();
    fs::copy(&bin_src, &cargo_bin).unwrap();
    fs::copy(&bin_src, &local_bin).unwrap();
    fs::copy(&bin_src, &path_bin).unwrap();

    let path_env = format!("{}:/usr/bin:/bin", extra_path_dir.display());
    let out = Command::new(&primary_bin)
        .env("TMPDIR", &test_tmp)
        .env("HOME", &fake_home)
        .env("CARGO_HOME", &fake_cargo)
        .env("PATH", &path_env)
        .env_remove("COWSH_HOME")
        .env_remove("COWSH_APPS_DIR")
        .args(["uninstall", "--yes"])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "uninstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(!cowsh_home.exists());
    assert!(!app_bundle.exists());
    assert!(!apps_dir.exists());
    assert!(!primary_bin.exists());
    assert!(!cargo_bin.exists());
    assert!(!local_bin.exists());
    assert!(!path_bin.exists());
    assert_eq!(
        fs::read_to_string(ssh_dir.join("config")).unwrap(),
        "Host prod\n    HostName 10.0.0.5\n"
    );

    let _ = fs::remove_dir_all(&work);
}
