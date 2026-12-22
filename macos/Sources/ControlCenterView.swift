import AppKit
import SwiftUI

@MainActor
private final class ControlCenterViewState: ObservableObject {
    @Published var selectedTab: SidebarTab = .overview
    @Published var appsSubTab: AppsSubTab = .installed
    @Published var selectedCatalogCategory: String = "All"
    @Published var poolSizes: [String: Int] = [:]

    @Published var showCustomDistroSheet = false
    @Published var customDistroUseOci = false
    @Published var newDistroPreset: DistroPreset = .ubuntu
    @Published var newDistroName = ""
    @Published var customOciImage = ""
    @Published var customRamMb: Double = 512
    @Published var customDiskMb: Double = 4096
    @Published var customCpus: Int = 2

    @Published var installManager: PackageManagerChoice = .apt
    @Published var installPackageText = ""
    @Published var installSnapshot: String = ""
    @Published var installEphemeral = false
    @Published var installNoHome = false

    @Published var shellOptionsSnapshot: String? = nil
    @Published var showShellOptionsSheet = false
    @Published var snapshotToInspect: SnapshotInfo? = nil
    @Published var appToDiagnose: LinuxAppInfo? = nil
    @Published var appDiagnosticsInitialMode: String = "doctor"
    @Published var showAddShimSheet = false
    @Published var showStartIdeSheet = false
    @Published var showAddCustomAppSheet = false

    @Published var benchIterations: Int = 20
    @Published var benchUsePool = false
    @Published var confirmFactoryReset = false

    @Published var snapshotToDelete: SnapshotInfo?
    @Published var snapshotToRepair: SnapshotInfo?
    @Published var confirmRebuildBase = false
    @Published var confirmUninstallAllApps = false
    @Published var confirmKillAllVMs = false

    @Published var logSearchText = ""
    @Published var logFilter = "All"
    @Published var expandedLogIDs: Set<UUID> = []
}

struct AppBundleIconView: View {
    let bundlePath: String?
    let isGui: Bool
    let size: CGFloat

    var body: some View {
        if let bundlePath, FileManager.default.fileExists(atPath: bundlePath) {
            Image(nsImage: NSWorkspace.shared.icon(forFile: bundlePath))
                .resizable()
                .interpolation(.high)
                .aspectRatio(contentMode: .fit)
                .frame(width: size, height: size)
        } else {
            ZStack {
                RoundedRectangle(cornerRadius: size * 0.24, style: .continuous)
                    .fill(isGui ? Color.accentColor.opacity(0.15) : Color.secondary.opacity(0.15))
                Image(systemName: isGui ? "app.fill" : "terminal.fill")
                    .font(.system(size: size * 0.5))
                    .foregroundStyle(isGui ? Color.accentColor : Color.secondary)
            }
            .frame(width: size, height: size)
        }
    }
}

struct DistroBadgeIcon: View {
    let preset: DistroPreset?
    let size: CGFloat

    init(preset: DistroPreset?, size: CGFloat) {
        self.preset = preset
        self.size = size
    }

    init(snapshotName: String, size: CGFloat) {
        self.preset = DistroPreset.badgePreset(for: snapshotName)
        self.size = size
    }

    var body: some View {
        let colors = preset?.brandColors ?? (Color(white: 0.28), Color(white: 0.16))
        let symbol = preset?.badgeSymbol ?? "terminal.fill"
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.26, style: .continuous)
                .fill(LinearGradient(colors: [colors.0, colors.1], startPoint: .topLeading, endPoint: .bottomTrailing))
                .shadow(color: colors.0.opacity(0.28), radius: 4, y: 2)
            Image(systemName: symbol)
                .font(.system(size: size * 0.48, weight: .semibold))
                .foregroundStyle(.white)
        }
        .frame(width: size, height: size)
    }
}

struct ControlCenterView: View {
    @ObservedObject var store: CowshStore
    @StateObject private var ui = ControlCenterViewState()

