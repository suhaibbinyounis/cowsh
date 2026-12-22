import SwiftUI

// MARK: - First-Run Onboarding Wizard

@MainActor
final class OnboardingViewModel: ObservableObject {
    @Published var step: Int = 0
    @Published var selectedDistro: DistroPreset = .ubuntu
}

struct OnboardingView: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm = OnboardingViewModel()
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(spacing: 12) {
                Image(systemName: "sparkles")
                    .font(.system(size: 28))
                    .foregroundStyle(.tint)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Welcome to Cowsh")
                        .font(.title2.weight(.bold))
                    Text("Instant Copy-on-Write ARM64 Linux microVMs on Apple Silicon")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Text("Step \(vm.step + 1) of 3")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            Divider()

            Group {
                if vm.step == 0 {
                    stepOneCLI
                } else if vm.step == 1 {
                    stepTwoDoctor
                } else {
                    stepThreeDistro
                }
            }
            .frame(maxWidth: .infinity, minHeight: 200, alignment: .topLeading)

            Divider()

            HStack {
                Button("Skip for Now") {
                    store.onboardingDismissed = true
                    store.showOnboardingSheet = false
                    dismiss()
                }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)

                Spacer()

                if vm.step > 0 {
                    Button("Back") { vm.step -= 1 }
                }

                if vm.step < 2 {
                    Button("Continue") { vm.step += 1 }
                        .buttonStyle(.borderedProminent)
                } else {
                    Button("Finish") {
                        store.onboardingDismissed = true
                        store.showOnboardingSheet = false
                        dismiss()
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
        .padding(24)
        .frame(width: 560)
    }

    private var stepOneCLI: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("1. Locate or Install the `cowsh` CLI")
                .font(.headline)
            if let path = store.cowshPath {
                HStack(spacing: 10) {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Found `cowsh` (\(store.cowshVersion))")
                            .font(.callout.weight(.semibold))
                        Text(path)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.green.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
            } else {
                Text("The `cowsh` CLI wasn't found in `/opt/homebrew/bin` or PATH. Install it with Homebrew or Cargo:")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                HStack {
                    Text("brew install suhaibbinyounis/tap/cowsh")
                        .font(.system(.callout, design: .monospaced))
                        .textSelection(.enabled)
                    Spacer()
                    Button("Copy") {
                        store.copyToClipboard("brew install suhaibbinyounis/tap/cowsh", toast: "Copied Homebrew install command")
                    }
                    Button("Run in Terminal") {
                        store.launchInPreferredTerminal("brew install suhaibbinyounis/tap/cowsh")
                    }
                }
                .padding(10)
                .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 8))

                Button("Re-check CLI Now") {
                    Task { await store.refresh() }
                }
                .buttonStyle(.bordered)
            }
        }
    }

    private var stepTwoDoctor: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("2. Verify Virtualization & Environment")
                .font(.headline)
            Text("Run `cowsh doctor` to confirm Apple Hypervisor.framework entitlements, kernel image, and snapshot store are healthy.")
                .font(.callout)
                .foregroundStyle(.secondary)

            Button {
                Task { await store.runDoctor() }
            } label: {
                if store.isJobRunning(key: "doctor") {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("Running doctor...")
                    }
                } else {
                    Label("Run cowsh doctor", systemImage: "stethoscope")
                }
            }
            .buttonStyle(.borderedProminent)
            .disabled(store.cowshPath == nil || store.isJobRunning(key: "doctor"))

            if !store.doctorOutput.isEmpty {
                ScrollView {
                    Text(store.doctorOutput)
                        .font(.system(.caption, design: .monospaced))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(8)
                }
                .frame(height: 110)
                .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
            }
        }
    }

    private var stepThreeDistro: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("3. Pull Your First Linux Distro")
                .font(.headline)
            if !store.snapshots.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
                    Text("You already have \(store.snapshots.count) snapshot(s) ready: \(store.snapshots.map(\.name).joined(separator: ", "))")
                        .font(.callout)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.green.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
            } else {
                Text("Pick a starter distro to freeze into an instant-boot snapshot:")
                    .font(.callout)
                    .foregroundStyle(.secondary)

                Picker("Starter Distro", selection: $vm.selectedDistro) {
                    ForEach([DistroPreset.ubuntu, .alpine, .debian, .fedora]) { d in
                        Text("\(d.displayName) — \(d.tagline)").tag(d)
                    }
                }
                .pickerStyle(.radioGroup)

                Button {
                    Task { await store.createDistro(distro: vm.selectedDistro) }
                } label: {
                    if store.isJobRunning(key: "distro:\(vm.selectedDistro.rawValue)") {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Pulling \(vm.selectedDistro.displayName)...")
                        }
                    } else {
                        Label("Pull \(vm.selectedDistro.displayName)", systemImage: "arrow.down.circle.fill")
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(store.cowshPath == nil)
            }
        }
    }
}

