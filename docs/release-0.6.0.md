# cowsh v0.6.0

## Highlights

- **Network Egress Allowlists & Metadata Isolation (`--net-allow`):** Restrict outbound guest traffic by IP, CIDR, or domain (with DNS A-record snooping and TCP RST on blocked connections), while automatically blocking private LAN, loopback, link-local, and cloud metadata IPs (`169.254.169.254`) whenever an allowlist is active.
- **Private OCI Registry Auth & Persistent Layer Cache:** Read credentials from `$DOCKER_CONFIG/config.json` / `~/.docker/config.json` (`credHelpers`, `auths`, and `credsStore`), verify and cache OCI layer blobs under `$COWSH_HOME/cache/oci/sha256/` with up to 4 concurrent downloads, and manage cache storage via `cowsh cache info` and `cowsh cache prune`.
- **Multi-Stage `Cowfile` Builds & `.cowshignore`:** Support `FROM <target> AS <alias>` and `COPY --from=<stage>` multi-stage builds with automatic intermediate cleanup, plus `.cowshignore` / `.dockerignore` filtering on `COPY` and deterministic SHA-256 build hashes.
- **Stateful MCP Sessions:** Added `cowsh_session_start`, `cowsh_session_exec`, `cowsh_session_diff`, and `cowsh_session_close` alongside `net_allow`, `workdir`, `env`, and `use_pool` support on `cowsh_exec` (8 MCP tools total).
- **Thin Python & TypeScript SDKs (`sdks/`):** Added zero-dependency Python (including direct `CWPL` v4 `SCM_RIGHTS` `PoolClient`) and TypeScript/Node 18+ client packages.
- **VMM & Pool Hardening:** Pooled `--net` execution over `CWPL` v4, `major.minor` snapshot VMM version compatibility, ext4 hardlink deduplication, and macOS `scutil --dns` host DNS discovery.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `node wiki/build.mjs`
