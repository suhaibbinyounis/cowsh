export function renderDiagram(name) {
  switch (name) {
    case "stats-hero":
      return statsHero();
    case "lifecycle":
      return lifecycleDiagram();
    case "memory-map":
      return memoryMapDiagram();
    case "pool":
      return poolDiagram();
    case "benchmarks":
      return benchmarksDiagram();
    default:
      throw new Error(`Unknown diagram token: {{diagram:${name}}}`);
  }
}

function statsHero() {
  return `
<div class="stat-grid" role="region" aria-label="Measured Apple M4 latency summary (v0.2.0)">
  <div class="stat-card">
    <span class="stat-value">7.6 ms</span>
    <span class="stat-label">Daemonless CoW thaw</span>
    <span class="stat-sub">7.3x faster than cold boot</span>
  </div>
  <div class="stat-card stat-card-accent">
    <span class="stat-value">1.4 ms</span>
    <span class="stat-label">Pooled direct socket</span>
    <span class="stat-sub">4.1 ms via pooled CLI</span>
  </div>
  <div class="stat-card">
    <span class="stat-value">55.8 ms</span>
    <span class="stat-label">Cold Linux 6.12.11 boot</span>
    <span class="stat-sub">148 ms one-time freeze</span>
  </div>
  <div class="stat-card">
    <span class="stat-value">Zero daemon</span>
    <span class="stat-label">Default mode overhead</span>
    <span class="stat-sub">MAP_PRIVATE + APFS clonefile</span>
  </div>
</div>`.trim();
}

function lifecycleDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 840 310" role="img" aria-labelledby="diag-lifecycle-title diag-lifecycle-desc">
    <title id="diag-lifecycle-title">cowsh Freeze and Copy-on-Write Thaw Lifecycle</title>
    <desc id="diag-lifecycle-desc">Phase 1 boots Linux once during cowsh freeze and saves sparse base.mem, COWSHST6 state, and optional base.ext4. Phase 2 thaws each command privately with MAP_PRIVATE and APFS fclonefileat in milliseconds and exits cleanly.</desc>
    <defs>
      <marker id="arrow-lc" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" class="svg-arrow-head" />
      </marker>
    </defs>

    <!-- Phase 1 -->
    <text x="16" y="24" class="svg-eyebrow">1. FREEZE ONCE · cowsh freeze (148 ms one-time)</text>
    <rect x="16" y="38" width="808" height="100" rx="10" class="svg-panel" />

    <rect x="34" y="56" width="166" height="64" rx="7" class="svg-box-accent" />
    <text x="117" y="83" text-anchor="middle" class="svg-title">Boot Linux</text>
    <text x="117" y="103" text-anchor="middle" class="svg-mono">Image + initramfs</text>

    <line x1="200" y1="88" x2="232" y2="88" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="236" y="56" width="166" height="64" rx="7" class="svg-box" />
    <text x="319" y="83" text-anchor="middle" class="svg-title">Quiesce /init</text>
    <text x="319" y="103" text-anchor="middle" class="svg-mono">sync() + COWSHFRZ</text>

    <line x1="402" y1="88" x2="434" y2="88" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="438" y="56" width="174" height="64" rx="7" class="svg-box" />
    <text x="525" y="83" text-anchor="middle" class="svg-title">Save State</text>
    <text x="525" y="103" text-anchor="middle" class="svg-mono">vCPU, GICv3, VirtIO</text>

    <line x1="612" y1="88" x2="644" y2="88" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="648" y="56" width="158" height="64" rx="7" class="svg-box-strong" />
    <text x="727" y="83" text-anchor="middle" class="svg-title">Snapshot</text>
    <text x="727" y="103" text-anchor="middle" class="svg-mono">mem + state + ext4</text>

    <!-- Connector -->
    <line x1="727" y1="138" x2="727" y2="174" class="svg-line-accent" marker-end="url(#arrow-lc)" />
    <text x="712" y="160" text-anchor="end" class="svg-note">Read-only immutable baseline</text>

    <!-- Phase 2 -->
    <text x="16" y="182" class="svg-eyebrow">2. THAW PER COMMAND · cowsh -c "..." (7.6 ms daemonless)</text>
    <rect x="16" y="196" width="808" height="100" rx="10" class="svg-panel" />

    <rect x="34" y="214" width="166" height="64" rx="7" class="svg-box-strong" />
    <text x="117" y="241" text-anchor="middle" class="svg-title">CoW Attach</text>
    <text x="117" y="261" text-anchor="middle" class="svg-mono">MAP_PRIVATE + clonefile</text>

    <line x1="200" y1="246" x2="232" y2="246" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="236" y="214" width="166" height="64" rx="7" class="svg-box" />
    <text x="319" y="241" text-anchor="middle" class="svg-title">Restore &amp; Reseed</text>
    <text x="319" y="261" text-anchor="middle" class="svg-mono">vTimer + getentropy</text>

    <line x1="402" y1="246" x2="434" y2="246" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="438" y="214" width="174" height="64" rx="7" class="svg-box-accent" />
    <text x="525" y="241" text-anchor="middle" class="svg-title">Run Isolated</text>
    <text x="525" y="261" text-anchor="middle" class="svg-mono">virtio-vsock + RNG</text>

    <line x1="612" y1="246" x2="644" y2="246" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="648" y="214" width="158" height="64" rx="7" class="svg-box" />
    <text x="727" y="241" text-anchor="middle" class="svg-title">Vanish Cleanly</text>
    <text x="727" y="261" text-anchor="middle" class="svg-mono">Dirty writes discarded</text>
  </svg>
  <figcaption>Figure 1: Freezing Linux once separates kernel boot from per-command Copy-on-Write execution.</figcaption>