// MARK: - Command Palette (Cmd+K)

@MainActor
final class CommandPaletteViewModel: ObservableObject {
    @Published var query: String = ""
}

struct CommandPaletteView: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm = CommandPaletteViewModel()
    @Environment(\.dismiss) private var dismiss

    private struct PaletteItem: Identifiable {
        let id: String
        let title: String
        let subtitle: String
        let icon: String
        let action: () -> Void
    }

    private var allItems: [PaletteItem] {
        var list: [PaletteItem] = [
            PaletteItem(id: "act:shell", title: "Open Default Linux Shell", subtitle: "Launch in \(store.preferredTerminal.displayName)", icon: "apple.terminal") {
                store.openShell()
            },
            PaletteItem(id: "act:mem", title: "Release Memory", subtitle: "Stop all warm pools", icon: "memorychip") {
                Task { await store.cleanMemory() }
            },
            PaletteItem(id: "act:disk", title: "Prune Disk Cache & Temp Clones", subtitle: "Reclaim \(ByteFormat.file(store.storage.reclaimableBytes))", icon: "trash") {
                Task { await store.cleanDisk() }
            },
            PaletteItem(id: "act:doctor", title: "Run cowsh doctor", subtitle: "Check virtualization & store health", icon: "stethoscope") {
                store.selectedTabRequest = .diagnostics
                Task { await store.runDoctor() }
            },
            PaletteItem(id: "act:bench", title: "Run Boot Benchmark", subtitle: "20-iteration cold boot latency test", icon: "stopwatch.fill") {
                store.selectedTabRequest = .diagnostics
                Task { await store.runBenchmark(iterations: 20, usePool: false) }
            },
        ]

        for tab in SidebarTab.allCases {
            list.append(PaletteItem(id: "tab:\(tab.rawValue)", title: "Go to \(tab.rawValue)", subtitle: "⌘\(tab.shortcutNumber)", icon: tab.systemImage) {
                store.selectedTabRequest = tab
            })
        }

        for snap in store.snapshots {
            list.append(PaletteItem(id: "snap:\(snap.name)", title: "Open Shell: \(snap.name)", subtitle: "\(ByteFormat.file(snap.allocatedBytes)) on disk", icon: "shippingbox.fill") {
                store.openShell(snapshot: snap.name)
            })
        }

        for app in store.apps {
            list.append(PaletteItem(id: "app:\(app.slug)", title: "Launch \(app.name)", subtitle: "Linux app (\(app.snapshot))", icon: "macwindow") {
                Task { await store.launchApp(app) }
            })
        }

        return list
    }

    private var filteredItems: [PaletteItem] {
        let q = vm.query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if q.isEmpty { return allItems }
        return allItems.filter {
            $0.title.lowercased().contains(q) || $0.subtitle.lowercased().contains(q)
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Jump to tab, launch app, open shell, or run a Linux command...", text: $vm.query)
                    .textFieldStyle(.plain)
                    .font(.title3)
                    .onSubmit {
                        if let first = filteredItems.first {
                            first.action()
                            dismiss()
                        } else if !vm.query.trimmingCharacters(in: .whitespaces).isEmpty {
                            let cmd = vm.query
                            Task { await store.runQuickCommand(cmd) }
                            dismiss()
                        }
                    }
                Button("Esc") { dismiss() }
                    .buttonStyle(.borderless)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .padding(14)

            Divider()

            ScrollView {
                LazyVStack(spacing: 2) {
                    let trimmed = vm.query.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !trimmed.isEmpty {
                        Button {
                            Task { await store.runQuickCommand(trimmed) }
                            dismiss()
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "terminal.fill")
                                    .foregroundStyle(.blue)
                                    .frame(width: 22)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text("Run `cowsh -c \"\(trimmed)\"`")
                                        .font(.callout.weight(.semibold))
                                    Text("Execute immediately in default Linux microVM")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .background(Color.blue.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
                        .padding(.horizontal, 8)
                        .padding(.top, 6)
                    }

                    ForEach(filteredItems.prefix(15)) { item in
                        Button {
                            item.action()
                            dismiss()
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: item.icon)
                                    .foregroundStyle(.secondary)
                                    .frame(width: 22)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(item.title)
                                        .font(.callout.weight(.medium))
                                    Text(item.subtitle)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .padding(.horizontal, 8)
                    }
                }
                .padding(.vertical, 6)
            }
            .frame(height: 320)
        }
        .frame(width: 540)
    }
}

