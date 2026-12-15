---
title: cowsh
subtitle: Snapshot-restored Copy-on-Write Linux microVMs for Apple Silicon — boot Linux once, execute commands in milliseconds
applies_to: cowsh v0.4.1
platform: macOS 15.0+ · Apple Silicon
crates: cowsh-hv, cowsh-fdt, cowsh-vmm, cowsh-sdk, cowsh-cli, cowsh-init
protocol: COWSHST7 · virtio-vsock · virtio-blk · virtio-net · CWPL v4
keywords: [cowsh, microvm, hypervisor, apple silicon, copy-on-write, snapshot, vsock, clonefile, ext4, worker pool, smp, virtio-net, sdk]
---

`cowsh` runs isolated ARM64 Linux commands on macOS without keeping an always-on VM running in the background and without rebooting Linux for every invocation. You boot an upstream Linux kernel once (`cowsh freeze`), save its RAM, CPU, interrupt controller, and optional ext4 disk state, and wake fresh Copy-on-Write VMs per command over Apple's `Hypervisor.framework`.

{{stats-hero}}

## Quickstart

### Install & run

Install the latest signed release and run your first Linux command:

```bash
# Install latest tagged release (v0.4.1) via Homebrew or 7-step progress curl script:
brew tap suhaibbinyounis/cowsh https://github.com/suhaibbinyounis/cowsh && brew install cowsh
# Or build HEAD directly from main:
# brew install --HEAD suhaibbinyounis/cowsh/cowsh
# Or zero-dependency curl installer (resolves latest v* release with live progress):
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh

# First invocation downloads the verified Linux 6.12.11 bundle, freezes `default`, and runs uname
cowsh -c "uname -a"
```

