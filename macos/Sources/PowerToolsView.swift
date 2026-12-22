import SwiftUI

enum PowerToolsSubTab: String, CaseIterable, Identifiable {
    case matrix = "Matrix Runner"
    case builder = "Cowfile Builder"
    case mcp = "AI / MCP Setup"

    var id: String { rawValue }
}

@MainActor
final class PowerToolsViewModel: ObservableObject {
    @Published var subTab: PowerToolsSubTab = .matrix

    // Matrix state
    @Published var selectedMatrixTargets: Set<String> = ["ubuntu", "alpine"]
    @Published var matrixCommand: String = "uname -a && cat /etc/os-release | head -n 2"
    @Published var matrixCopyFolder: String = ""
    @Published var matrixEnableNet: Bool = false
    @Published var matrixAutoCreate: Bool = true
    @Published var matrixFailFast: Bool = false
    @Published var expandedResultTarget: String? = nil

    // Cowfile Builder state
    @Published var buildContextFolder: String = ""
    @Published var buildCowfilePath: String = ""
    @Published var buildTag: String = "my-custom-env"
    @Published var buildMemoryMb: Double = 512
    @Published var buildDiskMb: Double = 4096
    @Published var buildCpus: Int = 2
    @Published var buildEnableNet: Bool = true
    @Published var buildNoCache: Bool = false
    @Published var buildForce: Bool = true
}