    var body: some View {
        NavigationSplitView {
            List(SidebarTab.allCases, selection: $ui.selectedTab) { tab in
                Label(tab.rawValue, systemImage: tab.systemImage)
                    .badge(badgeCount(for: tab))
                    .tag(tab)
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 185, ideal: 205, max: 235)
            .safeAreaInset(edge: .bottom) {
                VStack(alignment: .leading, spacing: 8) {
                    if !store.activeJobs.isEmpty {
                        Button {
                            ui.selectedTab = .diagnostics
                        } label: {
                            HStack(spacing: 7) {
                                ProgressView().controlSize(.mini)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(store.activeJobs.count == 1 ? store.activeJobs[0].title : "\(store.activeJobs.count) tasks running")
                                        .font(.caption2.weight(.semibold))
                                        .lineLimit(1)
                                    Text("Click for live log")
                                        .font(.system(size: 10))
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .padding(8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                    }

                    if store.isUpdateAvailable, let latest = store.availableUpdateVersion {
                        Button {
                            ui.selectedTab = .diagnostics
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "arrow.down.circle.fill")
                                    .foregroundStyle(.blue)
                                Text("Update \(latest)")
                                    .font(.caption2.weight(.semibold))
                                    .foregroundStyle(.blue)
                                Spacer()
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .background(Color.blue.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                    }

                    Divider()
                    HStack(spacing: 6) {
                        Circle()
                            .fill(store.cowshPath != nil ? Color.green : Color.red)
                            .frame(width: 7, height: 7)
                        Text(store.cowshPath != nil ? store.cowshVersion : "CLI Not Found")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    HStack(spacing: 12) {
                        Button {
                            store.openURL(CowshDocs.home)
                        } label: {
                            Label("Docs", systemImage: "book")
                                .font(.caption2)
                        }
                        .buttonStyle(.link)

                        Button {
                            store.openURL(CowshDocs.github)
                        } label: {
                            Label("GitHub", systemImage: "chevron.left.forwardslash.chevron.right")
                                .font(.caption2)
                        }
                        .buttonStyle(.link)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 10)
            }
        } detail: {
            ZStack(alignment: .bottom) {
                Group {
                    switch ui.selectedTab {
                    case .overview:
                        overviewTab
                    case .snapshots:
                        snapshotsTab
                    case .apps:
                        appsTab
                    case .shimsIde:
                        shimsIdeTab
                    case .powerTools:
                        ScrollView {
                            PowerToolsView(store: store)
                                .padding(20)
                        }
                    case .diagnostics:
                        diagnosticsTab
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)

                // Toast notification banner
                if let toast = store.toastMessage {
                    HStack(spacing: 8) {
                        Image(systemName: store.toastIsError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                            .foregroundStyle(store.toastIsError ? .red : .green)
                        Text(toast)
                            .font(.callout)
                            .lineLimit(2)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(.regularMaterial, in: Capsule())
                    .overlay(Capsule().strokeBorder(store.toastIsError ? Color.red.opacity(0.35) : Color.primary.opacity(0.1), lineWidth: 1))
                    .shadow(color: .black.opacity(0.16), radius: 10, y: 4)
                    .padding(.bottom, 16)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                }
            }
            .animation(.spring(response: 0.28, dampingFraction: 0.85), value: store.toastMessage)
        }
        .frame(minWidth: 940, minHeight: 620)
        .onChange(of: store.selectedTabRequest) { _, newTab in
            if let newTab {
                ui.selectedTab = newTab
                store.selectedTabRequest = nil
            }
        }
        .toolbar {
            ToolbarItemGroup(placement: .primaryAction) {
                if let job = store.activeJobs.first {
                    Button {
                        ui.selectedTab = .diagnostics
                    } label: {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text(store.activeJobs.count == 1 ? job.title : "\(store.activeJobs.count) active tasks")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.accentColor.opacity(0.1), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }

                Button {
                    store.showCommandPalette = true
                } label: {
                    Label("Quick Run (⌘K)", systemImage: "command")
                }
                .help("Open Command Palette (⌘K)")

                Button {
                    store.openURL(CowshDocs.home)
                } label: {
                    Label("Docs", systemImage: "book")
                }
                .help("Open cowsh documentation (cowsh.suhaib.in)")

                Button {
                    ui.shellOptionsSnapshot = nil
                    ui.showShellOptionsSheet = true
                } label: {
                    Label("Shell With...", systemImage: "slider.horizontal.3")
                }
                .help("Open Linux shell with custom mounts, networking, or port forwards")

                Button {
                    store.openShell()
                } label: {
                    Label("Open Shell", systemImage: "apple.terminal")
                }
                .help("Open interactive Linux shell in \(store.preferredTerminal.displayName)")

                Button {
                    Task { await store.refresh() }
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .disabled(store.isRefreshing)
                .help("Refresh Cowsh status (⌘R)")
            }
        }
        .sheet(isPresented: $ui.showCustomDistroSheet) {
            createDistroSheet
        }
        .sheet(isPresented: $store.showCommandPalette) {
            CommandPaletteView(store: store)
        }
        .sheet(isPresented: $store.showOnboardingSheet) {
            OnboardingView(store: store)
        }
        .sheet(isPresented: $ui.showShellOptionsSheet) {
            ShellOptionsSheet(store: store, snapshot: ui.shellOptionsSnapshot)
        }
        .sheet(item: $ui.snapshotToInspect) { snap in
            SnapshotInspectSheet(store: store, snapshot: snap)
        }
        .sheet(isPresented: $ui.showAddShimSheet) {
            AddShimSheet(store: store)
        }
        .sheet(isPresented: $ui.showStartIdeSheet) {
            StartIdeSessionSheet(store: store)
        }
        .sheet(isPresented: $ui.showAddCustomAppSheet) {
            AddCustomAppSheet(store: store)
        }
        .sheet(item: $ui.appToDiagnose) { app in
            AppDiagnosticsSheet(store: store, app: app, initialMode: ui.appDiagnosticsInitialMode)
        }
        .alert("Remove Snapshot?", isPresented: Binding(
            get: { ui.snapshotToDelete != nil },
            set: { if !$0 { ui.snapshotToDelete = nil } }
        )) {
            Button("Cancel", role: .cancel) { ui.snapshotToDelete = nil }
            Button("Remove", role: .destructive) {
                if let snap = ui.snapshotToDelete {
                    ui.snapshotToDelete = nil
                    Task { await store.removeSnapshot(snap.name) }
                }
            }
        } message: {
            if let snap = ui.snapshotToDelete {
                Text("This permanently deletes snapshot \"\(snap.name)\" (\(ByteFormat.file(snap.allocatedBytes)) on disk).")
            }
        }
        .alert("Uninstall All Linux Apps?", isPresented: $ui.confirmUninstallAllApps) {
            Button("Cancel", role: .cancel) {}
            Button("Uninstall All", role: .destructive) {
                Task { await store.removeAllApps() }
            }
        } message: {
            Text("This removes all \(store.apps.count) cowsh Linux app bundles from /Applications and clears their registry.")
        }
        .alert("Kill All Running Cowsh VMs?", isPresented: $ui.confirmKillAllVMs) {
            Button("Cancel", role: .cancel) {}
            Button("Kill All", role: .destructive) {
                Task { await store.killAllCowshProcesses() }
            }
        } message: {
            Text("This stops all warm pools and terminates \(store.runningProcesses.count) running cowsh process(es), releasing ~\(ByteFormat.compactMemory(store.effectiveCowshMemoryBytes)) of RAM immediately.")
        }
        .alert("Repair Snapshot?", isPresented: Binding(
            get: { ui.snapshotToRepair != nil },
            set: { if !$0 { ui.snapshotToRepair = nil } }
        )) {
            Button("Cancel", role: .cancel) { ui.snapshotToRepair = nil }
            Button(ui.snapshotToRepair?.repairActionLabel ?? "Repair", role: .destructive) {
                if let snap = ui.snapshotToRepair {
                    ui.snapshotToRepair = nil
                    Task { await store.repairSnapshot(snap) }
                }
            }
        } message: {
            if let snap = ui.snapshotToRepair {
                if snap.canAutoRebuild {
                    Text("This stops any running pool for \"\(snap.name)\" and rebuilds a clean snapshot image. Any custom files saved inside \"\(snap.name)\" will be reset.")
                } else {
                    Text("\"\(snap.name)\" is a custom snapshot and cannot be auto-rebuilt. Confirm to remove the broken snapshot directory.")
                }
            }
        }
        .alert("Rebuild Base Default Snapshot?", isPresented: $ui.confirmRebuildBase) {
            Button("Cancel", role: .cancel) {}
            Button("Rebuild Default", role: .destructive) {
                Task { await store.rebuildBaseAndDefault() }
            }
        } message: {
            Text("This stops any warm pool for default and runs `cowsh freeze default --force` to create a fresh default snapshot.")
        }
        .alert("Factory Reset Cowsh Data?", isPresented: $ui.confirmFactoryReset) {
            Button("Cancel", role: .cancel) {}
            Button("Factory Reset", role: .destructive) {
                Task { await store.factoryResetData() }
            }
        } message: {
            Text("This permanently deletes all snapshots, installed Linux app launchers, caches, and state in ~/.cowsh (the cowsh CLI binary itself is kept). This cannot be undone.")
        }
    }

    private func badgeCount(for tab: SidebarTab) -> Int {
        switch tab {
        case .overview: return store.runningProcesses.count
        case .snapshots: return store.snapshots.count
        case .apps: return store.apps.count
        case .shimsIde: return store.shims.count + store.ideSessions.count
        case .powerTools: return 0
        case .diagnostics: return store.activeJobs.count
        }
    }

    // MARK: - Tab 1: Overview

    private var overviewTab: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                if store.isUpdateAvailable, let latest = store.availableUpdateVersion {
                    HStack(spacing: 12) {
                        Image(systemName: "arrow.triangle.2.circlepath.circle.fill")
                            .font(.title3)
                            .foregroundStyle(.blue)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Cowsh \(latest) is available")
                                .font(.callout.weight(.semibold))
                            Text("You are running \(store.cowshVersion). Update in one click or view release notes.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Details") {
                            ui.selectedTab = .diagnostics
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        Button("Update Now") {
                            Task { await store.updateCowsh(refresh: false) }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(store.isJobRunning(key: "cowsh:update"))
                    }
                    .padding(12)
                    .background(Color.blue.opacity(0.09), in: RoundedRectangle(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.blue.opacity(0.25), lineWidth: 1))
                }

                if store.isDefaultSnapshotMissing || !store.brokenSnapshots.isEmpty {
                    HStack(spacing: 12) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.title3)
                            .foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(store.isDefaultSnapshotMissing
                                ? "Default snapshot pointer needs repair"
                                : "\(store.brokenSnapshots.count) snapshot(s) need repair")
                                .font(.callout.weight(.semibold))
                            Text(store.isDefaultSnapshotMissing
                                ? "Default snapshot \"\(store.defaultSnapshot)\" is missing on disk."
                                : "Broken: \(store.brokenSnapshots.map(\.name).joined(separator: ", "))")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        if store.isDefaultSnapshotMissing {
                            Button("Reset Default") {
                                Task { await store.resetDefaultSnapshot() }
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(.orange)
                            .controlSize(.small)
                        } else {
                            Button("Fix in Snapshots") {
                                ui.selectedTab = .snapshots
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(.orange)
                            .controlSize(.small)
                        }
                    }
                    .padding(12)
                    .background(Color.orange.opacity(0.11), in: RoundedRectangle(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.orange.opacity(0.3), lineWidth: 1))
                }

                LazyVGrid(columns: [GridItem(.adaptive(minimum: 200), spacing: 12)], spacing: 12) {
                    LiveMetricCard(
                        title: "Cowsh CPU (% of Mac)",
                        value: String(format: "%.1f%%", store.cowshMacCpuPercent),
                        detail: store.runningProcesses.isEmpty
                            ? "Idle · 0.0 / \(store.hostCoreCount) cores"
                            : String(format: "%.1f / %d cores · %d proc", store.totalCowshCoresUsed, store.hostCoreCount, store.runningProcesses.count),
                        icon: "cpu",
                        tint: store.cowshMacCpuPercent > 25 ? .orange : .green,
                        sparkValues: store.perfHistory.map(\.cpuPercent),
                        sparkMax: max(25.0, store.perfHistory.map(\.cpuPercent).max() ?? 25.0)
                    )

                    LiveMetricCard(
                        title: "Cowsh Memory (RAM)",
                        value: ByteFormat.compactMemory(store.effectiveCowshMemoryBytes),
                        detail: "\(String(format: "%.1f%%", store.cowshMemorySharePercent)) of \(ByteFormat.compactMemory(store.hostMemory.totalBytes)) Mac RAM",
                        icon: "memorychip",
                        tint: store.effectiveCowshMemoryBytes > 0 ? .blue : .secondary,
                        sparkValues: store.perfHistory.map { Double($0.ramBytes) / (1024.0 * 1024.0) },
                        sparkMax: max(256.0, (store.perfHistory.map { Double($0.ramBytes) / (1024.0 * 1024.0) }.max() ?? 256.0))
                    )

                    StatCard(
                        title: "APFS Disk Footprint",
                        value: ByteFormat.file(store.storage.totalAllocatedBytes),
                        detail: "Logical \(ByteFormat.file(store.storage.snapshotsLogicalBytes)) · \(ByteFormat.file(store.storage.reclaimableBytes)) reclaimable",
                        icon: "internaldrive",
                        tint: .indigo
                    )

                    StatCard(
                        title: "Environment",
                        value: "\(store.snapshots.count) distros · \(store.apps.count) apps",
                        detail: store.activePoolCount > 0
                            ? "\(store.totalReadyWorkers) warm workers ready"
                            : "Default: \(store.defaultSnapshot)",
                        icon: "shippingbox.fill",
                        tint: .purple
                    )
                }

                // Memory & Disk Controls
                CardContainer(title: "Memory Release & Disk Cleanup", icon: "wand.and.stars") {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(spacing: 10) {
                            Button {
                                Task { await store.cleanMemory() }
                            } label: {
                                Label("Release Pool Memory", systemImage: "memorychip")
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(store.activePoolCount == 0)

                            Button {
                                Task { await store.cleanDisk() }
                            } label: {
                                if store.isJobRunning(key: "cleanup:disk") {
                                    HStack(spacing: 6) {
                                        ProgressView().controlSize(.small)
                                        Text("Pruning...")
                                    }
                                } else {
                                    Label("Prune Cache & Temp (\(ByteFormat.file(store.storage.reclaimableBytes)))", systemImage: "trash")
                                }
                            }
                            .buttonStyle(.bordered)
                            .disabled(store.isJobRunning(key: "cleanup:disk"))

                            Button {
                                Task { await store.cleanAll() }
                            } label: {
                                Label("Full Cleanup", systemImage: "sparkles")
                            }
                            .buttonStyle(.bordered)

                            Button(role: .destructive) {
                                ui.confirmKillAllVMs = true
                            } label: {
                                Label("Kill All VMs", systemImage: "bolt.slash.fill")
                            }
                            .buttonStyle(.bordered)
                            .disabled(store.runningProcesses.isEmpty && store.activePoolCount == 0)

                            Spacer()

                            Button {
                                store.revealStoreInFinder()
                            } label: {
                                Label("~/.cowsh", systemImage: "folder")
                            }
                            .buttonStyle(.borderless)
                        }

                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 8) {
                                Text("Mac CPU")
                                    .font(.caption2.weight(.medium))
                                    .foregroundStyle(.secondary)
                                    .frame(width: 56, alignment: .leading)
                                ProgressView(value: min(1.0, store.cowshMacCpuPercent / 100.0))
                                    .frame(maxWidth: 180)
                                Text(String(format: "Cowsh: %.1f%% of Mac (%.1f / %d cores)", store.cowshMacCpuPercent, store.totalCowshCoresUsed, store.hostCoreCount))
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }

                            if store.hostMemory.totalBytes > 0 {
                                let hostRatio = min(1.0, Double(store.hostMemory.usedBytes) / Double(store.hostMemory.totalBytes))
                                HStack(spacing: 8) {
                                    Text("Mac RAM")
                                        .font(.caption2.weight(.medium))
                                        .foregroundStyle(.secondary)
                                        .frame(width: 56, alignment: .leading)
                                    ProgressView(value: hostRatio)
                                        .frame(maxWidth: 180)
                                    Text("\(ByteFormat.compactMemory(store.hostMemory.usedBytes)) / \(ByteFormat.compactMemory(store.hostMemory.totalBytes)) used · Cowsh: \(ByteFormat.compactMemory(store.effectiveCowshMemoryBytes)) (\(String(format: "%.1f%%", store.cowshMemorySharePercent)))")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }

                // Live Processes
                CardContainer(
                    title: "Live Cowsh Processes",
                    icon: "waveform.path.ecg",
                    trailing: AnyView(Text("Live · \(Int(store.telemetryIntervalSeconds))s").font(.caption2).foregroundStyle(.tertiary))
                ) {
                    if store.runningProcesses.isEmpty {
                        HStack(spacing: 8) {
                            Image(systemName: "checkmark.seal.fill")
                                .foregroundStyle(.green)
                            Text("All quiet. 0% CPU and 0 MB RAM occupied by cowsh.")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 4)
                    } else {
                        VStack(spacing: 8) {
                            ForEach(store.runningProcesses) { proc in
                                HStack(spacing: 10) {
                                    Image(systemName: proc.role.systemImage)
                                        .foregroundStyle(.tint)
                                        .frame(width: 18)

                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack(spacing: 6) {
                                            Text(proc.summary)
                                                .font(.callout.weight(.semibold))
                                            Text(proc.role.rawValue)
                                                .font(.caption2)
                                                .padding(.horizontal, 6)
                                                .padding(.vertical, 1)
                                                .background(Color.primary.opacity(0.07), in: Capsule())
                                            Text("PID \(proc.pid)")
                                                .font(.caption2.monospacedDigit())
                                                .foregroundStyle(.tertiary)
                                        }
                                        Text(proc.commandLine)
                                            .font(.caption2.monospaced())
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                    }

                                    Spacer()

                                    VStack(alignment: .trailing, spacing: 2) {
                                        let macPct = proc.macCpuPercent(hostCores: store.hostCoreCount)
                                        Text("\(ByteFormat.compactMemory(proc.rssBytes)) · \(String(format: "%.1f", proc.coresUsed)) cores (\(String(format: "%.1f%%", macPct)) Mac)")
                                            .font(.caption.monospacedDigit().weight(.medium))
                                        Text("Up \(proc.elapsed)")
                                            .font(.caption2)
                                            .foregroundStyle(.tertiary)
                                    }

                                    Button(role: .destructive) {
                                        Task { await store.killProcess(proc, force: false) }
                                    } label: {
                                        Label("Kill", systemImage: "xmark.circle")
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                }
                                .padding(.vertical, 2)

                                if proc.id != store.runningProcesses.last?.id {
                                    Divider()
                                }
                            }
                        }
                    }
                }

                // Warm Pools
                CardContainer(
                    title: "Warm Pools (Sub-3ms Thaw)",
                    icon: "bolt.fill",
                    trailing: AnyView(
                        Button("Docs") { store.openURL(CowshDocs.workerPool) }
                            .buttonStyle(.link)
                            .font(.caption)
                    )
                ) {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(alignment: .top, spacing: 10) {
                            Image(systemName: "info.circle.fill")
                                .foregroundStyle(.tint)
                                .padding(.top, 1)
                            VStack(alignment: .leading, spacing: 3) {
                                Text("Keeps pre-thawed Linux VMs parked in RAM so cowsh commands run in ~3 ms instead of ~13 ms. Once started, CLI commands and scripts use the pool automatically.")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                Text("Workers = parallel instant VMs to keep ready (~20-40 MB RAM each; 2 is a good default). Ready = idle VMs waiting, Busy = running now, Served = commands handled by the pool. Stop anytime to free RAM.")
                                    .font(.caption2)
                                    .foregroundStyle(.tertiary)
                            }
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.accentColor.opacity(0.07), in: RoundedRectangle(cornerRadius: 8))

                        if store.snapshots.isEmpty {
                            Text("No snapshots found yet. Add a Linux distro in the Snapshots tab.")
                                .foregroundStyle(.secondary)
                        } else {
                            VStack(spacing: 10) {
                                ForEach(store.snapshots) { snap in
                                    let poolBusy = store.isJobRunning(key: "pool:\(snap.name)")
                                    HStack(spacing: 12) {
                                        DistroBadgeIcon(preset: snap.badgePreset, size: 30)

                                        VStack(alignment: .leading, spacing: 2) {
                                            HStack(spacing: 6) {
                                                Text(snap.name)
                                                    .font(.headline)
                                                if snap.isDefault {
                                                    PillTag(text: "default", tint: .accentColor)
                                                }
                                                if snap.poolStatus?.running == true {
                                                    PillTag(text: "running", tint: .green)
                                                }
                                            }
                                            if let pool = snap.poolStatus, pool.running {
                                                Text("\(pool.ready)/\(pool.targetSize) workers ready · \(pool.busy) busy · \(pool.hits) served · \(ByteFormat.memory(pool.totalPhysBytes)) RAM")
                                                    .font(.caption)
                                                    .foregroundStyle(.secondary)
                                            } else {
                                                Text("Stopped · 0 MB RAM · commands cold-thaw in ~13 ms")
                                                    .font(.caption)
                                                    .foregroundStyle(.secondary)
                                            }
                                        }

                                        Spacer()

                                        if poolBusy {
                                            ProgressView().controlSize(.small)
                                        } else if snap.poolStatus?.running == true {
                                            Button("Stop Pool") {
                                                Task { await store.stopPool(snapshot: snap.name) }
                                            }
                                            .buttonStyle(.bordered)
                                            .help("Stop warm workers for \(snap.name) and release their RAM")
                                        } else {
                                            let binding = Binding<Int>(
                                                get: { ui.poolSizes[snap.name] ?? store.defaultPoolSize },
                                                set: { ui.poolSizes[snap.name] = $0 }
                                            )
                                            Stepper(
                                                "\(binding.wrappedValue) \(binding.wrappedValue == 1 ? "worker" : "workers")",
                                                value: binding,
                                                in: 1...8
                                            )
                                            .frame(width: 118)
                                            .font(.caption)
                                            .help("Number of pre-thawed VMs to keep ready in RAM for parallel commands")

                                            Button("Start Pool") {
                                                Task { await store.startPool(snapshot: snap.name, size: binding.wrappedValue) }
                                            }
                                            .buttonStyle(.borderedProminent)
                                            .help("Start \(binding.wrappedValue) warm worker(s) for \(snap.name) (sub-3 ms command latency)")
                                        }
                                    }

                                    if snap.id != store.snapshots.last?.id {
                                        Divider()
                                    }
                                }
                            }
                        }
                    }
                }
            }
            .padding(20)
        }
    }

    // MARK: - Tab 2: Snapshots & Distros (Distro Icons + Visual Cards)

    private var snapshotsTab: some View {
        let verifyingAll = store.isJobRunning(key: "snap:verify:all")

        return ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Snapshots & Distros")
                            .font(.title2.weight(.semibold))
                        Text("Instant Copy-on-Write ARM64 Linux environments stored in ~/.cowsh/snapshots.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Distro Docs") {
                        store.openURL(CowshDocs.distros)
                    }
                    .buttonStyle(.link)
                    .font(.callout)

                    Button {
                        Task { await store.verifyAllSnapshots() }
                    } label: {
                        if verifyingAll {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Verifying...")
                            }
                        } else {
                            Label("Verify All", systemImage: "checkmark.shield")
                        }
                    }
                    .buttonStyle(.bordered)
                    .disabled(verifyingAll || store.snapshots.isEmpty)

                    Button {
                        ui.customDistroUseOci = false
                        ui.customOciImage = ""
                        ui.newDistroName = ""
                        ui.showCustomDistroSheet = true
                    } label: {
                        Label("Custom Snapshot", systemImage: "plus")
                    }
                    .buttonStyle(.bordered)
                }

                if store.isDefaultSnapshotMissing {
                    HStack(spacing: 12) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.title3)
                            .foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Default snapshot \"\(store.defaultSnapshot)\" is missing")
                                .font(.callout.weight(.semibold))
                            Text("Running `cowsh` without `-d` will fail until you reset the default pointer or pick another snapshot.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Reset Default") {
                            Task { await store.resetDefaultSnapshot() }
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                        .controlSize(.small)
                    }
                    .padding(12)
                    .background(Color.orange.opacity(0.11), in: RoundedRectangle(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.orange.opacity(0.3), lineWidth: 1))
                }

                // Installed Snapshots
                if !store.snapshots.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Your Snapshots (\(store.snapshots.count))")
                            .font(.headline)

                        ForEach(store.snapshots) { snap in
                            let health = store.effectiveHealth(for: snap)
                            let isRepairing = store.isJobRunning(key: "snap:repair:\(snap.name)")
                            let isVerifying = health.isChecking || store.isJobRunning(key: "snap:verify:\(snap.name)")

                            VStack(alignment: .leading, spacing: 10) {
                                HStack(spacing: 14) {
                                    DistroBadgeIcon(preset: snap.badgePreset, size: 42)

                                    VStack(alignment: .leading, spacing: 4) {
                                        HStack(spacing: 6) {
                                            Text(snap.name)
                                                .font(.headline)
                                            if snap.isDefault {
                                                PillTag(text: "DEFAULT", tint: .accentColor)
                                            }
                                            if snap.poolStatus?.running == true {
                                                PillTag(text: "WARM POOL", tint: .green)
                                            }
                                            if health.isHealthy {
                                                PillTag(text: "VERIFIED", tint: .green)
                                            } else if health.isBroken {
                                                PillTag(text: "BROKEN", tint: .red)
                                            } else if isVerifying {
                                                ProgressView().controlSize(.mini)
                                            }
                                        }
                                        Text("APFS Disk: \(ByteFormat.file(snap.allocatedBytes)) (logical \(ByteFormat.file(snap.diskLogicalBytes))) · VM RAM: \(ByteFormat.memory(snap.ramBytes)) · \(snap.vcpuCount) vCPU")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .lineLimit(2)
                                    }

                                    Spacer(minLength: 8)

                                    HStack(spacing: 6) {
                                        if health.isBroken {
                                            Button {
                                                ui.snapshotToRepair = snap
                                            } label: {
                                                if isRepairing {
                                                    HStack(spacing: 5) {
                                                        ProgressView().controlSize(.mini)
                                                        Text("Fixing...")
                                                    }
                                                } else {
                                                    Label("Fix", systemImage: "wrench.and.screwdriver.fill")
                                                }
                                            }
                                            .buttonStyle(.borderedProminent)
                                            .tint(.orange)
                                            .controlSize(.small)
                                            .disabled(isRepairing)
                                        } else {
                                            Button {
                                                store.openShell(snapshot: snap.name)
                                            } label: {
                                                Label("Shell", systemImage: "apple.terminal")
                                            }
                                            .buttonStyle(.borderedProminent)
                                            .controlSize(.small)

                                            Button {
                                                ui.shellOptionsSnapshot = snap.name
                                                ui.showShellOptionsSheet = true
                                            } label: {
                                                Image(systemName: "slider.horizontal.3")
                                            }
                                            .buttonStyle(.bordered)
                                            .controlSize(.small)
                                            .help("Open shell with custom mounts, networking, or port forwards")
                                        }

                                        Button {
                                            ui.snapshotToInspect = snap
                                        } label: {
                                            Label("Inspect", systemImage: "info.circle")
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                        .help("Inspect, branch, resize disk, or manage kept clones")

                                        if !snap.isDefault && !health.isBroken {
                                            Button("Set Default") {
                                                Task { await store.setDefaultSnapshot(snap.name) }
                                            }
                                            .buttonStyle(.bordered)
                                            .controlSize(.small)
                                        }

                                        Button("Verify") {
                                            Task { await store.verifySnapshot(snap.name) }
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                        .disabled(isVerifying || isRepairing)

                                        if snap.canAutoRebuild && !health.isBroken {
                                            Button {
                                                ui.snapshotToRepair = snap
                                            } label: {
                                                if isRepairing {
                                                    ProgressView().controlSize(.mini)
                                                } else {
                                                    Image(systemName: "arrow.counterclockwise")
                                                }
                                            }
                                            .buttonStyle(.bordered)
                                            .controlSize(.small)
                                            .disabled(isRepairing)
                                            .help("Rebuild a clean \(snap.name) snapshot")
                                        }

                                        Button(role: .destructive) {
                                            ui.snapshotToDelete = snap
                                        } label: {
                                            Image(systemName: "trash")
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                        .help("Delete snapshot")
                                    }
                                    .fixedSize(horizontal: true, vertical: false)
                                }

                                if let reason = health.reason {
                                    HStack(spacing: 8) {
                                        Image(systemName: "exclamationmark.octagon.fill")
                                            .foregroundStyle(.red)
                                            .font(.caption)
                                        Text(reason)
                                            .font(.caption)
                                            .foregroundStyle(.red)
                                            .lineLimit(2)
                                        Spacer()
                                        Text(snap.canAutoRebuild ? "Click Fix to rebuild cleanly" : "Custom snapshot: delete & recreate")
                                            .font(.caption2)
                                            .foregroundStyle(.secondary)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 7)
                                    .background(Color.red.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                                }
                            }
                            .padding(14)
                            .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .strokeBorder(health.isBroken ? Color.red.opacity(0.4) : Color.primary.opacity(0.07), lineWidth: 1)
                            )
                        }
                    }
                }

                // Add a Linux Distro Card Gallery
                VStack(alignment: .leading, spacing: 10) {
                    Text("Add a Linux Distro")
                        .font(.headline)
                    Text("One-click pulls the official ARM64 rootfs, boots once, and freezes an instant-thaw snapshot.")
                        .font(.caption)
                        .foregroundStyle(.secondary)

                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 250), spacing: 12)], spacing: 12) {
                        ForEach(DistroPreset.allCases) { preset in
                            let alreadyExists = store.snapshots.contains(where: { $0.name.caseInsensitiveCompare(preset.rawValue) == .orderedSame })
                            let isCreating = store.isJobRunning(key: "distro:\(preset.rawValue)")

                            VStack(alignment: .leading, spacing: 12) {
                                HStack(spacing: 12) {
                                    DistroBadgeIcon(preset: preset, size: 40)
                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack(spacing: 6) {
                                            Text(preset.displayName)
                                                .font(.headline)
                                            PillTag(text: preset.packageManagerLabel, tint: .secondary)
                                        }
                                        Text(preset.tagline)
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .lineLimit(2)
                                    }
                                }

                                Spacer(minLength: 0)

                                HStack {
                                    if isCreating {
                                        HStack(spacing: 6) {
                                            ProgressView().controlSize(.small)
                                            Text("Creating snapshot...")
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                    } else if alreadyExists {
                                        Label("Installed", systemImage: "checkmark.circle.fill")
                                            .font(.caption.weight(.medium))
                                            .foregroundStyle(.green)
                                        Spacer()
                                        Button("Add Copy") {
                                            ui.customDistroUseOci = false
                                            ui.customOciImage = ""
                                            ui.newDistroPreset = preset
                                            ui.newDistroName = "\(preset.rawValue)-2"
                                            ui.showCustomDistroSheet = true
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                    } else {
                                        Spacer()
                                        Button {
                                            Task { await store.createDistro(distro: preset) }
                                        } label: {
                                            Label("Add \(preset.displayName)", systemImage: "plus.circle.fill")
                                        }
                                        .buttonStyle(.borderedProminent)
                                        .controlSize(.small)
                                    }
                                }
                            }
                            .padding(14)
                            .frame(maxWidth: .infinity, minHeight: 112, alignment: .topLeading)
                            .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
                        }
                    }
                }
            }
            .padding(20)
        }
    }

    private var createDistroSheet: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                DistroBadgeIcon(preset: ui.customDistroUseOci ? nil : ui.newDistroPreset, size: 38)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Create Custom Snapshot")
                        .font(.title3.weight(.semibold))
                    Text(ui.customDistroUseOci ? "Pull any linux/arm64 OCI image from Docker Hub, GHCR, or Quay" : ui.newDistroPreset.tagline)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Picker("Source", selection: $ui.customDistroUseOci) {
                Text("Built-in Distro").tag(false)
                Text("Custom OCI Image").tag(true)
            }
            .pickerStyle(.segmented)

            if ui.customDistroUseOci {
                VStack(alignment: .leading, spacing: 8) {
                    TextField("OCI image (e.g. ubuntu:22.04, debian:testing, python:3.12-slim)", text: $ui.customOciImage)
                        .textFieldStyle(.roundedBorder)
                    TextField("Snapshot name (e.g. ubuntu22, py312)", text: $ui.newDistroName)
                        .textFieldStyle(.roundedBorder)
                    Text("Any public or authenticated linux/arm64 container image works.")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            } else {
                Picker("Distribution", selection: $ui.newDistroPreset) {
                    ForEach(DistroPreset.allCases) { preset in
                        Text("\(preset.displayName) (\(preset.packageManagerLabel))").tag(preset)
                    }
                }

                TextField("Snapshot name (defaults to \(ui.newDistroPreset.rawValue))", text: $ui.newDistroName)
                    .textFieldStyle(.roundedBorder)
            }

            Divider()

            VStack(alignment: .leading, spacing: 10) {
                Text("VM Resources")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)

                HStack {
                    Text("RAM: \(Int(ui.customRamMb)) MB")
                        .font(.caption.monospacedDigit())
                        .frame(width: 110, alignment: .leading)
                    Slider(value: $ui.customRamMb, in: 256...8192, step: 256)
                }

                HStack {
                    Text("Disk: \(Int(ui.customDiskMb)) MB")
                        .font(.caption.monospacedDigit())
                        .frame(width: 110, alignment: .leading)
                    Slider(value: $ui.customDiskMb, in: 1024...32768, step: 1024)
                }

                Stepper("vCPUs: \(ui.customCpus)", value: $ui.customCpus, in: 1...8)
                    .font(.caption)
            }

            HStack {
                Spacer()
                Button("Cancel") {
                    ui.showCustomDistroSheet = false
                }
                .keyboardShortcut(.cancelAction)

                Button("Create") {
                    let useOci = ui.customDistroUseOci
                    let preset = ui.newDistroPreset
                    let name = ui.newDistroName
                    let oci = ui.customOciImage
                    let ram = Int(ui.customRamMb)
                    let disk = Int(ui.customDiskMb)
                    let cpus = ui.customCpus
                    ui.showCustomDistroSheet = false
                    if useOci {
                        Task { await store.createCustomOciSnapshot(name: name, imageRef: oci, memoryMb: ram, diskSizeMb: disk, cpus: cpus) }
                    } else {
                        Task { await store.createDistro(distro: preset, customName: name, memoryMb: ram, diskSizeMb: disk, cpus: cpus) }
                    }
                }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(ui.customDistroUseOci && (ui.customOciImage.trimmingCharacters(in: .whitespaces).isEmpty || ui.newDistroName.trimmingCharacters(in: .whitespaces).isEmpty))
            }
        }
        .padding(20)
        .frame(width: 480)
    }

    // MARK: - Tab 3: Linux Apps (Clean Two-Subtab Store + Installed Experience)

    private var appsTab: some View {
        VStack(spacing: 0) {
            // Top bar with segmented picker
            HStack(spacing: 12) {
                Picker("View", selection: $ui.appsSubTab) {
                    Text("Installed (\(store.apps.count))").tag(AppsSubTab.installed)
                    Text("Discover & Search").tag(AppsSubTab.discover)
                }
                .pickerStyle(.segmented)
                .frame(width: 280)

                Spacer()

                Button("Apps Docs") {
                    store.openURL(CowshDocs.linuxApps)
                }
                .buttonStyle(.link)
                .font(.callout)

                Button {
                    ui.showAddCustomAppSheet = true
                } label: {
                    Label("Add Custom App", systemImage: "plus")
                }
                .buttonStyle(.bordered)

                Button {
                    Task { await store.syncApps() }
                } label: {
                    if store.isJobRunning(key: "app:sync") {
                        ProgressView().controlSize(.small)
                    } else {
                        Label("Sync", systemImage: "arrow.triangle.2.circlepath")
                    }
                }
                .buttonStyle(.bordered)
                .disabled(store.isJobRunning(key: "app:sync"))

                if !store.apps.isEmpty {
                    Button(role: .destructive) {
                        ui.confirmUninstallAllApps = true
                    } label: {
                        Label("Uninstall All", systemImage: "trash")
                    }
                    .buttonStyle(.bordered)
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)

            // Non-blocking active installs banner
            let activeInstalls = store.activeJobs.filter { $0.kind == .install }
            if !activeInstalls.isEmpty {
                HStack(spacing: 10) {
                    ProgressView().controlSize(.small)
                    Text(activeInstalls.map(\.title).joined(separator: " · "))
                        .font(.caption.weight(.medium))
                        .lineLimit(1)
                    Spacer()
                    Button("View Log") {
                        ui.selectedTab = .diagnostics
                    }
                    .buttonStyle(.link)
                    .font(.caption)
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 8)
                .background(Color.accentColor.opacity(0.09))
            }

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if ui.appsSubTab == .installed {
                        installedAppsSection
                    } else {
                        discoverAppsSection
                    }
                }
                .padding(20)
            }
        }
    }

