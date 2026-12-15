use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::store::{Store, validate_name};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixCopySpec {
    pub host_path: PathBuf,
    pub guest_path: String,
}

#[derive(Debug, Clone)]
pub struct MatrixConfig {
    pub targets: Vec<String>,
    pub command: String,
    pub jobs: usize,
    pub fail_fast: bool,
    pub net: bool,
    pub timeout: Option<Duration>,
    pub copy: Option<MatrixCopySpec>,
    pub excludes: Vec<String>,
    pub workdir: Option<String>,
    pub env: Vec<String>,
}

impl MatrixConfig {
    pub fn new(targets: Vec<String>, command: impl Into<String>) -> Self {
        Self {
            targets,
            command: command.into(),
            jobs: 0,
            fail_fast: false,
            net: false,
            timeout: None,
            copy: None,
            excludes: Vec::new(),
            workdir: None,
            env: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatrixStatus {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    Error,
}

impl MatrixStatus {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Passed => "PASS",
            Self::Failed => "FAIL",
            Self::TimedOut => "TIMEOUT",
            Self::Cancelled => "CANCELLED",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixTargetResult {
    pub target: String,
    pub status: MatrixStatus,
    pub exit_code: Option<i32>,
    pub duration_ms: f64,
    pub stdout: String,
    pub stderr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixReport {
    pub command: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub duration_ms: f64,
    pub results: Vec<MatrixTargetResult>,
}

impl MatrixReport {
    /// Returns `0` when all targets passed, or the first failing exit code otherwise.
    pub fn exit_code(&self) -> i32 {
        for r in &self.results {
            match r.status {
                MatrixStatus::Passed => continue,
                MatrixStatus::TimedOut => return r.exit_code.unwrap_or(124),
                MatrixStatus::Failed => return r.exit_code.filter(|&c| c != 0).unwrap_or(1),
                MatrixStatus::Error | MatrixStatus::Cancelled => return 1,
            }
        }
        0
    }
}

/// Validates target names and returns deduplicated targets preserving input order.
pub fn validate_targets(targets: &[String]) -> io::Result<Vec<String>> {
    if targets.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "matrix requires at least one target snapshot or distro",
        ));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(targets.len());
    for raw in targets {
        let name = raw.trim();
        validate_name(name)?;
        if seen.insert(name.to_owned()) {
            out.push(name.to_owned());
        }
    }
    Ok(out)
}

/// Returns targets from `targets` whose snapshot directory does not yet have a `manifest.json`.
pub fn find_missing_snapshots(store: &Store, targets: &[String]) -> io::Result<Vec<String>> {
    let mut missing = Vec::new();
    for target in targets {
        let dir = store.snapshot(target)?;
        if !dir.join("manifest.json").is_file() {
            missing.push(target.clone());
        }
    }
    Ok(missing)
}

/// Builds the guest shell command string, optionally extracting a staged ustar archive from stdin,
/// applying `env` assignments, and `cd`-ing into `workdir`.
pub fn build_guest_command(
    command: &str,
    copy: Option<&MatrixCopySpec>,
    copy_is_file: Option<&str>,
    workdir: Option<&str>,
    env: &[String],
) -> io::Result<String> {
    let mut prefix = Vec::new();

    if let Some(spec) = copy {
        validate_guest_path(&spec.guest_path)?;
        if let Some(src_filename) = copy_is_file {
            let guest_path = Path::new(&spec.guest_path);
            let (dest_dir, rename_to) = if spec.guest_path.ends_with('/') {
                (spec.guest_path.trim_end_matches('/').to_owned(), None)
            } else {
                let parent = guest_path
                    .parent()
                    .and_then(|p| p.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("/");
                let dest_name = guest_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(src_filename);
                let rename = (dest_name != src_filename).then(|| dest_name.to_owned());
                (parent.to_owned(), rename)
            };
            let dest_dir_q = shell_single_quote(if dest_dir.is_empty() { "/" } else { &dest_dir });
            prefix.push(format!(
                "mkdir -p {dest_dir_q} && tar -xf - -C {dest_dir_q}"
            ));
            if let Some(new_name) = rename_to {
                let from_q = shell_single_quote(&format!(
                    "{}/{}",
                    dest_dir.trim_end_matches('/'),
                    src_filename
                ));
                let to_q =
                    shell_single_quote(&format!("{}/{}", dest_dir.trim_end_matches('/'), new_name));
                prefix.push(format!("mv -f {from_q} {to_q}"));
            }
        } else {
            let guest_q = shell_single_quote(&spec.guest_path);
            prefix.push(format!("mkdir -p {guest_q} && tar -xf - -C {guest_q}"));
        }
    }

    for entry in env {
        let Some((key, val)) = entry.split_once('=') else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid env entry `{entry}`; expected KEY=VALUE"),
            ));
        };
        if !is_valid_env_key(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid env variable name `{key}`"),
            ));
        }
        prefix.push(format!("export {key}={}", shell_single_quote(val)));
    }

    if let Some(wd) = workdir {
        validate_guest_path(wd)?;
        prefix.push(format!("cd {}", shell_single_quote(wd)));
    }

    if prefix.is_empty() {
        Ok(command.to_owned())
    } else {
        Ok(format!("{} && ( {command} )", prefix.join(" && ")))
    }
}

