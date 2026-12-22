# `cowsh` Repository Instructions (`AGENTS.md`)

`cowsh` is a snapshot-restored Copy-on-Write ARM64 Linux microVM engine for macOS Apple Silicon built directly on `Hypervisor.framework`.

## Mandatory Documentation & Wiki Synchronization

Documentation is a first-class deliverable in this repository—users and integrators rely on [`README.md`](README.md), [`DESIGN.md`](DESIGN.md), `docs/*.md`, and the static ArchWiki-style documentation under [`wiki/`](wiki/).

Whenever you modify behavior, flags, schemas, IPAs, protocols, defaults, CI guarantees, or benchmarks:

1. **Activate and follow the repository skill** at [`.agents/skills/cowsh-wiki-maintainer/SKILL.md`](.agents/skills/cowsh-wiki-maintainer/SKILL.md).
2. **Update every affected documentation surface in the same commit/PR**, specifically:
   - CLI flags, defaults, bounds, subcommands, or `COWSH_*` env vars -> `wiki/content/cli.md`, `README.md`
   - Installer, entitlements, kernel/initramfs URLs/hashes (`base-*`), or build commands -> `wiki/content/install.md`, `README.md`
   - Guest IPA map, GICv3 ordering, boot/freeze/thaw, vTimer rebase, or CSPRNG reseeding -> `wiki/content/architecture.md`, `wiki/diagrams.mjs`, `DESIGN.md`
   - `manifest.json` compatibility schema, `COWSHST*` wire format, sparse `base.mem`, or lock/publish semantics -> `wiki/content/architecture.md`, `DESIGN.md`
   - VirtIO devices (`virtio-vsock`, `virtio-blk`, `virtio-net`, `virtio-fs`, `virtio-snd`, `virtio_queue.rs`), `WakePacket`/`ExitPacket`, PL011 fallback, or `CWPL` protocol -> `wiki/content/architecture.md`, `docs/pool-protocol.md`, `DESIGN.md`
   - Sparse `ext4`, APFS `fclonefileat`, `--keep-disk`, or `guest/cowsh-init` (`DataMount`/`ChrootRootfs`) -> `wiki/content/storage-and-networking.md`, `README.md`
   - Pool coordinator/worker lifecycle, `--batch`, crash recovery, or sizing economics -> `wiki/content/worker-pool.md`, `docs/resource-lifecycle.md`
   - `benchmarks/*`, `scripts/bench.sh`, `--trace-startup` fields, or `.github/workflows/ci.yml` -> `wiki/content/worker-pool.md`, `wiki/diagrams.mjs`, `wiki/content/index.md`, `README.md`
   - Version bumps (`Cargo.toml` / `docs/release-*.md`) -> `wiki/site.config.mjs`, `wiki/content/*.md` frontmatter, `wiki/content/index.md`
3. **Verify before finishing:**
   - Rebuild & check all wiki links, anchors, and heading outlines: `npm --prefix wiki run build`
   - Never fabricate unmeasured benchmarks, unverified CLI flags, or claim hosted CI ran live Hypervisor E2E when `kern.hv_support=0`.
   - Keep `<!-- BENCHMARKS:START -->` and `<!-- BENCHMARKS:END -->` intact in `README.md` (`scripts/bench.sh --update-readme` parses those markers).