// MARK: - Open Shell With Options Sheet

@MainActor
final class ShellOptionsViewModel: ObservableObject {
    @Published var options: ShellLaunchOptions

    init(snapshot: String?) {
        var o = ShellLaunchOptions()
        o.snapshot = snapshot
        self.options = o
    }
}

struct ShellOptionsSheet: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm: ShellOptionsViewModel
    @Environment(\.dismiss) private var dismiss

    init(store: CowshStore, snapshot: String?) {
        self.store = store
        _vm = StateObject(wrappedValue: ShellOptionsViewModel(snapshot: snapshot))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Open Shell With Options")
                .font(.title3.weight(.bold))
            Text("Configure virtio-fs mounts, networking, port forwarding, and persistence before launching.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Form {
                Picker(
                    "Snapshot",
                    selection: Binding(
                        get: { vm.options.snapshot ?? "" },
                        set: { vm.options.snapshot = $0.isEmpty ? nil : $0 }
                    )
                ) {
                    Text("Default (\(store.defaultSnapshot))").tag("")
                    ForEach(store.snapshots) { snap in
                        Text(snap.name).tag(snap.name)
                    }
                }

                HStack {
                    TextField("Host folder to mount (optional)", text: $vm.options.hostMountPath)
                    Button("Choose...") {
                        if let path = store.pickFolder(title: "Choose Folder to Mount into Linux") {
                            vm.options.hostMountPath = path
                        }
                    }
                }

                if !vm.options.hostMountPath.isEmpty {
                    TextField("Guest mount path", text: $vm.options.guestMountPath)
                    Toggle("Mount Read-Only (:ro)", isOn: $vm.options.mountReadOnly)
                }

                Toggle("Enable outbound networking (--net)", isOn: $vm.options.enableNet)
                if vm.options.enableNet {
                    TextField("Allowed hosts/CIDRs (--net-allow, comma-separated)", text: $vm.options.netAllow)
                }

                Toggle("Persist disk changes back to snapshot (--persist)", isOn: $vm.options.persist)
                TextField("Port forwards (-p, e.g. 8080:80, 3000:3000)", text: $vm.options.portForwards)
                TextField("Initial command (-c, optional)", text: $vm.options.initialCommand)
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                Button("Launch in \(store.preferredTerminal.displayName)") {
                    store.openShell(options: vm.options)
                    dismiss()
                }
                .buttonStyle(.borderedProminent)
            }
        }
        .padding(20)
        .frame(width: 520, height: 480)
    }
}