/// Packs `spec.host_path` (file or directory) into a portable POSIX ustar archive in memory.
/// Returns `(tar_bytes, Some(file_name))` if `host_path` is a regular file, or `(tar_bytes, None)`
/// if `host_path` is a directory.
pub fn pack_copy_archive(
    spec: &MatrixCopySpec,
    excludes: &[String],
) -> io::Result<(Vec<u8>, Option<String>)> {
    validate_guest_path(&spec.guest_path)?;
    let meta = fs::metadata(&spec.host_path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("copy host path `{}`: {err}", spec.host_path.display()),
        )
    })?;

    let mut cmd = Command::new("/usr/bin/tar");
    cmd.env("COPYFILE_DISABLE", "1")
        .arg("--format")
        .arg("ustar")
        .arg("-cf")
        .arg("-");

    for pattern in excludes {
        cmd.arg("--exclude").arg(pattern);
    }

    let file_name = if meta.is_dir() {
        cmd.arg("-C").arg(&spec.host_path).arg(".");
        None
    } else if meta.is_file() {
        let canonical = fs::canonicalize(&spec.host_path)?;
        let parent = canonical.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "copy host path `{}` has no parent",
                    spec.host_path.display()
                ),
            )
        })?;
        let fname = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "copy host path `{}` has a non-UTF-8 file name",
                        spec.host_path.display()
                    ),
                )
            })?
            .to_owned();
        cmd.arg("-C").arg(parent).arg(&fname);
        Some(fname)
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "copy host path `{}` must be a file or directory",
                spec.host_path.display()
            ),
        ));
    };

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "failed to archive `{}`: {}",
            spec.host_path.display(),
            stderr.trim()
        )));
    }
    Ok((output.stdout, file_name))
}

