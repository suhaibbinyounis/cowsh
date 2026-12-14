---
name: cowsh-wiki-maintainer
description: Keep cowsh's ArchWiki-style documentation website (wiki/), README.md, DESIGN.md, and docs/ synchronized whenever source code, CLI options, binary protocols, snapshot schemas, guest init, CI workflows, or benchmarks change. Always use when updating or adding features, fixing protocol/architecture behavior, bumping release versions, or running benchmark updates.
---

# cowsh Wiki & Documentation Maintainer

Use this skill whenever any change in `cowsh` affects user-facing behavior, architecture, binary formats, protocols, storage, worker pools, tests, or performance measurements.

## Core Principles

1. **Read source of truth first:** Before editing any wiki page, inspect the actual modified Rust/shell files (`args.rs`, `snapshot.rs`, `protocol.rs`, `layout.rs`, `pool.rs`, `fetch.rs`, `ext4.rs`, `disk.rs`, `guest/cowsh-init/src/main.rs`, `benchmarks/*.metadata.json`, `.github/workflows/*`). Never document behavior from memory.
2. **Preserve accuracy & CI boundaries:**
   - Clearly distinguish shipped Milestone capabilities from planned Milestone features.
   - Never cite synthetic or stale benchmark numbers; report exact dates, OS/kernel versions, hardware model, `n`, and percentiles directly from `benchmarks/*.csv` / `benchmarks/*.metadata.json`.
   - Never equate passing hosted GitHub Actions (`kern.hv_support=0`) with live Apple Silicon Hypervisor hardware E2E (`kern.hv_support=1`).
3. **Preserve ArchWiki technical structure:**
   - Keep `wiki/content/*.md` organized with concise frontmatter (`title`, `subtitle`, `infobox_title`, `applies_to`, `platform`, `crates`, `protocol`, `keywords`, `related`), clear `##`/`###` hierarchy (never skip heading levels; never add an inline `#` H1 in body markdown), structured tables for flags/registers/fields, copy-ready command blocks, and `[!NOTE]` / `[!TIP]` / `[!WARNING]` / `[!CAUTION]` callouts.
   - Keep `<!-- BENCHMARKS:START -->` / `<!-- BENCHMARKS:END -->` comments intact in `README.md`.

## Change-to-Documentation Matrix

Inspect `git diff --name-only` (or touched paths) and update **every matching documentation file**:

| Changed files | Required updates |
| :--- | :--- |
| `crates/cowsh-cli/src/args.rs`, `main.rs`, `store.rs` | Update command synopsis, flags, defaults, bounds, and `COWSH_*` table in [`wiki/content/cli-reference.md`](../../../wiki/content/cli-reference.md) and usage examples in [`README.md`](../../../README.md). |
| `crates/cowsh-cli/src/fetch.rs`, `scripts/install.sh`, `entitlements.plist`, `guest/kernel/*`, `guest/rootfs/*` | Update pinned bundle URLs/SHA-256 digests, entitlements, and source build steps in [`wiki/content/installation.md`](../../../wiki/content/installation.md) and [`README.md`](../../../README.md). |
| `crates/cowsh-vmm/src/layout.rs`, `lib.rs`, `crates/cowsh-hv/*`, `crates/cowsh-fdt/*` | Update IPA tables, HV object ordering, vTimer/CSPRNG lifecycle, and inline SVG diagrams (`renderDiagram("memory-map")` / `renderDiagram("lifecycle")`) in [`wiki/content/architecture.md`](../../../wiki/content/architecture.md), [`wiki/diagrams.mjs`](../../../wiki/diagrams.mjs), and [`DESIGN.md`](../../../DESIGN.md). |
| `crates/cowsh-vmm/src/snapshot.rs`, `memory.rs`, `sha256.rs` | Update `$COWSH_HOME` tree, transactional staging/swap notes, `manifest.json` compatibility fields, and `COWSHST*` wire format table in [`wiki/content/snapshots-and-formats.md`](../../../wiki/content/snapshots-and-formats.md) and [`DESIGN.md`](../../../DESIGN.md). |
| `crates/cowsh-vmm/src/protocol.rs`, `devices/virtio_vsock.rs`, `devices/virtio_queue.rs`, `devices/pl011.rs` | Update descriptor bounds, `VS_FRAME_*` kinds, `WakePacket`/`ExitPacket` schemas, and M1 fallback notes in [`wiki/content/virtio-and-protocols.md`](../../../wiki/content/virtio-and-protocols.md) and [`DESIGN.md`](../../../DESIGN.md). |
| `crates/cowsh-vmm/src/ext4.rs`, `disk.rs`, `devices/virtio_blk.rs`, `guest/cowsh-init/src/main.rs` | Update ext4 bounds, APFS `fclonefileat` behavior, `--keep-disk`, and `DataMount`/`ChrootRootfs` rules in [`wiki/content/storage-and-rootfs.md`](../../../wiki/content/storage-and-rootfs.md) and [`README.md`](../../../README.md). |
| `crates/cowsh-cli/src/pool.rs`, `docs/pool-protocol.md`, `docs/resource-lifecycle.md` | Update `CWPL` wire layout, `SCM_RIGHTS` FD expectations, `--batch`/recovery/sizing guidance, and `renderDiagram("pool")` in [`wiki/content/worker-pool.md`](../../../wiki/content/worker-pool.md), [`wiki/content/virtio-and-protocols.md`](../../../wiki/content/virtio-and-protocols.md), and [`wiki/diagrams.mjs`](../../../wiki/diagrams.mjs). |
| `benchmarks/*`, `scripts/bench.sh`, `.github/workflows/*` | Update M4 benchmark numbers, chart (`renderDiagram("benchmarks")` in `wiki/diagrams.mjs`), `--trace-startup` descriptions, and CI vs. HV boundaries in [`wiki/content/benchmarks-and-ci.md`](../../../wiki/content/benchmarks-and-ci.md), [`wiki/content/index.md`](../../../wiki/content/index.md), and [`README.md`](../../../README.md). |
| Workspace version (`Cargo.toml`) or `docs/release-*.md` | Update `SITE.version` / `SITE.snapshotFormat` / `SITE.poolProtocol` in [`wiki/site.config.mjs`](../../../wiki/site.config.mjs), page frontmatter `applies_to`, release badges/highlights in [`wiki/content/index.md`](../../../wiki/content/index.md), [`README.md`](../../../README.md), and [`wiki/content/installation.md`](../../../wiki/content/installation.md). |
| Adding or renaming pages in `wiki/content/*.md` | Register the page in `CATEGORIES` inside [`wiki/site.config.mjs`](../../../wiki/site.config.mjs) with accurate `slug`, `title`, `navLabel`, and `summary`. |

## Mandatory Verification Checklist

After updating documentation:

1. Ensure dependencies are installed if `wiki/node_modules` is missing:
   ```bash
   npm --prefix wiki ci
   ```
2. Run the full static wiki build and post-build validator (verifies HTML structure, single `<h1>`, no skipped heading levels, `<html lang="en">`, internal link existence, `#fragment` targets, and generates `search-index.json`):
   ```bash
   npm --prefix wiki run build
   ```
3. If `git diff` touched Rust code or scripts as well, ensure `make fmt`, `make clippy`, and `make test` remain green.
4. Confirm zero unintended edits inside `.github/workflows/pages.yml` or tracked generated outputs (`wiki/dist/` is intentionally gitignored and built by CI on deployment).
