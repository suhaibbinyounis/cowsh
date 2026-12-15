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
fn shim_add_exec_rewrites_host_paths_and_mounts_live_virtio_fs() {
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
        std::env::temp_dir().join(format!("cowsh-m5-shim-e2e-{}-{nanos}", std::process::id()));
    let _cleanup = TempDirCleanup(work.clone());
    let home = work.join("cowsh-home");
    let proj = work.join("project");
    fs::create_dir_all(&proj).unwrap();
    fs::write(proj.join("hello.txt"), b"hello-via-shim\n").unwrap();
    seed_base_images(&home, &kernel, &initrd);

    // 1. Freeze a default snapshot with virtio-fs probed.
    let freeze = Command::new(cowsh_bin())
        .env("COWSH_HOME", &home)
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

    // 2. Register a host shim for Linux `cat` (as `lcat`) and `sh` (as `lsh`).
    let add_cat = Command::new(cowsh_bin())
        .env("COWSH_HOME", &home)
        .args(["shim", "add", "cat", "--as", "lcat"])
        .output()
        .expect("run cowsh shim add cat");
    assert!(
        add_cat.status.success(),
        "shim add cat failed: {}",
        String::from_utf8_lossy(&add_cat.stderr)
    );

    let add_sh = Command::new(cowsh_bin())
        .env("COWSH_HOME", &home)
        .args(["shim", "add", "sh", "--as", "lsh"])
        .output()
        .expect("run cowsh shim add sh");
    assert!(
        add_sh.status.success(),
        "shim add sh failed: {}",
        String::from_utf8_lossy(&add_sh.stderr)
    );

    let list = Command::new(cowsh_bin())
        .env("COWSH_HOME", &home)
        .args(["shim", "list"])
        .output()
        .expect("run cowsh shim list");
    assert!(list.status.success());
    let list_stdout = String::from_utf8_lossy(&list.stdout);
    assert!(list_stdout.contains("lcat"));
    assert!(list_stdout.contains("lsh"));

    // 3. Invoke the generated `lcat` shim directly with an absolute macOS path inside `$PWD`.
    let lcat_script = home.join("shims/lcat");
    let abs_input = proj.join("hello.txt");
    let run_lcat = Command::new(&lcat_script)
        .current_dir(&proj)
        .env("COWSH_HOME", &home)
        .env("COWSH_NO_POOL", "1")
        .arg(&abs_input)
        .output()
        .expect("execute lcat shim");
    assert!(
        run_lcat.status.success(),
        "lcat shim failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_lcat.stdout),
        String::from_utf8_lossy(&run_lcat.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_lcat.stdout).trim(),
        "hello-via-shim"
    );

    // 4. Invoke `lsh` to write a file into relative `./out.txt` and verify live on macOS.
    let lsh_script = home.join("shims/lsh");
    let run_lsh = Command::new(&lsh_script)
        .current_dir(&proj)
        .env("COWSH_HOME", &home)
        .env("COWSH_NO_POOL", "1")
        .args(["-c", "echo written-by-linux-shim > out.txt"])
        .output()
        .expect("execute lsh shim");
    assert!(
        run_lsh.status.success(),
        "lsh shim failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_lsh.stdout),
        String::from_utf8_lossy(&run_lsh.stderr)
    );
    assert_eq!(
        fs::read_to_string(proj.join("out.txt")).unwrap().trim(),
        "written-by-linux-shim"
    );

    // 5. Remove the shim cleanly.
    let rm = Command::new(cowsh_bin())
        .env("COWSH_HOME", &home)
        .args(["shim", "rm", "lcat"])
        .output()
        .expect("run cowsh shim rm");
    assert!(rm.status.success());
    assert!(!lcat_script.exists());
}
