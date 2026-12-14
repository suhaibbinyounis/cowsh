---
title: Development, Testing & Documentation Sync
subtitle: Workspace crate map, running unit/E2E/stress suites, custom domain hosting (cowsh.suhaib.in), and automated repository rules that keep this wiki up to date
infobox_title: Developer Guide
applies_to: cowsh v0.2.0
platform: macOS 15.0+ · Rust Workspace + Node SSG
crates: cowsh-hv, cowsh-fdt, cowsh-vmm, cowsh-cli, guest/cowsh-init
protocol: GitHub Pages · AGENTS.md · cowsh-wiki-maintainer skill
keywords: [contributing, workspace, crates, testing, stress, release, wiki, skills, AGENTS.md, github pages, custom domain, CNAME]
related:
  - benchmarks-and-ci | Benchmarks & CI Boundaries
  - installation | Installation & Setup
  - cli-reference | CLI & Environment Reference
---

This page covers `cowsh` workspace architecture, mandatory pre-release testing workflows, custom domain deployment options for this wiki, and the repository automation (`AGENTS.md` + workspace skill) that guarantees documentation stays current as the codebase evolves.

## Workspace layout

| Directory | Responsibility |
| :--- | :--- |
| `crates/cowsh-hv` | Safe Rust wrappers around Apple `Hypervisor.framework` (`hv_vm_*`, `hv_vcpu_*`, `hv_gic_*`, `hv_gic_state_*`) and register/timer IDs |
| `crates/cowsh-fdt` | Pure-Rust Flattened Device Tree (`.dtb`) generator for GICv3, PL011 UARTs, VirtIO-MMIO nodes (`virtio-vsock`, conditional `virtio-blk`), PSCI, timers, and `/chosen` initrd/bootargs |
| `crates/cowsh-vmm` | Core VMM (`Machine`, `PrewarmedVm`), guest memory & IPA layout, `COWSHST6` snapshot encoder/decoder + atomic writer, PL011/VirtIO-vsock/VirtIO-blk devices, sparse `ext4` formatter, APFS `fclonefileat` helpers |
| `crates/cowsh-cli` | CLI parser (`args.rs`), store & lock management (`store.rs`), verified tarball downloader (`fetch.rs`), `CWPL` v4 worker pool (`pool.rs`), raw terminal RAII guard (`tty.rs`), `bench` runner |
| `guest/cowsh-init` | Static `aarch64-unknown-linux-musl` PID 1 guest `/init` agent handling mounts, `/dev/vda` auto-detection (`DataMount`/`ChrootRootfs`), `RNDADDENTROPY`, `virtio-vsock`, M1 PL011/mailbox fallback, signals, and `POWER_OFF` |
| `guest/kernel` & `guest/rootfs` | Reproducible Linux `6.12.11` ARM64 defconfig (`cowsh_arm64_defconfig`), build scripts, and BusyBox initramfs packager |
| `wiki/` | Static ArchWiki-style documentation builder (`build.mjs`), Markdown sources (`wiki/content/*.md`), inline diagrams, accessible styles/search, and local preview server (`serve.mjs`) |

## Running checks & test suites

```bash
# Formatting & strict Clippy across host crates and musl guest init
make fmt
make clippy
(cd guest/cowsh-init && cargo clippy --target aarch64-unknown-linux-musl --all-targets -- -D warnings)

# Workspace unit tests (protocol decoders, snapshot format/locks, FDT, ext4, CLI args, SCM_RIGHTS)
make test

# Mandatory live Hypervisor E2E verification on Apple Silicon (kern.hv_support=1)
make image
COWSH_REQUIRE_E2E=1 COWSH_REQUIRE_M2=1 make test-e2e
COWSH_REQUIRE_M2=1 make test-release-pool

# Repeated pool stress & lifecycle scripts
python3 scripts/pool-lifecycle-bench.py --runs 5 --output benchmarks/pool-lifecycle.csv
python3 scripts/pool-stress.py
```

## Wiki local development & deployment

