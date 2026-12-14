export function renderDiagram(name) {
  switch (name) {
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

function lifecycleDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 880 285" role="img" aria-labelledby="diag-lifecycle-title diag-lifecycle-desc">
    <title id="diag-lifecycle-title">cowsh Freeze and Copy-on-Write Thaw Lifecycle</title>
    <desc id="diag-lifecycle-desc">One-time cowsh freeze boots ARM64 Linux and writes sparse base.mem, COWSHST6 base.state, manifest.json, and optional base.ext4. Subsequent runs map base.mem with MAP_PRIVATE, clone base.ext4 via APFS fclonefileat, restore vCPU/GIC/VirtIO state, inject CSPRNG entropy and wall-clock time, execute over virtio-vsock, and exit cleanly.</desc>
    <defs>
      <marker id="arrow-lc" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="6.5" markerHeight="6.5" orient="auto-start-reverse">
        <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" class="svg-arrow-head" />
      </marker>
    </defs>

    <!-- Band 1: Freeze -->
    <rect x="14" y="16" width="852" height="106" rx="6" class="svg-panel" />
    <text x="28" y="39" class="svg-eyebrow">PHASE 1 · ONE-TIME FREEZE (cowsh freeze — ~148 ms)</text>

    <rect x="28" y="52" width="168" height="54" rx="4" class="svg-box-accent" />
    <text x="112" y="75" text-anchor="middle" class="svg-title">1. Cold Boot Linux</text>
    <text x="112" y="93" text-anchor="middle" class="svg-mono">Image + initramfs</text>

    <line x1="196" y1="79" x2="232" y2="79" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="234" y="52" width="174" height="54" rx="4" class="svg-box" />
    <text x="321" y="75" text-anchor="middle" class="svg-title">2. Quiesce /init</text>
    <text x="321" y="93" text-anchor="middle" class="svg-mono">sync() + COWSHFRZ</text>

    <line x1="408" y1="79" x2="444" y2="79" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="446" y="52" width="194" height="54" rx="4" class="svg-box" />
    <text x="543" y="75" text-anchor="middle" class="svg-title">3. Capture Snapshot</text>
    <text x="543" y="93" text-anchor="middle" class="svg-mono">vCPU + GICv3 + VirtIO</text>

    <line x1="640" y1="79" x2="676" y2="79" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="678" y="52" width="174" height="54" rx="4" class="svg-box-strong" />
    <text x="765" y="75" text-anchor="middle" class="svg-title">4. Atomic Publish</text>
    <text x="765" y="93" text-anchor="middle" class="svg-mono">base.{mem,state,ext4}</text>

    <!-- Arrow down to Thaw -->
    <line x1="765" y1="122" x2="765" y2="148" class="svg-line-accent" marker-end="url(#arrow-lc)" />
    <text x="774" y="139" class="svg-note">Immutable baseline (SHA-256 + flock)</text>

    <!-- Band 2: CoW Thaw -->
    <rect x="14" y="150" width="852" height="120" rx="6" class="svg-panel" />
    <text x="28" y="173" class="svg-eyebrow">PHASE 2 · PER-COMMAND CoW THAW (cowsh -c "..." — 7.6 ms daemonless / 1.4 ms pooled socket)</text>

    <rect x="28" y="188" width="174" height="64" rx="4" class="svg-box-strong" />
    <text x="115" y="210" text-anchor="middle" class="svg-title">1. Zero-Copy Bind</text>
    <text x="115" y="227" text-anchor="middle" class="svg-mono">mmap(MAP_PRIVATE)</text>
    <text x="115" y="242" text-anchor="middle" class="svg-mono">fclonefileat(base.ext4)</text>

    <line x1="202" y1="220" x2="234" y2="220" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="236" y="188" width="188" height="64" rx="4" class="svg-box" />
    <text x="330" y="210" text-anchor="middle" class="svg-title">2. Restore &amp; Reseed</text>
    <text x="330" y="227" text-anchor="middle" class="svg-mono">COWSHST6 + vTimer rebase</text>
    <text x="330" y="242" text-anchor="middle" class="svg-mono">getentropy + WakePacket</text>

    <line x1="424" y1="220" x2="456" y2="220" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="458" y="188" width="194" height="64" rx="4" class="svg-box-accent" />
    <text x="555" y="210" text-anchor="middle" class="svg-title">3. Execute Single-Shot</text>
    <text x="555" y="227" text-anchor="middle" class="svg-mono">virtio-vsock stdout/stderr</text>
    <text x="555" y="242" text-anchor="middle" class="svg-mono">RNDADDENTROPY + sh</text>

    <line x1="652" y1="220" x2="684" y2="220" class="svg-line" marker-end="url(#arrow-lc)" />

    <rect x="686" y="188" width="166" height="64" rx="4" class="svg-box" />
    <text x="769" y="210" text-anchor="middle" class="svg-title">4. Destroy VM</text>
    <text x="769" y="227" text-anchor="middle" class="svg-mono">PSCI SYSTEM_OFF</text>
    <text x="769" y="242" text-anchor="middle" class="svg-mono">Dirty pages vanish</text>
  </svg>
  <figcaption>Figure 1: Separation of one-time Linux boot &amp; quiesce from per-invocation private CoW VM execution.</figcaption>
</figure>`.trim();
}

function memoryMapDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 880 340" role="img" aria-labelledby="diag-ipa-title diag-ipa-desc">
    <title id="diag-ipa-title">cowsh ARM64 Guest Physical Address (IPA) Memory Map</title>
    <desc id="diag-ipa-desc">Two-panel diagram showing Device MMIO slots from 0x0800_0000 to 0x0A01_FFFF on the left and default 128 MiB Guest RAM from 0x4000_0000 to 0x4800_0000 on the right, aligned to Apple Silicon 16 KiB host pages.</desc>

    <!-- Left Panel: MMIO Devices -->
    <rect x="14" y="16" width="420" height="308" rx="6" class="svg-panel" />
    <text x="28" y="39" class="svg-eyebrow">DEVICE MMIO WINDOWS (BELOW 0x4000_0000)</text>

    <rect x="28" y="54" width="392" height="38" rx="4" class="svg-box" />
    <text x="38" y="77" class="svg-mono-bold">0x0800_0000</text>
    <text x="146" y="77" class="svg-title">GICv3 Distributor (GICD)</text>
    <text x="410" y="77" text-anchor="end" class="svg-note">typ. 64 KiB</text>

    <rect x="28" y="100" width="392" height="38" rx="4" class="svg-box" />
    <text x="38" y="123" class="svg-mono-bold">0x080A_0000</text>
    <text x="146" y="123" class="svg-title">GICv3 Redistributor (GICR)</text>
    <text x="410" y="123" text-anchor="end" class="svg-note">128 KiB/vCPU</text>

    <rect x="28" y="146" width="392" height="38" rx="4" class="svg-box" />
    <text x="38" y="169" class="svg-mono-bold">0x0900_0000</text>
    <text x="146" y="169" class="svg-title">PL011 UART 0 (ttyAMA0)</text>
    <text x="410" y="169" text-anchor="end" class="svg-note">SPI 1 · INTID 33</text>

    <rect x="28" y="192" width="392" height="38" rx="4" class="svg-box" />
    <text x="38" y="215" class="svg-mono-bold">0x0901_0000</text>
    <text x="146" y="215" class="svg-title">PL011 UART 1 (ttyAMA1 ctrl)</text>
    <text x="410" y="215" text-anchor="end" class="svg-note">SPI 2 · INTID 34</text>

    <rect x="28" y="238" width="392" height="38" rx="4" class="svg-box-accent" />
    <text x="38" y="261" class="svg-mono-bold">0x0A00_0000</text>
    <text x="146" y="261" class="svg-title">VirtIO-MMIO Slot 0 (vsock)</text>
    <text x="410" y="261" text-anchor="end" class="svg-note">SPI 16 · INTID 48</text>

    <rect x="28" y="282" width="192" height="30" rx="4" class="svg-box-strong" />
    <text x="36" y="301" class="svg-mono">0x0A00_4000 · blk (SPI 17)</text>

    <rect x="228" y="282" width="192" height="30" rx="4" class="svg-box-dashed" />
    <text x="236" y="301" class="svg-mono">0x0A00_8000..1FFFF · Slots 2–7</text>

    <!-- Right Panel: Guest RAM -->
    <rect x="452" y="16" width="414" height="308" rx="6" class="svg-panel" />
    <text x="466" y="39" class="svg-eyebrow">GUEST RAM · DEFAULT 128 MiB (0x4000_0000–0x4800_0000)</text>

    <rect x="466" y="54" width="386" height="92" rx="4" class="svg-box-accent" />
    <text x="478" y="78" class="svg-mono-bold">0x4000_0000 + text_offset (2 MiB aligned)</text>
    <text x="478" y="99" class="svg-title">Uncompressed ARM64 Linux Image</text>
    <text x="478" y="118" class="svg-note">Magic 0x644d5241 ("ARM\\x64") · Boot PC entry</text>
    <text x="478" y="134" class="svg-note">Mapped RWX via hv_vm_map in 16 KiB host pages</text>

    <rect x="466" y="156" width="386" height="44" rx="4" class="svg-box" />
    <text x="478" y="182" class="svg-mono">Free Kernel Heap, Page Cache, &amp; Guest RAM (base.mem sparse)</text>

    <rect x="466" y="210" width="386" height="48" rx="4" class="svg-box-strong" />
    <text x="478" y="231" class="svg-mono-bold">0x4600_0000 (+ 96 MiB)</text>
    <text x="478" y="248" class="svg-note">initramfs.cpio.gz (BusyBox + static cowsh-init)</text>

    <rect x="466" y="268" width="386" height="44" rx="4" class="svg-box" />
    <text x="478" y="288" class="svg-mono-bold">0x47E0_0000 (top 2 MiB window)</text>
    <text x="478" y="303" class="svg-note">Flattened Device Tree (.dtb) · X0 on cold boot</text>
  </svg>
  <figcaption>Figure 2: Guest Physical Address (IPA) layout in crates/cowsh-vmm/src/layout.rs (16 KiB Apple Silicon page granularity).</figcaption>
</figure>`.trim();
}

function poolDiagram() {
  return `
<figure class="wiki-diagram">
  <svg viewBox="0 0 880 245" role="img" aria-labelledby="diag-pool-title diag-pool-desc">
    <title id="diag-pool-title">CWPL v4 Coordinator and One-Shot Worker Pool Dispatch</title>
    <desc id="diag-pool-desc">PoolClient sends an OP_EXEC CWPL v4 frame with 4 to 6 SCM_RIGHTS file descriptors over a Unix socket to the coordinator. The coordinator selects one ready single-use __pool-worker, forwards the descriptors plus client socket with FD_CLOEXEC, updates dispatch timestamps, sends RESP_DISPATCHED, and immediately spawns a replacement worker.</desc>
    <defs>
      <marker id="arrow-pl" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="6.5" markerHeight="6.5" orient="auto-start-reverse">
        <path d="M 0 1.5 L 8.5 5 L 0 8.5 z" class="svg-arrow-head" />
      </marker>
    </defs>

    <rect x="14" y="16" width="852" height="214" rx="6" class="svg-panel" />
    <text x="28" y="39" class="svg-eyebrow">CWPL v4 SINGLE-USE WORKER HANDOFF (pool-&lt;snapshot&gt;.sock)</text>

    <rect x="28" y="58" width="212" height="152" rx="4" class="svg-box" />
    <text x="134" y="82" text-anchor="middle" class="svg-title">PoolClient / cowsh CLI</text>
    <text x="134" y="102" text-anchor="middle" class="svg-mono">OP_EXEC + SCM_RIGHTS:</text>
    <text x="42" y="122" class="svg-mono">fds[0..2]: stdin, out, err</text>
    <text x="42" y="139" class="svg-mono">fds[3]: cancel liveness pipe</text>
    <text x="42" y="156" class="svg-mono">fds[4..5]: opt signal, resize</text>
    <text x="134" y="192" text-anchor="middle" class="svg-note">250 ms handshake deadline</text>

    <line x1="240" y1="112" x2="298" y2="112" class="svg-line" marker-end="url(#arrow-pl)" />
    <text x="269" y="104" text-anchor="middle" class="svg-note">sendmsg</text>

    <rect x="300" y="58" width="256" height="152" rx="4" class="svg-box-strong" />
    <text x="428" y="82" text-anchor="middle" class="svg-title">Coordinator (nonblocking poll)</text>
    <text x="428" y="102" text-anchor="middle" class="svg-mono">Up to 128 pending clients</text>
    <text x="314" y="124" class="svg-mono">1. Verify snapshot mtime/len</text>
    <text x="314" y="142" class="svg-mono">2. Pop Ready worker FIFO</text>
    <text x="314" y="160" class="svg-mono">3. If empty -> RESP_BUSY</text>
    <text x="314" y="178" class="svg-mono">4. Forward FDs + client sock</text>
    <text x="314" y="196" class="svg-mono">5. Spawn fresh replacement</text>

    <line x1="556" y1="100" x2="614" y2="100" class="svg-line-accent" marker-end="url(#arrow-pl)" />
    <text x="585" y="92" text-anchor="middle" class="svg-note">exec once</text>

    <rect x="616" y="56" width="234" height="82" rx="4" class="svg-box-accent" />
    <text x="733" y="78" text-anchor="middle" class="svg-title">__pool-worker (One-Shot VM)</text>
    <text x="733" y="96" text-anchor="middle" class="svg-mono">Already mapped + GIC restored</text>
    <text x="733" y="113" text-anchor="middle" class="svg-mono">Injects entropy, runs, RESP_EXIT</text>
    <text x="733" y="129" text-anchor="middle" class="svg-note">Process exits &amp; reclaims dirty pages</text>

    <line x1="556" y1="176" x2="614" y2="176" class="svg-line" marker-end="url(#arrow-pl)" />
    <text x="585" y="168" text-anchor="middle" class="svg-note">replenish</text>

    <rect x="616" y="148" width="234" height="62" rx="4" class="svg-box-dashed" />
    <text x="733" y="171" text-anchor="middle" class="svg-title">Standby Warming Worker</text>
    <text x="733" y="189" text-anchor="middle" class="svg-mono">HV VM + clonefile(base.ext4)</text>
  </svg>
  <figcaption>Figure 3: Dispatcher isolates every OP_EXEC inside a brand-new pre-warmed Hypervisor VM process; workers never run two commands.</figcaption>
</figure>`.trim();
}

function benchmarksDiagram() {
  return `
<figure class="wiki-chart">
  <div class="chart-header">
    <strong>Apple M4 Serial Execution Latency (v0.2.0, Linux 6.12.11, n=100, median)</strong>
    <span class="chart-sub">2026-12-14 · macOS 27.2.1 · 128 MiB guest RAM · pool_size=4</span>
  </div>
  <dl class="bar-chart">
    <div class="bar-row">
      <dt>Cold Boot (<code>--cold -c true</code>)</dt>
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
        <span class="bar-val">1.4 ms <small>(39.9x faster · p95 3.7 ms · 81/100 hits)</small></span>
      </dd>
    </div>
  </dl>
  <figcaption>Figure 4: Grounded from <code>benchmarks/latest-interleaved.csv</code> and <code>benchmarks/latest-interleaved.metadata.json</code>.</figcaption>
</figure>`.trim();
}
