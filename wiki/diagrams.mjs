export function renderDiagram(name, rootPrefix = "./") {
  switch (name) {
    case "stats-hero":
      return renderStatsHero();
    case "feature-grid":
      return renderFeatureGrid(rootPrefix);
    case "lifecycle":
      return renderLifecycleDiagram();
    case "memory-map":
      return renderMemoryMapDiagram();
    case "pool":
      return renderPoolDiagram();
    case "benchmarks":
      return renderBenchmarksDiagram();
    default:
      throw new Error(`Unknown diagram token: ${name}`);
  }
}

function renderStatsHero() {
  const stats = [
    {
      value: "1.5 ms",
      label: "Pooled Direct",
      detail: "35.4x faster than cold boot via PoolClient",
      accent: "cyan",
    },
    {
      value: "4.0 ms",
      label: "Pooled CLI",
      detail: "13.6x faster end-to-end cowsh -c true",
      accent: "cyan",
    },
    {
      value: "6.9 ms",
      label: "CoW Thaw",
      detail: "Daemonless snapshot restore on Apple Silicon",
      accent: "emerald",
    },
    {
      value: "54.6 ms",
      label: "Cold Boot",
      detail: "Full ARM64 Linux 6.12.11 kernel boot",
      accent: "muted",
    },
  ];
  const cards = stats
    .map(
      (s) => `<div class="stat-card stat-${s.accent}">
        <div class="stat-val">${s.value}</div>
        <div class="stat-label">${s.label}</div>
        <div class="stat-detail">${s.detail}</div>
      </div>`
    )
    .join("");
  return `<section class="stat-strip" aria-label="Measured Apple M4 latency benchmarks">${cards}</section>`;
}

function renderFeatureGrid(rootPrefix) {
  const features = [
    {
      title: "Linux Apps in /Applications",
      desc: "Install Linux desktop apps with cowsh apt, apk, dnf, or flatpak. Real .icns icons, Retina 2x HiDPI windows, fullscreen, and virtio-snd audio with zero XQuartz.",
      href: `${rootPrefix}linux-apps/`,
      tag: "apt / apk / dnf / flatpak",
    },
    {
      title: "Live Mounts, Shims & IDE",
      desc: "Mount macOS folders live over virtio-fs, expose Linux binaries on your macOS PATH with cowsh shim, and attach VS Code, Cursor, or Zed via cowsh ide.",
      href: `${rootPrefix}macos-integration/`,
      tag: "--mount / shim / ide",
    },
    {
      title: "Instant Snapshots",
      desc: "Freeze a live ARM64 Linux VM once and restore clean isolated copies in milliseconds with mmap Copy-on-Write memory.",
      href: `${rootPrefix}worker-pool/`,
      tag: "1.5 ms to 6.9 ms",
    },
    {
      title: "Distros & Cowfile",
      desc: "Pull Alpine, Debian, Ubuntu, Fedora, Rocky, openSUSE, or any ARM64 OCI image. Build SHA-256 cached snapshots from Cowfile or Dockerfile.",
      href: `${rootPrefix}distros-and-cowfile/`,
      tag: "cowsh build",
    },
    {
      title: "Parallel Matrix Testing",
      desc: "Run one test command across multiple Linux distros concurrently with isolated project copies and structured JSON output.",
      href: `${rootPrefix}matrix-and-mcp/`,
      tag: "cowsh matrix",
    },
    {
      title: "APFS CoW Disks & Diffs",
      desc: "Attach ext4 disks cloned via fclonefileat(2) in microseconds. Inspect exact file changes with cowsh diff or commit them atomically.",
      href: `${rootPrefix}storage-and-networking/`,
      tag: "Zero-copy APFS",
    },
    {
      title: "User-Space NAT & Allowlists",
      desc: "Air-gapped by default. Opt into outbound networking with --net, enforce domain/IP/CIDR egress allowlists with --net-allow, and forward ports with -p.",
      href: `${rootPrefix}storage-and-networking/#networking-and-port-forwarding`,
      tag: "--net-allow & -p",
    },
    {
      title: "Native MCP & Multi-Lang SDKs",
      desc: "Give AI coding agents hardware-isolated Linux sandboxes via cowsh mcp, or embed cowsh-sdk in Rust, Python, and TypeScript.",
      href: `${rootPrefix}matrix-and-mcp/#mcp-server-for-ai-agents`,
      tag: "cowsh mcp / SDK",
    },
  ];

  const cards = features
    .map(
      (f) => `<a class="feature-card" href="${f.href}">
        <div class="feature-card-top">
          <h3>${f.title}</h3>
          <span class="feature-tag">${f.tag}</span>
        </div>
        <p>${f.desc}</p>
      </a>`
    )
    .join("");

  return `<div class="feature-grid">${cards}</div>`;
}

