use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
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
    static SIGNED_BIN: OnceLock<PathBuf> = OnceLock::new();
    SIGNED_BIN
        .get_or_init(|| {
            let bin = std::env::var_os("COWSH_TEST_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_cowsh")));
            assert!(
                bin.is_file(),
                "cowsh test binary is missing: {}",
                bin.display()
            );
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
        })
        .clone()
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
        self.status_json_for("default")
    }

    fn status_json_for(&self, name: &str) -> serde_json::Value {
        let raw = self.run_ok(&["pool", "status", name, "--json"]);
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

    fn wait_idle(&self, target: u64) {
        self.wait_idle_for("default", target);
    }

    fn wait_idle_for(&self, name: &str, target: u64) {
        for _ in 0..120 {
            let status = self.status_json_for(name);
            if status["ready"].as_u64().unwrap_or(0) >= target
                && status["warming"].as_u64().unwrap_or(0) == 0
                && status["busy"].as_u64().unwrap_or(0) == 0
            {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pool did not return to {target} ready, idle workers");
    }

    fn wait_busy_pid(&self) -> libc::pid_t {
        for _ in 0..120 {
            let status = self.status_json();
            if let Some(pid) = status["busy_pids"].as_array().and_then(|pids| pids.first())
                && let Some(pid) = pid.as_u64()
            {
                return pid as libc::pid_t;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pool did not report a busy worker");
    }

    fn wait_busy_pids(&self, target: usize) -> Vec<libc::pid_t> {
        for _ in 0..120 {
            let status = self.status_json();
            let pids = status["busy_pids"]
                .as_array()
                .map(|pids| {
                    pids.iter()
                        .filter_map(|pid| pid.as_u64().map(|pid| pid as libc::pid_t))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if pids.len() >= target {
                return pids;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pool did not report {target} busy workers");
    }
}

fn disconnect_guest_client(mut child: Child, stdout: BufReader<ChildStdout>) {
    let _ = child.kill();
    drop(stdout);
    let _ = child.wait();
}

fn spawn_until_marker(env: &PoolTestEnv, marker: &str) -> (Child, BufReader<ChildStdout>, String) {
    let command = format!("echo {marker}; sleep 10; echo FINISHED");
    spawn_guest_command_until_marker(env, marker, &command)
}

fn spawn_guest_command_until_marker(
    env: &PoolTestEnv,
    marker: &str,
    command: &str,
) -> (Child, BufReader<ChildStdout>, String) {
    let mut child = env
        .base_cmd()
        .args(["-c", command])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn long-running guest command");
    let mut stdout = BufReader::new(child.stdout.take().expect("guest stdout"));
    let mut first_line = String::new();
    stdout
        .read_line(&mut first_line)
        .expect("read guest marker");
    assert_eq!(first_line.trim(), marker);
    (child, stdout, first_line)
}

fn collect_guest_output(
    mut child: Child,
    mut stdout: BufReader<ChildStdout>,
    mut output: String,
) -> (ExitStatus, String) {
    stdout
        .read_to_string(&mut output)
        .expect("read guest stdout");
    let status = child.wait().expect("wait for guest command");
    (status, output)
}

fn wait_pid_gone(pid: libc::pid_t) {
    for _ in 0..200 {
        if unsafe { libc::kill(pid, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("process {pid} survived teardown");
}

#[cfg(target_os = "macos")]
fn open_fd_count(pid: libc::pid_t) -> usize {
    let entry_size = std::mem::size_of::<libc::proc_fdinfo>();
    let mut buffer = vec![0u8; entry_size * 4096];
    let bytes = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            buffer.as_mut_ptr().cast(),
            buffer.len() as i32,
        )
    };
    assert!(bytes >= 0, "proc_pidinfo(PROC_PIDLISTFDS) failed for {pid}");
    assert_eq!(bytes as usize % entry_size, 0, "partial fd info for {pid}");
    bytes as usize / entry_size
}

fn pids_from_status(status: &serde_json::Value, key: &str) -> Vec<libc::pid_t> {
    status[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pid| pid.as_u64().map(|pid| pid as libc::pid_t))
        .collect()
}

fn assert_signal_shutdown(env: &PoolTestEnv, signal: libc::c_int, label: &str) {
    env.run_ok(&["pool", "start", "--size", "2"]);
    env.wait_idle(2);

    let marker_a = format!("{label}_WORKER_A");
    let marker_b = format!("{label}_WORKER_B");
    let (client_a, stdout_a, output_a) = spawn_until_marker(env, &marker_a);
    let (client_b, stdout_b, output_b) = spawn_until_marker(env, &marker_b);
    let active_workers = env.wait_busy_pids(2);
    assert!(active_workers.len() >= 2, "expected two active workers");
    let status = env.status_json();
    let coordinator_pid = status["pid"].as_u64().expect("coordinator pid") as libc::pid_t;
    let mut worker_pids = active_workers;
    worker_pids.extend(pids_from_status(&status, "ready_pids"));

    assert_eq!(unsafe { libc::kill(coordinator_pid, signal) }, 0);
    let (status_a, output_a) = collect_guest_output(client_a, stdout_a, output_a);
    let (status_b, output_b) = collect_guest_output(client_b, stdout_b, output_b);
    assert!(
        !status_a.success(),
        "{label} worker A unexpectedly succeeded"
    );
    assert!(
        !status_b.success(),
        "{label} worker B unexpectedly succeeded"
    );
    assert_eq!(output_a, format!("{marker_a}\n"));
    assert_eq!(output_b, format!("{marker_b}\n"));

    // Worker exit also ends its VM and every worker thread, including `cowsh-io-watch`.
    for pid in worker_pids {
        wait_pid_gone(pid);
    }
    wait_pid_gone(coordinator_pid);
    let socket = env.home.join("run/pool-default.sock");
    let pid_file = env.home.join("run/pool-default.pid");
    assert!(!socket.exists(), "{label} left the pool socket behind");
    assert!(
        !pid_file.exists(),
        "{label} left the coordinator PID file behind"
    );
}

fn assert_warming_shutdown(env: &PoolTestEnv) {
    let mut starter = env
        .base_cmd()
        .env("COWSH_TEST_POOL_WARM_DELAY_MS", "5000")
        .args(["pool", "start", "--size", "2"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn delayed pool startup");

    let deadline = Instant::now() + Duration::from_secs(3);
    let warming_status = loop {
        let status = env.status_json();
        if status["warming"].as_u64().unwrap_or(0) >= 2 {
            break Some(status);
        }
        if starter.try_wait().expect("check pool startup").is_some() {
            break None;
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let Some(status) = warming_status else {
        let _ = starter.kill();
        let output = starter
            .wait_with_output()
            .expect("reap delayed pool startup");
        panic!(
            "pool did not expose two warming workers: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    let coordinator_pid = status["pid"].as_u64().expect("coordinator pid") as libc::pid_t;
    let warming_pids = pids_from_status(&status, "warming_pids");
    assert_eq!(
        warming_pids.len(),
        2,
        "warming worker PIDs missing: {status}"
    );
    assert_eq!(unsafe { libc::kill(coordinator_pid, libc::SIGTERM) }, 0);
    let start_output = starter
        .wait_with_output()
        .expect("reap interrupted pool startup");
    assert!(
        !start_output.status.success(),
        "pool startup must report coordinator shutdown"
    );
    for pid in warming_pids {
        wait_pid_gone(pid);
    }
    wait_pid_gone(coordinator_pid);
    assert!(!env.home.join("run/pool-default.sock").exists());
    assert!(!env.home.join("run/pool-default.pid").exists());
}

fn assert_shutdown_during_client_cancellation(env: &PoolTestEnv) {
    env.run_ok(&["pool", "start", "--size", "2"]);
    env.wait_idle(2);
    let (mut canceling_client, canceling_stdout, canceling_output) =
        spawn_until_marker(env, "CLIENT_CANCELS_DURING_STOP");
    let (executing_client, executing_stdout, executing_output) =
        spawn_until_marker(env, "GUEST_EXECUTES_DURING_CANCEL_STOP");
    let worker_pids = env.wait_busy_pids(2);
    let status = env.status_json();
    let coordinator_pid = status["pid"].as_u64().expect("coordinator pid") as libc::pid_t;

    // Closing one client starts guest cancellation while the other worker is still executing.
    canceling_client
        .kill()
        .expect("kill canceling guest client");
    drop(canceling_stdout);
    assert_eq!(unsafe { libc::kill(coordinator_pid, libc::SIGTERM) }, 0);

    let canceling_status = canceling_client.wait().expect("reap canceled client");
    let (executing_status, executing_output) =
        collect_guest_output(executing_client, executing_stdout, executing_output);
    assert!(!canceling_status.success());
    assert_eq!(canceling_output, "CLIENT_CANCELS_DURING_STOP\n");
    assert!(!executing_status.success());
    assert_eq!(executing_output, "GUEST_EXECUTES_DURING_CANCEL_STOP\n");
    for pid in worker_pids {
        wait_pid_gone(pid);
    }
    wait_pid_gone(coordinator_pid);
    assert!(!env.home.join("run/pool-default.sock").exists());
    assert!(!env.home.join("run/pool-default.pid").exists());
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

    // Debug-only coordinator fault injection exercises startup and reload recovery deterministically.
    #[cfg(debug_assertions)]
    if std::env::var_os("COWSH_TEST_SKIP_FAULT_INJECTION").is_none() {
        let spawn_retry = env
            .base_cmd()
            .env("COWSH_TEST_POOL_SPAWN_FAILURES", "1")
            .args(["pool", "start", "--size", "2"])
            .output()
            .unwrap();
        assert!(
            spawn_retry.status.success(),
            "single spawn failure should retry: {}",
            String::from_utf8_lossy(&spawn_retry.stderr)
        );
        env.wait_idle(2);
        let spawn_status = env.status_json();
        assert!(spawn_status["worker_failures"].as_u64().unwrap_or(0) >= 1);
        env.run_ok(&["pool", "stop"]);

        let warm_retry = env
            .base_cmd()
            .env("COWSH_TEST_POOL_WARM_FAILURES", "1")
            .args(["pool", "start", "--size", "2"])
            .output()
            .unwrap();
        assert!(
            warm_retry.status.success(),
            "partial snapshot preparation failure should retry: {}",
            String::from_utf8_lossy(&warm_retry.stderr)
        );
        env.wait_idle(2);
        let warm_status = env.status_json();
        assert!(warm_status["worker_failures"].as_u64().unwrap_or(0) >= 1);
        env.run_ok(&["pool", "stop"]);

        let give_up = env
            .base_cmd()
            .env("COWSH_TEST_POOL_WARM_FAILURES", "2")
            .args(["pool", "start", "--size", "2"])
            .output()
            .unwrap();
        assert!(
            !give_up.status.success(),
            "all failed workers must abort startup"
        );
        let recovered_start = env
            .base_cmd()
            .args(["pool", "start", "--size", "2"])
            .output()
            .unwrap();
        assert!(
            recovered_start.status.success(),
            "startup should recover after the injected preparation problem is removed: {}",
            String::from_utf8_lossy(&recovered_start.stderr)
        );
        env.wait_idle(2);
        env.run_ok(&["pool", "stop"]);

        let reload_start = env
            .base_cmd()
            .env("COWSH_TEST_POOL_RELOAD_FAILURES", "1")
            .args(["pool", "start", "--size", "2"])
            .output()
            .unwrap();
        assert!(reload_start.status.success());
        env.wait_idle(2);
        let failed_reload = env
            .base_cmd()
            .args(["freeze", "default", "--force"])
            .output()
            .unwrap();
        assert!(
            !failed_reload.status.success(),
            "reload must report incomplete capacity"
        );
        assert!(
            String::from_utf8_lossy(&failed_reload.stderr).contains("pool reload failed"),
            "unexpected reload error: {}",
            String::from_utf8_lossy(&failed_reload.stderr)
        );
        let recovered_reload = env
            .base_cmd()
            .args(["freeze", "default", "--force"])
            .output()
            .unwrap();
        assert!(
            recovered_reload.status.success(),
            "reload should recover after the one-shot failure: {}",
            String::from_utf8_lossy(&recovered_reload.stderr)
        );
        env.wait_idle(2);
        env.run_ok(&["pool", "stop"]);
    }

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

    // Wait for replenished workers after the 2-command `--batch` burst, then verify isolation.
    env.wait_ready(2);
    let first_private_write = env.run_ok(&[
        "pool",
        "exec",
        "--no-fallback",
        "-c",
        "echo PRIVATE_TASK_STATE > /tmp/cowsh-pool-isolation; cat /tmp/cowsh-pool-isolation",
    ]);
    assert_eq!(first_private_write.trim(), "PRIVATE_TASK_STATE");
    env.wait_ready(1);
    let next_private_task = env.run_ok(&[
        "pool",
        "exec",
        "--no-fallback",
        "-c",
        "if [ -e /tmp/cowsh-pool-isolation ]; then echo STATE_LEAKED; exit 1; else echo FRESH_STATE; fi",
    ]);
    assert_eq!(next_private_task.trim(), "FRESH_STATE");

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

    // A dispatched worker crash must fail the caller without re-running the command via fallback.
    env.wait_idle(2);
    let (active_worker_client, active_worker_stdout, active_worker_output) =
        spawn_until_marker(&env, "ONCE_AFTER_DISPATCH");
    let active_worker_pid = env.wait_busy_pid();
    assert_eq!(unsafe { libc::kill(active_worker_pid, libc::SIGKILL) }, 0);
    let (active_worker_status, active_worker_output) = collect_guest_output(
        active_worker_client,
        active_worker_stdout,
        active_worker_output,
    );
    assert!(!active_worker_status.success());
    assert_eq!(active_worker_output, "ONCE_AFTER_DISPATCH\n");
    env.wait_idle(2);
    wait_pid_gone(active_worker_pid);

    // Dropping a client mid-command cancels its VM and releases the worker for replacement.
    let (mut disconnected_client, disconnected_stdout, disconnected_output) =
        spawn_until_marker(&env, "CLIENT_DISCONNECTED");
    let disconnected_worker_pid = env.wait_busy_pid();
    disconnected_client.kill().expect("kill pooled client");
    let _ = disconnected_client.wait().expect("reap pooled client");
    let mut disconnected_output = disconnected_output;
    let mut remaining = String::new();
    let mut disconnected_stdout = disconnected_stdout;
    disconnected_stdout
        .read_to_string(&mut remaining)
        .expect("read disconnected guest output");
    disconnected_output.push_str(&remaining);
    assert_eq!(disconnected_output, "CLIENT_DISCONNECTED\n");
    env.wait_idle(2);
    wait_pid_gone(disconnected_worker_pid);

    // Cancellation must interrupt CPU work, sleeping I/O, and a guest flooding serial output.
    for (marker, command) in [
        (
            "CANCEL_CPU_LOOP",
            "echo CANCEL_CPU_LOOP; while :; do :; done",
        ),
        ("CANCEL_SLEEP_IO", "echo CANCEL_SLEEP_IO; sleep 10"),
        (
            "CANCEL_SERIAL_FLOOD",
            "echo CANCEL_SERIAL_FLOOD; while :; do echo SERIAL_FLOOD; done",
        ),
    ] {
        let (client, stdout, _) = spawn_guest_command_until_marker(&env, marker, command);
        let worker_pid = env.wait_busy_pid();
        disconnect_guest_client(client, stdout);
        env.wait_idle(2);
        wait_pid_gone(worker_pid);
    }

    // Repeatedly cancel both occupied workers together to stress supervisor and replenishment races.
    for round in 0..3 {
        let first_marker = format!("CANCEL_PAIR_{round}_A");
        let second_marker = format!("CANCEL_PAIR_{round}_B");
        let first_command = format!("echo {first_marker}; while :; do :; done");
        let second_command = format!("echo {second_marker}; sleep 10");
        let (first_client, first_stdout, _) =
            spawn_guest_command_until_marker(&env, &first_marker, &first_command);
        let (second_client, second_stdout, _) =
            spawn_guest_command_until_marker(&env, &second_marker, &second_command);
        let worker_pids = env.wait_busy_pids(2);
        disconnect_guest_client(first_client, first_stdout);
        disconnect_guest_client(second_client, second_stdout);
        env.wait_idle(2);
        for pid in worker_pids {
            wait_pid_gone(pid);
        }
    }

    // Race cancellation against a guest nearing normal exit; either path must replenish cleanly.
    for round in 0..3 {
        let marker = format!("CANCEL_NEAR_EXIT_{round}");
        let command = format!("echo {marker}; sleep 0.25; echo FINISHED");
        let (mut client, stdout, _) = spawn_guest_command_until_marker(&env, &marker, &command);
        let worker_pid = env.wait_busy_pid();
        thread::sleep(Duration::from_millis(200));
        if matches!(client.try_wait(), Ok(None)) {
            let _ = client.kill();
        }
        drop(stdout);
        let _ = client.wait();
        env.wait_idle(2);
        wait_pid_gone(worker_pid);
    }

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

    // 8b. When running an M2 virtio-vsock kernel, verify pooled stderr separation, 8-bit clean
    // binary stdin (preserving 0x00 and 0x04), and host->guest SIGTERM forwarding.
    env.wait_ready(2);
    let has_vsock = env
        .base_cmd()
        .args([
            "pool",
            "exec",
            "--no-fallback",
            "-c",
            "test -d /sys/bus/virtio/drivers/vmw_vsock_virtio_transport",
        ])
        .status()
        .is_ok_and(|s| s.success());
    if has_vsock {
        env.wait_ready(1);
        let split_out = env
            .base_cmd()
            .args([
                "pool",
                "exec",
                "--no-fallback",
                "-c",
                "echo P_OUT; echo P_ERR >&2; exit 11",
            ])
            .output()
            .unwrap();
        assert_eq!(split_out.status.code(), Some(11));
        assert_eq!(&split_out.stdout, b"P_OUT\n");
        assert_eq!(&split_out.stderr, b"P_ERR\n");

        env.wait_ready(1);
        let mut payload = Vec::with_capacity(100_000);
        for i in 0..25_000usize {
            payload.extend_from_slice(&[0x00, 0x04, 0xff, (i & 0xff) as u8]);
        }
        let mut bin_child = env
            .base_cmd()
            .args(["pool", "exec", "--no-fallback", "-c", "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = bin_child.stdin.take().unwrap();
        let expected = payload.clone();
        let writer = thread::spawn(move || {
            stdin.write_all(&payload).unwrap();
            drop(stdin);
        });
        let bin_out = bin_child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(bin_out.status.success());
        assert!(bin_out.stderr.is_empty());
        assert_eq!(bin_out.stdout, expected);

        env.wait_ready(1);
        let mut trap_child = env
            .base_cmd()
            .args([
                "pool",
                "exec",
                "--no-fallback",
                "-c",
                "trap 'echo POOL_SIG_OK; exit 37' TERM; echo TRAP_READY; sleep 5",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut trap_stdout = BufReader::new(trap_child.stdout.take().unwrap());
        let mut first_line = String::new();
        trap_stdout.read_line(&mut first_line).unwrap();
        assert_eq!(first_line.trim(), "TRAP_READY");
        assert_eq!(
            unsafe { libc::kill(trap_child.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        let mut rest = String::new();
        trap_stdout.read_to_string(&mut rest).unwrap();
        let trap_status = trap_child.wait().unwrap();
        assert_eq!(trap_status.code(), Some(37));
        assert_eq!(rest.trim(), "POOL_SIG_OK");
    }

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

    // 10. Shutdown during active work cancels the guest, reaps its worker, and removes pool files.
    env.wait_ready(2);
    let (busy_on_stop, stop_stdout, stop_output) = spawn_until_marker(&env, "BUSY_DURING_STOP");
    let stop_worker_pid = env.wait_busy_pid();
    let t_stop = Instant::now();
    let stop_out = env.run_ok(&["pool", "stop"]);
    assert!(stop_out.contains("Stopped pool"), "{stop_out}");
    assert!(
        t_stop.elapsed() < Duration::from_secs(1),
        "pool stop hung waiting for busy worker: {:?}",
        t_stop.elapsed()
    );
    let (stop_busy_status, stop_output) =
        collect_guest_output(busy_on_stop, stop_stdout, stop_output);
    assert!(!stop_busy_status.success());
    assert_eq!(stop_output, "BUSY_DURING_STOP\n");
    wait_pid_gone(stop_worker_pid);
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

    // 11. Coordinator SIGKILL cancels active guests; stale socket/PID recovery still works.
    env.run_ok(&["pool", "start", "--size", "2"]);
    env.wait_idle(2);
    let (active_on_crash, crash_stdout, crash_output) =
        spawn_until_marker(&env, "COORDINATOR_DIED");
    let crash_worker_pid = env.wait_busy_pid();
    let coord_pid = env.status_json()["pid"].as_u64().unwrap() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(coord_pid, libc::SIGKILL) }, 0);
    let (crash_status, crash_output) =
        collect_guest_output(active_on_crash, crash_stdout, crash_output);
    assert!(!crash_status.success());
    assert_eq!(crash_output, "COORDINATOR_DIED\n");
    wait_pid_gone(crash_worker_pid);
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

    // Repeated request and lifecycle cycles must not retain coordinator descriptors or processes.
    env.run_ok(&["pool", "stop"]);
    let test_pid = unsafe { libc::getpid() };
    let test_fd_baseline = open_fd_count(test_pid);
    let socket = home.join("run/pool-default.sock");
    let pid_file = home.join("run/pool-default.pid");
    for cycle in 0..3 {
        env.run_ok(&["pool", "start", "--size", "2"]);
        env.wait_idle(2);
        let status = env.status_json();
        let coordinator_pid = status["pid"].as_u64().expect("coordinator pid") as libc::pid_t;
        let coordinator_fd_baseline = open_fd_count(coordinator_pid);
        let mut worker_pids = pids_from_status(&status, "ready_pids");
        let mut worker_fd_baseline = None;

        for request in 0..4 {
            let marker = format!("FD_CHECK_{cycle}_{request}");
            let command = format!("echo {marker}; sleep 0.05; echo DONE");
            let (client, stdout, output) =
                spawn_guest_command_until_marker(&env, &marker, &command);
            let worker_pid = env.wait_busy_pid();
            worker_pids.push(worker_pid);
            let fd_count = open_fd_count(worker_pid);
            if let Some(baseline) = worker_fd_baseline {
                assert_eq!(
                    fd_count, baseline,
                    "worker fd count changed in cycle {cycle}, request {request}"
                );
            } else {
                worker_fd_baseline = Some(fd_count);
            }
            let (guest_status, output) = collect_guest_output(client, stdout, output);
            assert!(guest_status.success());
            assert_eq!(output, format!("{marker}\nDONE\n"));
            env.wait_idle(2);
            let status = env.status_json();
            worker_pids.extend(pids_from_status(&status, "ready_pids"));
            let fd_count = open_fd_count(coordinator_pid);
            assert_eq!(
                fd_count, coordinator_fd_baseline,
                "coordinator fd count grew in cycle {cycle}, request {request}"
            );
        }

        env.run_ok(&["pool", "stop"]);
        wait_pid_gone(coordinator_pid);
        for pid in worker_pids {
            wait_pid_gone(pid);
        }
        assert!(
            !socket.exists(),
            "cycle {cycle} left the pool socket behind"
        );
        assert!(!pid_file.exists(), "cycle {cycle} left the PID file behind");
        assert_eq!(
            open_fd_count(test_pid),
            test_fd_baseline,
            "test process fd count grew after cycle {cycle}"
        );
    }

    // Force the coordinator to own live warming workers when graceful shutdown begins.
    if std::env::var_os("COWSH_TEST_SKIP_FAULT_INJECTION").is_none() {
        assert_warming_shutdown(&env);
    }

    // Shutdown while one worker is canceling a disconnected client and its peer is executing.
    assert_shutdown_during_client_cancellation(&env);

    // The normal release binary follows the same handled-signal cleanup path with two active VMs.
    assert_signal_shutdown(&env, libc::SIGTERM, "SIGTERM");
    assert_signal_shutdown(&env, libc::SIGINT, "SIGINT");
}

#[test]
fn pool_virtio_blk_cow_and_keep_disk_end_to_end() {
    if !cfg!(target_arch = "aarch64") {
        eprintln!("skipping pool_virtio_blk E2E: host is not aarch64");
        return;
    }
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if std::env::var_os("COWSH_REQUIRE_E2E").is_some() {
            panic!("COWSH_REQUIRE_E2E is set, but kernel/initramfs artifacts were not found");
        }
        eprintln!("skipping pool_virtio_blk E2E: missing guest kernel or initramfs artifacts");
        return;
    };

    let bin = ensure_signed_bin();
    let home = PathBuf::from(format!("/tmp/cowsh-pb-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    struct Cleanup {
        bin: PathBuf,
        home: PathBuf,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = Command::new(&self.bin)
                .env("COWSH_HOME", &self.home)
                .args(["pool", "stop", "blkpool"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_dir_all(&self.home);
        }
    }
    let _cleanup = Cleanup {
        bin: bin.clone(),
        home: home.clone(),
    };

    let env = PoolTestEnv {
        bin,
        home: home.clone(),
        kernel,
        initrd,
    };

    // Probe virtio-blk capability via `cowsh disk create` + `--cold --disk`.
    let probe_disk = home.join("probe.ext4");
    let created = env.run_ok(&[
        "disk",
        "create",
        probe_disk.to_str().unwrap(),
        "--size",
        "16",
    ]);
    assert!(created.contains("Created sparse ext4 disk"));
    let probe_out = env
        .base_cmd()
        .args([
            "--cold",
            "--disk",
            probe_disk.to_str().unwrap(),
            "-c",
            "test -e /sys/block/vda/size && echo BLK_OK || exit 99",
        ])
        .output()
        .expect("probe virtio-blk");
    if probe_out.status.code() == Some(99) {
        if std::env::var_os("COWSH_REQUIRE_M2").is_some() {
            panic!("COWSH_REQUIRE_M2 is set, but kernel does not expose virtio-blk (/dev/vda)");
        }
        eprintln!(
            "skipping pool_virtio_blk E2E: kernel does not expose virtio-blk (fallback verified in pool_e2e)"
        );
        return;
    }
    assert!(
        probe_out.status.success(),
        "virtio-blk probe failed: {}",
        String::from_utf8_lossy(&probe_out.stderr)
    );

    // Freeze inline 16 MiB disk snapshot, list & verify.
    env.run_ok(&["freeze", "blkpool", "--disk-size", "16"]);
    let list_out = env.run_ok(&["snapshot", "list"]);
    assert!(list_out.contains("blkpool") && list_out.contains("16 MiB"));
    let verify_out = env.run_ok(&["snapshot", "verify", "blkpool"]);
    assert!(verify_out.contains("base.ext4 SHA-256:"));

    // Start pool for blkpool and verify concurrent CoW isolation across parallel worker processes
    // without leaking temp disk files.
    env.run_ok(&["pool", "start", "blkpool", "--size", "4"]);
    env.wait_idle_for("blkpool", 4);
    let mut handles = Vec::new();
    for id in 0..4 {
        let bin = env.bin.clone();
        let home = env.home.clone();
        let kernel = env.kernel.clone();
        let initrd = env.initrd.clone();
        handles.push(thread::spawn(move || {
            let cmd = format!(
                "echo CONC_{id} > /mnt/c-{id}; sleep 0.05; \
                 for j in 0 1 2 3; do \
                   if [ \"$j\" != \"{id}\" ] && [ -e \"/mnt/c-$j\" ]; then exit 42; fi; \
                 done; \
                 cat /mnt/c-{id}"
            );
            let out = Command::new(&bin)
                .env("COWSH_HOME", &home)
                .env("COWSH_KERNEL", &kernel)
                .env("COWSH_INITRD", &initrd)
                .args(["pool", "exec", "-s", "blkpool", "--no-fallback", "-c", &cmd])
                .output()
                .expect("concurrent blk pool exec");
            assert!(
                out.status.success(),
                "concurrent blk pool worker {id} failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("CONC_{id}")
            );
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    env.wait_idle_for("blkpool", 4);
    let p2 = env.run_ok(&[
        "pool",
        "exec",
        "-s",
        "blkpool",
        "--no-fallback",
        "-c",
        "test ! -e /mnt/c-0 && test ! -e /mnt/c-1 && echo POOL_CLEAN",
    ]);
    assert_eq!(p2.trim(), "POOL_CLEAN");
    assert_eq!(
        fs::read_dir(home.join("tmp")).unwrap().count(),
        0,
        "pooled virtio-blk workers leaked temp ext4 clones"
    );

    // `--keep-disk` must bypass pool, preserve clone in tmp/, and print its path to stderr.
    let kept_res = env
        .base_cmd()
        .args([
            "-s",
            "blkpool",
            "--keep-disk",
            "-c",
            "echo KEPT_FROM_CLI > /mnt/cli.txt",
        ])
        .output()
        .expect("run --keep-disk");
    assert!(
        kept_res.status.success(),
        "--keep-disk failed: {}",
        String::from_utf8_lossy(&kept_res.stderr)
    );
    let kept_err = String::from_utf8_lossy(&kept_res.stderr);
    let kept_path = kept_err
        .lines()
        .find_map(|line| line.strip_prefix("Preserved CoW disk clone at "))
        .expect("expected preserved CoW disk clone message on stderr");
    let cold_read = env.run_ok(&["--cold", "--disk", kept_path, "-c", "cat /mnt/cli.txt"]);
    assert_eq!(cold_read.trim(), "KEPT_FROM_CLI");

    env.run_ok(&["pool", "stop", "blkpool"]);
    let post_verify = env.run_ok(&["snapshot", "verify", "blkpool"]);
    assert!(post_verify.contains("base.ext4 SHA-256:"));
}