    @ViewBuilder
    private var installedAppsSection: some View {
        if store.apps.isEmpty {
            VStack(spacing: 14) {
                Image(systemName: "square.grid.2x2")
                    .font(.system(size: 38))
                    .foregroundStyle(.secondary)
                Text("No Linux Apps Installed Yet")
                    .font(.title3.weight(.semibold))
                Text("Browse the Discover tab to install ARM64 Linux GUI apps into /Applications in one click.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                Button {
                    ui.appsSubTab = .discover
                } label: {
                    Label("Browse Linux Apps", systemImage: "sparkles")
                }
                .buttonStyle(.borderedProminent)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 60)
        } else {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 340), spacing: 12)], spacing: 12) {
                ForEach(store.apps) { app in
                    let runningProc = store.runningProcess(for: app)
                    let isRemoving = store.isJobRunning(key: "app:rm:\(app.slug)")

                    HStack(spacing: 14) {
                        AppBundleIconView(bundlePath: app.bundlePath, isGui: app.isGui, size: 46)

                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(app.name)
                                    .font(.headline)
                                    .lineLimit(1)
                                PillTag(text: app.snapshot, tint: .secondary)
                                if runningProc != nil {
                                    PillTag(text: "Running", tint: .green)
                                }
                            }
                            Text(app.comment.isEmpty ? app.exec : app.comment)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)

                            HStack(spacing: 6) {
                                if let proc = runningProc {
                                    Button(role: .destructive) {
                                        Task { await store.killProcess(proc) }
                                    } label: {
                                        Label("Stop (\(ByteFormat.compactMemory(proc.rssBytes)))", systemImage: "stop.fill")
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                } else {
                                    Button {
                                        Task { await store.launchApp(app) }
                                    } label: {
                                        Label("Open", systemImage: "play.fill")
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .controlSize(.small)
                                }

                                Menu {
                                    Button {
                                        Task { await store.launchApp(app, extraArgs: ["--x11"]) }
                                    } label: {
                                        Label("Launch with X11 (Xwayland)", systemImage: "display")
                                    }
                                    Button {
                                        Task { await store.launchApp(app, extraArgs: ["--no-sandbox"]) }
                                    } label: {
                                        Label("Launch with --no-sandbox", systemImage: "shield.slash")
                                    }
                                    Button {
                                        Task { await store.launchApp(app, extraArgs: ["--x11", "--software-gl"]) }
                                    } label: {
                                        Label("Launch with X11 + Software GL", systemImage: "cpu")
                                    }
                                    Divider()
                                    Button {
                                        ui.appDiagnosticsInitialMode = "doctor"
                                        ui.appToDiagnose = app
                                    } label: {
                                        Label("Diagnose App…", systemImage: "stethoscope")
                                    }
                                    Button {
                                        ui.appDiagnosticsInitialMode = "logs"
                                        ui.appToDiagnose = app
                                    } label: {
                                        Label("View Launch Log…", systemImage: "doc.text.magnifyingglass")
                                    }
                                    Button {
                                        Task { await store.repairApp(app) }
                                    } label: {
                                        Label("Repair GUI Runtime", systemImage: "wrench.and.screwdriver")
                                    }
                                    Divider()
                                    Button {
                                        Task { await store.resetApp(app.slug) }
                                    } label: {
                                        Label("Reset Saved State", systemImage: "arrow.counterclockwise")
                                    }
                                } label: {
                                    Image(systemName: "ellipsis.circle")
                                }
                                .menuStyle(.borderedButton)
                                .controlSize(.small)
                                .fixedSize()
                                .help("Launch options, diagnostics, logs & repair for \(app.name)")

                                Button(role: .destructive) {
                                    Task { await store.removeApp(app.slug) }
                                } label: {
                                    if isRemoving {
                                        ProgressView().controlSize(.mini)
                                    } else {
                                        Image(systemName: "trash")
                                    }
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)
                                .disabled(isRemoving)
                                .help("Uninstall \(app.name)")
                            }
                            .padding(.top, 4)
                        }

                        Spacer(minLength: 0)
                    }
                    .padding(14)
                    .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
                }
            }
        }
    }

    @ViewBuilder
    private var discoverAppsSection: some View {
        // Unified Search + Pre-flight Card
        CardContainer(title: "Search & Compatibility Check", icon: "magnifyingglass") {
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    Picker("Manager", selection: $ui.installManager) {
                        ForEach(PackageManagerChoice.allCases) { mgr in
                            Text(mgr.displayName).tag(mgr)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 86)

                    TextField("Search packages or test compatibility (e.g. gimp, mpv, steam...)", text: $ui.installPackageText)
                        .textFieldStyle(.roundedBorder)
                        .onSubmit { triggerSearchAndCheck() }

                    Picker("Snapshot", selection: $ui.installSnapshot) {
                        Text("Default (\(store.defaultSnapshot))").tag("")
                        ForEach(store.snapshots) { snap in
                            Text(snap.name).tag(snap.name)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 138)

                    Button {
                        triggerPreflightCheck()
                    } label: {
                        if store.isCheckingPreflight {
                            ProgressView().controlSize(.small)
                        } else {
                            Label("Check", systemImage: "checkmark.shield")
                        }
                    }
                    .buttonStyle(.bordered)
                    .disabled(ui.installPackageText.trimmingCharacters(in: .whitespaces).isEmpty || store.isCheckingPreflight)

                    Button {
                        triggerSearchAndCheck()
                    } label: {
                        if store.isSearchingPackages {
                            ProgressView().controlSize(.small)
                        } else {
                            Label("Search", systemImage: "magnifyingglass")
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(ui.installPackageText.trimmingCharacters(in: .whitespaces).isEmpty || store.isSearchingPackages)
                }

                HStack(spacing: 16) {
                    Toggle("Ephemeral (--ephemeral)", isOn: $ui.installEphemeral)
                        .toggleStyle(.checkbox)
                        .font(.caption)
                        .help("Discard app state changes every time the app exits")
                    Toggle("Isolate macOS Home (--no-home)", isOn: $ui.installNoHome)
                        .toggleStyle(.checkbox)
                        .font(.caption)
                        .help("Do not mount your macOS home folder inside the app VM")
                    Spacer()
                }

                if let status = store.preflightStatus {
                    preflightBanner(status)
                }

                if let searchError = store.searchError {
                    HStack(spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                        Text(searchError)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                } else if !store.isSearchingPackages && !store.lastSearchQuery.isEmpty && store.searchResults.isEmpty {
                    Text("No \(ui.installManager.rawValue) packages matching '\(store.lastSearchQuery)' found.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 4)
                }

                if !store.searchResults.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("Repo Results (\(store.searchResults.count))")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.secondary)
                            Spacer()
                            Button("Clear") {
                                store.searchResults = []
                                store.lastSearchQuery = ""
                                store.searchError = nil
                            }
                            .buttonStyle(.borderless)
                            .font(.caption)
                        }

                        ForEach(store.searchResults.prefix(12)) { item in
                            let installing = store.isJobRunning(key: "install:\(item.name.lowercased())")
                            HStack(spacing: 10) {
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(item.name)
                                        .font(.system(.callout, design: .monospaced).weight(.semibold))
                                    Text(item.summary)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                }
                                Spacer()
                                Button("Check") {
                                    ui.installPackageText = item.name
                                    triggerPreflightCheck()
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)

                                if item.isInstalled {
                                    PillTag(text: "Installed", tint: .green)
                                } else if installing {
                                    HStack(spacing: 5) {
                                        ProgressView().controlSize(.mini)
                                        Text("Installing")
                                            .font(.caption2)
                                            .foregroundStyle(.secondary)
                                    }
                                } else {
                                    Button("Install") {
                                        triggerInstall(packageName: item.name, manager: item.manager)
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .controlSize(.small)
                                }
                            }
                            .padding(.vertical, 6)
                            .padding(.horizontal, 10)
                            .background(Color.primary.opacity(0.03), in: RoundedRectangle(cornerRadius: 8))
                        }
                    }
                }
            }
        }

        // Category filter pills + Curated Catalog
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Featured ARM64 Apps")
                    .font(.headline)
                Spacer()
                HStack(spacing: 6) {
                    ForEach(AppCatalog.categories, id: \.self) { cat in
                        Button(cat) {
                            ui.selectedCatalogCategory = cat
                        }
                        .buttonStyle(.plain)
                        .font(.caption.weight(ui.selectedCatalogCategory == cat ? .semibold : .regular))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4)
                        .background(
                            ui.selectedCatalogCategory == cat ? Color.accentColor.opacity(0.18) : Color.primary.opacity(0.05),
                            in: Capsule()
                        )
                        .foregroundStyle(ui.selectedCatalogCategory == cat ? Color.accentColor : Color.secondary)
                    }
                }
            }

            let filtered = AppCatalog.featured.filter {
                ui.selectedCatalogCategory == "All" || $0.category == ui.selectedCatalogCategory
            }

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 255), spacing: 12)], spacing: 12) {
                ForEach(filtered) { item in
                    let installed = store.installedAppNamesLower.contains(item.packageName.lowercased())
                        || store.installedAppNamesLower.contains(item.name.lowercased())
                    let installing = store.isJobRunning(key: "install:\(item.packageName.lowercased())")

                    HStack(spacing: 12) {
                        ZStack {
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .fill(item.tint.opacity(0.16))
                            Image(systemName: item.icon)
                                .font(.system(size: 18, weight: .semibold))
                                .foregroundStyle(item.tint)
                        }
                        .frame(width: 40, height: 40)

                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 5) {
                                Text(item.name)
                                    .font(.callout.weight(.semibold))
                                PillTag(text: "ARM64", tint: .green)
                            }
                            Text(item.summary)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }

                        Spacer()

                        if installed {
                            Button("Open") {
                                if let app = store.apps.first(where: {
                                    $0.slug.caseInsensitiveCompare(item.packageName) == .orderedSame
                                        || $0.name.caseInsensitiveCompare(item.name) == .orderedSame
                                        || $0.name.caseInsensitiveCompare(item.packageName) == .orderedSame
                                }) {
                                    Task { await store.launchApp(app) }
                                } else {
                                    ui.appsSubTab = .installed
                                }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        } else if installing {
                            ProgressView().controlSize(.small)
                        } else {
                            Button("Install") {
                                triggerInstall(packageName: item.packageName, manager: item.manager)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    }
                    .padding(12)
                    .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
                }
            }
        }
    }

    @ViewBuilder
    private func preflightBanner(_ status: PackagePreflightStatus) -> some View {
        switch status {
        case let .compatible(pkg, manager, arch, version, downloadSize, installedSize, summary, alreadyInstalled):
            let installing = store.isJobRunning(key: "install:\(pkg.lowercased())")
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: alreadyInstalled ? "checkmark.circle.fill" : "checkmark.shield.fill")
                    .font(.title3)
                    .foregroundStyle(alreadyInstalled ? .blue : .green)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(alreadyInstalled ? "\(pkg) is already installed" : "\(pkg) is ready to install")
                            .font(.callout.weight(.semibold))
                        PillTag(text: arch.uppercased(), tint: .green)
                        Text(version)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    let sizeBits = [
                        downloadSize.map { "Download: \($0)" },
                        installedSize.map { "Disk: \($0)" }
                    ].compactMap { $0 }.joined(separator: " · ")
                    Text(sizeBits.isEmpty ? summary : "\(summary) (\(sizeBits))")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
                Spacer()
                if !alreadyInstalled {
                    if installing {
                        ProgressView().controlSize(.small)
                    } else {
                        Button("Install Now") {
                            triggerInstall(packageName: pkg, manager: manager)
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                }
            }
            .padding(12)
            .background((alreadyInstalled ? Color.blue : Color.green).opacity(0.1), in: RoundedRectangle(cornerRadius: 10))

        case let .incompatible(pkg, reason, suggestion):
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "xmark.octagon.fill")
                    .font(.title3)
                    .foregroundStyle(.red)
                VStack(alignment: .leading, spacing: 2) {
                    Text("\(pkg) is not supported on cowsh")
                        .font(.callout.weight(.semibold))
                        .foregroundStyle(.red)
                    Text(reason)
                        .font(.caption)
                    if let suggestion {
                        Text(suggestion)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
            }
            .padding(12)
            .background(Color.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 10))

        case let .notFound(pkg, reason):
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.title3)
                    .foregroundStyle(.orange)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Package not found: \(pkg)")
                        .font(.callout.weight(.semibold))
                    Text(reason)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            .padding(12)
            .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 10))
        }
    }

    private func triggerPreflightCheck() {
        let pkg = ui.installPackageText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !pkg.isEmpty else { return }
        let snap = ui.installSnapshot.isEmpty ? nil : ui.installSnapshot
        let mgr = ui.installManager
        Task {
            await store.checkPackageCompatibility(packageInput: pkg, manager: mgr, snapshot: snap)
        }
    }

    private func triggerSearchAndCheck() {
        let query = ui.installPackageText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return }
        let snap = ui.installSnapshot.isEmpty ? nil : ui.installSnapshot
        let mgr = ui.installManager
        Task {
            async let check: Void = store.checkPackageCompatibility(packageInput: query, manager: mgr, snapshot: snap)
            async let search: Void = store.searchPackages(query: query, manager: mgr, snapshot: snap)
            _ = await (check, search)
        }
    }

    private func triggerInstall(packageName: String, manager: PackageManagerChoice) {
        let pkg = packageName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !pkg.isEmpty else { return }
        let snap = ui.installSnapshot.isEmpty ? nil : ui.installSnapshot
        let ephemeral = ui.installEphemeral
        let noHome = ui.installNoHome
        Task {
            await store.installLinuxApp(manager: manager, packageInput: pkg, snapshot: snap, ephemeral: ephemeral, noHome: noHome)
        }
    }

    // MARK: - Tab 4: Shims & IDE

    private var shimsIdeTab: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                CardContainer(
                    title: "Host Command Shims",
                    icon: "link",
                    trailing: AnyView(
                        HStack(spacing: 8) {
                            Button {
                                store.copyShimPathSnippet()
                            } label: {
                                Label("Copy PATH", systemImage: "doc.on.doc")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            .help("Copy ~/.cowsh/shims PATH snippet to clipboard")

                            Button {
                                ui.showAddShimSheet = true
                            } label: {
                                Label("Add Shim", systemImage: "plus")
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    )
                ) {
                    if store.shims.isEmpty {
                        Text("No host shims configured. Click Add Shim to expose a Linux CLI tool directly on your Mac PATH.")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    } else {
                        VStack(spacing: 8) {
                            ForEach(store.shims) { shim in
                                HStack {
                                    Text(shim.alias)
                                        .font(.system(.body, design: .monospaced).weight(.semibold))
                                    Text(shim.detail)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                    Spacer()
                                    Button(role: .destructive) {
                                        Task { await store.removeShim(shim.alias) }
                                    } label: {
                                        Image(systemName: "trash")
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                }
                                if shim.id != store.shims.last?.id {
                                    Divider()
                                }
                            }
                        }
                    }
                }

                CardContainer(
                    title: "IDE Remote-SSH Sessions",
                    icon: "chevron.left.forwardslash.chevron.right",
                    trailing: AnyView(
                        HStack(spacing: 8) {
                            Button {
                                Task { await store.installIdeSshConfig() }
                            } label: {
                                Label("Install SSH Config", systemImage: "key.horizontal")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            .help("Add cowsh Include entry to ~/.ssh/config for Cursor, VS Code, and Zed")

                            Button {
                                ui.showStartIdeSheet = true
                            } label: {
                                Label("New Session", systemImage: "plus")
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                    )
                ) {
                    VStack(alignment: .leading, spacing: 10) {
                        if store.ideSessions.isEmpty {
                            Text("No active IDE SSH sessions. Click New Session to boot a Linux workspace and open it in \(store.preferredEditor.displayName).")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                        } else {
                            HStack {
                                Spacer()
                                Button("Stop All Sessions", role: .destructive) {
                                    Task { await store.stopAllIdeSessions() }
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.small)
                            }
                            ForEach(store.ideSessions) { session in
                                let isRunning = session.detail.lowercased().hasPrefix("running")
                                let isStopping = store.isJobRunning(key: "ide:down:\(session.name)")
                                HStack {
                                    Circle().fill(isRunning ? Color.green : Color.secondary.opacity(0.5)).frame(width: 8, height: 8)
                                    Text(session.name)
                                        .font(.system(.body, design: .monospaced).weight(.semibold))
                                    Text(session.detail)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                    Spacer()
                                    Button(isRunning ? "Stop" : "Remove") {
                                        Task { await store.stopIdeSession(session.name) }
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                    .disabled(isStopping)
                                }
                                if session.id != store.ideSessions.last?.id {
                                    Divider()
                                }
                            }
                        }
                    }
                }
            }
            .padding(20)
        }
    }

    // MARK: - Software Updates & Quick Fixes Cards

    private var softwareUpdatesCard: some View {
        let isUpdating = store.isJobRunning(key: "cowsh:update")
        let isChecking = store.updateStatus == .checking

        return CardContainer(
            title: "Software Updates",
            icon: "arrow.triangle.2.circlepath.circle",
            trailing: AnyView(
                Button("Release Notes") { store.openURL(store.availableUpdateURL) }
                    .buttonStyle(.link)
                    .font(.caption)
            )
        ) {
            VStack(alignment: .leading, spacing: 12) {
                HStack(alignment: .center, spacing: 12) {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 8) {
                            Text("Installed: \(store.cowshVersion)")
                                .font(.callout.weight(.semibold))
                            switch store.updateStatus {
                            case .idle:
                                PillTag(text: "Not checked", tint: .secondary)
                            case .checking:
                                HStack(spacing: 4) {
                                    ProgressView().controlSize(.mini)
                                    Text("Checking...")
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            case let .upToDate(_, latest):
                                PillTag(text: "Up to date (\(latest))", tint: .green)
                            case let .updateAvailable(_, latest, _):
                                PillTag(text: "Update \(latest) available", tint: .blue)
                            case .failed:
                                PillTag(text: "Check failed", tint: .orange)
                            }
                        }

                        if case let .failed(err) = store.updateStatus {
                            Text(err)
                                .font(.caption)
                                .foregroundStyle(.orange)
                        } else if let checked = store.lastUpdateCheck {
                            Text("Last checked \(checked, style: .relative) ago · Updates verify SHA-256 and re-sign Hypervisor entitlement automatically.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        } else {
                            Text("Checks GitHub Releases for new ARM64 macOS builds, verifies SHA-256, and re-signs automatically.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }

                    Spacer()
                }

                HStack(spacing: 8) {
                    Button {
                        Task { await store.checkForUpdates(silent: false, allowAutoInstall: false) }
                    } label: {
                        if isChecking {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Checking...")
                            }
                        } else {
                            Label("Check for Updates", systemImage: "magnifyingglass")
                        }
                    }
                    .buttonStyle(.bordered)
                    .disabled(isChecking || isUpdating)

                    if store.isUpdateAvailable {
                        Button {
                            Task { await store.updateCowsh(refresh: false) }
                        } label: {
                            if isUpdating {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Updating...")
                                }
                            } else {
                                Label("Update to \(store.availableUpdateVersion ?? "Latest")", systemImage: "arrow.down.circle.fill")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(isUpdating)
                    } else {
                        Button {
                            Task { await store.updateCowsh(refresh: false) }
                        } label: {
                            if isUpdating {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Updating...")
                                }
                            } else {
                                Label("Update Now", systemImage: "arrow.down.circle")
                            }
                        }
                        .buttonStyle(.bordered)
                        .disabled(isUpdating)
                    }

                    Button {
                        Task { await store.updateCowsh(refresh: true) }
                    } label: {
                        Label("Update & Refresh Base", systemImage: "arrow.clockwise.circle")
                    }
                    .buttonStyle(.bordered)
                    .disabled(isUpdating)
                    .help("Updates cowsh and refreshes the cached base kernel/initramfs and default snapshot")

                    Button {
                        store.updateAppBundle()
                    } label: {
                        Label("Update Cowsh.app", systemImage: "app.badge.arrow.down")
                    }
                    .buttonStyle(.bordered)
                    .help("Opens GitHub Releases to download the latest Cowsh.app bundle")

                    if store.updateNeedsTerminalFallback {
                        Button {
                            store.updateCowshInTerminal(refresh: false)
                        } label: {
                            Label("Update in Terminal", systemImage: "apple.terminal")
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(.orange)
                    } else {
                        Spacer()
                        Button {
                            store.updateCowshInTerminal(refresh: false)
                        } label: {
                            Label("Run in Terminal", systemImage: "apple.terminal")
                        }
                        .buttonStyle(.borderless)
                        .font(.caption)
                        .help("Open cowsh update in Terminal (useful if sudo or Homebrew is needed)")
                    }
                }

                Divider()

                HStack(spacing: 20) {
                    Toggle("Automatically check for updates", isOn: $store.autoCheckUpdates)
                        .toggleStyle(.switch)
                        .controlSize(.small)
                        .font(.caption)

                    Toggle("Auto-install updates when available", isOn: $store.autoInstallUpdates)
                        .toggleStyle(.switch)
                        .controlSize(.small)
                        .font(.caption)
                        .disabled(!store.autoCheckUpdates)

                    Spacer()
                }
            }
        }
    }

    private var quickFixesCard: some View {
        let verifyingAll = store.isJobRunning(key: "snap:verify:all")
        let rebuildingDefault = store.isJobRunning(key: "snap:repair:default")
        let syncingApps = store.isJobRunning(key: "app:sync")
        let cleaningDisk = store.isJobRunning(key: "cleanup:disk")

        return CardContainer(
            title: "Quick Fixes & Self-Healing",
            icon: "wrench.and.screwdriver"
        ) {
            VStack(alignment: .leading, spacing: 10) {
                Text("One-click recovery tools for broken snapshots, missing default pointers, stale caches, or out-of-sync Linux app bundles.")
                    .font(.caption)
                    .foregroundStyle(.secondary)

                LazyVGrid(columns: [GridItem(.adaptive(minimum: 250), spacing: 10)], spacing: 10) {
                    QuickFixRow(
                        title: "Verify All Snapshots",
                        subtitle: store.brokenSnapshots.isEmpty
                            ? "Check integrity of all \(store.snapshots.count) snapshot(s)"
                            : "\(store.brokenSnapshots.count) snapshot(s) reported broken",
                        icon: "checkmark.seal",
                        tint: store.brokenSnapshots.isEmpty ? .blue : .red,
                        isRunning: verifyingAll,
                        buttonTitle: "Verify All"
                    ) {
                        Task { await store.verifyAllSnapshots() }
                    }

                    QuickFixRow(
                        title: "Fix Default Pointer",
                        subtitle: store.isDefaultSnapshotMissing
                            ? "Broken: \"\(store.defaultSnapshot)\" does not exist"
                            : "Current default: \(store.defaultSnapshot)",
                        icon: "arrow.uturn.backward.circle",
                        tint: store.isDefaultSnapshotMissing ? .orange : .secondary,
                        isRunning: store.isJobRunning(key: "snap:default:reset"),
                        buttonTitle: "Reset"
                    ) {
                        Task { await store.resetDefaultSnapshot() }
                    }

                    QuickFixRow(
                        title: "Rebuild Base Default",
                        subtitle: "Re-freeze clean default snapshot (--force)",
                        icon: "shippingbox.and.arrow.backward",
                        tint: .indigo,
                        isRunning: rebuildingDefault,
                        buttonTitle: "Rebuild"
                    ) {
                        ui.confirmRebuildBase = true
                    }

                    QuickFixRow(
                        title: "Repair App Bundles",
                        subtitle: "Re-sync /Applications launchers & prune orphans",
                        icon: "app.badge.checkmark",
                        tint: .green,
                        isRunning: syncingApps,
                        buttonTitle: "Sync & Prune"
                    ) {
                        Task { await store.syncApps() }
                    }

                    QuickFixRow(
                        title: "Clean Cache & Temp",
                        subtitle: "\(ByteFormat.file(store.storage.reclaimableBytes)) reclaimable in cache/tmp",
                        icon: "sparkles",
                        tint: .purple,
                        isRunning: cleaningDisk,
                        buttonTitle: "Clean"
                    ) {
                        Task { await store.cleanDisk() }
                    }

                    QuickFixRow(
                        title: "Stop Stuck VMs & Pools",
                        subtitle: store.runningProcesses.isEmpty
                            ? "No running cowsh processes"
                            : "\(store.runningProcesses.count) process(es) · \(ByteFormat.compactMemory(store.effectiveCowshMemoryBytes))",
                        icon: "bolt.slash",
                        tint: .red,
                        isRunning: false,
                        buttonTitle: "Kill All"
                    ) {
                        ui.confirmKillAllVMs = true
                    }

                    QuickFixRow(
                        title: "Factory Reset Data",
                        subtitle: "Wipe ~/.cowsh snapshots, apps & caches (keeps CLI)",
                        icon: "exclamationmark.triangle",
                        tint: .red,
                        isRunning: store.isJobRunning(key: "factory-reset"),
                        buttonTitle: "Reset..."
                    ) {
                        ui.confirmFactoryReset = true
                    }
                }
            }
        }
    }

    // MARK: - Tab 5: Diagnostics & Activity Log

    private var diagnosticsTab: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                softwareUpdatesCard
                quickFixesCard

                CardContainer(
                    title: "Boot & Thaw Benchmark (cowsh bench)",
                    icon: "stopwatch.fill"
                ) {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack(spacing: 12) {
                            Text("Measure real ARM64 microVM thaw + command execution latency on this Mac.")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                            Spacer()
                            Stepper("\(ui.benchIterations) runs", value: $ui.benchIterations, in: 5...100, step: 5)
                                .frame(width: 110)
                                .font(.caption)
                            Toggle("Use Pool", isOn: $ui.benchUsePool)
                                .toggleStyle(.switch)
                                .controlSize(.small)
                                .font(.caption)
                            Button {
                                Task { await store.runBenchmark(iterations: ui.benchIterations, usePool: ui.benchUsePool) }
                            } label: {
                                if store.isJobRunning(key: "bench:run") {
                                    HStack(spacing: 6) {
                                        ProgressView().controlSize(.small)
                                        Text("Running...")
                                    }
                                } else {
                                    Label("Run Bench", systemImage: "play.fill")
                                }
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(store.isJobRunning(key: "bench:run"))
                        }

                        if !store.benchmarkOutput.isEmpty {
                            ScrollView(.horizontal) {
                                Text(store.benchmarkOutput)
                                    .font(.system(.caption, design: .monospaced))
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(10)
                            }
                            .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))
                        }
                    }
                }

                CardContainer(
                    title: "System Diagnostics (cowsh doctor)",
                    icon: "checkmark.shield",
                    trailing: AnyView(
                        Button("Troubleshooting Docs") { store.openURL(CowshDocs.troubleshooting) }
                            .buttonStyle(.link)
                            .font(.caption)
                    )
                ) {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Text("Verify Apple Silicon Hypervisor.framework entitlement, signing, store layout, and kernel assets.")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                            Spacer()
                            Button {
                                Task { await store.runDoctor() }
                            } label: {
                                if store.isJobRunning(key: "doctor") {
                                    HStack(spacing: 6) {
                                        ProgressView().controlSize(.small)
                                        Text("Running...")
                                    }
                                } else {
                                    Label("Run Doctor", systemImage: "stethoscope")
                                }
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(store.isJobRunning(key: "doctor"))
                        }

                        if !store.doctorOutput.isEmpty {
                            ScrollView(.horizontal) {
                                Text(store.doctorOutput)
                                    .font(.system(.caption, design: .monospaced))
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(10)
                            }
                            .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))
                        }
                    }
                }

                CardContainer(
                    title: "Activity Log (\(store.logs.count))",
                    icon: "list.bullet.rectangle",
                    trailing: AnyView(
                        HStack(spacing: 10) {
                            if !ui.expandedLogIDs.isEmpty {
                                Button("Collapse All") { ui.expandedLogIDs.removeAll() }
                                    .buttonStyle(.borderless)
                                    .font(.caption)
                            }
                            if !store.logs.isEmpty {
                                Button("Clear") {
                                    ui.expandedLogIDs.removeAll()
                                    store.clearLogs()
                                }
                                .buttonStyle(.borderless)
                                .font(.caption)
                            }
                        }
                    )
                ) {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(spacing: 8) {
                            HStack(spacing: 6) {
                                Image(systemName: "magnifyingglass")
                                    .foregroundStyle(.secondary)
                                    .font(.caption)
                                TextField("Search commands or output...", text: $ui.logSearchText)
                                    .textFieldStyle(.plain)
                                    .font(.callout)
                                if !ui.logSearchText.isEmpty {
                                    Button {
                                        ui.logSearchText = ""
                                    } label: {
                                        Image(systemName: "xmark.circle.fill")
                                            .foregroundStyle(.secondary)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(.horizontal, 9)
                            .padding(.vertical, 5)
                            .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))

                            HStack(spacing: 4) {
                                ForEach(["All", "Errors", "Running"], id: \.self) { filter in
                                    Button(filter) {
                                        ui.logFilter = filter
                                    }
                                    .buttonStyle(.plain)
                                    .font(.caption.weight(ui.logFilter == filter ? .semibold : .regular))
                                    .padding(.horizontal, 9)
                                    .padding(.vertical, 4)
                                    .background(
                                        ui.logFilter == filter ? Color.accentColor.opacity(0.18) : Color.primary.opacity(0.05),
                                        in: Capsule()
                                    )
                                    .foregroundStyle(ui.logFilter == filter ? Color.accentColor : Color.secondary)
                                }
                            }
                        }

                        let query = ui.logSearchText.trimmingCharacters(in: .whitespacesAndNewlines)
                        let filteredLogs = store.logs.filter { entry in
                            if ui.logFilter == "Errors" && (entry.isRunning || entry.exitCode == 0) {
                                return false
                            }
                            if ui.logFilter == "Running" && !entry.isRunning {
                                return false
                            }
                            if !query.isEmpty {
                                return entry.command.localizedCaseInsensitiveContains(query)
                                    || entry.output.localizedCaseInsensitiveContains(query)
                            }
                            return true
                        }

                        if store.logs.isEmpty {
                            Text("No commands run in this session yet. Click any log row to expand its output.")
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                                .padding(.vertical, 4)
                        } else if filteredLogs.isEmpty {
                            Text("No log entries match your search/filter.")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .padding(.vertical, 4)
                        } else {
                            VStack(spacing: 6) {
                                ForEach(filteredLogs) { entry in
                                    let isExpanded = ui.expandedLogIDs.contains(entry.id)
                                    VStack(alignment: .leading, spacing: 0) {
                                        Button {
                                            if isExpanded {
                                                ui.expandedLogIDs.remove(entry.id)
                                            } else {
                                                ui.expandedLogIDs.insert(entry.id)
                                            }
                                        } label: {
                                            HStack(spacing: 8) {
                                                Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                                                    .font(.system(size: 10, weight: .semibold))
                                                    .foregroundStyle(.secondary)
                                                    .frame(width: 12)

                                                if entry.isRunning {
                                                    ProgressView().controlSize(.mini)
                                                } else {
                                                    Image(systemName: entry.exitCode == 0 ? "checkmark.circle.fill" : "xmark.circle.fill")
                                                        .foregroundStyle(entry.exitCode == 0 ? .green : .red)
                                                        .font(.caption)
                                                }

                                                Text(entry.command)
                                                    .font(.system(.caption, design: .monospaced).weight(.semibold))
                                                    .lineLimit(1)
                                                    .truncationMode(.tail)

                                                Spacer()

                                                if let code = entry.exitCode {
                                                    PillTag(text: "exit \(code)", tint: code == 0 ? .green : .red)
                                                } else if entry.isRunning {
                                                    PillTag(text: "running", tint: .blue)
                                                }

                                                Text(entry.timestamp, style: .time)
                                                    .font(.caption2.monospacedDigit())
                                                    .foregroundStyle(.tertiary)
                                            }
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 8)
                                            .contentShape(Rectangle())
                                        }
                                        .buttonStyle(.plain)

                                        if isExpanded {
                                            Divider().padding(.horizontal, 10)
                                            VStack(alignment: .leading, spacing: 6) {
                                                HStack {
                                                    Text(entry.output.isEmpty ? "No output captured." : "Output")
                                                        .font(.caption2.weight(.medium))
                                                        .foregroundStyle(.secondary)
                                                    Spacer()
                                                    Button {
                                                        let pasteboard = NSPasteboard.general
                                                        pasteboard.clearContents()
                                                        pasteboard.setString("$ \(entry.command)\n\(entry.output)", forType: .string)
                                                        store.showToast("Copied log entry")
                                                    } label: {
                                                        Label("Copy", systemImage: "doc.on.doc")
                                                            .font(.caption2)
                                                    }
                                                    .buttonStyle(.borderless)
                                                }

                                                if !entry.output.isEmpty {
                                                    ScrollView {
                                                        Text(entry.output)
                                                            .font(.system(.caption2, design: .monospaced))
                                                            .foregroundStyle(.secondary)
                                                            .textSelection(.enabled)
                                                            .frame(maxWidth: .infinity, alignment: .leading)
                                                    }
                                                    .frame(maxHeight: 220)
                                                    .padding(8)
                                                    .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 6))
                                                }
                                            }
                                            .padding(10)
                                        }
                                    }
                                    .background(Color.primary.opacity(0.03), in: RoundedRectangle(cornerRadius: 8))
                                    .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.primary.opacity(0.06), lineWidth: 1))
                                }
                            }
                        }
                    }
                }
            }
            .padding(20)
        }
    }
}

