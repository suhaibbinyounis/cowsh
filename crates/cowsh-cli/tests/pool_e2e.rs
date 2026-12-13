use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn find_guest_artifacts() -> Option<(PathBuf, PathBuf)> {
    let root = repo_root();
    let candidates = [
        (
            std::env::var_os("COWSH_KERNEL").map(PathBuf::from),
            std::env::var_os("COWSH_INITRD").map(PathBuf::from),
        ),
        (
            Some(root.join("build/Image")),
            Some(root.join("build/initramfs.cpio.gz")),
        ),
        (
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".cowsh/kernels/linux-arm64/Image")),
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".cowsh/kernels/linux-arm64/initramfs.cpio.gz")),
        ),
    ];
    for (k, i) in candidates {
        if let (Some(k), Some(i)) = (k, i)
            && k.is_file()
            && i.is_file()
        {
            return Some((k, i));
        }
    }
    None
}

fn ensure_signed_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let entitlements = repo_root().join("entitlements.plist");
    let status = Command::new("codesign")
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(&entitlements)
        .arg(&bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run codesign on cowsh binary");
    assert!(status.success(), "codesign failed for {}", bin.display());
    bin
}

struct PoolTestEnv {
    bin: PathBuf,
    home: PathBuf,
    kernel: PathBuf,
    initrd: PathBuf,
}

impl PoolTestEnv {
    fn base_cmd(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env("COWSH_HOME", &self.home)
            .env("COWSH_KERNEL", &self.kernel)
            .env("COWSH_INITRD", &self.initrd);
        cmd
    }

    fn run_ok(&self, args: &[&str]) -> String {
        let out = self.base_cmd().args(args).output().expect("spawn cowsh");
        assert!(
            out.status.success(),
            "cowsh {:?} failed ({}):\nstdout: {}\nstderr: {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

impl Drop for PoolTestEnv {
    fn drop(&mut self) {
        let _ = self
            .base_cmd()
            .args(["pool", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn pool_end_to_end_isolation_reload_timeout_and_fallback() {
    let require_e2e = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if require_e2e {
            panic!("COWSH_REQUIRE_E2E is set, but kernel Image and initramfs were not found");
        }
        eprintln!("skipping pool_e2e: missing kernel/initramfs artifacts");
        return;
    };

    let bin = ensure_signed_bin();
    // Keep path short so Unix domain socket path stays well below macOS 104-byte limit.
    let home = PathBuf::from(format!("/tmp/cowsh-p-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();

    let env = PoolTestEnv {
        bin,
        home: home.clone(),
        kernel: kernel.clone(),
        initrd: initrd.clone(),
    };

    // 1. Freeze default snapshot once.
    env.run_ok(&["freeze", "default"]);

    // 2. Start pool with 2 standby workers and inspect status.
    let start_out = env.run_ok(&["pool", "start", "--size", "2"]);
    assert!(
        start_out.contains("2/2 ready"),
        "unexpected start output: {start_out}"
    );
    let status_out = env.run_ok(&["pool", "status"]);
    assert!(
        status_out.contains("ready: 2/2"),
        "unexpected status output: {status_out}"
    );

    // 3. Pooled command execution, exit code propagation, stdin pipe, and env forwarding.
    let uname = env.run_ok(&["-c", "uname -a"]);
    assert!(uname.contains("Linux"), "unexpected uname output: {uname}");

    let exit_out = env
        .base_cmd()
        .args(["-c", "exit 42"])
        .output()
        .expect("run exit 42");
    assert_eq!(exit_out.status.code(), Some(42));

    let mut pipe_child = env
        .base_cmd()
        .args(["-c", "wc -l"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn wc -l");
    pipe_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"alpha\nbeta\ngamma\n")
        .unwrap();
    let pipe_out = pipe_child.wait_with_output().unwrap();
    assert!(pipe_out.status.success());
    assert_eq!(String::from_utf8_lossy(&pipe_out.stdout).trim(), "3");

    let tz_out = env
        .base_cmd()
        .env("TZ", "UTC+5")
        .args(["-c", "echo $TZ"])
        .output()
        .unwrap();
    assert!(tz_out.status.success());
    assert_eq!(String::from_utf8_lossy(&tz_out.stdout).trim(), "UTC+5");

    // 4. tmpfs CoW dirty isolation across sequential pooled runs.
    let marker = env.run_ok(&[
        "-c",
        "touch /tmp/pool_dirty && ls /tmp/pool_dirty >/dev/null && echo DIRTY_OK",
    ]);
    assert_eq!(marker.trim(), "DIRTY_OK");
    let clean = env.run_ok(&["-c", "test ! -e /tmp/pool_dirty && echo CLEAN"]);
    assert_eq!(clean.trim(), "CLEAN");

    // 5. Burst concurrency exceeding pool size (6 parallel runs against 2-worker pool):
    // proves both pooled hits and seamless BUSY fallback preserve distinct guest CSPRNG entropy.
    let handles: Vec<_> = (0..6)
        .map(|_| {
            let bin = env.bin.clone();
            let home = env.home.clone();
            thread::spawn(move || {
                let out = Command::new(&bin)
                    .env("COWSH_HOME", &home)
                    .args(["-c", "cat /proc/sys/kernel/random/uuid"])
                    .output()
                    .expect("parallel uuid run");
                assert!(out.status.success());
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            })
        })
        .collect();
    let mut uuids = HashSet::new();
    for h in handles {
        let u = h.join().unwrap();
        assert_eq!(u.len(), 36, "invalid uuid: {u}");
        assert!(
            uuids.insert(u.clone()),
            "duplicate uuid across pooled/fallback VMs: {u}"
        );
    }

    // 6. Pooled timeout watchdog must abort runaway guest without wedging the pool.
    let timeout_out = env
        .base_cmd()
        .args(["-T", "0.25", "-c", "while :; do :; done"])
        .output()
        .unwrap();
    assert!(!timeout_out.status.success());
    let stderr = String::from_utf8_lossy(&timeout_out.stderr);
    assert!(
        stderr.contains("timed out") || stderr.contains("exceeded configured timeout"),
        "stderr: {stderr}"
    );

    let post_timeout = env.run_ok(&["-c", "echo ALIVE_AFTER_TIMEOUT"]);
    assert_eq!(post_timeout.trim(), "ALIVE_AFTER_TIMEOUT");

    // 7. `freeze --force` automatically reloads active pool workers without stale state.
    let re_freeze = env.run_ok(&["freeze", "default", "--force"]);
    assert!(re_freeze.contains("Frozen `default`"), "{re_freeze}");
    let after_reload = env.run_ok(&["-c", "echo AFTER_RELOAD"]);
    assert_eq!(after_reload.trim(), "AFTER_RELOAD");

    // 8. Stop pool and confirm clean socket/PID cleanup + transparent fallback.
    let stop_out = env.run_ok(&["pool", "stop"]);
    assert!(stop_out.contains("Stopped pool"), "{stop_out}");
    assert!(!Path::new(&home).join("run/pool-default.sock").exists());
    assert!(!Path::new(&home).join("run/pool-default.pid").exists());
    let stopped_status = env.run_ok(&["pool", "status"]);
    assert!(
        stopped_status.contains("is not running"),
        "{stopped_status}"
    );

    let fallback = env.run_ok(&["-c", "echo FALLBACK_OK"]);
    assert_eq!(fallback.trim(), "FALLBACK_OK");
}