The documentation site under `wiki/` builds cleanly from Markdown with zero heavyweight client frameworks using `marked` + strict post-build link/heading validation:

```bash
# Install wiki parser (first time or in CI via npm ci)
npm --prefix wiki install

# Build static site into wiki/dist/ and verify all links, #anchors, and heading outlines
npm --prefix wiki run build

# Serve locally on http://127.0.0.1:4173/
npm --prefix wiki run serve
```

### Automatic GitHub Pages deployment

`.github/workflows/pages.yml` builds `wiki/dist/` with Node and deploys automatically to GitHub Pages whenever commits land on `main` touching documentation or source crates (`wiki/**`, `docs/**`, `crates/**`, `guest/**`, `benchmarks/**`, `README.md`, `DESIGN.md`).

### Pointing a custom domain (`cowsh.suhaib.in`)

Because all generated links and assets use path-relative prefixes, **no rebuild changes are required** to serve the exact same `wiki/dist/` bundle from `cowsh.suhaib.in`:

* **Option A (GitHub Pages Custom Domain + Cloudflare DNS):** Create a Cloudflare `CNAME` record for `cowsh.suhaib.in` pointing to `suhaibbinyounis.github.io`, add `wiki/public/CNAME` (copied to `dist/CNAME`), and enable Custom Domain HTTPS in GitHub Repository Settings -> Pages.
* **Option B (Cloudflare Pages / Wrangler):** Once authenticated locally (`npx wrangler login`), deploy `wiki/dist` directly:
  ```bash
  npm --prefix wiki run build
  npx wrangler pages deploy wiki/dist --project-name cowsh-wiki
  ```
* **Option C (Firebase Hosting):** Once re-authenticated locally (`firebase login --reauth`), initialize hosting pointing `"public": "wiki/dist"` and run `firebase deploy --only hosting`.

## Documentation sync automation

> [!IMPORTANT]
> Every repository contributor and AI coding agent working in `cowsh` must follow root [`AGENTS.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/AGENTS.md) and load [`.agents/skills/cowsh-wiki-maintainer/SKILL.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/.agents/skills/cowsh-wiki-maintainer/SKILL.md) whenever modifying CLI flags, VMM devices/IPAs, snapshot formats, guest init, pool protocols, CI workflows, or benchmarks.

### Repository file-to-wiki responsibility matrix

| Changed code / config area | Wiki pages & docs to update in the same commit / PR |
| :--- | :--- |
| `crates/cowsh-cli/src/{args.rs, main.rs, fetch.rs}` | `wiki/content/cli-reference.md`, `wiki/content/installation.md`, `README.md` |
| `crates/cowsh-vmm/src/{layout.rs, lib.rs}` or `cowsh-fdt` | `wiki/content/architecture.md`, `wiki/diagrams.mjs`, `DESIGN.md` |
| `crates/cowsh-vmm/src/snapshot.rs` | `wiki/content/snapshots-and-formats.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{protocol.rs, devices/}` | `wiki/content/virtio-and-protocols.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{ext4.rs, disk.rs}` or `guest/cowsh-init` | `wiki/content/storage-and-rootfs.md`, `README.md` |
| `crates/cowsh-cli/src/pool.rs` or `docs/pool-protocol.md` | `wiki/content/worker-pool.md`, `wiki/content/virtio-and-protocols.md`, `wiki/diagrams.mjs` |
| `benchmarks/*`, `scripts/bench.sh`, `.github/workflows/*` | `wiki/content/benchmarks-and-ci.md`, `wiki/diagrams.mjs`, `wiki/content/index.md`, `README.md` |
| Version bump (`Cargo.toml` / `docs/release-*.md`) | `wiki/site.config.mjs` (`version`, `kernelVersion`), `wiki/content/*.md` frontmatter `applies_to`, `wiki/content/index.md` |

After editing any documentation page, always run `npm --prefix wiki run build` so broken links, missing anchor IDs, skipped heading levels, and stale `search-index.json` entries fail immediately before push.
