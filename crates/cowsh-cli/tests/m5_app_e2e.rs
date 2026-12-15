use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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

fn cowsh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cowsh"))
}

fn seed_base_images(home: &Path, kernel: &Path, initrd: &Path) {
    let kdir = home.join("kernels/linux-arm64");
    fs::create_dir_all(&kdir).unwrap();
    fs::copy(kernel, kdir.join("Image")).unwrap();
    fs::copy(initrd, kdir.join("initramfs.cpio.gz")).unwrap();
}

#[test]
fn app_add_bundle_launch_mounts_home_and_rewrites_host_paths() {
    let root = repo_root();
    let kernel = std::env::var_os("COWSH_KERNEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build/Image"));
    let initrd = std::env::var_os("COWSH_INITRD")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("build/initramfs.cpio.gz"));
    let require_e2e = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    if !kernel.is_file() || !initrd.is_file() {
        if require_e2e {
            panic!("COWSH_REQUIRE_E2E is set, but base images are missing");
        }
        return;
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work =
        std::env::temp_dir().join(format!("cowsh-m5-app-e2e-{}-{nanos}", std::process::id()));
    let _cleanup = TempDirCleanup(work.clone());
    let cowsh_home = work.join("cowsh-home");
    let fake_home = work.join("user-home");
    let apps_dir = work.join("Applications");
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&apps_dir).unwrap();
    let sample_file = fake_home.join("note.txt");
    fs::write(&sample_file, b"hello-from-macos-app-bundle\n").unwrap();
    seed_base_images(&cowsh_home, &kernel, &initrd);

    // 1. Freeze a default snapshot.
    let freeze = Command::new(cowsh_bin())
        .env("COWSH_HOME", &cowsh_home)
        .env("COWSH_NO_POOL", "1")
        .args(["freeze", "default"])
        .output()
        .expect("run cowsh freeze");
    assert!(
        freeze.status.success(),
        "freeze failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&freeze.stdout),
        String::from_utf8_lossy(&freeze.stderr)
    );

    // 2. Register a headless `.app` bundle backed by Linux `cat` (no XQuartz required in CI).
    let add = Command::new(cowsh_bin())
        .env("COWSH_HOME", &cowsh_home)
        .env("HOME", &fake_home)
        .args([
            "app",
            "add",
            "cat",
            "--name",
            "Linux Cat",
            "--as",
            "linux-cat",
            "-s",
            "default",
            "--no-gui",
            "--no-net",
            "--dir",
        ])
        .arg(&apps_dir)
        .output()
        .expect("run cowsh app add");
    assert!(
        add.status.success(),
        "app add failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&add.stdout),
        String::from_utf8_lossy(&add.stderr)
    );

    let bundle_dir = apps_dir.join("Linux Cat.app");
    let plist_path = bundle_dir.join("Contents/Info.plist");
    let launcher_path = bundle_dir.join("Contents/MacOS/launcher");
    assert!(plist_path.is_file(), "Info.plist was not created");
    assert!(launcher_path.is_file(), "launcher script was not created");

    // 3. Verify `cowsh app list` reports the registered bundle.
    let list = Command::new(cowsh_bin())
        .env("COWSH_HOME", &cowsh_home)
        .args(["app", "list"])
        .output()
        .expect("run cowsh app list");
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("linux-cat"));
    assert!(list_out.contains("Linux Cat"));

    // 4. Execute the generated `.app/Contents/MacOS/launcher` directly with a file under `$HOME`.
    let launch = Command::new(&launcher_path)
        .env("COWSH_HOME", &cowsh_home)
        .env("COWSH_NO_POOL", "1")
        .env("HOME", &fake_home)
        .arg(&sample_file)
        .output()
        .expect("execute generated .app launcher");
    assert!(
        launch.status.success(),
        ".app launcher failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&launch.stdout),
        String::from_utf8_lossy(&launch.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&launch.stdout).trim(),
        "hello-from-macos-app-bundle"
    );

    // 5. Remove the app cleanly and verify the `.app` bundle is deleted.
    let rm = Command::new(cowsh_bin())
        .env("COWSH_HOME", &cowsh_home)
        .args(["app", "rm", "linux-cat"])
        .output()
        .expect("run cowsh app rm");
    assert!(rm.status.success());
    assert!(!bundle_dir.exists());
}