// MARK: - Reusable Polished Components

struct CardContainer<Content: View>: View {
    let title: String
    var icon: String? = nil
    var subtitle: String? = nil
    var trailing: AnyView? = nil
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                HStack {
                    if let icon {
                        Label(title, systemImage: icon)
                            .font(.headline)
                    } else {
                        Text(title)
                            .font(.headline)
                    }
                    Spacer()
                    if let trailing {
                        trailing
                    }
                }
                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            content
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.032), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
    }
}

struct PillTag: View {
    let text: String
    let tint: Color

    var body: some View {
        Text(text)
            .font(.system(size: 10, weight: .semibold))
            .foregroundStyle(tint == .secondary ? .secondary : tint)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background((tint == .secondary ? Color.primary.opacity(0.07) : tint.opacity(0.14)), in: Capsule())
    }
}

struct StatCard: View {
    let title: String
    let value: String
    let detail: String
    let icon: String
    let tint: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(title)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Image(systemName: icon)
                    .foregroundStyle(tint)
            }
            Text(value)
                .font(.system(.title2, design: .rounded).weight(.bold))
                .lineLimit(1)
                .minimumScaleFactor(0.8)
            Text(detail)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(14)
        .frame(maxWidth: .infinity, minHeight: 98, alignment: .topLeading)
        .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
    }
}