function renderLifecycleDiagram() {
  return `<figure class="diagram-card" aria-label="cowsh execution lifecycle">
    <div class="flow-steps">
      <div class="flow-step">
        <span class="flow-num">01</span>
        <p class="flow-title">Freeze Once</p>
        <p class="flow-desc">Boot ARM64 Linux <code>6.12.11</code> via <code>Hypervisor.framework</code>, quiesce guest RAM and CPU/GIC/VirtIO state into <code>base.mem</code> + <code>state.bin</code>.</p>
      </div>
      <div class="flow-arrow" aria-hidden="true">&rarr;</div>
      <div class="flow-step">
        <span class="flow-num">02</span>
        <p class="flow-title">CoW Thaw or Pool</p>
        <p class="flow-desc">Map <code>base.mem</code> with <code>MAP_PRIVATE</code>, APFS-clone any attached <code>ext4</code> disk, rebase vTimers, and reseed guest entropy.</p>
      </div>
      <div class="flow-arrow" aria-hidden="true">&rarr;</div>
      <div class="flow-step">
        <span class="flow-num">03</span>
        <p class="flow-title">Run &amp; Discard</p>
        <p class="flow-desc">Stream TTY, command I/O, or native Wayland GUI frames over <code>virtio-vsock</code>. Exit cleanly, or inspect and commit disk changes with <code>cowsh diff</code>.</p>
      </div>
    </div>
    <figcaption>Every shell runs in its own hardware-isolated Apple Silicon VM with zero shared mutable state.</figcaption>
  </figure>`;
}

function renderMemoryMapDiagram() {
  const rows = [
    { addr: "0x0800_0000", size: "64 KiB", name: "GICv3 Distributor (GICD)", kind: "mmio" },
    { addr: "0x080A_0000", size: "128 KiB / vCPU", name: "GICv3 Redistributors (GICR)", kind: "mmio" },
    { addr: "0x0900_0000", size: "4 KiB", name: "PL011 UART0 (Console / Boot)", kind: "mmio" },
    { addr: "0x0901_0000", size: "4 KiB", name: "PL011 UART1 (Control Fallback)", kind: "mmio" },
    { addr: "0x0A00_0000", size: "4 KiB", name: "VirtIO-MMIO Slot 0 (virtio-vsock, IRQ 48)", kind: "virtio" },
    { addr: "0x0A00_1000", size: "4 KiB", name: "VirtIO-MMIO Slot 1 (virtio-blk, IRQ 49)", kind: "virtio" },
    { addr: "0x0A00_2000", size: "4 KiB", name: "VirtIO-MMIO Slot 2 (virtio-net, IRQ 50)", kind: "virtio" },
    { addr: "0x0A00_3000", size: "4 KiB", name: "VirtIO-MMIO Slot 3 (virtio-fs, IRQ 51)", kind: "virtio" },
    { addr: "0x0A00_4000", size: "4 KiB", name: "VirtIO-MMIO Slot 4 (virtio-snd, IRQ 52)", kind: "virtio" },
    { addr: "0x4000_0000", size: "64 MiB to 16 GiB", name: "Guest RAM (Kernel Image, Initramfs, DTB, Page Heap)", kind: "ram" },
  ];

  const items = rows
    .map(
      (r) => `<div class="mem-row mem-${r.kind}">
        <code class="mem-addr">${r.addr}</code>
        <span class="mem-name">${r.name}</span>
        <span class="mem-size">${r.size}</span>
      </div>`
    )
    .join("");

  return `<figure class="diagram-card" aria-label="Guest IPA memory map">
    <div class="mem-map">${items}</div>
    <figcaption>Fixed ARM64 Intermediate Physical Address (IPA) layout mapped inside <code>Hypervisor.framework</code>.</figcaption>
  </figure>`;
}