struct PowerToolsView: View {
    @ObservedObject var store: CowshStore
    @StateObject private var vm = PowerToolsViewModel()

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack {
                Picker("Tool", selection: $vm.subTab) {
                    ForEach(PowerToolsSubTab.allCases) { tab in
                        Text(tab.rawValue).tag(tab)
                    }
                }
                .pickerStyle(.segmented)
                .frame(width: 420)
                Spacer()
                Button {
                    store.openURL(CowshDocs.distros)
                } label: {
                    Label("Cowfile & Matrix Docs", systemImage: "book")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }

            switch vm.subTab {
            case .matrix:
                matrixSection
            case .builder:
                builderSection
            case .mcp:
                mcpSection
            }
        }
    }

    // MARK: - Matrix Runner

    private var matrixSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            CardContainer(title: "Visual Matrix Runner", subtitle: "Run the same test or build command across multiple Linux distros in parallel") {
                VStack(alignment: .leading, spacing: 12) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Target Distros / Snapshots")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        let allTargets = Array(Set(store.snapshots.map(\.name) + DistroPreset.allCases.map(\.rawValue))).sorted()
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 105), spacing: 8)], spacing: 8) {
                            ForEach(allTargets, id: \.self) { target in
                                let selected = vm.selectedMatrixTargets.contains(target)
                                Button {
                                    if selected {
                                        vm.selectedMatrixTargets.remove(target)
                                    } else {
                                        vm.selectedMatrixTargets.insert(target)
                                    }
                                } label: {
                                    HStack(spacing: 5) {
                                        Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                                            .foregroundStyle(selected ? .white : .secondary)
                                        Text(target)
                                            .font(.caption.weight(.medium))
                                            .lineLimit(1)
                                    }
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 6)
                                    .padding(.horizontal, 8)
                                    .background(
                                        selected ? Color.accentColor : Color.primary.opacity(0.06),
                                        in: RoundedRectangle(cornerRadius: 8)
                                    )
                                    .foregroundStyle(selected ? .white : .primary)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }

                    VStack(alignment: .leading, spacing: 4) {
                        Text("Command to execute in each distro (-c)")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        TextField("e.g. pytest -q  or  cargo test", text: $vm.matrixCommand)
                            .textFieldStyle(.roundedBorder)
                            .font(.system(.callout, design: .monospaced))
                    }

                    HStack(spacing: 8) {
                        TextField("Optional project folder to copy into /work", text: $vm.matrixCopyFolder)
                            .textFieldStyle(.roundedBorder)
                        Button("Choose Folder...") {
                            if let path = store.pickFolder(title: "Choose Project Folder to Copy into Matrix") {
                                vm.matrixCopyFolder = path
                            }
                        }
                        if !vm.matrixCopyFolder.isEmpty {
                            Button("Clear") { vm.matrixCopyFolder = "" }
                                .buttonStyle(.borderless)
                                .foregroundStyle(.secondary)
                        }
                    }

                    HStack(spacing: 16) {
                        Toggle("Network (--net)", isOn: $vm.matrixEnableNet)
                        Toggle("Auto-create missing distros", isOn: $vm.matrixAutoCreate)
                        Toggle("Fail fast", isOn: $vm.matrixFailFast)
                        Spacer()
                        Button {
                            let targets = Array(vm.selectedMatrixTargets).sorted()
                            Task {
                                await store.runMatrix(
                                    targets: targets,
                                    command: vm.matrixCommand,
                                    copyHostPath: vm.matrixCopyFolder,
                                    enableNet: vm.matrixEnableNet,
                                    autoCreate: vm.matrixAutoCreate,
                                    failFast: vm.matrixFailFast
                                )
                            }
                        } label: {
                            if store.isJobRunning(key: "matrix:run") {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Running...")
                                }
                            } else {
                                Label("Run Matrix (\(vm.selectedMatrixTargets.count))", systemImage: "play.fill")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(vm.selectedMatrixTargets.isEmpty || vm.matrixCommand.trimmingCharacters(in: .whitespaces).isEmpty || store.isJobRunning(key: "matrix:run"))
                    }
                    .font(.callout)
                }
            }

            if !store.matrixResults.isEmpty {
                CardContainer(title: "Matrix Results", subtitle: "\(store.matrixResults.filter(\.passed).count) of \(store.matrixResults.count) passed") {
                    VStack(spacing: 8) {
                        ForEach(store.matrixResults) { res in
                            VStack(alignment: .leading, spacing: 6) {
                                HStack(spacing: 10) {
                                    Image(systemName: res.passed ? "checkmark.circle.fill" : "xmark.octagon.fill")
                                        .foregroundStyle(res.passed ? .green : .red)
                                    Text(res.target)
                                        .font(.headline)
                                    let failLabel = res.exitCode.map { "EXIT \($0)" } ?? "ERROR"
                                    PillTag(text: res.passed ? "PASS" : failLabel, tint: res.passed ? .green : .red)
                                    if let ms = res.durationMs {
                                        Text(String(format: "%.0f ms", ms))
                                            .font(.caption.monospacedDigit())
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    Button(vm.expandedResultTarget == res.target ? "Hide Output" : "Show Output") {
                                        vm.expandedResultTarget = (vm.expandedResultTarget == res.target) ? nil : res.target
                                    }
                                    .buttonStyle(.bordered)
                                    .controlSize(.small)
                                }

                                if vm.expandedResultTarget == res.target {
                                    ScrollView {
                                        Text(res.output.isEmpty ? "(no output)" : res.output)
                                            .font(.system(.caption, design: .monospaced))
                                            .textSelection(.enabled)
                                            .frame(maxWidth: .infinity, alignment: .leading)
                                            .padding(8)
                                    }
                                    .frame(maxHeight: 180)
                                    .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                                }
                            }
                            .padding(10)
                            .background(Color.primary.opacity(0.03), in: RoundedRectangle(cornerRadius: 10))
                        }
                    }
                }
            }
        }
    }

    // MARK: - Cowfile / Dockerfile Builder

    private var builderSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            CardContainer(title: "Cowfile / Dockerfile Builder", subtitle: "Build a reproducible frozen snapshot from a local Cowfile or Dockerfile") {
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 8) {
                        TextField("Build context folder (containing Cowfile or Dockerfile)", text: $vm.buildContextFolder)
                            .textFieldStyle(.roundedBorder)
                        Button("Choose Folder...") {
                            if let path = store.pickFolder(title: "Choose Build Context Folder") {
                                vm.buildContextFolder = path
                                if vm.buildTag == "my-custom-env" || vm.buildTag.isEmpty {
                                    vm.buildTag = DistroPreset.sanitizeSlug(URL(fileURLWithPath: path).lastPathComponent, fallback: "my-custom-env")
                                }
                            }
                        }
                    }

                    HStack(spacing: 8) {
                        TextField("Optional custom Cowfile/Dockerfile path (-f)", text: $vm.buildCowfilePath)
                            .textFieldStyle(.roundedBorder)
                        Button("Choose File...") {
                            if let path = store.pickFile(title: "Choose Cowfile or Dockerfile") {
                                vm.buildCowfilePath = path
                            }
                        }
                    }

                    HStack(spacing: 12) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Snapshot Tag (-t)")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.secondary)
                            TextField("e.g. rust-ci", text: $vm.buildTag)
                                .textFieldStyle(.roundedBorder)
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text("vCPUs: \(vm.buildCpus)")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.secondary)
                            Stepper("", value: $vm.buildCpus, in: 1...8)
                                .labelsHidden()
                        }
                    }

                    HStack(spacing: 20) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("RAM: \(Int(vm.buildMemoryMb)) MB")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                            Slider(value: $vm.buildMemoryMb, in: 256...4096, step: 256)
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text("Disk: \(Int(vm.buildDiskMb)) MB")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                            Slider(value: $vm.buildDiskMb, in: 1024...16384, step: 1024)
                        }
                    }

                    HStack(spacing: 16) {
                        Toggle("Network", isOn: $vm.buildEnableNet)
                        Toggle("No Cache", isOn: $vm.buildNoCache)
                        Toggle("Overwrite Existing (--force)", isOn: $vm.buildForce)
                        Spacer()
                        let trimmedBuildTag = vm.buildTag.trimmingCharacters(in: .whitespacesAndNewlines)
                        let trimmedBuildContext = vm.buildContextFolder.trimmingCharacters(in: .whitespacesAndNewlines)
                        let isBuildingTag = !trimmedBuildTag.isEmpty && store.isJobRunning(key: "build:\(trimmedBuildTag)")
                        Button {
                            Task {
                                _ = await store.runCowfileBuild(
                                    contextPath: trimmedBuildContext,
                                    cowfilePath: vm.buildCowfilePath,
                                    tag: trimmedBuildTag,
                                    memoryMb: Int(vm.buildMemoryMb),
                                    diskSizeMb: Int(vm.buildDiskMb),
                                    cpus: vm.buildCpus,
                                    enableNet: vm.buildEnableNet,
                                    noCache: vm.buildNoCache,
                                    force: vm.buildForce
                                )
                            }
                        } label: {
                            if isBuildingTag {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text("Building...")
                                }
                            } else {
                                Label("Build Snapshot", systemImage: "hammer.fill")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(trimmedBuildContext.isEmpty || trimmedBuildTag.isEmpty || isBuildingTag)
                    }
                    .font(.callout)
                }
            }

            if !store.buildOutput.isEmpty {
                CardContainer(title: "Live Build Output", subtitle: "Streams stdout & stderr as layers execute") {
                    ScrollView {
                        Text(store.buildOutput)
                            .font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(8)
                    }
                    .frame(height: 200)
                    .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                }
            }
        }
    }

    // MARK: - One-Click MCP Setup

    private var mcpSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            CardContainer(title: "One-Click AI Agent MCP Server", subtitle: "Give Claude Desktop, Cursor, or Windsurf instant access to isolated Linux microVMs via `cowsh mcp`") {
                VStack(alignment: .leading, spacing: 14) {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 12) {
                        ForEach(McpClientTarget.allCases) { client in
                            VStack(alignment: .leading, spacing: 8) {
                                HStack {
                                    Text(client.rawValue)
                                        .font(.headline)
                                    Spacer()
                                    if client.isConfigPresent {
                                        PillTag(text: "Config Found", tint: .green)
                                    }
                                }
                                let homePath = FileManager.default.homeDirectoryForCurrentUser.path
                                let fullPath = client.configURL.path
                                let displayPath: String = {
                                    if fullPath == homePath { return "~" }
                                    if fullPath.hasPrefix(homePath + "/") { return "~" + fullPath.dropFirst(homePath.count) }
                                    return fullPath
                                }()
                                Text(displayPath)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(2)
                                Spacer(minLength: 4)
                                Button("Auto-Install MCP") {
                                    store.installMcpConfig(for: client)
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                                .frame(maxWidth: .infinity)
                            }
                            .padding(12)
                            .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 10))
                        }
                    }

                    Divider()

                    HStack {
                        Text("JSON-RPC Configuration Snippet")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        Spacer()
                        Button {
                            store.copyMcpConfig()
                        } label: {
                            Label("Copy JSON", systemImage: "doc.on.doc")
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }

                    Text(store.mcpConfigJSON)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .background(Color.black.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                }
            }
        }
    }
}