// MARK: - Snapshot Inspect / Branch / Resize / Kept Clones Sheet

@MainActor
final class SnapshotInspectViewModel: ObservableObject {
    @Published var inspectOutput: String = "Loading snapshot details..."
    @Published var branchName: String = ""
    @Published var branchCommand: String = ""
    @Published var branchEnableNet: Bool = true
    @Published var resizeMb: Double = 8192
    @Published var diffOutput: String = ""
    @Published var selectedClonePath: String? = nil
    @Published var cloneToCommit: KeptCloneInfo? = nil
    @Published var cloneToDiscard: KeptCloneInfo? = nil
    @Published var isBranching: Bool = false
    @Published var isResizing: Bool = false
}

struct SnapshotInspectSheet: View {
    @ObservedObject var store: CowshStore
    let snapshot: SnapshotInfo
    @StateObject private var vm = SnapshotInspectViewModel()
    @Environment(\.dismiss) private var dismiss

    private var minDiskMb: Double {
        let current = ceil(Double(snapshot.diskLogicalBytes) / (1024.0 * 1024.0))
        return max(1024.0, (current / 1024.0).rounded(.up) * 1024.0)
    }

    private var maxDiskMb: Double {
        max(minDiskMb + 1024.0, 32768.0)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                DistroBadgeIcon(snapshotName: snapshot.name, size: 32)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Snapshot: \(snapshot.name)")
                        .font(.title3.weight(.bold))
                    Text("\(ByteFormat.memory(snapshot.ramBytes)) RAM · \(snapshot.vcpuCount) vCPU · \(ByteFormat.file(snapshot.allocatedBytes)) on disk")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("Done") { dismiss() }
            }

