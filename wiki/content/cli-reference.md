---
title: CLI & Environment Reference
subtitle: Authoritative reference for every cowsh subcommand, CLI flag, valid bound, environment variable, and exit code
infobox_title: CLI Quick Reference
applies_to: cowsh v0.2.0
platform: macOS 15.0+ (Apple Silicon)
crates: crates/cowsh-cli/src/{args.rs, main.rs, store.rs, fetch.rs, pool.rs}
protocol: POSIX / Exit code passthrough
keywords: [cli, flags, subcommands, freeze, disk, snapshot, pool, bench, environment, env, timeout, trace-startup, keep-disk]
related:
  - installation | Installation & Setup
  - storage-and-rootfs | CoW Storage & Rootfs
  - worker-pool | Pre-Warmed Worker Pool
  - benchmarks-and-ci | Benchmarks & CI
---

All `cowsh` entry points live in a single CLI binary (`crates/cowsh-cli/src/args.rs` and `main.rs`). When invoked without a subcommand, `cowsh` runs a command (`-c`) or interactive shell (`tty` or raw pipe) using the named CoW snapshot (`default` if omitted).

## Command synopsis

```text
cowsh [OPTIONS] [-c COMMAND]
cowsh freeze [NAME] [--kernel PATH] [--initrd PATH] [--disk PATH | --disk-size MB] [-m MB] [-f|--force]
cowsh disk create PATH --size MB
cowsh snapshot list|inspect NAME|verify NAME|rm NAME
cowsh pool start|status|stop [NAME] [--size N] [--foreground] [--json]
cowsh pool exec [-s NAME] [--no-fallback] [-T SECS] [--trace-startup] (-c COMMAND | --batch)
cowsh doctor
cowsh bench [-n ITERS] [--pool] [--pool-matrix] [--raw-csv PATH]
```

> [!NOTE]
> Hidden internal subcommands `__pool-worker` and `__pool-coordinator` are invoked only by `cowsh pool` to launch daemonized coordinator and worker child processes with inherited file descriptors.

## Subcommands & flags

### Executing commands (`cowsh`)

| Flag | Default | Valid range / rule | Description |
| :--- | :--- | :--- | :--- |
| `-s`, `--snapshot NAME` | `default` | Non-empty snapshot name | Select snapshot directory under `$COWSH_HOME/snapshots/NAME`. |
| `-c COMMAND` | Interactive mode | Arbitrary UTF-8 string | Execute `COMMAND` via `/bin/sh -c` in the guest; omit for an interactive shell. |
| `--cold` | `false` | Mutually exclusive with `--keep-disk` | Bypass snapshots and cold-boot ARM64 Linux for this single run. |
| `--disk PATH` | None | Requires `--cold` | Attach a pre-created ext4/ext2 image during `--cold` (or use `freeze --disk` for CoW runs). |
| `--keep-disk` | `false` | Disallowed with `--cold`; bypasses worker pool | Preserve the APFS CoW disk clone under `$COWSH_HOME/tmp/run-*.ext4` and print its path to stderr on exit. |
| `-m`, `--memory MB` | `128` | `1..=16384` MiB (integer) | Guest RAM allocation in MiB during `--cold` runs (`-m` is ignored if restoring a frozen snapshot whose size is fixed in `manifest.json`). |
| `-T`, `--timeout SECS` | None | Finite float `(0, 86400.0]` | Abort guest VM if execution exceeds `SECS` seconds. |
| `--trace-startup` | `false` | Flag | Print detailed per-stage startup, GIC, `mmap`, exit counts, IPC hop, and `getrusage` telemetry to `stderr`. |
| `-h`, `--help` | — | Flag | Print built-in CLI help and exit `0`. |
| `-V`, `--version` | — | Flag | Print `cowsh <version>` and exit `0`. |

> [!TIP]
> Combining `--` after options before extra positional words is rejected cleanly (`use -c to pass a command string`) so users never accidentally pass ambiguous host argv.

