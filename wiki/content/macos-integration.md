---
title: Live Mounts, Shims & IDE
subtitle: Mount macOS folders live over virtio-fs, put Linux tools directly on your macOS PATH, and attach VS Code, Cursor, or Zed over Remote-SSH.
keywords: [virtio-fs, mount, shim, PATH, IDE, VS Code, Cursor, Zed, Remote-SSH, macOS integration]
related:
  - linux-apps | Linux Apps & Native GUI
  - storage-and-networking | Disks, Diffs & Networking
  - cli | CLI & Environment
---

## Live Host Directory Mounting (`--mount` / `virtio-fs`)

Mount any macOS directory directly into a Linux microVM with `--mount <host_dir>:<guest_path>[:ro]`, powered by `cowsh`'s built-in pure-Rust VirtIO-fs (FUSE v7.31) server:

```bash
# Live read-write mount on a thawed snapshot (instant, zero copy)
cowsh --mount .:/work -c "ls -la /work && echo from-linux > /work/out.txt"

# Live read-only mount (guest writes fail with EROFS)
cowsh --mount .:/work:ro -c "cat /work/README.md"

# Works identically with --cold
cowsh --cold --mount .:/work -c "ls /work"
```

### Key Properties

- **Works on thawed snapshots:** Newly frozen snapshots probe the VirtIO-fs MMIO device (`tag = "host"`) while idle during freeze, so `--mount` attaches any host directory at thaw time with zero cold-boot penalty.
- **Strict host root confinement:** The in-VMM FUSE backend rejects `..` traversal components and refuses to open symlinks that resolve outside the mounted host directory. Read-only mounts enforce `-EROFS` in both the guest mount (`-o ro`) and the host FUSE backend.
- **Guest root ownership compatibility:** VirtIO-fs reports host files as `uid 0 / gid 0` inside the guest so Linux tools running as root (such as `git`, Firefox, and Chromium) work cleanly without ownership errors while macOS file permissions remain unchanged on the host.
- **`--mount` vs. `-v`/`--volume`:** Use `--mount` for live, zero-copy bidirectional access to host project folders. Use `-v`/`--volume` when you want an isolated sparse `ext4` copy that only syncs back on clean exit (or discards all writes with `:ro`).

## Transparent macOS `PATH` Shims (`cowsh shim`)

Expose any Linux binary from any snapshot directly on your macOS `PATH` so terminals, Makefiles, scripts, and editors invoke Linux tools seamlessly without typing `cowsh`:

```bash
# Register Linux tools as host shims in ~/.cowsh/shims/
cowsh shim add gcc -d debian
cowsh shim add pytest --as lpytest -d python --ro
cowsh shim add strace -d ubuntu

# Add ~/.cowsh/shims to your shell PATH (or add this line to ~/.zshrc)
eval "$(cowsh shim path)"

# Call them directly from any macOS project directory
gcc -O2 main.c -o app
lpytest tests/
```

When you invoke a shim:

1. `cowsh` live-mounts your current macOS working directory (`$PWD`) into `/work` (customizable with `--guest-dir`) over `virtio-fs`.
2. Sets the guest working directory to `/work`.
3. Rewrites absolute macOS paths inside `$PWD` (including `--flag=/host/path`) into `/work/...` so build tools and IDEs work unmodified.

Manage shims anytime with `cowsh shim list` and `cowsh shim rm <alias>`.

## IDE Remote-SSH Bridge (`cowsh ide`)

Connect **VS Code**, **Cursor**, **Zed**, **JetBrains**, or plain `ssh` directly into a `cowsh` Linux snapshot with your macOS project live-mounted at `/work`:

```bash
# One-time setup: add `Include "~/.cowsh/ide/ssh_config"` to ~/.ssh/config
cowsh ide ssh-config --install

# Start a Remote-SSH bridge for the current folder (requires openssh-server or dropbear in the snapshot)
cowsh ide up . -d debian --open cursor

# Other editors
cowsh ide up . -d debian --open vscode
cowsh ide up . -d debian --open zed

# Inspect or stop running IDE bridges
cowsh ide list
cowsh ide down --all
```

`cowsh ide up` automatically:

- Generates a per-session Ed25519 SSH keypair under `~/.cowsh/ide/<name>/`.
- Binds a free localhost port forwarded to guest `sshd` (or `dropbear`) on port `2222`.
- Enables outbound `--net` and live-mounts your project directory over `virtio-fs`.
- Writes a ready-to-use `Host cowsh-<name>` entry into `~/.cowsh/ide/ssh_config`.