            TabView {
                // Tab 1: Inspect
                VStack(alignment: .leading, spacing: 8) {
                    ScrollView {
                        Text(vm.inspectOutput)
                            .font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(10)
                    }
                    .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                }
                .padding(.top, 8)
                .tabItem { Text("Inspect") }

                // Tab 2: Branch & Resize
                Form {
                    Section("Branch into New Snapshot (--from-snapshot)") {
                        TextField("New snapshot name (e.g. \(snapshot.name)-dev)", text: $vm.branchName)
                        TextField("Optional setup command (-c, e.g. apt-get install -y jq)", text: $vm.branchCommand)
                        Toggle("Enable networking during setup (--net)", isOn: $vm.branchEnableNet)
                        Button {
                            vm.isBranching = true
                            Task {
                                defer { vm.isBranching = false }
                                let ok = await store.branchSnapshot(
                                    from: snapshot.name,
                                    newName: vm.branchName,
                                    setupCommand: vm.branchCommand,
                                    enableNet: vm.branchEnableNet
                                )
                                if ok { dismiss() }
                            }
                        } label: {
                            if vm.isBranching {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Branching...")
                                }
                            } else {
                                Text("Create Branched Snapshot")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(vm.branchName.trimmingCharacters(in: .whitespaces).isEmpty || vm.isBranching)
                    }

                    Section("Grow Root Disk (cowsh disk resize)") {
                        Text("New disk size: \(Int(vm.resizeMb)) MB (current: \(Int(minDiskMb)) MB min)")
                            .font(.callout.monospacedDigit())
                        Slider(value: $vm.resizeMb, in: minDiskMb...maxDiskMb, step: 1024)
                        Button {
                            vm.isResizing = true
                            Task {
                                defer { vm.isResizing = false }
                                _ = await store.resizeSnapshotDisk(snapshotName: snapshot.name, newSizeMb: Int(vm.resizeMb))
                            }
                        } label: {
                            if vm.isResizing {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Resizing...")
                                }
                            } else {
                                Text("Resize Disk Image")
                            }
                        }
                        .buttonStyle(.bordered)
                        .disabled(vm.isResizing || vm.resizeMb <= minDiskMb)
                    }
                }
                .formStyle(.grouped)
                .tabItem { Text("Branch & Resize") }

                // Tab 3: Kept Clones (Diff / Commit / Discard)
                VStack(alignment: .leading, spacing: 10) {
                    if store.keptClones.isEmpty {
                        Text("No kept CoW clones found in `~/.cowsh/tmp`. Run a session with `--keep-disk` to inspect, diff, or commit changes here.")
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .padding(12)
                    } else {
                        Text("Clone filenames do not encode their parent snapshot. Verify the diff against \"\(snapshot.name)\" before committing.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 4)

                        List(store.keptClones) { clone in
                            let diffing = store.isJobRunning(key: "clone:diff:\(clone.name)")
                            let committing = store.isJobRunning(key: "clone:commit:\(snapshot.name)")
                            let discarding = store.isJobRunning(key: "clone:discard:\(clone.name)")
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(clone.name).font(.callout.weight(.medium))
                                    Text(ByteFormat.file(clone.sizeBytes))
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Button("Diff") {
                                    vm.selectedClonePath = clone.path
                                    Task { vm.diffOutput = await store.diffClone(baseSnapshot: snapshot.name, clonePath: clone.path) }
                                }
                                .controlSize(.small)
                                .disabled(diffing || committing || discarding)
                                Button("Commit") {
                                    vm.cloneToCommit = clone
                                }
                                .controlSize(.small)
                                .disabled(committing || discarding)
                                Button("Discard", role: .destructive) {
                                    vm.cloneToDiscard = clone
                                }
                                .controlSize(.small)
                                .disabled(committing || discarding)
                            }
                        }
                        .frame(height: 150)

                        if !vm.diffOutput.isEmpty {
                            ScrollView {
                                Text(vm.diffOutput)
                                    .font(.system(.caption, design: .monospaced))
                                    .textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(8)
                            }
                            .frame(height: 120)
                            .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                        }
                    }
                }
                .padding(.top, 8)
                .tabItem { Text("Clones (\(store.keptClones.count))") }
            }
        }
        .padding(20)
        .frame(width: 560, height: 480)
        .alert("Commit Clone into \(snapshot.name)?", isPresented: Binding(
            get: { vm.cloneToCommit != nil },
            set: { if !$0 { vm.cloneToCommit = nil } }
        )) {
            Button("Cancel", role: .cancel) { vm.cloneToCommit = nil }
            Button("Commit", role: .destructive) {
                if let clone = vm.cloneToCommit {
                    vm.cloneToCommit = nil
                    Task { _ = await store.commitClone(snapshotName: snapshot.name, clonePath: clone.path) }
                }
            }
        } message: {
            if let clone = vm.cloneToCommit {
                Text("This commits disk clone \"\(clone.name)\" into snapshot \"\(snapshot.name)\". Because clone filenames do not record their origin snapshot, confirm this clone belongs to \"\(snapshot.name)\".")
            }
        }
        .alert("Discard Clone?", isPresented: Binding(
            get: { vm.cloneToDiscard != nil },
            set: { if !$0 { vm.cloneToDiscard = nil } }
        )) {
            Button("Cancel", role: .cancel) { vm.cloneToDiscard = nil }
            Button("Discard", role: .destructive) {
                if let clone = vm.cloneToDiscard {
                    vm.cloneToDiscard = nil
                    Task { _ = await store.discardClone(clonePath: clone.path) }
                }
            }
        } message: {
            if let clone = vm.cloneToDiscard {
                Text("This permanently deletes kept clone \"\(clone.name)\" (\(ByteFormat.file(clone.sizeBytes))).")
            }
        }
        .task {
            vm.resizeMb = min(maxDiskMb, max(minDiskMb, minDiskMb + 2048))
            vm.inspectOutput = await store.inspectSnapshot(snapshot.name)
        }
    }
}