/// Runs `config.command` in parallel across `config.targets` by spawning one child `cowsh`
/// process per target (respecting Hypervisor.framework's one-VM-per-process limit).
pub fn run_matrix(
    store: &Store,
    executable: &Path,
    config: &MatrixConfig,
) -> io::Result<MatrixReport> {
    let targets = validate_targets(&config.targets)?;
    if config.command.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "matrix command cannot be empty",
        ));
    }

    let (staged_tar, copy_is_file) = match config.copy.as_ref() {
        Some(spec) => {
            let (bytes, fname) = pack_copy_archive(spec, &config.excludes)?;
            (Some(Arc::new(bytes)), fname)
        }
        None => (None, None),
    };

    let effective_command = build_guest_command(
        &config.command,
        config.copy.as_ref(),
        copy_is_file.as_deref(),
        config.workdir.as_deref(),
        &config.env,
    )?;

    let available = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let jobs = if config.jobs == 0 {
        targets.len().min(available).max(1)
    } else {
        config.jobs.min(targets.len()).max(1)
    };

    let wall_start = Instant::now();
    let next_index = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let active_pids: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    let slots: Vec<Mutex<Option<MatrixTargetResult>>> =
        (0..targets.len()).map(|_| Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let idx = next_index.fetch_add(1, Ordering::Relaxed);
                    if idx >= targets.len() {
                        break;
                    }
                    let target = &targets[idx];
                    if cancelled.load(Ordering::Acquire) {
                        *slots[idx].lock().unwrap() = Some(MatrixTargetResult {
                            target: target.clone(),
                            status: MatrixStatus::Cancelled,
                            exit_code: None,
                            duration_ms: 0.0,
                            stdout: String::new(),
                            stderr: String::new(),
                            error: None,
                        });
                        continue;
                    }

                    let result = run_single_target(
                        store,
                        executable,
                        target,
                        &effective_command,
                        config.net,
                        config.timeout,
                        staged_tar.as_deref(),
                        &active_pids,
                        &cancelled,
                    );

                    let failed = result.status != MatrixStatus::Passed;
                    *slots[idx].lock().unwrap() = Some(result);

                    if failed && config.fail_fast && !cancelled.swap(true, Ordering::AcqRel) {
                        terminate_active_children(&active_pids);
                    }
                }
            });
        }
    });

    let results: Vec<MatrixTargetResult> = slots
        .into_iter()
        .map(|slot| slot.into_inner().unwrap().expect("matrix slot populated"))
        .collect();

    let passed = results
        .iter()
        .filter(|r| r.status == MatrixStatus::Passed)
        .count();
    let cancelled_count = results
        .iter()
        .filter(|r| r.status == MatrixStatus::Cancelled)
        .count();
    let failed = results.len() - passed - cancelled_count;

    Ok(MatrixReport {
        command: config.command.clone(),
        total: results.len(),
        passed,
        failed,
        cancelled: cancelled_count,
        duration_ms: wall_start.elapsed().as_secs_f64() * 1000.0,
        results,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_single_target(
    store: &Store,
    executable: &Path,
    target: &str,
    effective_command: &str,
    net: bool,
    timeout: Option<Duration>,
    staged_tar: Option<&Vec<u8>>,
    active_pids: &Mutex<Vec<u32>>,
    cancelled: &AtomicBool,
) -> MatrixTargetResult {
    let t0 = Instant::now();
    let mut cmd = Command::new(executable);
    cmd.env("COWSH_HOME", store.root()).arg("-s").arg(target);
    if net {
        cmd.arg("--net");
    }
    if let Some(dur) = timeout {
        cmd.arg("-T").arg(format!("{:.3}", dur.as_secs_f64()));
    }
    cmd.arg("-c")
        .arg(effective_command)
        .stdin(if staged_tar.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return MatrixTargetResult {
                target: target.to_owned(),
                status: MatrixStatus::Error,
                exit_code: None,
                duration_ms: t0.elapsed().as_secs_f64() * 1000.0,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(format!("failed to spawn cowsh for `{target}`: {err}")),
            };
        }
    };

    let pid = child.id();
    {
        let mut guard = active_pids.lock().unwrap();
        if cancelled.load(Ordering::Acquire) {
            let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        } else {
            guard.push(pid);
        }
    }

    let child_stdin = child.stdin.take();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let (stdout_bytes, stderr_bytes) = thread::scope(|s| {
        let in_handle = child_stdin.map(|mut stdin| {
            let tar_bytes = staged_tar.map(|v| v.as_slice()).unwrap_or(&[]);
            s.spawn(move || {
                let _ = stdin.write_all(tar_bytes);
                drop(stdin);
            })
        });
        let out_handle = s.spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            if let Some(mut out) = child_stdout {
                let _ = out.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = s.spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            if let Some(mut err) = child_stderr {
                let _ = err.read_to_end(&mut buf);
            }
            buf
        });
        if let Some(h) = in_handle {
            let _ = h.join();
        }
        let out = out_handle.join().unwrap_or_default();
        let err = err_handle.join().unwrap_or_default();
        (out, err)
    });

    let wait_res = child.wait();
    {
        let mut guard = active_pids.lock().unwrap();
        guard.retain(|&p| p != pid);
    }

    let duration_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

    match wait_res {
        Ok(status) => {
            let code = status.code();
            let was_cancelled = cancelled.load(Ordering::Acquire) && code != Some(0);
            let matrix_status = if code == Some(0) {
                MatrixStatus::Passed
            } else if was_cancelled && code.is_none() {
                MatrixStatus::Cancelled
            } else if code == Some(124) && timeout.is_some() {
                MatrixStatus::TimedOut
            } else {
                MatrixStatus::Failed
            };
            MatrixTargetResult {
                target: target.to_owned(),
                status: matrix_status,
                exit_code: code,
                duration_ms,
                stdout,
                stderr,
                error: None,
            }
        }
        Err(err) => MatrixTargetResult {
            target: target.to_owned(),
            status: MatrixStatus::Error,
            exit_code: None,
            duration_ms,
            stdout,
            stderr,
            error: Some(format!("failed waiting on `{target}`: {err}")),
        },
    }
}

