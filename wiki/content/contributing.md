---
title: SDK, Testing & Documentation Sync
subtitle: Embeddable cowsh-sdk Rust library, workspace crate layout, running E2E tests, custom domain hosting, and keeping this wiki synchronized
applies_to: cowsh v0.4.0
platform: macOS 15.0+ · Rust Workspace + Node Wiki SSG
crates: cowsh-hv, cowsh-fdt, cowsh-vmm, cowsh-sdk, cowsh-cli, guest/cowsh-init
protocol: GitHub Pages · AGENTS.md · cowsh-wiki-maintainer skill
keywords: [contributing, sdk, library, workspace, crates, testing, release, wiki, skills, AGENTS.md, github pages, cowsh.suhaib.in]
related:
  - benchmarks-and-ci | Benchmarks & CI Boundaries
  - installation | Install, Update & Uninstall
  - cli-reference | CLI & Environment Reference
---

This guide covers the Rust workspace structure, local test commands, wiki authoring/custom-domain options, and the repository rules that keep this documentation aligned with every commit.

## Repository map

| Path | Role |
| :--- | :--- |
| `crates/cowsh-hv` | Safe Rust bindings to Apple `Hypervisor.framework` (`hv_vm`, `hv_vcpu`, `hv_gic`, registers, vTimer) |
| `crates/cowsh-fdt` | Flattened Device Tree (`.dtb`) generator for `1..=8` CPUs, GICv3, UARTs, VirtIO-MMIO nodes, PSCI, and `/chosen` |
| `crates/cowsh-vmm` | Core VMM, IPA layout, `COWSHST7` snapshot serializer, SMP PSCI, PL011, `virtio-vsock`, `virtio-blk`, `virtio-net`/`net_nat.rs`, `ext4.rs`, `ext4_diff.rs`, `disk.rs` |
| `crates/cowsh-sdk` | Embeddable high-level Rust API (`Cowsh`), `Store`, base bundle `fetch`, and `CWPL` v4 worker `pool` |
| `crates/cowsh-cli` | CLI binary parser (`args.rs`), subcommand dispatch (`main.rs`), `update`/`uninstall` (`self_manage.rs`), `bench` |
| `guest/cowsh-init` | Static `aarch64-unknown-linux-musl` PID 1 guest agent (`RNDADDENTROPY`, `vsock`, M1 fallback, `/mnt`/`chroot`, `eth0` net setup, warm-freeze loop) |
| `guest/kernel` & `guest/rootfs` | Linux `6.12.11` defconfig, kernel builder, and BusyBox initramfs packager |
| `wiki/` | Static documentation builder (`build.mjs`), Markdown articles (`wiki/content/*.md`), SVG diagrams, preview server |

## Embedding `cowsh-sdk`

Embed `cowsh` directly inside Rust agent runtimes, test harnesses, or sandboxing orchestration using `crates/cowsh-sdk`:

```rust,no_run
use cowsh_sdk::{Cowsh, ExecOptions, FreezeConfig, FreezeDisk};

let client = Cowsh::open()?;
client.freeze(
    "dev",
    &FreezeConfig {
        vcpu_count: 2,
        disk: FreezeDisk::CreateMb(128),
        force: true,
        ..Default::default()
    },
)?;
let out = client.exec(
    "dev",
    "nproc && uname -r",
    &ExecOptions {
        net: true,
        ..ExecOptions::new()
    },
)?;
```

Key `Cowsh` methods include `open()` / `with_home()`, `exec()` / `cold_exec()`, `freeze()` / `freeze_with_output()` (for `--from-running` / `--from-snapshot`), `list_snapshots()` / `inspect_snapshot()` / `verify_snapshot()` / `remove_snapshot()`, `start_pool()` / `pool_status()` / `stop_pool()` / `stop_all_pools()`, and `diff_disk()` / `commit_disk()` / `discard_disk()`.

