export const SITE = {
  name: "cowsh Wiki",
  shortName: "cowsh",
  tagline: "Snapshot-restored Copy-on-Write Linux microVM engine for Apple Silicon",
  version: "0.3.0",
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
    id: "getting-started",
    label: "Getting Started",
    pages: [
      {
        slug: "index",
        title: "cowsh (Home)",
        navLabel: "Main Page",
        summary: "Overview, comparison matrix, execution flow, and documentation portal.",
      },
      {
        slug: "installation",
        title: "Install, Update & Uninstall",
        navLabel: "Install, Update & Uninstall",
        summary: "macOS 15+ requirements, Homebrew formula & installer script, updating, clean uninstall, base bundles, and source builds.",
      },
      {
        slug: "cli-reference",
        title: "CLI & Environment Reference",
        navLabel: "CLI & Env Reference",
        summary: "Complete subcommands, flags, limits, environment variables, and exit code behavior.",
      },
    ],
  },
  {
    id: "core-mechanics",
    label: "Core Internals",
    pages: [
      {
        slug: "architecture",
        title: "Architecture & VM Lifecycle",
        navLabel: "Architecture",
        summary: "Hypervisor.framework ordering, IPA memory map, ARM64 Image boot, freeze/thaw, vTimer rebase, CSPRNG reseeding.",
      },
      {
        slug: "snapshots-and-formats",
        title: "Snapshots & Binary Formats",
        navLabel: "Snapshots & COWSHST7",
        summary: "Directory layout under ~/.cowsh, transactional publish/swap, manifest schema, and COWSHST7 multi-vCPU/device layout.",
      },
    ],
  },
  {
    id: "devices-and-storage",
    label: "Devices & Storage",
    pages: [
      {
        slug: "virtio-and-protocols",
        title: "VirtIO Devices & Host-Guest Protocols",
        navLabel: "VirtIO & Protocols",
        summary: "virtio-vsock framing, virtio-blk, virtio-net user-space NAT (--net/-p), signals, SIGWINCH, M1 dual-PL011 fallback, and CWPL v4.",
      },
      {
        slug: "storage-and-rootfs",
        title: "Copy-on-Write Storage, Diffs & Rootfs",
        navLabel: "CoW Storage & Diffs",
        summary: "Pure-Rust sparse ext4 creation, APFS fclonefileat(2) cloning, --keep-disk, cowsh diff / commit / discard, and DataMount vs ChrootRootfs.",
      },
    ],
  },
  {
    id: "operations",
    label: "Operations & Measurement",
    pages: [
      {
        slug: "worker-pool",
        title: "Pre-Warmed Worker Pool",
        navLabel: "Worker Pool",
        summary: "One-shot dispatch invariant, coordinator loop, SCM_RIGHTS handoff, --batch mode, and failure recovery.",
      },
      {
        slug: "benchmarks-and-ci",
        title: "Benchmarks, Tracing & CI Boundaries",
        navLabel: "Benchmarks & CI",
        summary: "Apple M4 measured latency numbers, --trace-startup breakdown, concurrency matrix, hosted CI vs kern.hv_support=1.",
      },
    ],
  },
  {
    id: "development",
    label: "Development & Maintenance",
    pages: [
      {
        slug: "contributing",
        title: "SDK, Testing & Documentation Sync",
        navLabel: "SDK & Contributing",
        summary: "Embeddable cowsh-sdk crate, workspace layout, E2E suites, custom domain hosting, and wiki maintenance.",
      },
    ],
  },
];

export const ALL_PAGES = CATEGORIES.flatMap((cat) =>
  cat.pages.map((p) => ({ ...p, categoryId: cat.id, categoryLabel: cat.label }))
);
