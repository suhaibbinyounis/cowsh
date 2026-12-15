---
title: CLI & Environment Reference
subtitle: Every cowsh subcommand, command-line flag, allowed numeric range, environment variable, and exit status
applies_to: cowsh v0.5.0
platform: macOS 15.0+ · Apple Silicon
crates: crates/cowsh-cli/src/{args.rs, main.rs, self_manage.rs} · crates/cowsh-sdk/src/
protocol: POSIX Exit Codes · SIGINT/SIGTERM/SIGWINCH
keywords: [cli, flags, subcommands, freeze, from-running, from-snapshot, diff, commit, discard, cpus, net, publish, disk, snapshot, pool, bench, update, uninstall, environment]
related:
  - installation | Install, Update & Uninstall
  - storage-and-rootfs | CoW Storage & Rootfs
  - worker-pool | Pre-Warmed Worker Pool
---

A single `cowsh` binary handles running commands, freezing snapshots, creating disks, running a worker pool, and benchmarking.

## Command summary

```text
cowsh [OPTIONS] [-d DISTRO] [-v HOST:GUEST[:ro]] [--persist] [-c COMMAND]
cowsh distro list|create DISTRO [NAME] [--disk-size MB] [-m MB] [--cpus N] [-f|--force]|use NAME|--reset|default [NAME|--reset]|rm NAME
cowsh freeze [NAME] [--image OCI_REF] [--kernel PATH] [--initrd PATH] [--disk PATH | --disk-size MB] [-m MB] [--cpus N] [-f|--force] [--from-running | --from-snapshot BASE] [-c COMMAND] [--net] [-p HOST:GUEST] [-T SECS]
cowsh disk create PATH --size MB
cowsh disk import SRC_DIR DEST.ext4 [--size MB]
cowsh disk resize PATH --size MB
cowsh disk discard PATH
cowsh diff BASE CLONE [-p|--patch] [--stat] [--json] [--commit | --discard] [--keep-clone]
cowsh snapshot list|default [NAME|--reset]|inspect NAME|verify NAME|commit NAME CLONE [--keep-clone]|rm NAME
cowsh pool start|status|stop [NAME] [--size N] [--foreground] [--json]
cowsh pool exec [-s NAME] [--no-fallback] [-T SECS] [--trace-startup] (-c COMMAND | --batch)
cowsh mcp
cowsh doctor
cowsh update [VERSION] [--version TAG] [--refresh] [-f|--force]   (or `cowsh --update`)
cowsh uninstall [-y|--yes] [--keep-data | --data-only]            (or `cowsh --uninstall`)
cowsh bench [-n ITERS] [--pool] [--pool-matrix] [--raw-csv PATH]
```

## Running commands (`cowsh`)

Omitting `-c` starts an interactive Linux shell inside the guest; `-c COMMAND` executes `/bin/sh -c` and exits with the guest's exit status.

| Flag | Default | Valid rule & description |
| :--- | :--- | :--- |
| `-s`, `--snapshot NAME` | Active default (`default`) | Run from snapshot under `$COWSH_HOME/snapshots/NAME` (or the snapshot configured via `cowsh distro use` / `cowsh snapshot default`). |
| `-d`, `--distro NAME` | Active default | Alias for `-s NAME` (launch a frozen Linux distro snapshot). |
| `-c COMMAND` | Interactive shell | UTF-8 command string to execute in the guest. |
| `-v`, `--volume H:G[:ro]` | None | Sync host directory `H` into guest path `G` via sparse ext4 + APFS clone; writes sync back to `H` on exit unless `:ro`. Mutually exclusive with `--disk`, `--keep-disk`, and `--persist`. |
| `--persist` | `false` | Auto-commit disk changes back into the snapshot on clean exit (`0`); discards clone on non-zero exit. Mutually exclusive with `--keep-disk` and `--cold`. |
| `--cold` | `false` | Boot Linux cleanly instead of restoring a snapshot. Mutually exclusive with `--keep-disk` and `--persist`. |
| `--disk PATH` | None | Attach an ext4/ext2 image during `--cold` (for CoW snapshots, use `freeze --disk` once). |
| `--keep-disk` | `false` | Keep the APFS CoW disk clone under `$COWSH_HOME/tmp/run-*.ext4` and print its path on exit. |
| `-m`, `--memory MB` | `128` | Guest RAM in MiB (`1..=16384`) for cold runs. |
| `--cpus N` | `1` | Guest vCPU count (`1..=8`). Requires `--cold` on runs (thawed snapshots use their saved topology). |
| `--net` | `false` | Enable pure-Rust user-space NAT (`eth0` at `10.0.2.15/24`, gw `10.0.2.2`, DNS `10.0.2.3`). Bypasses pool. |
| `-p`, `--publish SPEC` | None | Forward `127.0.0.1:HOST` TCP port to guest (`HOST:GUEST` or `PORT`, non-zero; implies `--net`, repeatable). |
| `-T`, `--timeout SECS` | None | Cancel guest execution if runtime exceeds `SECS` (`(0, 86400.0]`). |
| `--trace-startup` | `false` | Print per-stage latency, VM exits, IPC ticks, and `rusage` counters to `stderr`. |

