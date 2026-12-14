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
    <span class="stat-sub">7.3x faster than cold</span>
  </div>
  <div class="stat-card stat-card-accent">
    <span class="stat-value">1.4 ms</span>
    <span class="stat-label">Pooled direct socket</span>
    <span class="stat-sub">4.1 ms pooled CLI</span>
  </div>
  <div class="stat-card">
    <span class="stat-value">55.8 ms</span>
    <span class="stat-label">Cold Linux boot</span>
    <span class="stat-sub">148 ms initial freeze</span>
  </div>
  <div class="stat-card">
    <span class="stat-value">No daemon</span>
    <span class="stat-label">Default isolation</span>
    <span class="stat-sub">MAP_PRIVATE + clonefile</span>
  </div>
</div>`.trim();
}

function lifecycleDiagram() {
  return `
<figure class="wiki-diagram" role="region" aria-label="Freeze and Copy-on-Write Thaw Lifecycle">
  <div class="arch-band">
    <p class="arch-eyebrow">1. Freeze once · <code>cowsh freeze</code> (~148 ms)</p>
    <ol class="arch-steps">
      <li class="arch-node arch-node-accent">
        <strong>1. Boot Linux</strong>
        <span><code>Image</code> + <code>initramfs</code></span>
      </li>
      <li class="arch-node">
        <strong>2. Quiesce <code>/init</code></strong>
        <span><code>sync()</code> + <code>COWSHFRZ</code></span>
      </li>
      <li class="arch-node">
        <strong>3. Save state</strong>
        <span>vCPU + GICv3 + VirtIO</span>
      </li>
      <li class="arch-node arch-node-strong">
        <strong>4. Snapshot bundle</strong>
        <span><code>base.mem</code> + <code>state</code> + <code>ext4</code></span>
      </li>
    </ol>
  </div>

  <div class="arch-connector" aria-hidden="true">
    <span>Immutable read-only baseline (SHA-256 + flock)</span>
  </div>

  <div class="arch-band">
    <p class="arch-eyebrow">2. Thaw per command · <code>cowsh -c "..."</code> (7.6 ms daemonless / 1.4 ms pooled)</p>
    <ol class="arch-steps">
      <li class="arch-node arch-node-strong">
        <strong>1. CoW attach</strong>
        <span><code>MAP_PRIVATE</code> + <code>fclonefileat</code></span>
      </li>
      <li class="arch-node">
        <strong>2. Restore &amp; reseed</strong>
        <span>vTimer + <code>getentropy</code></span>
      </li>
      <li class="arch-node arch-node-accent">
        <strong>3. Run isolated</strong>
        <span><code>virtio-vsock</code> + RNG mix</span>
      </li>
      <li class="arch-node">
        <strong>4. Vanish cleanly</strong>
        <span>Dirty RAM/disk discarded</span>
      </li>
    </ol>
  </div>
  <figcaption>Figure 1: Booting and quiescing Linux happens once at freeze time; normal commands wake privately and discard dirty pages on exit.</figcaption>
</figure>`.trim();
}

function memoryMapDiagram() {
  return `
<figure class="wiki-diagram" role="region" aria-label="ARM64 Guest Physical Address (IPA) Memory Map">
  <div class="arch-split">
    <div class="arch-col">
      <p class="arch-eyebrow">Device MMIO Windows (below RAM)</p>
      <ul class="ipa-list">
        <li><code>0x0800_0000</code><span><strong>GICv3 Distributor</strong> · typ. 64 KiB</span></li>
        <li><code>0x080A_0000</code><span><strong>GICv3 Redistributor</strong> · 128 KiB</span></li>
        <li><code>0x0900_0000</code><span><strong>PL011 UART 0</strong> · console (INTID 33)</span></li>
        <li><code>0x0901_0000</code><span><strong>PL011 UART 1</strong> · control (INTID 34)</span></li>
        <li class="ipa-highlight"><code>0x0A00_0000</code><span><strong>VirtIO Slot 0 · vsock</strong> · INTID 48</span></li>
        <li class="ipa-strong"><code>0x0A00_4000</code><span><strong>VirtIO Slot 1 · blk</strong> · INTID 49</span></li>
        <li class="ipa-strong"><code>0x0A00_8000</code><span><strong>VirtIO Slot 2 · net</strong> · INTID 50</span></li>
        <li class="ipa-dashed"><code>0x0A00_C000–1FFFF</code><span><strong>VirtIO Slots 3–7</strong> · reserved</span></li>
      </ul>
    </div>

    <div class="arch-col">
      <p class="arch-eyebrow">Guest RAM (128 MiB default · 16 KiB pages)</p>
      <ul class="ipa-list">
        <li class="ipa-highlight"><code>0x4000_0000 + offset</code><span><strong>ARM64 Linux Image</strong> · 2 MiB aligned, RWX</span></li>
        <li><code>Guest Heap</code><span><strong>Kernel &amp; page cache</strong> · sparse <code>base.mem</code></span></li>
        <li class="ipa-strong"><code>0x4600_0000</code><span><strong>initramfs.cpio.gz</strong> · BusyBox + <code>cowsh-init</code></span></li>
        <li><code>0x47E0_0000</code><span><strong>Device Tree (.dtb)</strong> · top 2 MiB, passed in <code>X0</code></span></li>
      </ul>
    </div>
  </div>
  <figcaption>Figure 2: Guest Physical Address layout defined in <code>crates/cowsh-vmm/src/layout.rs</code> (aligned to Apple Silicon 16 KiB host pages).</figcaption>
</figure>`.trim();
}

function poolDiagram() {
  return `
<figure class="wiki-diagram" role="region" aria-label="CWPL v4 Coordinator and One-Shot Worker Pool">
  <div class="arch-band">
    <p class="arch-eyebrow">CWPL v4 Unix Socket Dispatch (<code>pool-&lt;snapshot&gt;.sock</code>)</p>
    <div class="pool-flow">
      <div class="arch-node">
        <strong>Client process</strong>
        <span><code>OP_EXEC</code> + <code>SCM_RIGHTS</code> FDs</span>
        <span><code>stdin</code>, <code>stdout</code>, <code>stderr</code>, cancel/signal pipes</span>
      </div>
      <div class="arch-node arch-node-strong">
        <strong>Pool coordinator</strong>
        <span>Nonblocking <code>poll(2)</code> handshake</span>
        <span>Checks snapshot freshness; sends <code>RESP_BUSY</code> if empty</span>
      </div>
      <div class="pool-branches">
        <div class="arch-node arch-node-accent">
          <strong>One-shot worker VM</strong>
          <span>Pre-warmed RAM + GICv3 + disk clone; runs 1 command, sends <code>RESP_EXIT</code>, exits</span>
        </div>
        <div class="arch-node arch-node-dashed">
          <strong>Background replacement</strong>
          <span>Coordinator spawns fresh standby worker immediately to maintain pool size</span>
        </div>
      </div>
    </div>
  </div>
  <figcaption>Figure 3: Each dispatched command executes inside its own freshly prepared Hypervisor VM process—workers are never reused.</figcaption>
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
