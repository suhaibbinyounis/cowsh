use std::path::PathBuf;

#[derive(Debug)]
pub enum Action {
    Run {
        snapshot: String,
        command: Option<String>,
        cold: bool,
        memory_mb: usize,
        timeout_secs: Option<f64>,
        trace_startup: bool,
    },
    Freeze {
        name: String,
        kernel: Option<PathBuf>,
        initrd: Option<PathBuf>,
        memory_mb: usize,
        force: bool,
    },
    SnapshotList,
    SnapshotRemove {
        name: String,
    },
    SnapshotInspect {
        name: String,
    },
    SnapshotVerify {
        name: String,
    },
    Doctor,
    PoolStart {
        snapshot: String,
        size: usize,
        foreground: bool,
    },
    PoolStatus {
        snapshot: String,
    },
    PoolStop {
        snapshot: String,
    },
    PoolWorker {
        snapshot: String,
    },
    PoolCoordinator {
        snapshot: String,
        size: usize,
        ready_fd: Option<i32>,
    },
    Bench {
        iterations: usize,
        pool: bool,
    },
    Help,
    Version,
}

pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let first = args.next();
    match first.as_deref() {
        None => Ok(Action::Run {
            snapshot: "default".into(),
            command: None,
            cold: false,
            memory_mb: 128,
            timeout_secs: None,
            trace_startup: false,
        }),
        Some("--help" | "-h" | "help") => Ok(Action::Help),
        Some("--version" | "-V") => Ok(Action::Version),
        Some("doctor") => no_extra(args, Action::Doctor),
        Some("freeze") => parse_freeze(args),
        Some("snapshot") => parse_snapshot(args),
        Some("pool") => parse_pool(args),
        Some("bench") => parse_bench(args),
        Some("__pool-worker") => parse_pool_worker(args),
        Some("__pool-coordinator") => parse_pool_coordinator(args),
        _ => parse_run(first.into_iter().chain(args)),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    let mut command = None;
    let mut cold = false;
    let mut memory_mb = 128usize;
    let mut timeout_secs = None;
    let mut trace_startup = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-V" | "--version" => return Ok(Action::Version),
            "-s" | "--snapshot" => snapshot = args.next().ok_or("missing value for --snapshot")?,
            "-c" => command = Some(args.next().ok_or("missing command after -c")?),
            "-m" | "--memory" => {
                memory_mb = parse_memory_mb(args.next().ok_or("missing value for --memory")?)?;
            }
            "-T" | "--timeout" => {
                timeout_secs = Some(parse_timeout_secs(
                    args.next().ok_or("missing value for --timeout")?,
                )?);
            }
            "--trace-startup" => trace_startup = true,
            "--" => {
                if args.next().is_some() {
                    return Err("use `-c` to pass a command string".into());
                }
            }
            "--cold" => cold = true,
            other => return Err(format!("unknown option `{other}`; try `cowsh --help`")),
        }
    }
    Ok(Action::Run {
        snapshot,
        command,
        cold,
        memory_mb,
        timeout_secs,
        trace_startup,
    })
}

fn parse_freeze(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut name = "default".to_owned();
    let mut kernel = None;
    let mut initrd = None;
    let mut memory_mb = 128usize;
    let mut force = false;
    let mut name_seen = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-f" | "--force" => force = true,
            "-k" | "--kernel" => {
                kernel = Some(PathBuf::from(
                    args.next().ok_or("missing path for --kernel")?,
                ))
            }
            "--initrd" => {
                initrd = Some(PathBuf::from(
                    args.next().ok_or("missing path for --initrd")?,
                ))
            }
            "-m" | "--memory" => {
                memory_mb = parse_memory_mb(args.next().ok_or("missing value for --memory")?)?;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown freeze option `{value}`"));
            }
            value if !name_seen => {
                name = value.to_owned();
                name_seen = true;
            }
            value => return Err(format!("unexpected argument `{value}`")),
        }
    }
    Ok(Action::Freeze {
        name,
        kernel,
        initrd,
        memory_mb,
        force,
    })
}

const MAX_MEMORY_MB: usize = 16 * 1024;