private struct LiveMetricCard: View {
    let title: String
    let value: String
    let detail: String
    let icon: String
    let tint: Color
    let sparkValues: [Double]
    let sparkMax: Double

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(title)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Image(systemName: icon)
                    .foregroundStyle(tint)
            }
            HStack(alignment: .bottom) {
                Text(value)
                    .font(.system(.title2, design: .rounded).weight(.bold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                Spacer()
                SparklineView(values: sparkValues, maxValue: sparkMax, tint: tint)
                    .frame(width: 68, height: 22)
            }
            Text(detail)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(14)
        .frame(maxWidth: .infinity, minHeight: 98, alignment: .topLeading)
        .background(Color.primary.opacity(0.035), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color.primary.opacity(0.07), lineWidth: 1))
    }
}

private struct SparklineView: View {
    let values: [Double]
    let maxValue: Double
    let tint: Color

    var body: some View {
        GeometryReader { geo in
            if values.count >= 2 {
                let step = geo.size.width / CGFloat(max(1, values.count - 1))
                let denom = max(1.0, maxValue)
                Path { path in
                    for (idx, val) in values.enumerated() {
                        let x = CGFloat(idx) * step
                        let norm = min(1.0, max(0.0, val / denom))
                        let y = geo.size.height - (CGFloat(norm) * (geo.size.height - 2)) - 1
                        if idx == 0 {
                            path.move(to: CGPoint(x: x, y: y))
                        } else {
                            path.addLine(to: CGPoint(x: x, y: y))
                        }
                    }
                }
                .stroke(tint, style: StrokeStyle(lineWidth: 1.75, lineCap: .round, lineJoin: .round))
            } else {
                Path { path in
                    path.move(to: CGPoint(x: 0, y: geo.size.height - 2))
                    path.addLine(to: CGPoint(x: geo.size.width, y: geo.size.height - 2))
                }
                .stroke(tint.opacity(0.35), lineWidth: 1.2)
            }
        }
    }
}