See [`crates/cowsh-sdk/tests/sdk_e2e.rs`](https://github.com/suhaibbinyounis/cowsh/blob/main/crates/cowsh-sdk/tests/sdk_e2e.rs) for working test examples covering `stdin`/`stdout`/`stderr` capture and snapshot management.

## Running checks & test suites

```bash
# Formatting, strict Clippy, and unit tests (runs cleanly even without HV hardware)
make fmt
make clippy
(cd guest/cowsh-init && cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings)
make test

# Live Hypervisor hardware verification on Apple Silicon (kern.hv_support=1)
make image
COWSH_REQUIRE_E2E=1 COWSH_REQUIRE_M2=1 make test-e2e
COWSH_REQUIRE_M2=1 make test-release-pool

# Repeated pool stress & lifecycle tracking
python3 scripts/pool-lifecycle-bench.py --runs 5 --output benchmarks/pool-lifecycle.csv
python3 scripts/pool-stress.py
```

## Building & previewing the wiki locally

`wiki/` builds plain Markdown into semantic HTML using only `marked` and runs automated checks verifying internal links, `#fragment` anchors, single `<h1>`, heading order, and search index generation:

```bash
npm --prefix wiki install
npm --prefix wiki run build
npm --prefix wiki run serve   # http://127.0.0.1:4173/
```

`.github/workflows/pages.yml` builds and publishes `wiki/dist/` automatically on pushes to `main`.

### Custom domain deployment (`https://cowsh.suhaib.in`)

This documentation is published canonically at [`https://cowsh.suhaib.in/`](https://cowsh.suhaib.in/) using relative internal links, [wiki/public/CNAME](https://github.com/suhaibbinyounis/cowsh/blob/main/wiki/public/CNAME), generated `sitemap.xml` + `robots.txt`, and `.github/workflows/pages.yml`. Because all generated paths are relative, the same `wiki/dist/` bundle also works cleanly if deployed to Cloudflare Pages (`npx wrangler pages deploy wiki/dist`) or Firebase Hosting (`firebase deploy --only hosting`).

## Documentation sync automation

> [!IMPORTANT]
> Repository rule [`AGENTS.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/AGENTS.md) and skill [`.agents/skills/cowsh-wiki-maintainer/SKILL.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/.agents/skills/cowsh-wiki-maintainer/SKILL.md) require contributors and agents to update affected docs in the same commit or PR and run `npm --prefix wiki run build` before finishing.

<details>
<summary>Expand file-to-wiki responsibility matrix</summary>

| Modified files | Required doc updates |
| :--- | :--- |
| `crates/cowsh-cli/src/{args.rs, main.rs, self_manage.rs}` | `wiki/content/cli-reference.md`, `wiki/content/installation.md`, `README.md` |
| `crates/cowsh-sdk/src/*` | `wiki/content/contributing.md`, `wiki/content/worker-pool.md`, `wiki/content/cli-reference.md` |
| `crates/cowsh-vmm/src/{layout.rs, lib.rs}`, `cowsh-fdt`, `cowsh-hv` | `wiki/content/architecture.md`, `wiki/diagrams.mjs`, `DESIGN.md` |
| `crates/cowsh-vmm/src/snapshot.rs` | `wiki/content/snapshots-and-formats.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{protocol.rs, devices/}` | `wiki/content/virtio-and-protocols.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{ext4.rs, ext4_diff.rs, disk.rs}`, `guest/cowsh-init` | `wiki/content/storage-and-rootfs.md`, `README.md` |
| `crates/cowsh-cli/src/pool.rs`, `docs/pool-protocol.md` | `wiki/content/worker-pool.md`, `wiki/content/virtio-and-protocols.md`, `wiki/diagrams.mjs` |
| `benchmarks/*`, `scripts/bench.sh`, `.github/workflows/*` | `wiki/content/benchmarks-and-ci.md`, `wiki/diagrams.mjs`, `wiki/content/index.md`, `README.md` |
| Release version bumps | `wiki/site.config.mjs`, frontmatter `applies_to`, `wiki/content/index.md` |

</details>