fn parse_memory_mb(raw: String) -> Result<usize, String> {
    let mb: usize = raw
        .parse()
        .map_err(|_| "--memory must be a positive integer in megabytes")?;
    if mb == 0 || mb > MAX_MEMORY_MB {
        return Err(format!(
            "--memory must be between 1 and {MAX_MEMORY_MB} MiB"
        ));
    }
    Ok(mb)
}

fn parse_timeout_secs(raw: String) -> Result<f64, String> {
    let secs: f64 = raw
        .parse()
        .map_err(|_| "--timeout must be a positive number of seconds")?;
    if !secs.is_finite() || secs <= 0.0 || secs > 86_400.0 {
        return Err("--timeout must be between 0 and 86400 seconds".into());
    }
    Ok(secs)
}

fn parse_snapshot(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("list" | "ls") => no_extra(args, Action::SnapshotList),
        Some("rm" | "remove") => {
            let action = Action::SnapshotRemove {
                name: args.next().ok_or("missing snapshot name")?,
            };
            no_extra(args, action)
        }
        Some("inspect") => {
            let action = Action::SnapshotInspect {
                name: args.next().ok_or("missing snapshot name")?,
            };
            no_extra(args, action)
        }
        Some("verify") => {
            let action = Action::SnapshotVerify {
                name: args.next().ok_or("missing snapshot name")?,
            };
            no_extra(args, action)
        }
        Some(cmd) => Err(format!("unknown snapshot command `{cmd}`")),
        None => Err("expected `list`, `inspect`, `verify`, or `rm` after `snapshot`".into()),
    }
}

fn parse_bench(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut iterations = std::env::var("COWSH_BENCH_ITERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(100);
    let mut pool = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--pool" => pool = true,
            "-n" | "--iters" => {
                let raw = args.next().ok_or("missing value for --iters")?;
                iterations = raw
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or("--iters must be a positive integer")?;
            }
            other => return Err(format!("unknown bench option `{other}`")),
        }
    }
    Ok(Action::Bench { iterations, pool })
}

fn default_pool_size() -> usize {
    std::env::var("COWSH_POOL_SIZE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| (1..=crate::pool::MAX_POOL_SIZE).contains(&n))
        .unwrap_or(crate::pool::DEFAULT_POOL_SIZE)
}

fn parse_pool_size(raw: String) -> Result<usize, String> {
    let size = raw
        .parse::<usize>()
        .map_err(|_| "--size must be a positive integer")?;
    if size == 0 || size > crate::pool::MAX_POOL_SIZE {
        return Err(format!(
            "--size must be between 1 and {}",
            crate::pool::MAX_POOL_SIZE
        ));
    }
    Ok(size)
}

fn parse_pool(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    match args.next().as_deref() {
        Some("start") => {
            let mut snapshot = "default".to_owned();
            let mut size = default_pool_size();
            let mut foreground = false;
            let mut name_seen = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" => {
                        snapshot = args.next().ok_or("missing value for --snapshot")?;
                        name_seen = true;
                    }
                    "-n" | "--size" => {
                        size = parse_pool_size(args.next().ok_or("missing value for --size")?)?;
                    }
                    "--foreground" => foreground = true,
                    val if val.starts_with('-') => {
                        return Err(format!("unknown pool start option `{val}`"));
                    }
                    val if !name_seen => {
                        snapshot = val.to_owned();
                        name_seen = true;
                    }
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            Ok(Action::PoolStart {
                snapshot,
                size,
                foreground,
            })
        }
        Some(verb @ ("status" | "stop")) => {
            let mut snapshot = "default".to_owned();
            let mut name_seen = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Action::Help),
                    "-s" | "--snapshot" => {
                        snapshot = args.next().ok_or("missing value for --snapshot")?;
                        name_seen = true;
                    }
                    val if val.starts_with('-') => {
                        return Err(format!("unknown pool {verb} option `{val}`"));
                    }
                    val if !name_seen => {
                        snapshot = val.to_owned();
                        name_seen = true;
                    }
                    val => return Err(format!("unexpected argument `{val}`")),
                }
            }
            if verb == "status" {
                Ok(Action::PoolStatus { snapshot })
            } else {
                Ok(Action::PoolStop { snapshot })
            }
        }
        Some("-h" | "--help") => Ok(Action::Help),
        Some(cmd) => Err(format!("unknown pool command `{cmd}`")),
        None => Err("expected `start`, `status`, or `stop` after `pool`".into()),
    }
}

