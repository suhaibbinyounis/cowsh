import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function readWorkspaceVersion() {
  const cargoPath = path.resolve(__dirname, "..", "Cargo.toml");
  const raw = fs.readFileSync(cargoPath, "utf8");
  const match = raw.match(/\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error("Could not read [workspace.package] version from Cargo.toml");
  }
  return match[1];
}

export const SITE = {
  name: "cowsh Docs",
  shortName: "cowsh",
  tagline: "Real Linux on your Mac: native Linux apps, instant ARM64 microVMs, and disposable Linux environments for Apple Silicon",
  version: readWorkspaceVersion(),
  kernelVersion: "6.12.11",
  snapshotFormat: "COWSHST7",
  poolProtocol: "CWPL v4",
  repoUrl: "https://github.com/suhaibbinyounis/cowsh",
  license: "Apache-2.0",
  author: "Suhaib Bin Younis",
  authorId: "https://suhaibbinyounis.com/#person",
  authorUrl: "https://suhaibbinyounis.com/",
  authorSameAs: [
    "https://github.com/suhaibbinyounis",
    "https://suhaib.in/#person",
  ],
  defaultOrigin: process.env.COWSH_WIKI_ORIGIN || "https://cowsh.suhaib.in",
};

export const CATEGORIES = [
  {
    id: "start",
    label: "Start",
    pages: [
      {
        slug: "index",
        title: "cowsh",
        navLabel: "Overview",
        summary:
          "Run Linux on your Mac and use it like it's part of macOS: install Linux desktop apps into /Applications, open real Linux terminals in milliseconds, and run clean environments across distros.",
      },
      {
        slug: "install",
        title: "Install & Setup",
        navLabel: "Install & Setup",
        summary:
          "Install via Cargo, Homebrew, or shell script on Apple Silicon macOS 15+, verify with cowsh doctor, update, or uninstall cleanly.",
      },
      {
        slug: "troubleshooting",
        title: "Troubleshooting & FAQ",
        navLabel: "Troubleshooting",
        summary:
          "Fix outdated snapshots after upgrades, debug Linux GUI apps via launch.log, resolve entitlements, reclaim APFS disk space, and reset the worker pool.",
      },
    ],
  },
  {
    id: "guides",
    label: "Guides",
    pages: [
      {
        slug: "linux-apps",
        title: "Linux Apps & Native GUI",
        navLabel: "Linux Apps & GUI",
        summary:
          "Install Linux desktop apps into macOS /Applications with cowsh apt, apk, dnf, or flatpak, complete with Retina 2x HiDPI windows, native fullscreen, virtio-snd audio, and persistent or ephemeral state.",
      },
      {
        slug: "macos-integration",
        title: "Live Mounts, Shims & IDE",
        navLabel: "Mounts, Shims & IDE",
        summary:
          "Live-mount macOS project folders over virtio-fs, expose Linux binaries on your macOS PATH with cowsh shim, and connect VS Code, Cursor, or Zed via cowsh ide.",
      },
      {
        slug: "distros-and-cowfile",
        title: "Distros & Cowfile",
        navLabel: "Distros & Cowfile",
        summary:
          "Pull Alpine, Ubuntu, Debian, Fedora, Rocky, openSUSE, or any ARM64 OCI image, build SHA-256 cached snapshots from Cowfile or Dockerfile, mount host folders, and persist changes.",
      },
      {
        slug: "matrix-and-mcp",
        title: "Matrix Testing & MCP",
        navLabel: "Matrix & MCP",
        summary:
          "Run one command across multiple Linux distros in parallel with cowsh matrix, or connect AI coding agents via the built-in JSON-RPC 2.0 MCP server.",
      },
      {
        slug: "storage-and-networking",
        title: "Disks, Diffs & Networking",
        navLabel: "Disks, Diffs & Networking",
        summary:
          "APFS Copy-on-Write ext4 disks, pure-Rust filesystem diffs and cache-coherent commits, warm runtime branching, user-space NAT, egress allowlists, and host port forwarding.",
      },
    ],
  },
  {
    id: "reference",
    label: "Reference",
    pages: [
      {
        slug: "cli",
        title: "CLI & Environment",
        navLabel: "CLI & Environment",
        summary:
          "Complete command syntax, flags, resource bounds, exit codes, and COWSH_* environment variables.",
      },
      {
        slug: "sdk",
        title: "Rust SDK (cowsh-sdk)",
        navLabel: "Rust SDK",
        summary:
          "Embed millisecond Linux microVMs in Rust with Cowsh, 1.5 ms PoolClient dispatch, FreezeConfig warm branching, Cowfile hashing, MatrixConfig, OCI import, and ext4 diffs.",
      },
      {
        slug: "worker-pool",
        title: "Worker Pool & Benchmarks",
        navLabel: "Worker Pool & Benchmarks",
        summary:
          "CWPL v4 pre-warmed pool architecture, batch execution, Apple M4 latency measurements, and startup tracing.",
      },
    ],
  },
  {
    id: "internals",
    label: "Internals",
    pages: [
      {
        slug: "architecture",
        title: "Architecture & Stack",
        navLabel: "Architecture & Stack",
        summary:
          "Full transparency into what cowsh builds from scratch in Rust vs. what it builds on: Apple Silicon Hypervisor.framework VMM, IPA memory map, COWSHST7 snapshots, VirtIO-MMIO v2 devices, Wayland GUI pipeline, and the 5-crate workspace.",
      },
    ],
  },
];

export const ALL_PAGES = CATEGORIES.flatMap((cat) =>
  cat.pages.map((p) => ({ ...p, categoryId: cat.id, categoryLabel: cat.label }))
);

export const LEGACY_REDIRECTS = [
  { from: "installation", to: "install/" },
  { from: "cli-reference", to: "cli/" },
  { from: "snapshots-and-formats", to: "architecture/#snapshots-and-cowshst7" },
  { from: "virtio-and-protocols", to: "architecture/#virtio-mmio-v2-devices" },
  { from: "storage-and-rootfs", to: "storage-and-networking/" },
  { from: "benchmarks-and-ci", to: "worker-pool/#benchmarks" },
  { from: "contributing", to: "architecture/#workspace-crates" },
];