function renderPoolDiagram() {
  return `<figure class="diagram-card" aria-label="CWPL v4 worker pool dispatch flow">
    <div class="flow-steps">
      <div class="flow-step">
        <span class="flow-num">01</span>
        <p class="flow-title">Pre-Warmed Standby</p>
        <p class="flow-desc">Coordinator keeps <code>N</code> thawed workers parked on <code>MAP_PRIVATE</code> memory, ready before you run a command.</p>
      </div>
      <div class="flow-arrow" aria-hidden="true">&rarr;</div>
      <div class="flow-step">
        <span class="flow-num">02</span>
        <p class="flow-title">SCM_RIGHTS Handoff</p>
        <p class="flow-desc">CLI connects over Unix socket, sends command and TTY FDs via <code>CWPL v4</code>, and wakes one worker immediately.</p>
      </div>
      <div class="flow-arrow" aria-hidden="true">&rarr;</div>
      <div class="flow-step">
        <span class="flow-num">03</span>
        <p class="flow-title">One-Shot &amp; Refill</p>
        <p class="flow-desc">Worker executes once and exits (never reused). Coordinator spawns a fresh replacement worker in the background.</p>
      </div>
    </div>
    <figcaption>Strict one-shot worker invariant: zero cross-command state leakage with 4.0 ms CLI latency.</figcaption>
  </figure>`;
}

function renderBenchmarksDiagram() {
  const rows = [
    { label: "Pooled Direct (PoolClient)", median: 1.5, p95: 1.8, p99: 1.9, speedup: "35.4x", pct: 3, cls: "bar-cyan" },
    { label: "Pooled CLI (cowsh -s default -c true)", median: 4.0, p95: 4.5, p99: 4.7, speedup: "13.6x", pct: 8, cls: "bar-cyan" },
    { label: "Daemonless CoW Thaw (COWSH_NO_POOL=1)", median: 6.9, p95: 7.5, p99: 7.6, speedup: "7.9x", pct: 13, cls: "bar-emerald" },
    { label: "Cold Boot (cowsh --cold -c true)", median: 54.6, p95: 60.4, p99: 60.7, speedup: "1.0x", pct: 100, cls: "bar-muted" },
  ];

  const bars = rows
    .map(
      (r) => `<div class="bench-row">
        <div class="bench-head">
          <span class="bench-name">${r.label}</span>
          <span class="bench-metrics"><strong>${r.median.toFixed(1)} ms</strong> median · p95 ${r.p95.toFixed(1)} ms · p99 ${r.p99.toFixed(1)} ms <span class="bench-badge">${r.speedup}</span></span>
        </div>
        <div class="bench-track" aria-hidden="true">
          <div class="bench-fill ${r.cls}" style="width:${r.pct}%"></div>
        </div>
      </div>`
    )
    .join("");

  return `<figure class="diagram-card" aria-label="Apple M4 startup latency chart">
    <div class="bench-chart">${bars}</div>
    <figcaption>Apple M4 (cowsh 0.10.3, macOS 27.3, Linux 6.12.11, 128 MiB RAM, n=100 interleaved runs, <code>benchmarks/resource-baseline-2026-12-21.md</code>).</figcaption>
  </figure>`;
}