struct QuickFixRow: View {
    let title: String
    let subtitle: String
    let icon: String
    let tint: Color
    let isRunning: Bool
    let buttonTitle: String
    let action: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            ZStack {
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill((tint == .secondary ? Color.primary.opacity(0.07) : tint.opacity(0.14)))
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(tint == .secondary ? .secondary : tint)
            }
            .frame(width: 32, height: 32)

            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.callout.weight(.semibold))
                    .lineLimit(1)
                Text(subtitle)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }

            Spacer(minLength: 4)

            Button {
                action()
            } label: {
                if isRunning {
                    ProgressView().controlSize(.mini)
                } else {
                    Text(buttonTitle)
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(isRunning)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.primary.opacity(0.03), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color.primary.opacity(0.06), lineWidth: 1))
    }
}

@MainActor
private final class AppDiagnosticsState: ObservableObject {
    @Published var mode: String
    @Published var output: String = "Running diagnostics…"
    @Published var isLoading: Bool = true
    var loadGeneration: UInt64 = 0

    init(initialMode: String) {
        self.mode = initialMode
    }
}

private struct AppDiagnosticsSheet: View {
    @ObservedObject var store: CowshStore
    let app: LinuxAppInfo
    @Environment(\.dismiss) private var dismiss
    @StateObject private var state: AppDiagnosticsState

