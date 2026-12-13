use std::path::PathBuf;

#[derive(Debug)]
pub enum Action {
    Run {
        snapshot: String,
        command: Option<String>,
        cold: bool,
        memory_mb: usize,
    },
    Freeze {
        name: String,
        kernel: Option<PathBuf>,
        initrd: Option<PathBuf>,
        memory_mb: usize,
    },
    SnapshotList,
    SnapshotRemove {
        name: String,
    },
    SnapshotInspect {
        name: String,
    },
    Doctor,
    Bench,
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
        }),
        Some("--help" | "-h" | "help") => Ok(Action::Help),
        Some("--version" | "-V") => Ok(Action::Version),
        Some("doctor") => no_extra(args, Action::Doctor),
        Some("freeze") => parse_freeze(args),
        Some("snapshot") => parse_snapshot(args),
        Some("bench") => no_extra(args, Action::Bench),
        _ => parse_run(first.into_iter().chain(args)),
    }
}

fn parse_run(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut snapshot = "default".to_owned();
    let mut command = None;
    let mut cold = false;
    let mut memory_mb = 128usize;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "-V" | "--version" => return Ok(Action::Version),
            "-s" | "--snapshot" => snapshot = args.next().ok_or("missing value for --snapshot")?,
            "-c" => command = Some(args.next().ok_or("missing command after -c")?),
            "-m" | "--memory" => {
                memory_mb = parse_memory_mb(args.next().ok_or("missing value for --memory")?)?;
            }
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
    })
}

fn parse_freeze(mut args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut name = "default".to_owned();
    let mut kernel = None;
    let mut initrd = None;
    let mut memory_mb = 128usize;
    let mut name_seen = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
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
    })
}

fn parse_memory_mb(raw: String) -> Result<usize, String> {
    let mb: usize = raw
        .parse()
        .map_err(|_| "--memory must be a positive integer in megabytes")?;
    if mb == 0 {
        return Err("--memory must be greater than zero".into());
    }
    Ok(mb)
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
        Some(cmd) => Err(format!("unknown snapshot command `{cmd}`")),
        None => Err("expected `list`, `rm`, or `inspect` after `snapshot`".into()),
    }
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
    cowsh freeze [NAME] [--kernel PATH] [--initrd PATH] [-m MB]
    cowsh snapshot list|inspect NAME|rm NAME
    cowsh doctor
    cowsh bench

OPTIONS:
    -s, --snapshot NAME   Snapshot to run (default: default)
    -c COMMAND            Run a command instead of an interactive shell
    --cold                Boot Linux for this run instead of using a snapshot
    -k, --kernel PATH     ARM64 Linux Image for freeze
    --initrd PATH         Initramfs for freeze
    -m, --memory MB       Guest RAM size in MiB (default: 128)
    -h, --help            Show this help

Snapshots live under $COWSH_HOME or ~/.cowsh."#
}