### Freezing snapshots (`cowsh freeze`)

Boot Linux once, wait until `cowsh-init` quiesces after mounting pseudo-filesystems and preparing optional block storage, then atomically commit `base.mem`, `base.state`, `manifest.json`, and optional `base.ext4`.

| Flag | Default | Rules | Description |
| :--- | :--- | :--- | :--- |
| `[NAME]` | `default` | Positional snapshot name | Name of snapshot to create under `$COWSH_HOME/snapshots/`. |
| `-k`, `--kernel PATH` | Auto/cached `Image` | Optional | Path to uncompressed ARM64 Linux kernel `Image`. |
| `--initrd PATH` | Auto/cached `initramfs.cpio.gz` | Optional | Path to guest initramfs archive. |
| `--disk PATH` | None | Mutually exclusive with `--disk-size` | Clone/copy existing ext4 image into the snapshot as `base.ext4`. |
| `--disk-size MB` | None | `1..=65536` MiB; mutually exclusive with `--disk` | Generate a fresh sparse ext4 image in-process and bake it into the snapshot as `base.ext4`. |
| `-m`, `--memory MB` | `128` | `1..=16384` MiB | Guest RAM allocated and recorded in the snapshot. |
| `-f`, `--force` | `false` | Flag | Atomically replace an existing snapshot directory (using `renamex_np(RENAME_SWAP)` + trash cleanup) and reload active pool workers if stale. |

### Creating sparse ext4 images (`cowsh disk create`)

```bash
cowsh disk create work.ext4 --size 256
```

Creates a sparse Linux-mountable ext4 filesystem (`1..=65536` MiB via `-s` / `--size MB`) directly in Rust with zero external `mkfs.ext4` dependency. See [Copy-on-Write Storage & Rootfs](storage-and-rootfs.md) for layout details.

### Managing snapshots (`cowsh snapshot`)

| Subcommand | Description |
| :--- | :--- |
| `cowsh snapshot list` (`ls`) | List installed snapshots, RAM sizes, disk presence, and creation timestamps. |
| `cowsh snapshot inspect NAME` | Display parsed `manifest.json` metadata including SHA-256 digests, VMM version, device layout version, and GIC compatibility parameters. |
| `cowsh snapshot verify NAME` | Acquire shared lock, verify no symlink components exist inside the snapshot, recompute full SHA-256 hashes of `base.mem`, `base.state`, and optional `base.ext4`, and verify `COWSHST6` CRC32 & schema compatibility. |
| `cowsh snapshot rm NAME` | Acquire exclusive lock, move snapshot atomically to a trash directory, and remove it cleanly even if parallel readers were finishing. |

### Managing pre-warmed worker pools (`cowsh pool`)

| Subcommand | Flags / Defaults | Description |
| :--- | :--- | :--- |
| `cowsh pool start [NAME]` | `-s`/`--snapshot NAME` (`default`), `-n`/`--size N` (`4` or `COWSH_POOL_SIZE`, max `64`), `--foreground` | Launch background (or `--foreground`) coordinator maintaining `N` single-use warm workers on `$COWSH_HOME/run/pool-<NAME>.sock`. |
| `cowsh pool status [NAME]` | `-s NAME`, `--json` | Inspect coordinator PID, socket path, `ready` / `warming` / `busy` worker counts, hit/reject counters, replenishment timings, and `proc_pid_rusage` memory footprint. |
| `cowsh pool stop [NAME]` | `-s NAME` | Gracefully cancel active runs, stop standby workers, remove PID/socket files, and exit coordinator. |
| `cowsh pool exec` | `-s NAME`, `-c COMMAND` or `--batch` (mutually exclusive), `--no-fallback`, `-T SECS`, `--trace-startup` | Dispatch command(s) explicitly over `CWPL` v4 socket. `--batch` reads newline-delimited commands from `stdin` over one persistent client connection, still spawning a **brand-new disposable VM** per line. |