    init(store: CowshStore, app: LinuxAppInfo, initialMode: String) {
        self.store = store
        self.app = app
        _state = StateObject(wrappedValue: AppDiagnosticsState(initialMode: initialMode))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                AppBundleIconView(bundlePath: app.bundlePath, isGui: app.isGui, size: 36)
                VStack(alignment: .leading, spacing: 2) {
                    Text("\(app.name) Diagnostics")
                        .font(.title3.weight(.semibold))
                    Text("slug: \(app.slug) · snapshot: \(app.snapshot)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Picker("", selection: $state.mode) {
                    Text("Doctor").tag("doctor")
                    Text("Launch Log").tag("logs")
                }
                .pickerStyle(.segmented)
                .frame(width: 210)
            }

            ScrollView {
                if state.isLoading {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text(state.mode == "doctor" ? "Checking executable, shared libraries, Xwayland, D-Bus, and Mesa GL…" : "Reading launch.log…")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                } else {
                    Text(state.output)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(12)
                }
            }
            .frame(maxWidth: .infinity, minHeight: 280, maxHeight: 380)
            .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color.primary.opacity(0.08), lineWidth: 1))

            HStack(spacing: 8) {
                Button {
                    Task {
                        await store.repairApp(app)
                        await reload()
                    }
                } label: {
                    Label("Repair GUI Runtime", systemImage: "wrench.and.screwdriver")
                }
                .buttonStyle(.borderedProminent)
                .disabled(state.isLoading)

                Button {
                    Task { await store.launchApp(app, extraArgs: ["--x11"]) }
                } label: {
                    Label("Launch with X11", systemImage: "display")
                }
                .buttonStyle(.bordered)

                if state.mode == "logs" {
                    Button("Clear Log") {
                        Task {
                            await store.clearAppLog(app)
                            await reload()
                        }
                    }
                    .buttonStyle(.bordered)
                }

                Spacer()

                Button {
                    Task { await reload() }
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .buttonStyle(.bordered)
                .disabled(state.isLoading)

                Button("Done") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 640)
        .task {
            await reload()
        }
        .onChange(of: state.mode) { _, _ in
            Task { await reload() }
        }
    }

    private func reload() async {
        state.loadGeneration &+= 1
        let gen = state.loadGeneration
        let currentMode = state.mode
        state.isLoading = true
        let result: String
        if currentMode == "doctor" {
            result = await store.diagnoseApp(app)
        } else {
            result = await store.readAppLog(app)
        }
        guard gen == state.loadGeneration else { return }
        state.output = result
        state.isLoading = false
    }
}
