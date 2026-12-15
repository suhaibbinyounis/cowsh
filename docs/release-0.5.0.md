# Release v0.5.0

## Highlights

- **Parallel cross-distro testing (`cowsh matrix`):** Run a single command concurrently across multiple Linux distro snapshots with isolated project copies (`--copy`), working directory (`-w`), env vars (`-e`), `--fail-fast`, `--auto-create`, `--timeout`, and structured `--json` output.
- **Declarative snapshot builds (`Cowfile` & `Dockerfile`):** Build layer-cached microVM snapshots with `cowsh build`, supporting `FROM`, `RUN`, `COPY`, `ENV`, `WORKDIR`, `NET`, `RAM`, `CPUS`, `PORT`, `PERSIST`, and `MATRIX`.
- **`cowsh_matrix` MCP tool:** Exposed parallel multi-distro execution alongside `cowsh_exec`, `cowsh_list_snapshots`, and `cowsh_pool_status` in `cowsh mcp`.
- **crates.io distribution (`cargo install cowsh`):** Published all 5 workspace crates (`cowsh`, `cowsh-sdk`, `cowsh-vmm`, `cowsh-hv`, `cowsh-fdt`) with automatic macOS Hypervisor entitlement self-signing on first run and OIDC Trusted Publishing on tagged releases.
- **Redesigned documentation site:** Rebuilt `https://cowsh.suhaib.in/` with a clean 4-section architecture, interactive install switcher, full sitemap, and legacy URL redirects.