## Freezing & managing snapshots

### `cowsh freeze`

```bash
cowsh freeze default --force
cowsh freeze dev --disk-size 256 --cpus 4
cowsh freeze pybox --disk ./rootfs.ext4 -m 512 --from-running -c "pip list > /dev/null"
cowsh freeze pybox-branch --from-snapshot pybox -c "python3 -m http.server 8000 &"
```

* **`-f`, `--force`**: Atomically swap an existing snapshot (`renamex_np(RENAME_SWAP)`) and signal active pools to reload.
* **`--image OCI_REF`**: Pull a `linux/arm64` OCI image (e.g. `alpine:3.20`, `ubuntu:24.04`, `ghcr.io/org/app:tag`) via OCI Registry v2, apply whiteouts, pack into a sparse ext4 image (optionally sized with `--disk-size MB`), and freeze it. Mutually exclusive with `--disk` and `--from-snapshot`.
* **`--disk PATH` vs `--disk-size MB`**: Attach an existing ext4 image or generate a fresh sparse one (`1..=65536` MiB). These two flags cannot be used together.
* **`--cpus N`**: Freeze `1..=8` vCPUs (`MPIDR_EL1` + GICv3 SMP redistributors + PSCI). Subsequent thaws restore the saved vCPU topology automatically.
* **`--from-running` & `--from-snapshot BASE`**: Run interactive (omit `-c`) or scripted (`-c COMMAND`) setup—including starting resident background processes or installing files—then freeze live memory + disk on setup exit (`0`). Setup failures abort cleanly without publishing partial snapshots. `-c`, `-T/--timeout`, `--net`, and `-p/--publish` on `freeze` require `--from-running` or `--from-snapshot`, and `--from-snapshot` cannot be combined with `--kernel`, `--initrd`, `--disk`, `--disk-size`, or `--cpus` (it inherits the parent snapshot topology).
* **`--net` / `-p SPEC`**: Enable networking during `--from-running` / `--from-snapshot` setup.
* **`-k`, `--kernel PATH` / `--initrd PATH`**: Use a custom kernel or initramfs instead of `~/.cowsh/kernels/linux-arm64/`.

### `cowsh distro`

* `cowsh distro list` (`ls`): List curated `linux/arm64` presets (`alpine`, `ubuntu`, `debian`, `fedora`, `rocky`, `opensuse`) with default RAM/disk sizes, installed status, and active default marker.
* `cowsh distro create DISTRO [NAME] [--disk-size MB] [-m MB] [--cpus N] [-f|--force]` (aliases `add`, `pull`): Pull a curated distro preset or any custom `linux/arm64` OCI reference (e.g. `ubuntu:24.04`, `ghcr.io/org/img:tag`), prepare distro compatibility defaults (`apt` root sandbox, `/etc/hosts`, `/tmp`, `/root`), pack into sparse `ext4`, and freeze.
* `cowsh distro use NAME|--reset` (or `cowsh distro default [NAME|--reset]`): Set the active default snapshot stored in `$COWSH_HOME/default-snapshot` so `cowsh` and `cowsh -c "..."` run it directly without `-d`, or reset back to `default`.
* `cowsh distro rm NAME` (alias `remove`): Stop any active pool for `NAME`, reset the default snapshot if it pointed to `NAME`, and remove the distro snapshot.

### `cowsh snapshot`, `cowsh diff` & `cowsh disk`

* `cowsh snapshot list` (`ls`): Show saved snapshots, sizes, creation dates, and active default snapshot (when customized).
* `cowsh snapshot default [NAME|--reset]`: Show, set, or reset the active default snapshot used when `-s`/`-d` is omitted.
* `cowsh snapshot inspect NAME`: Print parsed `manifest.json` metadata and hashes.
* `cowsh snapshot verify NAME`: Acquire a shared lock, check for symlinks, and recompute full SHA-256 digests + `COWSHST7` CRC-32.
* `cowsh snapshot commit NAME CLONE [--keep-clone]`: Commit an updated `ext4` clone back into an existing disk-backed snapshot `NAME` (re-freezing atomically via `--force` while preserving `ram_size` and `vcpu_count`). Clones inside `$COWSH_HOME/tmp/` are removed on commit unless `--keep-clone` is passed.
* `cowsh snapshot rm NAME`: Atomically trash and remove a snapshot directory.
* `cowsh diff BASE CLONE [-p|--patch] [--stat] [--json] [--commit | --discard] [--keep-clone]`: Compare a `--keep-disk` clone's ext4 tree against `BASE` (snapshot name or `.ext4` path) without mounting, optionally emitting unified text diffs (`-p`/`--patch`), JSON, committing into `BASE`, or deleting `CLONE` (`--commit` and `--discard` are mutually exclusive).
* `cowsh disk create PATH --size MB`: Format a sparse ext4 file (`1..=65536` MiB) on macOS with zero external tools.
* `cowsh disk import SRC_DIR DEST.ext4 [--size MB]`: Pack a host directory (files, subdirectories, symlinks, and Unix permissions) into a sparse ext4 image on macOS.
* `cowsh disk resize PATH --size MB`: Resize an existing ext4 image cleanly by extracting and repacking into the target size (`1..=65536` MiB).
* `cowsh disk discard PATH`: Safely remove a validated, non-symlink ext4 clone image.
* `cowsh mcp`: Run a JSON-RPC 2.0 MCP stdio server (`protocolVersion: 2024-11-05`) exposing `cowsh_exec`, `cowsh_list_snapshots`, and `cowsh_pool_status`.