fn parse_pool_worker(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--snapshot" => {
                snapshot = args.next().ok_or("missing value for --snapshot")?;
            }
            other => return Err(format!("unknown worker option `{other}`")),
        }
    }
    Ok(Action::PoolWorker { snapshot })
}

fn parse_pool_coordinator(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    let mut size = default_pool_size();
    let mut ready_fd = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-s" | "--snapshot" => {
                snapshot = args.next().ok_or("missing value for --snapshot")?;
            }
            "-n" | "--size" => {
                size = parse_pool_size(args.next().ok_or("missing value for --size")?)?;
            }
            "--ready-fd" => {
                let raw = args.next().ok_or("missing value for --ready-fd")?;
                let fd: i32 = raw.parse().map_err(|_| "--ready-fd must be an integer")?;
                ready_fd = Some(fd);
            }
            other => return Err(format!("unknown coordinator option `{other}`")),
        }
    }
    Ok(Action::PoolCoordinator {
        snapshot,
        size,
        ready_fd,
    })
}

fn no_extra<T>(mut args: impl Iterator<Item = String>, value: T) -> Result<T, String> {
    if let Some(extra) = args.next() {
        Err(format!("unexpected argument `{extra}`"))
    } else {
        Ok(value)
    }
}

pub fn help() -> &'static str {
    r#"cowsh — Copy-on-Write Linux microVM shell for Apple Silicon

USAGE:
    cowsh [OPTIONS] [-c COMMAND]
    cowsh freeze [NAME] [--kernel PATH] [--initrd PATH] [-m MB] [-f|--force]
    cowsh snapshot list|inspect NAME|verify NAME|rm NAME
    cowsh pool start|status|stop [NAME] [--size N] [--foreground]
    cowsh doctor
    cowsh bench [-n ITERS] [--pool]

OPTIONS:
    -s, --snapshot NAME   Snapshot to run (default: default)
    -c COMMAND            Run a command instead of an interactive shell
    --cold                Boot Linux for this run instead of using a snapshot
    -k, --kernel PATH     ARM64 Linux Image for freeze
    --initrd PATH         Initramfs for freeze
    -m, --memory MB       Guest RAM size in MiB (default: 128)
    -T, --timeout SECS    Abort guest execution if it exceeds SECS seconds
    --trace-startup       Print phase-by-phase restore, exit, and memory fault timings to stderr
    -f, --force           Replace an existing snapshot atomically during freeze
    --size N              Number of pre-warmed workers in `cowsh pool start` (default: 4)
    --foreground          Run `cowsh pool start` in the foreground instead of daemonizing
    --pool                Include pooled warm execution measurements in `cowsh bench`
    -h, --help            Show this help

Snapshots live under $COWSH_HOME or ~/.cowsh."#
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_vec(args: &[&str]) -> Result<Action, String> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parses_freeze_force_verify_and_bench_iters() {
        match parse_vec(&["freeze", "demo", "--force", "-m", "256"]).unwrap() {
            Action::Freeze {
                name,
                memory_mb,
                force,
                ..
            } => {
                assert_eq!(name, "demo");
                assert_eq!(memory_mb, 256);
                assert!(force);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["snapshot", "verify", "default"]).unwrap() {
            Action::SnapshotVerify { name } => assert_eq!(name, "default"),
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["bench", "-n", "50", "--pool"]).unwrap() {
            Action::Bench { iterations, pool } => {
                assert_eq!(iterations, 50);
                assert!(pool);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "start", "demo", "--size", "6", "--foreground"]).unwrap() {
            Action::PoolStart {
                snapshot,
                size,
                foreground,
            } => {
                assert_eq!(snapshot, "demo");
                assert_eq!(size, 6);
                assert!(foreground);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "status", "-s", "demo"]).unwrap() {
            Action::PoolStatus { snapshot } => assert_eq!(snapshot, "demo"),
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["pool", "stop"]).unwrap() {
            Action::PoolStop { snapshot } => assert_eq!(snapshot, "default"),
            other => panic!("unexpected action: {other:?}"),
        }

        match parse_vec(&["-T", "2.5", "--trace-startup", "-c", "true"]).unwrap() {
            Action::Run {
                timeout_secs,
                trace_startup,
                ..
            } => {
                assert_eq!(timeout_secs, Some(2.5));
                assert!(trace_startup);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