Use multi-vCPU snapshots, warm runtime branching, opt-in networking, `ext4` diff/commit, worker pools, or the embeddable [`cowsh-sdk`](./contributing/#embedding-cowsh-sdk) Rust crate:

```bash
# First-class Linux distros, default snapshot switching, persistent packages, host volumes & MCP
cowsh distro list && cowsh distro create ubuntu && cowsh distro use ubuntu
cowsh --net --persist -c "apt-get update && apt-get install -y curl"
cowsh -v ./project:/workspace -c "ls /workspace && echo done > /workspace/out.txt"
cowsh mcp

# Multi-vCPU + writable CoW scratch disk + diff/commit workflow
cowsh freeze workspace --cpus 4 --disk-size 128
cowsh -s workspace --keep-disk -c "nproc && echo isolated > /workspace/out"
cowsh diff workspace ~/.cowsh/tmp/run-*.ext4 --patch
cowsh snapshot commit workspace ~/.cowsh/tmp/run-*.ext4

# Warm runtime snapshots & opt-in user-space NAT (`10.0.2.15/24`, gw `10.0.2.2`)
cowsh freeze pybox --from-running -c "echo ready > /tmp/state"
cowsh -s pybox -p 8080:80 -c "busybox httpd -f -p 80"

# Optional pre-warmed worker pool
cowsh pool start && cowsh -c "id" && cowsh pool stop
```

### Update

On newer builds, update in place with one command (stopping pools, verifying SHA-256 + `codesign`, swapping the binary, and running `cowsh doctor`):

```bash
cowsh --update            # or: cowsh update [--version TAG] [--refresh] [-f|--force]
```

*(On `v0.2.0` release binaries without `--update`, re-run the installer and refresh `default`:)*

```bash
cowsh pool stop
curl -fsSL https://raw.githubusercontent.com/suhaibbinyounis/cowsh/main/scripts/install.sh | sh
cowsh doctor && cowsh freeze default --force
```

### Uninstall / delete

Remove the binary, stop pools, and delete `~/.cowsh` (or `$COWSH_HOME`):

```bash
cowsh --uninstall         # or: cowsh uninstall [--yes] [--keep-data | --data-only]
```

*(Or manually on `v0.2.0` and earlier:)*

```bash
cowsh pool stop
sudo rm -f /usr/local/bin/cowsh
rm -f ~/.local/bin/cowsh
rm -rf "${COWSH_HOME:-$HOME/.cowsh}"
```

See [Install, Update & Uninstall](./installation/) for custom install paths, updating from source, refreshing the kernel bundle (`~/.cowsh/kernels/linux-arm64`), and deleting individual snapshots (`cowsh snapshot rm <name>`).

> [!NOTE]
> Treat `cowsh` as a fast, disposable local isolation environment — **not** a hardened security sandbox for hostile or untrusted multi-tenant workloads.

## How Copy-on-Write execution works

Traditional macOS tools force a choice between speed and isolation:

* **Always-on VMs** (`Docker Desktop`, `OrbStack`, `Lima`, `Colima`) run fast once booted, but share one long-lived Linux kernel across runs and hold background memory open.
* **Cold-boot microVMs** (`Apple container`, `vfkit`, `libkrun`) create a fresh VM every time, but repeat Linux decompression and init startup on every run.
* **`cowsh`** separates boot from execution. Untouched RAM pages (`mmap(..., MAP_PRIVATE)`) and unmodified disk blocks (`APFS fclonefileat(2)`) stay shared in host memory and APFS metadata; only pages or blocks touched during a command allocate private storage, and everything vanishes when the process exits.

{{diagram:lifecycle}}

## Comparison with existing tools

| Tool | Startup model | Isolation per command | Storage & I/O | Host layer & signing |
| :--- | :--- | :--- | :--- | :--- |
| **Docker / OrbStack** | Persistent background VM + daemon | Shared kernel across containers | OCI layers, bind mounts, full networking | `Virtualization.framework` (commercial bundle) |
| **Lima / Colima** | Persistent VM + SSH/socket | Shared kernel inside VM | qcow2/raw disks, virtiofs/9p, networking | QEMU / `Virtualization.framework` |
| **Apple `container` / `vfkit`** | Cold boot per microVM | Fresh kernel per run | OCI / disk attachments via host APIs | `Virtualization.framework` (Apple entitlements) |
| **`libkrun`** | Cold boot inside host process | Fresh kernel per run | VirtIO block, filesystem, networking (`tsi`) | `Hypervisor.framework` |
| **`cowsh` (`v0.4.1`)** | CoW snapshot thaw (**12.8 ms**; **2.3 ms** pooled) | Fresh disposable VM per command (`1..=8` vCPUs) | `virtio-vsock` streams + APFS CoW `ext4` disks + `-v` volumes + OCI/distros + opt-in `virtio-net` NAT | Raw `Hypervisor.framework` (ad-hoc `codesign` only) |

## Browse documentation

{{category-portal}}

## Milestone status (`v0.4.1`)

* **Shipped (M1 + M2 + M3 + M4 foundations):** `cowsh-sdk` embeddable crate, hardware ARM64 SMP vCPUs (`1..=8` with PSCI `CPU_ON`/`CPU_OFF`), transactional `COWSHST7` snapshots (`base.mem` + `base.state` + `base.ext4`) with `RNDADDENTROPY` CSPRNG reseeding + `CLOCK_REALTIME` sync, `virtio-vsock` separated `stdout`/`stderr` + signals + `SIGWINCH`, pure-Rust sparse `ext4` creation/import/resize + `cowsh diff`/`snapshot commit`/`disk discard` + APFS `fclonefileat` CoW disks (`DataMount` & `ChrootRootfs`), first-class Linux distro snapshots (`cowsh distro list|create|use|rm`, `cowsh snapshot default`, `-d`/`--distro`, `--persist`), host directory sharing (`-v HOST:GUEST[:ro]`), zero-dependency OCI Registry v2 import (`cowsh freeze --image`), native JSON-RPC 2.0 MCP server (`cowsh mcp`), `--from-running` / `--from-snapshot` warm runtime branching, opt-in `virtio-net` user-space NAT (`--net`, `-p HOST:GUEST`, 512 TCP / 256 UDP), optional `CWPL` v4 pre-warmed pools, `cowsh update`/`uninstall`, and `Formula/cowsh.rb`.
