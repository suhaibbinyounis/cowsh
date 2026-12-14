---
title: Development, Testing & Documentation Sync
subtitle: Workspace crate layout, running E2E and stress tests, connecting custom domain cowsh.suhaib.in, and keeping this wiki synchronized
applies_to: cowsh v0.2.0
platform: macOS 15.0+ · Rust Workspace + Node Wiki SSG
crates: cowsh-hv, cowsh-fdt, cowsh-vmm, cowsh-cli, guest/cowsh-init
protocol: GitHub Pages · AGENTS.md · cowsh-wiki-maintainer skill
keywords: [contributing, workspace, crates, testing, release, wiki, skills, AGENTS.md, github pages, cowsh.suhaib.in]
related:
  - benchmarks-and-ci | Benchmarks & CI Boundaries
  - installation | Installation & Setup
  - cli-reference | CLI & Environment Reference
---

This guide covers the Rust workspace structure, local test commands, wiki authoring/custom-domain options, and the repository rules that keep this documentation aligned with every commit.

## Repository map

| Path | Role |
| :--- | :--- |
| `crates/cowsh-hv` | Safe Rust bindings to Apple `Hypervisor.framework` (`hv_vm`, `hv_vcpu`, `hv_gic`, registers, vTimer) |
| `crates/cowsh-fdt` | Flattened Device Tree (`.dtb`) generator for GICv3, UARTs, VirtIO-MMIO nodes, PSCI, and `/chosen` |
| `crates/cowsh-vmm` | Core VMM, IPA layout, `COWSHST6` snapshot serializer/verifier, PL011, `virtio-vsock`, `virtio-blk`, `ext4.rs`, `disk.rs` |
| `crates/cowsh-cli` | CLI parser (`args.rs`), store/locks (`store.rs`), tarball fetcher (`fetch.rs`), `CWPL` v4 pool (`pool.rs`), `bench` |
| `guest/cowsh-init` | Static `aarch64-unknown-linux-musl` PID 1 guest agent (`RNDADDENTROPY`, `vsock`, M1 fallback, `/mnt` / `chroot`) |
| `guest/kernel` & `guest/rootfs` | Linux `6.12.11` defconfig, kernel builder, and BusyBox initramfs packager |
| `wiki/` | Static documentation builder (`build.mjs`), Markdown articles (`wiki/content/*.md`), SVG diagrams, preview server |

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

### Using custom domain `cowsh.suhaib.in`

Because every generated link and asset uses relative paths, the exact same `wiki/dist/` build works under `suhaibbinyounis.github.io/cowsh/` or a custom domain:

* **GitHub Pages Custom Domain:** Point a `CNAME` record in Cloudflare (`cowsh.suhaib.in` -> `suhaibbinyounis.github.io`), place `cowsh.suhaib.in` in `wiki/public/CNAME` (copied to `wiki/dist/CNAME`), and enable HTTPS in GitHub Repo Settings -> Pages.
* **Cloudflare Pages / Firebase Hosting:** Once authenticated (`npx wrangler login` or `firebase login --reauth`), deploy `wiki/dist` directly.

## Documentation sync automation

> [!IMPORTANT]
> Repository rule [`AGENTS.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/AGENTS.md) and skill [`.agents/skills/cowsh-wiki-maintainer/SKILL.md`](https://github.com/suhaibbinyounis/cowsh/blob/main/.agents/skills/cowsh-wiki-maintainer/SKILL.md) require contributors and agents to update affected docs in the same commit or PR and run `npm --prefix wiki run build` before finishing.

<details>
<summary>Expand file-to-wiki responsibility matrix</summary>

| Modified files | Required doc updates |
| :--- | :--- |
| `crates/cowsh-cli/src/{args.rs, main.rs, fetch.rs}` | `wiki/content/cli-reference.md`, `wiki/content/installation.md`, `README.md` |
| `crates/cowsh-vmm/src/{layout.rs, lib.rs}`, `cowsh-fdt`, `cowsh-hv` | `wiki/content/architecture.md`, `wiki/diagrams.mjs`, `DESIGN.md` |
| `crates/cowsh-vmm/src/snapshot.rs` | `wiki/content/snapshots-and-formats.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{protocol.rs, devices/}` | `wiki/content/virtio-and-protocols.md`, `DESIGN.md` |
| `crates/cowsh-vmm/src/{ext4.rs, disk.rs}`, `guest/cowsh-init` | `wiki/content/storage-and-rootfs.md`, `README.md` |
| `crates/cowsh-cli/src/pool.rs`, `docs/pool-protocol.md` | `wiki/content/worker-pool.md`, `wiki/content/virtio-and-protocols.md`, `wiki/diagrams.mjs` |
| `benchmarks/*`, `scripts/bench.sh`, `.github/workflows/*` | `wiki/content/benchmarks-and-ci.md`, `wiki/diagrams.mjs`, `wiki/content/index.md`, `README.md` |
| Release version bumps | `wiki/site.config.mjs`, frontmatter `applies_to`, `wiki/content/index.md` |

</details>