fn terminate_active_children(active_pids: &Mutex<Vec<u32>>) {
    let pids: Vec<u32> = active_pids.lock().unwrap().clone();
    for pid in pids {
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

fn validate_guest_path(path: &str) -> io::Result<()> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("guest path `{path}` must be an absolute Linux path"),
        ));
    }
    Ok(())
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn shell_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn validates_and_deduplicates_targets_preserving_order() {
        let res = validate_targets(&[
            "ubuntu".into(),
            "alpine".into(),
            "ubuntu".into(),
            "debian".into(),
        ])
        .unwrap();
        assert_eq!(res, vec!["ubuntu", "alpine", "debian"]);
        assert!(validate_targets(&[]).is_err());
        assert!(validate_targets(&["../escape".into()]).is_err());
    }

    #[test]
    fn builds_guest_command_with_copy_env_and_workdir() {
        let spec = MatrixCopySpec {
            host_path: PathBuf::from("."),
            guest_path: "/work".into(),
        };
        let cmd = build_guest_command(
            "./test.sh",
            Some(&spec),
            None,
            Some("/work"),
            &["CI=1".into(), "MSG=hi there".into()],
        )
        .unwrap();
        assert!(cmd.contains("mkdir -p '/work' && tar -xf - -C '/work'"));
        assert!(cmd.contains("export CI='1'"));
        assert!(cmd.contains("export MSG='hi there'"));
        assert!(cmd.contains("cd '/work'"));
        assert!(cmd.ends_with("&& ( ./test.sh )"));

        // Invalid env key is rejected.
        assert!(build_guest_command("true", None, None, None, &["1BAD=x".into()]).is_err());
        // Relative guest path is rejected.
        assert!(build_guest_command("true", None, None, Some("relative"), &[]).is_err());
    }

    #[test]
    fn packs_directory_and_file_into_ustar_archive() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cowsh-matrix-tar-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(dir.join("skipme")).unwrap();
        fs::write(dir.join("hello.txt"), b"hello world\n").unwrap();
        fs::write(dir.join("skipme/ignored.txt"), b"nope\n").unwrap();

        let dir_spec = MatrixCopySpec {
            host_path: dir.clone(),
            guest_path: "/work".into(),
        };
        let (tar_bytes, fname) = pack_copy_archive(&dir_spec, &["skipme".into()]).unwrap();
        assert!(fname.is_none());
        assert!(!tar_bytes.is_empty());

        let file_spec = MatrixCopySpec {
            host_path: dir.join("hello.txt"),
            guest_path: "/work/renamed.txt".into(),
        };
        let (file_tar, fname) = pack_copy_archive(&file_spec, &[]).unwrap();
        assert_eq!(fname.as_deref(), Some("hello.txt"));
        assert!(!file_tar.is_empty());

        let cmd = build_guest_command(
            "cat /work/renamed.txt",
            Some(&file_spec),
            fname.as_deref(),
            None,
            &[],
        )
        .unwrap();
        assert!(cmd.contains("mv -f '/work/hello.txt' '/work/renamed.txt'"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn matrix_report_exit_code_reflects_failures() {
        let passing = MatrixReport {
            command: "true".into(),
            total: 2,
            passed: 2,
            failed: 0,
            cancelled: 0,
            duration_ms: 10.0,
            results: vec![
                MatrixTargetResult {
                    target: "a".into(),
                    status: MatrixStatus::Passed,
                    exit_code: Some(0),
                    duration_ms: 5.0,
                    stdout: String::new(),
                    stderr: String::new(),
                    error: None,
                },
                MatrixTargetResult {
                    target: "b".into(),
                    status: MatrixStatus::Passed,
                    exit_code: Some(0),
                    duration_ms: 5.0,
                    stdout: String::new(),
                    stderr: String::new(),
                    error: None,
                },
            ],
        };
        assert_eq!(passing.exit_code(), 0);

        let mut failing = passing.clone();
        failing.results[1].status = MatrixStatus::Failed;
        failing.results[1].exit_code = Some(42);
        assert_eq!(failing.exit_code(), 42);
    }
}