// MARK: - Add Shim Sheet

@MainActor
final class AddShimViewModel: ObservableObject {
    @Published var command: String = ""
    @Published var alias: String = ""
    @Published var snapshot: String = ""
    @Published var guestDir: String = "/work"
    @Published var enableNet: Bool = false
    @Published var readOnly: Bool = false
    @Published var isSubmitting: Bool = false
}

struct AddShimSheet: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm = AddShimViewModel()
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Add Host Command Shim")
                .font(.title3.weight(.bold))
            Text("Run a Linux CLI tool seamlessly from your macOS terminal via `~/.cowsh/shims`.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Form {
                TextField("Linux command (e.g. gcc, python3, ffmpeg)", text: $vm.command)
                TextField("Host alias (optional, e.g. linux-gcc)", text: $vm.alias)
                Picker("Snapshot", selection: $vm.snapshot) {
                    Text("Default (\(store.defaultSnapshot))").tag("")
                    ForEach(store.snapshots) { snap in
                        Text(snap.name).tag(snap.name)
                    }
                }
                TextField("Guest mount dir", text: $vm.guestDir)
                Toggle("Allow networking (--net)", isOn: $vm.enableNet)
                Toggle("Mount host directory read-only (--ro)", isOn: $vm.readOnly)
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                Button {
                    vm.isSubmitting = true
                    Task {
                        defer { vm.isSubmitting = false }
                        let ok = await store.addShim(
                            command: vm.command,
                            alias: vm.alias,
                            snapshot: vm.snapshot.isEmpty ? nil : vm.snapshot,
                            guestDir: vm.guestDir,
                            enableNet: vm.enableNet,
                            readOnly: vm.readOnly
                        )
                        if ok { dismiss() }
                    }
                } label: {
                    if vm.isSubmitting {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Creating...")
                        }
                    } else {
                        Text("Create Shim")
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(vm.command.trimmingCharacters(in: .whitespaces).isEmpty || vm.isSubmitting)
            }
        }
        .padding(20)
        .frame(width: 460, height: 360)
    }
}

// MARK: - Start IDE Session Sheet

@MainActor
final class StartIdeViewModel: ObservableObject {
    @Published var projectPath: String = ""
    @Published var sessionName: String = ""
    @Published var snapshot: String = ""
    @Published var port: String = ""
    @Published var readOnly: Bool = false
    @Published var openInEditor: Bool = true
    @Published var editor: PreferredEditor
    @Published var isSubmitting: Bool = false

    init(defaultEditor: PreferredEditor) {
        self.editor = defaultEditor
    }
}

struct StartIdeSessionSheet: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm: StartIdeViewModel
    @Environment(\.dismiss) private var dismiss

    init(store: CowshStore) {
        self.store = store
        _vm = StateObject(wrappedValue: StartIdeViewModel(defaultEditor: store.preferredEditor))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Start Remote IDE Session")
                .font(.title3.weight(.bold))
            Text("Boot a Linux microVM with SSH + live virtio-fs mount and open it directly in Cursor, VS Code, or Zed.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Form {
                HStack {
                    TextField("Project folder", text: $vm.projectPath)
                    Button("Choose...") {
                        if let path = store.pickFolder(title: "Choose Project Folder for IDE Session") {
                            vm.projectPath = path
                            if vm.sessionName.isEmpty {
                                vm.sessionName = DistroPreset.sanitizeSlug(URL(fileURLWithPath: path).lastPathComponent, fallback: "ide")
                            }
                        }
                    }
                }
                TextField("Session name (optional)", text: $vm.sessionName)
                Picker("Snapshot", selection: $vm.snapshot) {
                    Text("Default (\(store.defaultSnapshot))").tag("")
                    ForEach(store.snapshots) { snap in
                        Text(snap.name).tag(snap.name)
                    }
                }
                TextField("SSH port (optional, auto-assigned if blank)", text: $vm.port)
                Toggle("Mount read-only (--ro)", isOn: $vm.readOnly)
                Toggle("Open editor automatically", isOn: $vm.openInEditor)
                if vm.openInEditor {
                    Picker("Editor", selection: $vm.editor) {
                        ForEach(PreferredEditor.allCases) { ed in
                            Text(ed.displayName).tag(ed)
                        }
                    }
                }
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                Button {
                    vm.isSubmitting = true
                    Task {
                        defer { vm.isSubmitting = false }
                        let ok = await store.startIdeSession(
                            projectPath: vm.projectPath,
                            name: vm.sessionName,
                            snapshot: vm.snapshot.isEmpty ? nil : vm.snapshot,
                            port: vm.port,
                            readOnly: vm.readOnly,
                            openEditor: vm.openInEditor ? vm.editor : nil
                        )
                        if ok { dismiss() }
                    }
                } label: {
                    if vm.isSubmitting {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Starting...")
                        }
                    } else {
                        Text("Start IDE Session")
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(vm.projectPath.trimmingCharacters(in: .whitespaces).isEmpty || vm.isSubmitting)
            }
        }
        .padding(20)
        .frame(width: 500, height: 420)
    }
}