## Worker pool & benchmarks

* `cowsh pool start [NAME] [--size N] [--foreground]`: Keep `N` (`1..=64`, default `4` or `COWSH_POOL_SIZE`) pre-warmed single-use workers ready on `$COWSH_HOME/run/pool-<NAME>.sock`.
* `cowsh pool status [NAME] [--json]`: Show `ready`, `warming`, `busy` worker counts, replenishment stats, and `proc_pid_rusage` footprint.
* `cowsh pool stop [NAME]`: Gracefully cancel running workers, stop standby workers, and remove socket/PID files.
* `cowsh pool exec -c "..." | --batch`: Dispatch directly to the pool (`--no-fallback` disables automatic fallback to direct CoW thaw; `--batch` streams newline-delimited commands over one connection).
* `cowsh bench [-n ITERS] [--pool] [--pool-matrix] [--raw-csv PATH]`: Run interleaved cold/thaw benchmarks (`--pool-matrix` tests pool sizes `1..8` across concurrencies `1..16` and cannot be combined with `--raw-csv`).

## Updating & uninstalling

* `cowsh update [VERSION] [--version TAG] [--refresh] [-f|--force]` (alias `cowsh --update`): Download and SHA-256-verify `cowsh-darwin-arm64.tar.gz`, validate tar entries, apply the Hypervisor entitlement with `codesign`, stop running pools, swap the executable atomically (escalating with `sudo` when needed), and verify via `cowsh doctor`. `--refresh` clears `~/.cowsh/kernels/linux-arm64` and rebuilds plain `default` snapshots; `--force` reinstalls even when already on the target tag.
* `cowsh uninstall [-y|--yes] [--keep-data | --data-only]` (alias `cowsh --uninstall`): Stop all running pools, remove `$COWSH_HOME` (unless `--keep-data`), and remove the running binary (unless `--data-only`). Non-interactive calls require `--yes`.

## Environment variables

| Variable | Default | Effect |
| :--- | :--- | :--- |
| `COWSH_HOME` | `~/.cowsh` | Storage directory for `kernels/`, `snapshots/`, `run/`, and `tmp/`. |
| `COWSH_KERNEL` / `COWSH_INITRD` | Cached base bundle | Override kernel `Image` or `initramfs.cpio.gz` paths during `freeze` / `--cold`. |
| `COWSH_BASE_URL` / `COWSH_BASE_SHA256` | `base-0.3.0` release | Override download URL and expected tarball SHA-256 checksum. |
| `COWSH_VERSION` / `COWSH_RELEASE_URL` | `latest` / GitHub Releases | Override target release tag or release mirror directory used by `cowsh update`. |
| `COWSH_POOL_SIZE` | `4` (`1..=64`) | Default standby worker count when `--size` is omitted. |
| `COWSH_NO_POOL=1` | Unset | Force daemonless direct CoW thaw even when a pool is running. |
| `COWSH_BENCH_ITERS` | `100` | Default iteration count for `cowsh bench`. |
| `COWSH_BOOTARGS` | Built-in `root=/dev/ram0 ...` | Override kernel command line during cold boot or `freeze`. |
| `COWSH_TRACE_STARTUP=1` | Unset | Emit startup timing and `rusage` traces to `stderr`. |
| `COWSH_TRACE_NET=1` | Unset | Emit `virtio-net` NAT TCP SYN/reject diagnostic traces to `stderr`. |
| `COWSH_DEBUG=1` | Unset | Print raw kernel boot console logs during `freeze` and `--cold`. |

## Exit status behavior

`cowsh` forwards the guest process exit code (`VS_FRAME_EXIT` on M2 kernels, `COWSHEX1` on M1 fallback). Host errors—such as invalid flags, timeout cancellations, SHA-256 mismatches, or `--no-fallback` pool misses—print an error to `stderr` and exit with code `1`. Over `virtio-vsock`, host `SIGINT`, `SIGTERM`, `SIGHUP`, and `SIGQUIT` forward cleanly to the guest process group.