### Diagnostics and benchmarking

* `cowsh doctor`: Verifies Hypervisor capability (`hv_vm_create`), store directory, kernel/initrd paths, and environment overrides.
* `cowsh bench [-n ITERS] [--pool] [--pool-matrix] [--raw-csv PATH]`:
  * Default `-n` is `100` (overridable via `COWSH_BENCH_ITERS`).
  * Standard `cowsh bench` interleaves `--cold` and CoW thaw runs (`-c true`) and reports min, p50, p95, p99, max, speedup, and optional `--raw-csv` output.
  * `--pool` adds pooled CLI and direct `PoolClient` measurements.
  * `--pool-matrix` sweeps pool sizes `1..8` across concurrencies `1..16` (incompatible with `--raw-csv`, requires no pre-existing `default` pool running unless isolated via `COWSH_HOME`).

## Environment variables

| Variable | Scope | Default / Values | Behavior |
| :--- | :--- | :--- | :--- |
| `COWSH_HOME` | All commands | `~/.cowsh` | Root directory for `kernels/`, `snapshots/`, `run/`, and `tmp/`. |
| `COWSH_KERNEL` | `freeze`, `--cold`, `doctor` | Unset (uses cached base `Image`) | Explicit path override for ARM64 Linux kernel `Image`. |
| `COWSH_INITRD` | `freeze`, `--cold`, `doctor` | Unset (uses cached `initramfs.cpio.gz`) | Explicit path override for initramfs archive. |
| `COWSH_BASE_URL` | First-run image download | `base-0.2.0` release URL | Override base bundle tarball download URL. |
| `COWSH_BASE_SHA256` | First-run image download | `5a795e29d4...7c95035` | Override expected SHA-256 checksum for downloaded tarball. |
| `COWSH_POOL_SIZE` | `pool start`, `bench --pool` | `4` (valid `1..=64`) | Default worker count when `--size` is not explicitly supplied. |
| `COWSH_NO_POOL` | `cowsh [-c ...]` | Unset (`1` enables) | Force daemonless direct CoW thaw even when a pool coordinator is running. |
| `COWSH_BENCH_ITERS` | `cowsh bench` | `100` | Default iteration count when `-n`/`--iters` is omitted. |
| `COWSH_TRACE_STARTUP` | `cowsh`, `pool exec` | Unset (`1` enables) | Equivalent to passing `--trace-startup`. |
| `COWSH_DEBUG` | `freeze`, `--cold` | Unset (`1` enables) | Stream early Linux boot console output (`ttyAMA0`) during boot/freeze. |
| `COWSH_BOOTARGS` | `freeze`, `--cold` | Internal default bootargs | Override kernel command line placed into `/chosen/bootargs` in FDT. |

> [!NOTE]
> Test-harness environment variables such as `COWSH_REQUIRE_E2E`, `COWSH_REQUIRE_M2`, `COWSH_TEST_BIN`, `COWSH_TEST_SKIP_FAULT_INJECTION`, and debug-only fault injection hooks are documented in [Development, Testing & Docs Sync](contributing.md).

## Exit codes and signal propagation

* **Guest pass-through:** `cowsh` forwards the exact integer exit status returned by the guest command (either via `VS_FRAME_EXIT` on M2 kernels or `COWSHEX1` / mailbox exit packet on M1 kernels).
* **Host-side failure:** CLI parsing errors, snapshot verification failures, Hypervisor errors, timeout cancellations (`-T`), or missing pool workers with `--no-fallback` print `cowsh: <error>` to stderr and exit with status `1`.
* **Forwarded host signals (M2 `virtio-vsock`):** When executing over `virtio-vsock`, host `SIGINT`, `SIGTERM`, `SIGHUP`, and `SIGQUIT` are transmitted over control frames (`VS_FRAME_SIGNAL`) to `cowsh-init`, which signals the guest process group rather than abruptly killing the VMM without flushing `virtio-blk`.