// MARK: - Add Custom Linux App Sheet

@MainActor
final class AddCustomAppViewModel: ObservableObject {
    @Published var command: String = ""
    @Published var name: String = ""
    @Published var slug: String = ""
    @Published var snapshot: String = ""
    @Published var ephemeral: Bool = false
    @Published var terminal: Bool = false
    @Published var noGui: Bool = false
    @Published var noNet: Bool = false
    @Published var noHome: Bool = false
    @Published var isSubmitting: Bool = false
}

struct AddCustomAppSheet: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm = AddCustomAppViewModel()
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Add Custom Linux App")
                .font(.title3.weight(.bold))
            Text("Wrap any Linux command or binary as a clickable macOS `.app` launcher in `/Applications`.")
                .font(.caption)
                .foregroundStyle(.secondary)

            Form {
                TextField("Guest command (e.g. htop, btop, /usr/bin/mytool)", text: $vm.command)
                TextField("Display name (optional)", text: $vm.name)
                TextField("Slug / bundle ID (optional)", text: $vm.slug)
                Picker("Snapshot", selection: $vm.snapshot) {
                    Text("Default (\(store.defaultSnapshot))").tag("")
                    ForEach(store.snapshots) { snap in
                        Text(snap.name).tag(snap.name)
                    }
                }
                Toggle("Ephemeral (discard changes on exit)", isOn: $vm.ephemeral)
                Toggle("Terminal app (open in terminal window)", isOn: $vm.terminal)
                Toggle("Disable Wayland GUI (--no-gui)", isOn: $vm.noGui)
                Toggle("Disable networking (--no-net)", isOn: $vm.noNet)
                Toggle("Do not mount macOS home (--no-home)", isOn: $vm.noHome)
            }
            .formStyle(.grouped)

            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                Button {
                    vm.isSubmitting = true
                    Task {
                        defer { vm.isSubmitting = false }
                        let ok = await store.addCustomApp(
                            command: vm.command,
                            name: vm.name,
                            slug: vm.slug,
                            snapshot: vm.snapshot.isEmpty ? nil : vm.snapshot,
                            ephemeral: vm.ephemeral,
                            terminal: vm.terminal,
                            noGui: vm.noGui,
                            noNet: vm.noNet,
                            noHome: vm.noHome
                        )
                        if ok { dismiss() }
                    }
                } label: {
                    if vm.isSubmitting {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Creating...")
                        }
                    } else {
                        Text("Create App Launcher")
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(vm.command.trimmingCharacters(in: .whitespaces).isEmpty || vm.isSubmitting)
            }
        }
        .padding(20)
        .frame(width: 480, height: 430)
    }
}