</figure>`.trim();
}

function memoryMapDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 840 360" role="img" aria-labelledby="diag-ipa-title diag-ipa-desc">
    <title id="diag-ipa-title">cowsh ARM64 Guest Physical Address (IPA) Memory Map</title>
    <desc id="diag-ipa-desc">MMIO devices occupy addresses from 0x0800_0000 to 0x0A01_FFFF and default 128 MiB guest RAM maps at 0x4000_0000 to 0x4800_0000 aligned to 16 KiB Apple Silicon host pages.</desc>

    <!-- Left Column: Devices -->
    <text x="16" y="24" class="svg-eyebrow">MMIO DEVICES (BELOW RAM)</text>
    <rect x="16" y="38" width="392" height="306" rx="10" class="svg-panel" />

    <rect x="32" y="54" width="360" height="40" rx="6" class="svg-box" />
    <text x="44" y="79" class="svg-mono-bold">0x0800_0000</text>
    <text x="152" y="79" class="svg-title">GICv3 Distributor</text>
    <text x="380" y="79" text-anchor="end" class="svg-note">64 KiB</text>

    <rect x="32" y="102" width="360" height="40" rx="6" class="svg-box" />
    <text x="44" y="127" class="svg-mono-bold">0x080A_0000</text>
    <text x="152" y="127" class="svg-title">GICv3 Redistributor</text>
    <text x="380" y="127" text-anchor="end" class="svg-note">128 KiB</text>

    <rect x="32" y="150" width="360" height="40" rx="6" class="svg-box" />
    <text x="44" y="175" class="svg-mono-bold">0x0900_0000</text>
    <text x="152" y="175" class="svg-title">PL011 UART 0</text>
    <text x="380" y="175" text-anchor="end" class="svg-note">INTID 33</text>

    <rect x="32" y="198" width="360" height="40" rx="6" class="svg-box" />
    <text x="44" y="223" class="svg-mono-bold">0x0901_0000</text>
    <text x="152" y="223" class="svg-title">PL011 UART 1 (ctrl)</text>
    <text x="380" y="223" text-anchor="end" class="svg-note">INTID 34</text>

    <rect x="32" y="246" width="360" height="40" rx="6" class="svg-box-accent" />
    <text x="44" y="271" class="svg-mono-bold">0x0A00_0000</text>
    <text x="152" y="271" class="svg-title">VirtIO Slot 0 · vsock</text>
    <text x="380" y="271" text-anchor="end" class="svg-note">INTID 48</text>

    <rect x="32" y="294" width="176" height="36" rx="6" class="svg-box-strong" />
    <text x="120" y="317" text-anchor="middle" class="svg-mono">0x0A00_4000 · blk</text>

    <rect x="216" y="294" width="176" height="36" rx="6" class="svg-box-dashed" />
    <text x="304" y="317" text-anchor="middle" class="svg-mono">Slots 2–7 reserved</text>

    <!-- Right Column: Guest RAM -->
    <text x="432" y="24" class="svg-eyebrow">GUEST RAM (128 MiB DEFAULT · 16 KiB PAGES)</text>
    <rect x="432" y="38" width="392" height="306" rx="10" class="svg-panel" />

    <rect x="448" y="54" width="360" height="86" rx="6" class="svg-box-accent" />
    <text x="462" y="79" class="svg-mono-bold">0x4000_0000 + text_offset</text>
    <text x="462" y="102" class="svg-title">Uncompressed ARM64 Linux Image</text>
    <text x="462" y="123" class="svg-note">2 MiB aligned · hv_vm_map (RWX)</text>

    <rect x="448" y="150" width="360" height="62" rx="6" class="svg-box" />
    <text x="462" y="177" class="svg-title">Guest Kernel Heap &amp; Page Cache</text>
    <text x="462" y="197" class="svg-mono">Backed by sparse base.mem (MAP_PRIVATE)</text>

    <rect x="448" y="222" width="360" height="54" rx="6" class="svg-box-strong" />
    <text x="462" y="245" class="svg-mono-bold">0x4600_0000 (+ 96 MiB)</text>
    <text x="462" y="264" class="svg-note">initramfs.cpio.gz (BusyBox + cowsh-init)</text>

    <rect x="448" y="286" width="360" height="44" rx="6" class="svg-box" />
    <text x="462" y="313" class="svg-mono-bold">0x47E0_0000</text>
    <text x="580" y="313" class="svg-note">Device Tree (.dtb, max 2 MiB)</text>
  </svg>
  <figcaption>Figure 2: Guest Physical Address (IPA) layout from crates/cowsh-vmm/src/layout.rs.</figcaption>
</figure>`.trim();
}

function poolDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 840 265" role="img" aria-labelledby="diag-pool-title diag-pool-desc">
    <title id="diag-pool-title">CWPL v4 Coordinator and Single-Use Worker Pool</title>
    <desc id="diag-pool-desc">A client sends OP_EXEC with 4 to 6 SCM_RIGHTS descriptors to the coordinator. The coordinator pops a pre-warmed one-shot worker, transfers the descriptors, replies RESP_DISPATCHED, and spawns a fresh replacement worker.</desc>
    <defs>
      <marker id="arrow-pl" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" class="svg-arrow-head" />
      </marker>
    </defs>

    <text x="16" y="24" class="svg-eyebrow">CWPL v4 UNIX SOCKET DISPATCH (ONE-SHOT WORKER ISOLATION)</text>
    <rect x="16" y="38" width="808" height="212" rx="10" class="svg-panel" />

    <rect x="34" y="66" width="206" height="156" rx="8" class="svg-box" />
    <text x="137" y="96" text-anchor="middle" class="svg-title">Client Process</text>
    <text x="137" y="122" text-anchor="middle" class="svg-mono">OP_EXEC + SCM_RIGHTS</text>
    <text x="137" y="144" text-anchor="middle" class="svg-note">stdin, stdout, stderr</text>
    <text x="137" y="164" text-anchor="middle" class="svg-note">cancel + signal/resize FDs</text>
    <text x="137" y="198" text-anchor="middle" class="svg-mono">250 ms handshake cap</text>

    <line x1="240" y1="144" x2="294" y2="144" class="svg-line" marker-end="url(#arrow-pl)" />

    <rect x="298" y="66" width="234" height="156" rx="8" class="svg-box-strong" />
    <text x="415" y="96" text-anchor="middle" class="svg-title">Pool Coordinator</text>
    <text x="415" y="124" text-anchor="middle" class="svg-note">Nonblocking poll(2) loop</text>
    <text x="415" y="148" text-anchor="middle" class="svg-note">Checks snapshot freshness</text>
    <text x="415" y="172" text-anchor="middle" class="svg-note">Pops 1 Ready worker (or BUSY)</text>
    <text x="415" y="196" text-anchor="middle" class="svg-note">Replenishes pool in background</text>

    <line x1="532" y1="108" x2="584" y2="108" class="svg-line-accent" marker-end="url(#arrow-pl)" />

    <rect x="588" y="58" width="218" height="84" rx="8" class="svg-box-accent" />
    <text x="697" y="86" text-anchor="middle" class="svg-title">One-Shot Worker VM</text>
    <text x="697" y="108" text-anchor="middle" class="svg-mono">Runs 1 command, sends EXIT</text>
    <text x="697" y="126" text-anchor="middle" class="svg-note">Exits cleanly (zero reuse)</text>

    <line x1="532" y1="186" x2="584" y2="186" class="svg-line" marker-end="url(#arrow-pl)" />

    <rect x="588" y="156" width="218" height="70" rx="8" class="svg-box-dashed" />
    <text x="697" y="185" text-anchor="middle" class="svg-title">Replacement Worker</text>
    <text x="697" y="206" text-anchor="middle" class="svg-note">Pre-maps RAM + GICv3 + disk</text>
  </svg>
  <figcaption>Figure 3: Each dispatched command executes inside its own pre-warmed Hypervisor VM process.</figcaption>
