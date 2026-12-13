use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

    fn status_json(&self) -> serde_json::Value {
        let raw = self.run_ok(&["pool", "status", "--json"]);
        serde_json::from_str(&raw).expect("parse pool status --json")
    }

    fn wait_ready(&self, target: u64) {
        for _ in 0..80 {
            if self.status_json()["ready"].as_u64().unwrap_or(0) >= target {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pool did not reach {target} ready workers in time");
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
fn pool_end_to_end_isolation_reliability_and_recovery() {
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

    // 2. Concurrent `cowsh pool start` race: two simultaneous starts must both converge cleanly.
    let s1 = {
        let bin = env.bin.clone();
        let home = env.home.clone();
        thread::spawn(move || {
            Command::new(&bin)
                .env("COWSH_HOME", &home)
                .args(["pool", "start", "--size", "2"])
                .output()
                .unwrap()
        })
    };
    let s2 = {
        let bin = env.bin.clone();
        let home = env.home.clone();
        thread::spawn(move || {
            Command::new(&bin)
                .env("COWSH_HOME", &home)
                .args(["pool", "start", "--size", "2"])
                .output()
                .unwrap()
        })
    };
    let o1 = s1.join().unwrap();
    let o2 = s2.join().unwrap();
    assert!(
        o1.status.success(),
        "start 1 failed: {}",
        String::from_utf8_lossy(&o1.stderr)
    );
    assert!(
        o2.status.success(),
        "start 2 failed: {}",
        String::from_utf8_lossy(&o2.stderr)
    );

    let st0 = env.status_json();
    assert_eq!(st0["ready"].as_u64(), Some(2));
    assert!(st0["idle_worker_phys_avg_bytes"].as_u64().unwrap_or(0) > 0);

    // 3. `cowsh pool exec`, `--no-fallback`, `--batch`, stdin pipe, exit codes, and env forwarding.
    let uname = env.run_ok(&["pool", "exec", "--no-fallback", "-c", "uname -a"]);
    assert!(uname.contains("Linux"), "unexpected uname output: {uname}");

    let exit_out = env
        .base_cmd()
        .args(["pool", "exec", "--no-fallback", "-c", "exit 42"])
        .output()
        .expect("run exit 42");
    assert_eq!(exit_out.status.code(), Some(42));

    // Wait for debug workers to replenish before asserting `--no-fallback` batch hits.
    env.wait_ready(2);
    let mut batch_child = env
        .base_cmd()
        .args(["pool", "exec", "--batch", "--no-fallback"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn pool exec --batch");
    batch_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"echo BATCH_ONE\necho BATCH_TWO\n")
        .unwrap();
    let batch_out = batch_child.wait_with_output().unwrap();
    assert!(
        batch_out.status.success(),
        "batch --no-fallback stderr: {}",
        String::from_utf8_lossy(&batch_out.stderr)
    );
    let batch_text = String::from_utf8_lossy(&batch_out.stdout);
    assert!(batch_text.contains("BATCH_ONE"), "{batch_text}");
    assert!(batch_text.contains("BATCH_TWO"), "{batch_text}");

    // Overflow `--batch` beyond pool capacity (4 lines on 2-worker pool) with default fallback,
    // verifying single-use VM isolation and exact exit code propagation.
    let mut batch_fail = env
        .base_cmd()
        .args(["pool", "exec", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn overflowing batch");
    batch_fail
        .stdin
        .take()
        .unwrap()
        .write_all(b"touch /tmp/b_iso\ntest ! -e /tmp/b_iso && echo B_CLEAN\necho B_3\nexit 7\n")
        .unwrap();
    let batch_fail_out = batch_fail.wait_with_output().unwrap();
    assert_eq!(batch_fail_out.status.code(), Some(7));
    let batch_fail_text = String::from_utf8_lossy(&batch_fail_out.stdout);
    assert!(batch_fail_text.contains("B_CLEAN"), "{batch_fail_text}");
    assert!(batch_fail_text.contains("B_3"), "{batch_fail_text}");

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

    // 5. Wait for replenishment and verify non-blocking head-of-line immunity:
    // open one stalled partial frame client and one abrupt disconnect client concurrently, then
    // assert a healthy `pool exec --no-fallback` completes immediately (not blocked 250 ms).
    env.wait_ready(2);
    let sock_path = home.join("run/pool-default.sock");
    let mut stalled = UnixStream::connect(&sock_path).expect("connect stalled client");
    stalled.write_all(&[0x20, 0x00]).unwrap();
    stalled.flush().unwrap();
    let abrupt = UnixStream::connect(&sock_path).expect("connect abrupt client");
    drop(abrupt);

    let t_fast = Instant::now();
    let nonblock_out = env.run_ok(&["pool", "exec", "--no-fallback", "-c", "echo NONBLOCK_OK"]);
    assert_eq!(nonblock_out.trim(), "NONBLOCK_OK");
    assert!(
        t_fast.elapsed() < Duration::from_millis(180),
        "healthy client was delayed by stalled peer: {:?}",
        t_fast.elapsed()
    );
    thread::sleep(Duration::from_millis(300));
    drop(stalled);
    let st_after_stall = env.status_json();
    assert!(
        st_after_stall["client_timeouts"].as_u64().unwrap_or(0) >= 1,
        "expected client_timeouts >= 1, got {st_after_stall}"
    );

    // 6. Idle worker crash resilience (`kill -9` on an active standby worker PID):
    // coordinator must detect dead worker, count worker_failures, replenish, and never dispatch dead fd.
    env.wait_ready(2);
    let st_before_kill = env.status_json();
    let dead_pid = st_before_kill["ready_pids"][0]
        .as_u64()
        .expect("ready_pids[0]") as libc::pid_t;
    assert_eq!(unsafe { libc::kill(dead_pid, libc::SIGKILL) }, 0);
    thread::sleep(Duration::from_millis(80));
    env.wait_ready(2);
    let st_after_kill = env.status_json();
    assert!(
        st_after_kill["worker_failures"].as_u64().unwrap_or(0) >= 1,
        "expected worker_failures >= 1 after SIGKILL worker, got {st_after_kill}"
    );
    let post_crash = env.run_ok(&[
        "pool",
        "exec",
        "--no-fallback",
        "-c",
        "echo AFTER_WORKER_CRASH",
    ]);
    assert_eq!(post_crash.trim(), "AFTER_WORKER_CRASH");

    // 7. Burst concurrency exceeding pool capacity (8 parallel runs against 2-worker pool).
    let handles: Vec<_> = (0..8)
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

    // 8. Pooled timeout watchdog must abort runaway guest without wedging pool.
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

    // 9. `freeze --force` reload while a pooled command is actively busy.
    env.wait_ready(2);
    let busy_child = env
        .base_cmd()
        .args([
            "pool",
            "exec",
            "--no-fallback",
            "-c",
            "sleep 0.25; echo BUSY_BEFORE_RELOAD",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(40));
    let re_freeze = env.run_ok(&["freeze", "default", "--force"]);
    assert!(re_freeze.contains("Frozen `default`"), "{re_freeze}");
    let busy_out = busy_child.wait_with_output().unwrap();
    assert!(busy_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&busy_out.stdout).trim(),
        "BUSY_BEFORE_RELOAD"
    );
    let after_reload = env.run_ok(&["-c", "echo AFTER_RELOAD"]);
    assert_eq!(after_reload.trim(), "AFTER_RELOAD");

    // 10. Shutdown (`pool stop`) while a guest is busy: `pool stop` must return promptly while the
    // already-dispatched guest finishes cleanly, AND stale files must be removed.
    env.wait_ready(2);
    let busy_on_stop = env
        .base_cmd()
        .args([
            "pool",
            "exec",
            "--no-fallback",
            "-c",
            "sleep 0.35; echo BUSY_DURING_STOP",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(40));
    let t_stop = Instant::now();
    let stop_out = env.run_ok(&["pool", "stop"]);
    assert!(stop_out.contains("Stopped pool"), "{stop_out}");
    assert!(
        t_stop.elapsed() < Duration::from_millis(250),
        "pool stop hung waiting for busy worker: {:?}",
        t_stop.elapsed()
    );
    let stop_busy_res = busy_on_stop.wait_with_output().unwrap();
    assert!(stop_busy_res.status.success());
    assert_eq!(
        String::from_utf8_lossy(&stop_busy_res.stdout).trim(),
        "BUSY_DURING_STOP"
    );
    assert!(!sock_path.exists());
    assert!(!home.join("run/pool-default.pid").exists());

    // `--no-fallback` must error when pool is stopped; default `cowsh` must fall back seamlessly.
    let no_fb = env
        .base_cmd()
        .args(["pool", "exec", "--no-fallback", "-c", "true"])
        .output()
        .unwrap();
    assert!(!no_fb.status.success());
    let fallback = env.run_ok(&["-c", "echo FALLBACK_OK"]);
    assert_eq!(fallback.trim(), "FALLBACK_OK");

    // 11. Coordinator SIGKILL + stale socket/PID recovery:
    // start pool, SIGKILL coordinator leaving stale socket behind, confirm fallback & clean restart.
    env.run_ok(&["pool", "start", "--size", "2"]);
    let coord_pid = env.status_json()["pid"].as_u64().unwrap() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(coord_pid, libc::SIGKILL) }, 0);
    // Briefly wait for kernel to tear down listening fd.
    thread::sleep(Duration::from_millis(50));
    let fb_stale = env.run_ok(&["-c", "echo FALLBACK_WITH_STALE_SOCK"]);
    assert_eq!(fb_stale.trim(), "FALLBACK_WITH_STALE_SOCK");
    let post_sigkill_status = env.run_ok(&["pool", "status"]);
    assert!(
        post_sigkill_status.contains("is not running"),
        "expected not running after SIGKILL, got: {post_sigkill_status}"
    );
    assert!(
        !sock_path.exists(),
        "stale socket should be cleaned on connect refusal"
    );
    env.run_ok(&["pool", "start", "--size", "2"]);
    let recovered = env.run_ok(&["pool", "exec", "--no-fallback", "-c", "echo RECOVERED_POOL"]);
    assert_eq!(recovered.trim(), "RECOVERED_POOL");
}