</figure>`.trim();
}

function benchmarksDiagram() {
  return `
<figure class="wiki-chart">
  <div class="chart-header">
    <strong>Apple M4 Latency — Serial Execution (v0.2.0, Linux 6.12.11, n=100)</strong>
    <span class="chart-sub">macOS 27.2.1 · 128 MiB RAM · -c true</span>
  </div>
  <dl class="bar-chart">
    <div class="bar-row">
      <dt>Cold Boot (<code>--cold</code>)</dt>
      <dd>
        <div class="bar-track"><span class="bar-fill bar-cold" style="width: 100%"></span></div>
        <span class="bar-val">55.8 ms <small>(p95 65.9 ms)</small></span>
      </dd>
    </div>
    <div class="bar-row">
      <dt>Daemonless CoW Thaw (<code>COWSH_NO_POOL=1</code>)</dt>
      <dd>
        <div class="bar-track"><span class="bar-fill bar-thaw" style="width: 13.6%"></span></div>
        <span class="bar-val">7.6 ms <small>(7.3x faster · p95 9.4 ms)</small></span>
      </dd>
    </div>
    <div class="bar-row">
      <dt>Pooled CLI (<code>cowsh -c true</code>)</dt>
      <dd>
        <div class="bar-track"><span class="bar-fill bar-pool-cli" style="width: 7.3%"></span></div>
        <span class="bar-val">4.1 ms <small>(13.7x faster · p95 5.1 ms)</small></span>
      </dd>
    </div>
    <div class="bar-row">
      <dt>Pooled Direct Socket (<code>PoolClient</code>)</dt>
      <dd>
        <div class="bar-track"><span class="bar-fill bar-pool-sock" style="width: 2.5%"></span></div>
        <span class="bar-val">1.4 ms <small>(39.9x faster · 81/100 pool hits)</small></span>
      </dd>
    </div>
  </dl>
  <figcaption>Figure 4: Grounded from <code>benchmarks/latest-interleaved.csv</code> (2026-12-14).</figcaption>
</figure>`.trim();
}
